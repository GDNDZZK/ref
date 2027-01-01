//! Global config profile management backed by `profiles.json`.

use crate::api::ApiError;
use crate::hub::Hub;
use crate::subscription_patch::{self as patch, PatchError};
use crate::subscription_store::{self as store, CommitPlan, Snapshot};
use crate::subscriptions::{
    self, FetchOutcome, SUBSCRIPTIONS_STATE_FILE, SubscriptionState, spec_matches_key,
    validate_interval_minutes, validate_subscription_url,
};
use crate::util::write_atomic;
use ref_config::{PROFILES_FILE, ProfileManifest, SubscriptionSpec, resolve_profile_path};
use ref_proto::{
    ConfigFileEntry, ConfigFilesInfo, ConfigSubscription, ConfigSubscriptionInput,
    ERR_CONFIG_COMMIT_UNKNOWN, ERR_CONFIG_CONFLICT, ERR_CONFIG_STALE, ERR_CONFIG_TRUST_REQUIRED,
    ERR_CONFIG_UNAVAILABLE, ERR_INVALID_RESET, ERR_NOT_FOUND, EditStatus, ResetTarget,
    SubscriptionEdits,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

pub(crate) const ACTIVE_FILE: &str = "ref.json";
const JSONC_OVERRIDE_FILE: &str = "ref.jsonc";
const BAK_PREFIX: &str = "ref.json.";
const BAK_SUFFIX: &str = ".bak";
const TMP_SUFFIX: &str = ".tmp.json";
const UPDATE_CHECK_FILE: &str = "update-check.json";
const MAX_BACKUP_NUM: u32 = 999_999;
const EMPTY_CONFIG_TEXT: &str = "{}\n";
const LABEL_KEY: &str = "$name";
const ENV_OPEN: &str = "{env:";
const INVALID_UTF8_SUMMARY: &str = "invalid UTF-8";
const INVALID_UTF8_ERROR: &str = "File is not valid UTF-8";
const MAX_SLUG_LEN: usize = 48;
const MAX_GENERATED_PROFILE_ATTEMPTS: u32 = 10_000;

const RESERVED_FILES: &[&str] = &[
    PROFILES_FILE,
    SUBSCRIPTIONS_STATE_FILE,
    "subscriptions.lock",
    "subscriptions.txn",
    UPDATE_CHECK_FILE,
    "opencode.json",
    "opencode.jsonc",
    "config.json",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedProfile {
    pub(crate) display_file: String,
    pub(crate) state_key: String,
    pub(crate) path: PathBuf,
    pub(crate) is_external: bool,
    pub(crate) auto_discovered: bool,
}

pub(crate) fn effective_home(hub: &Hub) -> Option<&Path> {
    if hub.opts.sandbox_cwd.is_some() {
        None
    } else {
        hub.opts.home.as_deref()
    }
}

fn normalize_slashes(raw: &str) -> String {
    raw.replace('\\', "/")
}

fn is_reserved_name(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.ends_with(TMP_SUFFIX)
        || lower.starts_with(".ref-subscriptions.")
        || RESERVED_FILES
            .iter()
            .any(|reserved| file_name.eq_ignore_ascii_case(reserved))
}

fn reserved_in_root(dir: &Path, path: &Path) -> bool {
    path.strip_prefix(dir).is_ok_and(|relative| {
        relative
            .iter()
            .any(|part| part.to_str().is_some_and(is_reserved_name))
    })
}

fn check_reserved_path(dir: &Path, path: &Path) -> Result<(), ApiError> {
    if reserved_in_root(dir, path) || reserved_in_root(dir, &normalized_dedup_key(dir, path)) {
        return Err("Reserved config file cannot be used as a profile.".into());
    }
    Ok(())
}

fn is_json_or_jsonc(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.ends_with(".json") || lower.ends_with(".jsonc")
}

fn is_legacy_bak(file_name: &str) -> bool {
    let Some(mid) = file_name
        .strip_prefix(BAK_PREFIX)
        .and_then(|s| s.strip_suffix(BAK_SUFFIX))
    else {
        return false;
    };
    if mid.is_empty() || mid.starts_with('0') || !mid.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    mid.parse::<u32>()
        .is_ok_and(|num| (1..=MAX_BACKUP_NUM).contains(&num))
}

fn has_external_extension(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    !lower.ends_with(TMP_SUFFIX)
        && (lower.ends_with(".json") || lower.ends_with(".jsonc") || lower.ends_with(".bak"))
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_external_raw(raw: &str) -> bool {
    raw == "~"
        || raw.starts_with("~/")
        || raw.starts_with("~\\")
        || Path::new(raw).is_absolute()
        || has_windows_drive_prefix(raw)
}

/// Validates and normalizes a config profile path (internal relative or external absolute/`~/`).
pub(crate) fn resolve_profile(
    config_dir: &Path,
    home: Option<&Path>,
    raw: &str,
) -> Result<ResolvedProfile, ApiError> {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        return Err("Expected a profile path, not a URL.".into());
    }
    let invalid = || ApiError::from(format!("Invalid config profile path: {raw:?}"));
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(invalid());
    }

    if is_external_raw(trimmed) {
        return resolve_external_profile(config_dir, home, trimmed);
    }

    let slashed = normalize_slashes(trimmed);
    let mut rest = slashed.as_str();
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    if rest.is_empty() || rest.starts_with('/') || rest.ends_with('/') {
        return Err(invalid());
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains(':'))
    {
        return Err(invalid());
    }
    let file_name = *parts.last().ok_or_else(invalid)?;
    if !is_json_or_jsonc(file_name) && !is_legacy_bak(file_name) {
        return Err(invalid());
    }
    let display_file = parts.join("/");
    let path = parts
        .iter()
        .fold(config_dir.to_path_buf(), |acc, p| acc.join(p));
    check_reserved_path(config_dir, &path)?;
    let auto_discovered = parts.len() == 1;
    Ok(ResolvedProfile {
        state_key: display_file.clone(),
        display_file,
        path,
        is_external: false,
        auto_discovered,
    })
}

fn resolve_external_profile(
    config_dir: &Path,
    home: Option<&Path>,
    trimmed: &str,
) -> Result<ResolvedProfile, ApiError> {
    let invalid = || ApiError::from(format!("Invalid external config profile path: {trimmed:?}"));
    let slashed = collapse_slashes(&normalize_slashes(trimmed));
    if slashed == "~" || slashed.ends_with('/') {
        return Err(invalid());
    }
    let is_tilde = slashed.starts_with("~/");
    if is_tilde && home.is_none() {
        return Err(format!(
            "Cannot expand '~' for profile {trimmed:?}: home directory is not configured."
        )
        .into());
    }
    if slashed.split('/').enumerate().any(|(i, p)| {
        p == ".." || (p.contains(':') && !(i == 0 && p.len() == 2 && has_windows_drive_prefix(p)))
    }) {
        return Err(invalid());
    }
    let path = resolve_profile_path(config_dir, home, &slashed);
    if !path.is_absolute() {
        return Err(invalid());
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(invalid)?;
    if file_name.eq_ignore_ascii_case(SUBSCRIPTIONS_STATE_FILE)
        || file_name.eq_ignore_ascii_case(PROFILES_FILE)
        || file_name.eq_ignore_ascii_case(UPDATE_CHECK_FILE)
        || file_name
            .to_ascii_lowercase()
            .starts_with(".ref-subscriptions.")
    {
        return Err("Reserved file cannot be used as a profile.".into());
    }
    if !has_external_extension(file_name) {
        return Err(format!(
            "External config profile must end with .json, .jsonc, or .bak: {trimmed:?}"
        )
        .into());
    }
    check_reserved_path(config_dir, &path)?;
    let display_file = if is_tilde {
        collapse_slashes(&slashed)
    } else {
        normalize_slashes(&path.to_string_lossy())
    };
    let state_key = normalize_slashes(&path.to_string_lossy());
    Ok(ResolvedProfile {
        display_file,
        state_key,
        path,
        is_external: true,
        auto_discovered: false,
    })
}

fn collapse_slashes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_slash = false;
    for ch in s.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            prev_slash = false;
            out.push(ch);
        }
    }
    out
}

fn file_metadata_opt(path: &Path, label: &str) -> Result<Option<std::fs::Metadata>, ApiError> {
    match std::fs::metadata(path) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err(format!("Config path is not a file: {label}").into());
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => {
            tracing::warn!(
                "cannot stat config profile {}: kind={:?} os={:?}",
                path.display(),
                e.kind(),
                e.raw_os_error()
            );
            Err(format!("Cannot stat {label}: {e}").into())
        }
    }
}

pub(crate) fn load_manifest(config_dir: &Path) -> Result<ProfileManifest, ApiError> {
    let manifest_path = config_dir.join(PROFILES_FILE);
    let Some(meta) = file_metadata_opt(&manifest_path, PROFILES_FILE)? else {
        return Ok(ProfileManifest::default());
    };
    if meta.len() > 1024 * 1024 {
        return Err(PatchError::Unavailable.into());
    }
    ref_config::load_profiles_manifest(config_dir)
        .map(|opt| opt.unwrap_or_default())
        .map_err(|_| ApiError::from("Invalid profiles manifest."))
}

fn save_manifest(config_dir: &Path, manifest: &ProfileManifest) -> Result<(), ApiError> {
    store::write_manifest(config_dir, manifest)
}

fn modified_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn is_root_auto_discovered(name: &str) -> bool {
    !is_reserved_name(name) && (is_json_or_jsonc(name) || is_legacy_bak(name))
}

fn discover_root_profiles(dir: &Path) -> Result<Vec<ResolvedProfile>, ApiError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            tracing::warn!(
                "cannot read config directory {}: kind={:?} os={:?}",
                dir.display(),
                e.kind(),
                e.raw_os_error()
            );
            return Err(ApiError::from(format!(
                "Cannot read {}: {e}",
                dir.display()
            )));
        }
    };
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_root_auto_discovered(name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        out.push(ResolvedProfile {
            display_file: name.to_string(),
            state_key: name.to_string(),
            path,
            is_external: false,
            auto_discovered: true,
        });
    }
    Ok(out)
}

pub(crate) fn active_profile(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
) -> Result<ResolvedProfile, ApiError> {
    let raw = manifest.active.as_deref().unwrap_or(ACTIVE_FILE);
    let requested = resolve_profile(config_dir, home, raw)?;
    let identity = normalized_dedup_key(config_dir, &requested.path);
    let matches = |target: &ResolvedProfile| {
        target.state_key == requested.state_key
            || normalized_dedup_key(config_dir, &target.path) == identity
    };
    for spec in &manifest.subscriptions {
        if let Ok(target) = resolve_profile(config_dir, home, &spec.file)
            && matches(&target)
        {
            return Ok(target);
        }
    }
    for file in &manifest.files {
        if let Ok(target) = resolve_profile(config_dir, home, file)
            && target.is_external
            && matches(&target)
        {
            return Ok(target);
        }
    }
    Ok(requested)
}

fn parse_raw_object(raw: &str) -> (Value, Option<String>) {
    match ref_config::parse_jsonc(raw) {
        Ok(v @ Value::Object(_)) => (v, None),
        Ok(_) => (Value::Null, Some("config must be a JSON object".into())),
        Err(e) => (Value::Null, Some(e.to_string())),
    }
}

fn require_object(raw: &str) -> Result<Map<String, Value>, ApiError> {
    match ref_config::parse_jsonc(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err("Config must be a JSON object.".into()),
        Err(e) => Err(format!("Invalid JSONC: {e}").into()),
    }
}

fn extract_label(parsed: &Value) -> Option<String> {
    parsed
        .get(LABEL_KEY)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn normalize_opt_name(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn summarize_profile(exists: bool, parsed: &Value, parse_error: Option<&str>) -> String {
    if parse_error.is_some() {
        return "syntax error".into();
    }
    if !exists {
        return "not created yet".into();
    }
    let Some(obj) = parsed.as_object() else {
        return "empty".into();
    };
    let mut parts = Vec::new();
    if let Some(providers) = obj.get("provider").and_then(Value::as_object)
        && !providers.is_empty()
    {
        let n = providers.len();
        let noun = if n == 1 { "provider" } else { "providers" };
        parts.push(format!("{n} {noun}"));
    }
    if let Some(model) = obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(model.to_string());
    }
    if let Some(mcp) = obj.get("mcp").and_then(Value::as_object)
        && !mcp.is_empty()
    {
        parts.push(format!("{} mcp", mcp.len()));
    }
    if parts.is_empty()
        && let Some(agents) = obj.get("agent").and_then(Value::as_object)
        && !agents.is_empty()
    {
        let n = agents.len();
        let noun = if n == 1 { "agent" } else { "agents" };
        parts.push(format!("{n} {noun}"));
    }
    if parts.is_empty() {
        "empty".into()
    } else {
        parts.join(" · ")
    }
}

fn collect_env_vars(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::String(s) => collect_env_vars_in_str(s, out),
        Value::Array(items) => {
            for item in items {
                collect_env_vars(item, out);
            }
        }
        Value::Object(map) => {
            for val in map.values() {
                collect_env_vars(val, out);
            }
        }
        _ => {}
    }
}

fn collect_env_vars_in_str(mut rest: &str, out: &mut BTreeSet<String>) {
    while let Some(start) = rest.find(ENV_OPEN) {
        let after_open = &rest[start + ENV_OPEN.len()..];
        let Some(end) = after_open.find('}') else {
            break;
        };
        let var = after_open[..end].trim();
        if !var.is_empty() {
            out.insert(var.to_string());
        }
        rest = &after_open[end + 1..];
    }
}

fn build_env_status(parsed: &Value, is_mock: bool) -> BTreeMap<String, bool> {
    build_env_status_with(parsed, is_mock, |var| std::env::var(var).ok())
}

fn build_env_status_with(
    parsed: &Value,
    is_mock: bool,
    lookup: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, bool> {
    let mut vars = BTreeSet::new();
    collect_env_vars(parsed, &mut vars);
    vars.into_iter()
        .map(|var| {
            let present = !is_mock && lookup(&var).is_some_and(|v| !v.trim().is_empty());
            (var, present)
        })
        .collect()
}

fn env_config_override(is_mock: bool) -> Option<String> {
    if is_mock {
        return None;
    }
    for key in ["REF_CONFIG", "OPENCODE_CONFIG"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn global_dirs_for_overrides(
    config_dir: &Path,
    home: Option<&Path>,
    is_mock: bool,
) -> Vec<PathBuf> {
    let mut dirs = vec![config_dir.to_path_buf()];
    if is_mock {
        return dirs;
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".config")));
    if let Some(oc_dir) = std::env::var_os("OPENCODE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(oc_dir));
    } else if let Some(b) = &base {
        dirs.push(b.join("opencode"));
    }
    if let Some(b) = &base {
        let ref_dir = b.join("ref");
        if ref_dir != config_dir {
            dirs.push(ref_dir);
        }
    }
    dirs
}

struct DecodedProfile {
    raw_text: String,
    parsed: Value,
    parse_error: Option<String>,
    invalid_utf8: bool,
}

impl DecodedProfile {
    fn empty() -> Self {
        Self {
            raw_text: EMPTY_CONFIG_TEXT.to_string(),
            parsed: json!({}),
            parse_error: None,
            invalid_utf8: false,
        }
    }
}

fn decode_profile_bytes(bytes: &[u8]) -> DecodedProfile {
    match std::str::from_utf8(bytes) {
        Ok(raw) => {
            let (parsed, parse_error) = parse_raw_object(raw);
            DecodedProfile {
                raw_text: raw.to_string(),
                parsed,
                parse_error,
                invalid_utf8: false,
            }
        }
        Err(_) => DecodedProfile {
            raw_text: String::from_utf8_lossy(bytes).into_owned(),
            parsed: Value::Null,
            parse_error: Some(INVALID_UTF8_ERROR.to_string()),
            invalid_utf8: true,
        },
    }
}

fn build_subscription_view(
    spec: &SubscriptionSpec,
    state: Option<&SubscriptionState>,
) -> ConfigSubscription {
    ConfigSubscription {
        name: normalize_opt_name(spec.name.as_deref()),
        url: spec.url.clone(),
        auto_update: spec.auto_update,
        interval_minutes: spec.interval_minutes,
        update_on_startup: spec.update_on_startup.unwrap_or(spec.auto_update),
        last_checked_at: state.and_then(|s| s.last_checked_at),
        last_updated_at: state.and_then(|s| s.last_updated_at),
        last_error: state.and_then(SubscriptionState::safe_error),
    }
}

fn build_entry(
    resolved: &ResolvedProfile,
    active: bool,
    meta: Option<&std::fs::Metadata>,
    decoded: &DecodedProfile,
    subscription: Option<ConfigSubscription>,
) -> ConfigFileEntry {
    let exists = meta.is_some();
    let summary = if decoded.invalid_utf8 {
        INVALID_UTF8_SUMMARY.to_string()
    } else {
        summarize_profile(exists, &decoded.parsed, decoded.parse_error.as_deref())
    };
    let label = subscription
        .as_ref()
        .and_then(|s| normalize_opt_name(s.name.as_deref()))
        .or_else(|| extract_label(&decoded.parsed));
    ConfigFileEntry {
        file: resolved.display_file.clone(),
        active,
        exists,
        label,
        summary,
        modified_at: meta.map_or(0, modified_ms),
        size: meta.map_or(0, std::fs::Metadata::len),
        is_external: resolved.is_external,
        subscription,
    }
}

fn require_config_dir(hub: &Hub) -> Result<PathBuf, ApiError> {
    hub.opts
        .config_dir
        .clone()
        .ok_or_else(|| ApiError::from("Global config directory is not configured."))
}

fn normalized_dedup_key(config_dir: &Path, path: &Path) -> PathBuf {
    let Ok(real) = dunce::canonicalize(path) else {
        return path.to_path_buf();
    };
    if let Ok(root) = dunce::canonicalize(config_dir)
        && let Ok(relative) = real.strip_prefix(root)
    {
        return config_dir.join(relative);
    }
    real
}

fn check_registration(dir: &Path, home: Option<&Path>, snap: &Snapshot) -> Result<(), ApiError> {
    let identity = normalized_dedup_key(dir, &snap.target.path);
    let mut registered = None;
    let registrations = snap
        .manifest
        .files
        .iter()
        .chain(&snap.manifest.active)
        .chain(snap.manifest.subscriptions.iter().map(|s| &s.file));
    for raw in registrations {
        let Ok(entry) = resolve_profile(dir, home, raw) else {
            continue;
        };
        if normalized_dedup_key(dir, &entry.path) != identity {
            continue;
        }
        if registered.is_none() || entry.is_external {
            registered = Some(entry.display_file);
        }
        if entry.is_external {
            break;
        }
    }
    if registered.is_some_and(|file| file != snap.file) {
        return Err("Use the existing profile entry instead of an alias.".into());
    }
    Ok(())
}

struct CollectedProfiles {
    active: ResolvedProfile,
    discovered: BTreeMap<String, ResolvedProfile>,
    warnings: Vec<String>,
}

fn collect_manifest_profiles(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
) -> Result<CollectedProfiles, ApiError> {
    let active = active_profile(config_dir, home, manifest)?;
    let mut map: BTreeMap<String, ResolvedProfile> = BTreeMap::new();
    let mut seen_paths = BTreeSet::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut insert_profile = |prof: ResolvedProfile| {
        if map.contains_key(&prof.state_key) {
            return;
        }
        if !seen_paths.insert(normalized_dedup_key(config_dir, &prof.path)) {
            return;
        }
        map.insert(prof.state_key.clone(), prof);
    };

    for spec in &manifest.subscriptions {
        match resolve_profile(config_dir, home, &spec.file) {
            Ok(res) => insert_profile(res),
            Err(_) => warnings.push("Invalid subscription entry in profiles.json.".into()),
        }
    }
    insert_profile(active.clone());
    for raw in &manifest.files {
        match resolve_profile(config_dir, home, raw) {
            Ok(res) => insert_profile(res),
            Err(err) => {
                if raw.contains("://") {
                    warnings.push("Invalid profile path in profiles.json.".into());
                } else {
                    warnings.push(format!(
                        "Invalid profile entry {raw:?} in {PROFILES_FILE}: {err}"
                    ));
                }
            }
        }
    }
    for item in discover_root_profiles(config_dir)? {
        insert_profile(item);
    }
    Ok(CollectedProfiles {
        active,
        discovered: map,
        warnings,
    })
}

fn ensure_registered_if_needed(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &mut ProfileManifest,
    resolved: &ResolvedProfile,
) -> bool {
    let before = manifest.files.len();
    let identity = normalized_dedup_key(config_dir, &resolved.path);
    let registered = |file: &str| {
        resolve_profile(config_dir, home, file)
            .is_ok_and(|r| normalized_dedup_key(config_dir, &r.path) == identity)
    };
    let bound = manifest.subscriptions.iter().any(|s| registered(&s.file));
    let mut kept = false;
    let mut changed = false;
    manifest.files.retain_mut(|file| {
        if !registered(file) {
            return true;
        }
        if bound || kept {
            return false;
        }
        kept = true;
        if resolved.is_external && !is_external_raw(file.trim()) {
            file.clone_from(&resolved.display_file);
            changed = true;
        }
        true
    });
    if resolved.auto_discovered || bound || kept {
        return changed || before != manifest.files.len();
    }
    manifest.files.push(resolved.display_file.clone());
    true
}

fn remove_from_files(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &mut ProfileManifest,
    state_key: &str,
) -> bool {
    let Ok(target) = resolve_profile(config_dir, home, state_key) else {
        return false;
    };
    let identity = normalized_dedup_key(config_dir, &target.path);
    let before = manifest.files.len();
    manifest.files.retain(|f| {
        resolve_profile(config_dir, home, f)
            .ok()
            .is_none_or(|r| normalized_dedup_key(config_dir, &r.path) != identity)
    });
    manifest.files.len() != before
}

fn remove_from_subscriptions(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &mut ProfileManifest,
    state_key: &str,
) -> bool {
    let before = manifest.subscriptions.len();
    manifest
        .subscriptions
        .retain(|s| !spec_matches_key(config_dir, home, s, state_key));
    manifest.subscriptions.len() != before
}

fn slugify_profile_name(raw: &str) -> Option<String> {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= MAX_SLUG_LEN {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    (!slug.is_empty()).then_some(slug)
}

fn generate_unique_profile(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
    stem: Option<String>,
) -> Result<ResolvedProfile, ApiError> {
    let taken: BTreeSet<String> = manifest
        .files
        .iter()
        .filter_map(|f| {
            resolve_profile(config_dir, home, f)
                .ok()
                .map(|r| r.state_key)
        })
        .chain(manifest.subscriptions.iter().filter_map(|s| {
            resolve_profile(config_dir, home, &s.file)
                .ok()
                .map(|r| r.state_key)
        }))
        .collect();

    let is_available = |name: &str| -> bool {
        if is_reserved_name(name) || taken.contains(name) {
            return false;
        }
        std::fs::symlink_metadata(config_dir.join(name)).is_err()
    };
    if let Some(base) = stem {
        let first = format!("{base}.json");
        if is_available(&first) {
            return resolve_profile(config_dir, home, &first);
        }
        for n in 2..=MAX_GENERATED_PROFILE_ATTEMPTS {
            let cand = format!("{base}-{n}.json");
            if is_available(&cand) {
                return resolve_profile(config_dir, home, &cand);
            }
        }
    } else {
        for n in 1..=MAX_GENERATED_PROFILE_ATTEMPTS {
            let cand = format!("profile-{n}.json");
            if is_available(&cand) {
                return resolve_profile(config_dir, home, &cand);
            }
        }
    }
    Err("Could not allocate a unique config profile filename.".into())
}

async fn load_proxy_for_cwd(
    hub: &Arc<Hub>,
    cwd: &str,
) -> Result<ref_config::ProxyConfig, ApiError> {
    crate::ops::load_config_checked(hub, PathBuf::from(cwd))
        .await
        .map(|cfg| cfg.proxy)
}

impl From<PatchError> for ApiError {
    fn from(error: PatchError) -> Self {
        match error {
            PatchError::Invalid => "Invalid subscription JSONC object.".into(),
            PatchError::Limit => "Subscription edit limit exceeded.".into(),
            PatchError::Stale => {
                Self::coded(ERR_CONFIG_STALE, "Configuration changed. Read it again.")
            }
            PatchError::Unavailable => Self::coded(
                ERR_CONFIG_UNAVAILABLE,
                "Subscription state unavailable. Review the file before continuing.",
            ),
            PatchError::InvalidReset => Self::coded(ERR_INVALID_RESET, "Invalid reset target."),
            PatchError::Conflict(_) => Self::coded(
                ERR_CONFIG_CONFLICT,
                "Subscription changes conflict with local edits.",
            ),
            PatchError::TrustRequired => Self::coded(
                ERR_CONFIG_TRUST_REQUIRED,
                "Subscription destination requires review.",
            ),
        }
    }
}

fn unknown() -> ApiError {
    ApiError::coded(
        ERR_CONFIG_COMMIT_UNKNOWN,
        "Configuration write outcome unknown. Read it again before retrying.",
    )
}

pub(crate) async fn with_store<T: Send + 'static>(
    hub: &Arc<Hub>,
    op: impl FnOnce(&Arc<Hub>, &Path) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let dir = require_config_dir(hub)?;
    let _lock = hub.config_files_lock.lock().await;
    let hub = hub.clone();
    tokio::task::spawn_blocking(move || op(&hub, &dir))
        .await
        .map_err(|_| ApiError::from(PatchError::Unavailable))?
}

fn verify_revision(snap: &Snapshot, expected: Option<&str>) -> Result<(), ApiError> {
    let actual = snap.spec.as_ref().map(|_| snap.revision.as_str());
    if actual != expected || actual == Some("") {
        return Err(PatchError::Stale.into());
    }
    Ok(())
}

pub(crate) fn require_editable(snap: &Snapshot) -> Result<(), ApiError> {
    match snap.status {
        Some(EditStatus::Ready | EditStatus::Conflict | EditStatus::TrustRequired)
            if snap.spec.is_some() && snap.record().is_some() =>
        {
            Ok(())
        }
        _ => Err(PatchError::Unavailable.into()),
    }
}

fn subscription_edits(snap: &Snapshot) -> Result<Option<SubscriptionEdits>, ApiError> {
    if snap.spec.is_none() {
        return Ok(None);
    }
    let status = snap.status.ok_or(PatchError::Unavailable)?;
    let changes = if require_editable(snap).is_ok() {
        let record = snap.record().ok_or(PatchError::Unavailable)?;
        let latest = record.candidate.as_ref().map_or(&record.base, |c| &c.raw);
        patch::changes(&patch::parse(latest)?, &record.patch, &record.blocked)
    } else {
        Vec::new()
    };
    Ok(Some(SubscriptionEdits {
        revision: snap.revision.clone(),
        status,
        changes,
    }))
}

fn build_info(
    hub: &Arc<Hub>,
    config_dir: &Path,
    selected_raw: Option<&str>,
    cwd: &str,
) -> Result<Value, ApiError> {
    let is_mock = hub.opts.sandbox_cwd.is_some();
    let home = effective_home(hub);
    let tables = store::load_tables(config_dir, home)?;
    let manifest = &tables.manifest;
    let CollectedProfiles {
        active,
        discovered,
        warnings: mut extra_warnings,
    } = collect_manifest_profiles(config_dir, home, manifest)?;

    let raw = selected_raw.map(str::trim).filter(|s| !s.is_empty());
    let mut snap = store::snapshot_with(
        config_dir,
        home,
        &tables,
        raw.unwrap_or(&active.display_file),
    )?;
    if snap.status == Some(EditStatus::BaselineMissing)
        && let Ok(migrated) = store::migrate(&snap)
    {
        let mut state = snap.state.clone().unwrap_or_default();
        state.schema = 1;
        state.etag = None;
        state.last_modified = None;
        state.last_error = None;
        state.content_sha256 = Some(store::sha256(migrated.base.as_bytes()));
        state.record = Some(migrated);
        if store::commit(
            config_dir,
            &snap,
            CommitPlan {
                manifest: snap.manifest.clone(),
                state: Some(state),
                effective: snap.effective.clone(),
            },
        )
        .is_ok()
            && let Ok(updated) = store::snapshot(config_dir, home, &snap.file)
        {
            snap = updated;
        }
    }
    let selected = &snap.target;
    let subscription_edits = subscription_edits(&snap)?;
    let meta = file_metadata_opt(&selected.path, &selected.display_file)?;
    let mut damaged = snap.status == Some(EditStatus::Damaged);
    let selected_dedup_key = normalized_dedup_key(config_dir, &selected.path);
    if !discovered.contains_key(&selected.state_key) && snap.effective.is_none() {
        return Err(ApiError::coded(ERR_NOT_FOUND, "Config profile not found."));
    }
    let selected_decoded = snap
        .effective
        .as_deref()
        .map_or_else(DecodedProfile::empty, decode_profile_bytes);
    let override_key = manifest
        .active
        .is_none()
        .then(|| normalized_dedup_key(config_dir, &config_dir.join(JSONC_OVERRIDE_FILE)));
    let mut has_jsonc_override =
        meta.is_some() && override_key.as_ref() == Some(&selected_dedup_key);
    let mut files = Vec::with_capacity(discovered.len());
    for (key, prof) in &discovered {
        let is_selected = key == &selected.state_key
            || normalized_dedup_key(config_dir, &prof.path) == selected_dedup_key;
        if is_selected {
            continue;
        }
        let row = match store::snapshot_with(config_dir, home, &tables, &prof.display_file) {
            Ok(row) => row,
            Err(err) if err.code.is_none() || err.code == Some(ERR_CONFIG_UNAVAILABLE) => {
                extra_warnings.push("Config profile unavailable.".into());
                continue;
            }
            Err(err) => return Err(err),
        };
        let row_meta = file_metadata_opt(&prof.path, &prof.display_file)?;
        damaged |= row.status == Some(EditStatus::Damaged);
        let decoded = row
            .effective
            .as_deref()
            .map_or_else(DecodedProfile::empty, decode_profile_bytes);
        if row_meta.is_some()
            && override_key.as_ref() == Some(&normalized_dedup_key(config_dir, &prof.path))
        {
            has_jsonc_override = true;
        }
        files.push(build_entry(
            prof,
            key == &active.state_key,
            row_meta.as_ref(),
            &decoded,
            row.spec
                .as_ref()
                .map(|spec| build_subscription_view(spec, row.state.as_ref())),
        ));
    }
    if damaged {
        extra_warnings.push("Subscription state unavailable.".into());
    }
    let selected_active = active.state_key == selected.state_key
        || normalized_dedup_key(config_dir, &active.path) == selected_dedup_key;
    files.push(build_entry(
        selected,
        selected_active,
        meta.as_ref(),
        &selected_decoded,
        snap.spec
            .as_ref()
            .map(|spec| build_subscription_view(spec, snap.state.as_ref())),
    ));
    files.sort_by(|a, b| {
        (!a.active, a.file != ACTIVE_FILE, a.file.as_str()).cmp(&(
            !b.active,
            b.file != ACTIVE_FILE,
            b.file.as_str(),
        ))
    });

    let selected_content = selected_decoded;
    let env_status = build_env_status(&selected_content.parsed, is_mock);
    let env_override = env_config_override(is_mock);
    let globals = global_dirs_for_overrides(config_dir, home, is_mock);
    let project_overrides = ref_config::project_config_files(
        home,
        &globals,
        hub.opts.sandbox_cwd.as_deref(),
        Path::new(cwd),
    )
    .into_iter()
    .map(|p| p.to_string_lossy().into_owned())
    .collect();

    let info = ConfigFilesInfo {
        config_dir: config_dir.to_string_lossy().into_owned(),
        files,
        selected_file: selected.display_file.clone(),
        raw_text: selected_content.raw_text,
        parsed: selected_content.parsed,
        parse_error: selected_content.parse_error,
        env_status,
        has_jsonc_override,
        env_config_override: env_override,
        project_overrides,
        warnings: extra_warnings,
        subscription_edits,
    };
    serde_json::to_value(info).map_err(|_| PatchError::Unavailable.into())
}

fn after_write(
    hub: &Arc<Hub>,
    dir: &Path,
    selected: Option<&str>,
    cwd: &str,
) -> Result<Value, ApiError> {
    build_info(hub, dir, selected, cwd).map_err(|_| unknown())
}

pub(crate) async fn get_config_files(
    hub: &Arc<Hub>,
    file: Option<String>,
    cwd: String,
) -> Result<Value, ApiError> {
    with_store(hub, move |hub, dir| {
        build_info(hub, dir, file.as_deref(), &cwd)
    })
    .await
}

pub(crate) async fn preview_config_reset(
    hub: &Arc<Hub>,
    file: String,
    expected_revision: String,
    content: String,
    release_ids: Vec<String>,
    target: ResetTarget,
) -> Result<Value, ApiError> {
    with_store(hub, move |hub, dir| {
        let snap = store::snapshot(dir, effective_home(hub), &file)?;
        verify_revision(&snap, Some(&expected_revision))?;
        require_editable(&snap)?;
        let draft = patch::parse(&content)?;
        let preview = patch::preview(&snap, &draft, &release_ids, &target)?;
        serde_json::to_value(preview).map_err(|_| PatchError::Unavailable.into())
    })
    .await
}

fn write_local(
    dir: &Path,
    home: Option<&Path>,
    snap: &Snapshot,
    content: String,
) -> Result<(), ApiError> {
    if snap.spec.is_some() {
        return Err(PatchError::Stale.into());
    }
    check_registration(dir, home, snap)?;
    let mut manifest = snap.manifest.clone();
    let register = ensure_registered_if_needed(dir, home, &mut manifest, &snap.target);
    write_atomic(&snap.target.path, content.as_bytes(), true).map_err(|e| {
        tracing::warn!(
            "failed to write config profile {}: kind={:?} os={:?}",
            snap.target.path.display(),
            e.kind(),
            e.raw_os_error()
        );
        ApiError::from(format!("Cannot save config profile: {e}"))
    })?;
    if register {
        save_manifest(dir, &manifest).map_err(|_| unknown())?;
    }
    Ok(())
}

pub(crate) async fn save_config_file(
    hub: &Arc<Hub>,
    file: String,
    content: String,
    cwd: String,
    expected_revision: Option<String>,
    release_ids: Vec<String>,
) -> Result<Value, ApiError> {
    with_store(hub, move |hub, dir| {
        let home = effective_home(hub);
        let snap = store::snapshot(dir, home, &file)?;
        verify_revision(&snap, expected_revision.as_deref())?;
        if snap.spec.is_none() {
            if !release_ids.is_empty() {
                return Err(PatchError::Stale.into());
            }
            require_object(&content)?;
            write_local(dir, home, &snap, content)?;
        } else {
            match snap.status {
                Some(EditStatus::Ready | EditStatus::Conflict | EditStatus::TrustRequired) => {
                    let draft = patch::parse(&content)?;
                    let (ops, effective) = patch::propose(&snap, &draft, &release_ids)?;
                    let prior = snap.record().ok_or(PatchError::Unavailable)?;
                    if prior.patch == ops && prior.candidate.is_none() && release_ids.is_empty() {
                        let mut info = build_info(hub, dir, Some(&snap.file), &cwd)?;
                        if let Some(warnings) = info["warnings"].as_array_mut() {
                            warnings.push(json!("Only structural subscription edits are saved."));
                        }
                        return Ok(info);
                    }
                    let mut state = snap.state.clone().ok_or(PatchError::Unavailable)?;
                    if let Some(candidate) = prior.candidate.clone() {
                        state.accept(candidate)?;
                    }
                    let record = state.record.as_mut().ok_or(PatchError::Unavailable)?;
                    record.patch = ops;
                    record.effective_sha256 = store::sha256(effective.raw.as_bytes());
                    record.renew();
                    store::commit(
                        dir,
                        &snap,
                        CommitPlan {
                            manifest: snap.manifest.clone(),
                            state: Some(state),
                            effective: Some(effective.raw.into_bytes()),
                        },
                    )?;
                }
                Some(EditStatus::BaselineMissing) if store::migrate(&snap).is_ok() => {
                    let migrated = store::migrate(&snap)?;
                    let mut migrated_state = snap.state.clone().unwrap_or_default();
                    migrated_state.schema = 1;
                    migrated_state.etag = None;
                    migrated_state.last_modified = None;
                    migrated_state.last_error = None;
                    migrated_state.content_sha256 = Some(store::sha256(migrated.base.as_bytes()));
                    migrated_state.record = Some(migrated);
                    let mut migrated_snap = snap.clone();
                    migrated_snap.state = Some(migrated_state.clone());
                    migrated_snap.status = Some(EditStatus::Ready);

                    let draft = patch::parse(&content)?;
                    let (ops, effective) = patch::propose(&migrated_snap, &draft, &release_ids)?;
                    let record = migrated_state
                        .record
                        .as_mut()
                        .ok_or(PatchError::Unavailable)?;
                    record.patch = ops;
                    record.effective_sha256 = store::sha256(effective.raw.as_bytes());
                    record.renew();
                    store::commit(
                        dir,
                        &snap,
                        CommitPlan {
                            manifest: snap.manifest.clone(),
                            state: Some(migrated_state),
                            effective: Some(effective.raw.into_bytes()),
                        },
                    )?;
                }
                Some(EditStatus::Drift | EditStatus::BaselineMissing) => {
                    if !release_ids.is_empty() {
                        return Err(PatchError::InvalidReset.into());
                    }
                    require_object(&content)?;
                    // do not fabricate a remote baseline or silently re-enable auto-overwrite.
                    store::commit(
                        dir,
                        &snap,
                        CommitPlan {
                            manifest: snap.manifest.clone(),
                            state: snap.state.clone(),
                            effective: Some(content.into_bytes()),
                        },
                    )?;
                }
                _ => return Err(PatchError::Unavailable.into()),
            }
        }
        after_write(hub, dir, Some(&snap.file), &cwd)
    })
    .await
}

pub(crate) async fn create_config_file(
    hub: &Arc<Hub>,
    label: Option<String>,
    clone_current: bool,
    content: Option<String>,
    file: Option<String>,
    subscription: Option<ConfigSubscriptionInput>,
    cwd: String,
) -> Result<Value, ApiError> {
    let config_dir = require_config_dir(hub)?;
    if let Some(sub_in) = subscription {
        return create_subscribed_config_file(hub, config_dir, label, file, sub_in, cwd).await;
    }

    with_store(hub, move |hub, dir| {
        let home = effective_home(hub);
        let manifest = load_manifest(dir)?;
        let label_trimmed = normalize_opt_name(label.as_deref());
        let target = if let Some(raw) = file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            resolve_profile(dir, home, raw)?
        } else if manifest.active.is_none()
            && label_trimmed.is_none()
            && file_metadata_opt(&dir.join(ACTIVE_FILE), ACTIVE_FILE)?.is_none()
        {
            resolve_profile(dir, home, ACTIVE_FILE)?
        } else {
            let stem = label_trimmed.as_deref().and_then(slugify_profile_name);
            generate_unique_profile(dir, home, &manifest, stem)?
        };
        let snap = store::snapshot(dir, home, &target.display_file)?;
        if snap.spec.is_some() || snap.effective.is_some() {
            return Err("Config profile already exists.".into());
        }
        let mut map = if let Some(raw) = content {
            require_object(&raw)?
        } else if clone_current {
            let active = active_profile(dir, home, &manifest)?;
            let source = store::snapshot(dir, home, &active.display_file)?;
            match source.effective {
                Some(bytes) => {
                    let raw = std::str::from_utf8(&bytes).map_err(|_| INVALID_UTF8_ERROR)?;
                    require_object(raw)?
                }
                None => Map::new(),
            }
        } else {
            Map::new()
        };

        if let Some(lbl) = label {
            let trimmed = lbl.trim();
            if trimmed.is_empty() {
                map.remove(LABEL_KEY);
            } else {
                map.insert(LABEL_KEY.to_string(), Value::String(trimmed.to_string()));
            }
        }

        let mut new_text =
            serde_json::to_string_pretty(&Value::Object(map)).expect("object serializes");
        new_text.push('\n');

        write_local(dir, home, &snap, new_text)?;
        after_write(hub, dir, Some(&snap.file), &cwd)
    })
    .await
}

fn subscription_spec(
    file: String,
    input: ConfigSubscriptionInput,
) -> Result<SubscriptionSpec, ApiError> {
    validate_interval_minutes(input.interval_minutes)?;
    Ok(SubscriptionSpec {
        name: normalize_opt_name(input.name.as_deref()),
        file,
        url: validate_subscription_url(&input.url)?,
        auto_update: input.auto_update,
        interval_minutes: input.interval_minutes,
        update_on_startup: input.update_on_startup,
    })
}

async fn create_subscribed_config_file(
    hub: &Arc<Hub>,
    config_dir: PathBuf,
    label: Option<String>,
    file: Option<String>,
    sub_in: ConfigSubscriptionInput,
    cwd: String,
) -> Result<Value, ApiError> {
    let (snap, spec) = with_store(hub, move |hub, dir| {
        let home = effective_home(hub);
        let name = match file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => raw.to_owned(),
            None => {
                // A path component of the URL can be a bearer secret.
                let stem = sub_in
                    .name
                    .as_deref()
                    .and_then(slugify_profile_name)
                    .or_else(|| label.as_deref().and_then(slugify_profile_name))
                    .unwrap_or_else(|| "subscription".into());
                let manifest = load_manifest(&config_dir)?;
                generate_unique_profile(&config_dir, home, &manifest, Some(stem))?.display_file
            }
        };
        let snap = store::snapshot(dir, home, &name)?;
        if snap.effective.is_some() || snap.spec.is_some() {
            return Err("Config profile already exists.".into());
        }
        check_registration(&config_dir, home, &snap)?;
        let spec = subscription_spec(snap.file.clone(), sub_in)?;
        Ok((snap, spec))
    })
    .await?;
    fetch_binding(hub, snap, spec, cwd).await
}

/// Both first bind and an explicit source change start a completely new binding.
/// Do not alter the old file or validators until the new document is accepted.
async fn fetch_binding(
    hub: &Arc<Hub>,
    expected: Snapshot,
    spec: SubscriptionSpec,
    cwd: String,
) -> Result<Value, ApiError> {
    let proxy = load_proxy_for_cwd(hub, &cwd).await?;
    let fetched = subscriptions::fetch_subscription(&spec.url, &proxy, None, None).await;
    with_store(hub, move |hub, dir| {
        let home = effective_home(hub);
        let snap = store::snapshot(dir, home, &expected.file)?;
        if !expected.same_target(&snap)
            || (expected.spec.is_none() && expected.manifest != snap.manifest)
        {
            return Err(PatchError::Stale.into());
        }
        if expected.spec.is_none() {
            check_registration(dir, home, &snap)?;
        }
        let FetchOutcome::Updated(download) = fetched? else {
            return Err("Unexpected HTTP 304.".into());
        };
        let mut manifest = snap.manifest.clone();
        remove_from_files(dir, home, &mut manifest, &snap.target.state_key);
        remove_from_subscriptions(dir, home, &mut manifest, &snap.target.state_key);
        let effective = Some(download.raw.as_bytes().to_vec());
        let state = Some(SubscriptionState::initial(&spec.url, download));
        manifest.subscriptions.push(spec);
        store::commit(
            dir,
            &snap,
            CommitPlan {
                manifest,
                state,
                effective,
            },
        )?;
        after_write(hub, dir, Some(&snap.file), &cwd)
    })
    .await
}

pub(crate) async fn select_config_file(
    hub: &Arc<Hub>,
    file: String,
    cwd: String,
) -> Result<Value, ApiError> {
    with_store(hub, move |hub, dir| {
        let home = effective_home(hub);
        let snap = store::snapshot(dir, home, &file)?;
        let target = &snap.target;
        if snap.spec.is_none() {
            check_registration(dir, home, &snap)?;
        }
        let bytes = snap.effective.as_deref().ok_or_else(|| {
            ApiError::coded(
                ERR_NOT_FOUND,
                format!("Config profile not found: {}", target.display_file),
            )
        })?;
        require_object(std::str::from_utf8(bytes).map_err(|_| INVALID_UTF8_ERROR)?)?;
        let mut manifest = snap.manifest.clone();
        let active = active_profile(dir, home, &manifest)?;
        if normalized_dedup_key(dir, &active.path) != normalized_dedup_key(dir, &target.path) {
            manifest.active =
                (target.state_key != ACTIVE_FILE).then(|| target.display_file.clone());
        }
        ensure_registered_if_needed(dir, home, &mut manifest, target);
        if manifest == snap.manifest {
            return build_info(hub, dir, Some(&snap.file), &cwd);
        }
        save_manifest(dir, &manifest)?;
        after_write(hub, dir, Some(&snap.file), &cwd)
    })
    .await
}

enum Binding {
    Done(Value),
    Fetch(Box<Snapshot>, SubscriptionSpec),
}

pub(crate) async fn set_config_subscription(
    hub: &Arc<Hub>,
    file: String,
    subscription: Option<ConfigSubscriptionInput>,
    cwd: String,
    expected_revision: Option<String>,
) -> Result<Value, ApiError> {
    let work = cwd.clone();
    let action = with_store(hub, move |hub, dir| {
        let home = effective_home(hub);
        let snap = store::snapshot(dir, home, &file)?;
        verify_revision(&snap, expected_revision.as_deref())?;
        let mut manifest = snap.manifest.clone();
        let key = &snap.target.state_key;
        let state = if let Some(input) = subscription {
            let spelling = snap.spec.as_ref().map_or(&snap.file, |old| &old.file);
            let spec = subscription_spec(spelling.clone(), input)?;
            let Some(old) = &snap.spec else {
                check_registration(dir, home, &snap)?;
                return Ok(Binding::Fetch(Box::new(snap), spec));
            };
            if old.url.trim() != spec.url {
                let has_edits = snap
                    .record()
                    .is_some_and(|r| !r.patch.0.is_empty() || r.candidate.is_some());
                if has_edits || require_editable(&snap).is_err() {
                    return Err(ApiError::coded(
                        ERR_CONFIG_CONFLICT,
                        "Create a separate subscription or explicitly unlink this one first.",
                    ));
                }
                return Ok(Binding::Fetch(Box::new(snap), spec));
            }
            if *old == spec {
                return build_info(hub, dir, Some(&snap.file), &work).map(Binding::Done);
            }
            if snap.status == Some(EditStatus::Damaged) {
                return Err(PatchError::Unavailable.into());
            }
            let entry = manifest
                .subscriptions
                .iter_mut()
                .find(|entry| *entry == old)
                .ok_or(PatchError::Stale)?;
            *entry = spec;
            let mut next_state = snap.state.clone();
            if let Some(record) = next_state.as_mut().and_then(|s| s.record.as_mut()) {
                record.renew();
            }
            next_state
        } else {
            if !remove_from_subscriptions(dir, home, &mut manifest, key) {
                return Err(ApiError::coded(ERR_NOT_FOUND, "Profile is not subscribed."));
            }
            ensure_registered_if_needed(dir, home, &mut manifest, &snap.target);
            None
        };
        store::commit(
            dir,
            &snap,
            CommitPlan {
                manifest,
                state,
                effective: snap.effective.clone(),
            },
        )?;
        let selected = (snap.effective.is_some() || !snap.target.auto_discovered)
            .then_some(snap.file.as_str());
        after_write(hub, dir, selected, &work).map(Binding::Done)
    })
    .await?;
    match action {
        Binding::Done(info) => Ok(info),
        Binding::Fetch(expected, spec) => fetch_binding(hub, *expected, spec, cwd).await,
    }
}

pub(crate) async fn refresh_config_subscription(
    hub: &Arc<Hub>,
    file: String,
    cwd: String,
) -> Result<Value, ApiError> {
    let spec = with_store(hub, move |hub, dir| {
        store::snapshot(dir, effective_home(hub), &file)?
            .spec
            .ok_or_else(|| ApiError::coded(ERR_NOT_FOUND, "Profile is not subscribed."))
    })
    .await?;
    let proxy = load_proxy_for_cwd(hub, &cwd).await?;
    let selected = spec.file.clone();
    subscriptions::refresh_with(hub, &spec, &proxy, move |hub, dir, _| {
        after_write(hub, dir, Some(&selected), &cwd)
    })
    .await
}

fn pick_next_active(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
    deleted_key: &str,
) -> Result<Option<String>, ApiError> {
    let discovered = collect_manifest_profiles(config_dir, home, manifest)?.discovered;
    let deleted = resolve_profile(config_dir, home, deleted_key)?;
    let removed = normalized_dedup_key(config_dir, &deleted.path);
    let default_path = config_dir.join(ACTIVE_FILE);
    let default = normalized_dedup_key(config_dir, &default_path);
    let mut candidates = Vec::new();
    for prof in discovered.into_values() {
        let id = normalized_dedup_key(config_dir, &prof.path);
        if id == removed {
            continue;
        }
        let Ok(Some(meta)) = file_metadata_opt(&prof.path, &prof.display_file) else {
            continue;
        };
        candidates.push((
            id != default,
            std::cmp::Reverse(modified_ms(&meta)),
            prof.display_file,
            prof.path,
        ));
    }
    candidates.sort();
    for (non_default, _, file, path) in candidates {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        if require_object(&raw).is_ok() {
            return Ok(non_default.then_some(file));
        }
    }
    Ok(None)
}

fn remove_local(dir: &Path, home: Option<&Path>, snap: &Snapshot) -> Result<(), ApiError> {
    let current = store::snapshot(dir, home, &snap.file)?;
    if snap.target.is_external || snap.spec.is_some() || !snap.same_target(&current) {
        return Err(PatchError::Stale.into());
    }
    match std::fs::remove_file(&snap.target.path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => {
            tracing::warn!(
                "cannot remove config profile {}: kind={:?} os={:?}",
                snap.target.path.display(),
                e.kind(),
                e.raw_os_error()
            );
            Err(ApiError::from("Cannot remove config profile."))
        }
    }
}

pub(crate) async fn delete_config_file(
    hub: &Arc<Hub>,
    file: String,
    cwd: String,
    expected_revision: Option<String>,
) -> Result<Value, ApiError> {
    with_store(hub, move |hub, dir| {
        let home = effective_home(hub);
        let snap = store::snapshot(dir, home, &file)?;
        verify_revision(&snap, expected_revision.as_deref())?;
        let target = &snap.target;
        let key = &target.state_key;
        let mut manifest = snap.manifest.clone();
        if snap.spec.is_none() {
            check_registration(dir, home, &snap)?;
        }
        let current = active_profile(dir, home, &manifest)?;
        let active =
            normalized_dedup_key(dir, &current.path) == normalized_dedup_key(dir, &target.path);
        let listed = remove_from_files(dir, home, &mut manifest, key);
        let tracked = listed || snap.spec.is_some() || (active && manifest.active.is_some());
        if !tracked && (target.is_external || (!active && snap.effective.is_none())) {
            return Err(ApiError::coded(ERR_NOT_FOUND, "Config profile not found."));
        }
        remove_from_subscriptions(dir, home, &mut manifest, key);
        if active {
            manifest.active = pick_next_active(dir, home, &manifest, key)?;
        }
        let change_manifest = manifest != snap.manifest;
        let remove_file = !target.is_external && snap.effective.is_some();
        if !change_manifest && !remove_file {
            return build_info(hub, dir, None, &cwd);
        }
        if snap.spec.is_some() {
            store::commit(
                dir,
                &snap,
                CommitPlan {
                    manifest,
                    state: None,
                    effective: if remove_file {
                        None
                    } else {
                        snap.effective.clone()
                    },
                },
            )?;
        } else {
            if change_manifest {
                save_manifest(dir, &manifest)?;
            }
            if remove_file {
                remove_local(dir, home, &snap)
                    .map_err(|err| if change_manifest { unknown() } else { err })?;
            }
        }
        after_write(hub, dir, None, &cwd)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "ref-cfg-unit-{tag}-{}-{}",
            std::process::id(),
            crate::util::random_hex(6)
        ))
    }

    #[test]
    fn resolve_profile_validation() {
        let base = std::env::temp_dir();
        let cfg_dir_buf = base.join("ref-cfg-test");
        let home_buf = base.join("home-alice");
        let cfg_dir = cfg_dir_buf.as_path();
        let home = home_buf.as_path();

        let root = resolve_profile(cfg_dir, Some(home), "ref.json").unwrap();
        assert_eq!(root.display_file, "ref.json");
        assert!(!root.is_external);
        assert!(root.auto_discovered);

        let sub = resolve_profile(cfg_dir, Some(home), "profiles\\team.json").unwrap();
        assert_eq!(sub.display_file, "profiles/team.json");
        assert_eq!(sub.state_key, "profiles/team.json");
        assert!(!sub.is_external);
        assert!(!sub.auto_discovered);

        let bak = resolve_profile(cfg_dir, Some(home), "ref.json.42.bak").unwrap();
        assert_eq!(bak.display_file, "ref.json.42.bak");
        assert!(bak.auto_discovered);

        let jsonc = resolve_profile(cfg_dir, Some(home), "ref.jsonc").unwrap();
        assert_eq!(jsonc.display_file, "ref.jsonc");
        assert!(jsonc.auto_discovered);

        let expected_work = home.join("configs").join("work.jsonc");
        let expected_work_key = normalize_slashes(&expected_work.to_string_lossy());
        let ext_tilde = resolve_profile(cfg_dir, Some(home), "~/configs/work.jsonc").unwrap();
        assert_eq!(ext_tilde.display_file, "~/configs/work.jsonc");
        assert_eq!(ext_tilde.state_key, expected_work_key);
        assert!(ext_tilde.is_external);
        assert!(!ext_tilde.auto_discovered);

        let ext_abs = resolve_profile(cfg_dir, Some(home), &expected_work_key).unwrap();
        assert_eq!(ext_abs.state_key, ext_tilde.state_key);
        assert!(ext_abs.is_external);

        let team_bak = base.join("etc-ref").join("team.bak");
        let team_bak_str = normalize_slashes(&team_bak.to_string_lossy());
        let ext_bak = resolve_profile(cfg_dir, Some(home), &team_bak_str).unwrap();
        assert!(ext_bak.is_external);

        for slot in [
            "profiles.json",
            "subscriptions.txn",
            "subscriptions-state.json",
        ] {
            let file = format!("~/{slot}/team.json");
            assert!(resolve_profile(cfg_dir, Some(cfg_dir), &file).is_err());
            assert!(resolve_profile(cfg_dir, Some(home), &file).is_ok());
        }

        for bad in [
            "",
            "profiles.json",
            "subscriptions-state.json",
            "update-check.json",
            "opencode.json",
            "opencode.jsonc",
            "config.json",
            "ref.json.tmp.json",
            "profiles/opencode.json",
            "profiles/foo.tmp.json",
            "subscriptions-state.json/private.json",
            "profiles/.ref-subscriptions.private.json",
            "profiles/secret:alias.json",
            "ref.json.0.bak",
            "ref.json.01.bak",
            "ref.json.1000000.bak",
            "../ref.json",
            "profiles/../ref.json",
            "notes.txt",
            "~",
            "~/",
            "/tmp/bad.txt",
            "/tmp/bad.tmp.json",
        ] {
            assert!(
                resolve_profile(cfg_dir, Some(home), bad).is_err(),
                "accepted {bad:?}"
            );
        }
    }

    #[test]
    fn write_atomic_preserves_leaf_symlink_and_allows_775_dirs() {
        let root = tmp_dir("atomic");
        let cfg_dir = root.join("config");
        let target = cfg_dir.join("ref.json");
        write_atomic(&target, b"{\"a\":1}\n", true).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"a\":1}\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&cfg_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o600
            );
            // Existing 0775 directory is accepted without chmod or rejection.
            std::fs::set_permissions(&cfg_dir, std::fs::Permissions::from_mode(0o775)).unwrap();
            write_atomic(&target, b"{\"a\":2}\n", true).unwrap();
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"a\":2}\n");
            assert_eq!(
                std::fs::metadata(&cfg_dir).unwrap().permissions().mode() & 0o777,
                0o775
            );

            // Editing a leaf symlink updates its target and keeps the symlink intact.
            let outside = root.join("shared.json");
            std::fs::write(&outside, "{\"v\":1}\n").unwrap();
            let link = cfg_dir.join("linked.json");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            write_atomic(&link, b"{\"v\":2}\n", true).unwrap();
            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "{\"v\":2}\n");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn discover_root_profiles_ignores_reserved_and_follows_symlinks() {
        let root = tmp_dir("discover");
        let cfg_dir = root.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("ref.json"), "{}\n").unwrap();
        std::fs::write(cfg_dir.join("ref.json.tmp.json"), "stale").unwrap();
        std::fs::write(cfg_dir.join(".ref-subscriptions.tmp"), "stale").unwrap();
        std::fs::write(cfg_dir.join("subscriptions.txn"), "legacy").unwrap();
        std::fs::write(cfg_dir.join("profiles.json"), "{}\n").unwrap();

        #[cfg(unix)]
        {
            let target = root.join("external.json");
            std::fs::write(&target, "{\"model\":\"p/m\"}\n").unwrap();
            std::os::unix::fs::symlink(&target, cfg_dir.join("linked.json")).unwrap();
        }

        let found: BTreeSet<String> = discover_root_profiles(&cfg_dir)
            .unwrap()
            .into_iter()
            .map(|p| p.display_file)
            .collect();
        assert!(found.contains("ref.json"));
        assert!(!found.contains("ref.json.tmp.json"));
        assert!(!found.contains(".ref-subscriptions.tmp"));
        assert!(!found.contains("subscriptions.txn"));
        assert!(!found.contains("profiles.json"));
        #[cfg(unix)]
        assert!(found.contains("linked.json"));

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn env_scanning_and_profile_summaries() {
        let parsed = json!({
            "$name": "  Work  ",
            "model": "anthropic/claude-sonnet-4-5",
            "provider": {
                "anthropic": { "options": { "apiKey": "{env:PATH}" } },
                "openai": { "options": { "headers": { "X": "{env:MISSING_REF_TEST_ENV_999} {env:PATH}" } } }
            }
        });
        assert_eq!(extract_label(&parsed).as_deref(), Some("Work"));
        assert_eq!(
            summarize_profile(true, &parsed, None),
            "2 providers · anthropic/claude-sonnet-4-5"
        );
        assert_eq!(
            summarize_profile(false, &json!({}), None),
            "not created yet"
        );
        assert_eq!(
            summarize_profile(true, &Value::Null, Some("bad")),
            "syntax error"
        );

        let real_env = build_env_status(&parsed, false);
        assert_eq!(real_env.get("PATH"), Some(&true));
        assert_eq!(real_env.get("MISSING_REF_TEST_ENV_999"), Some(&false));

        let mock_env = build_env_status(&parsed, true);
        assert_eq!(mock_env.get("PATH"), Some(&false));

        let ws_doc =
            json!({ "a": "{env:BLANK_VAR}", "b": "{env:PADDED_VAR}", "c": "{env:EMPTY_VAR}" });
        let ws_env = build_env_status_with(&ws_doc, false, |k| match k {
            "BLANK_VAR" => Some("   \t\n ".into()),
            "PADDED_VAR" => Some("  sk-live  ".into()),
            "EMPTY_VAR" => Some(String::new()),
            _ => None,
        });
        assert_eq!(ws_env.get("BLANK_VAR"), Some(&false));
        assert_eq!(ws_env.get("PADDED_VAR"), Some(&true));
        assert_eq!(ws_env.get("EMPTY_VAR"), Some(&false));
    }
}
