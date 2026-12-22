//! Crash-safe global config profile management backed by `profiles.json`.

use crate::api::ApiError;
use crate::hub::Hub;
use crate::subscriptions::{
    self, FetchOutcome, SUBSCRIPTIONS_STATE_FILE, SubscriptionState, load_states, save_states,
    spec_matches_key, validate_interval_minutes, validate_subscription_url,
};
use ref_config::{PROFILES_FILE, ProfileManifest, SubscriptionSpec, resolve_profile_path};
use ref_proto::{
    ConfigFileEntry, ConfigFilesInfo, ConfigSubscription, ConfigSubscriptionInput, ERR_NOT_FOUND,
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
    UPDATE_CHECK_FILE,
    "opencode.json",
    "opencode.jsonc",
    "config.json",
];

#[cfg(unix)]
const DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const FILE_MODE: u32 = 0o600;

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

/// Removes leftover `*.tmp.json` regular files in `dir` on server startup.
/// Never follows symlinks.
pub(crate) fn cleanup_incomplete(dir: &Path) {
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            tracing::debug!("cannot stat config dir {}: {e}", dir.display());
            return;
        }
    };
    let ft = meta.file_type();
    if ft.is_symlink() || !ft.is_dir() {
        tracing::warn!(
            "skipping cleanup on non-regular config dir {}",
            dir.display()
        );
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::debug!("cannot read config dir {}: {e}", dir.display());
            return;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.ends_with(TMP_SUFFIX) {
            continue;
        }
        let path = entry.path();
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                "cannot remove incomplete config temp {}: {e}",
                path.display()
            );
        }
    }
}

/// Atomically writes `bytes` to `target` via sibling `<name>.tmp.json` + fsync + rename.
/// Refuses symlinks and non-regular files at both `target` and `<name>.tmp.json`.
pub(crate) fn write_cow_json(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("invalid config path: {}", target.display()))?;
    ensure_config_dir(parent)?;
    reject_non_regular_target(target)?;

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid config file name: {}", target.display()))?;
    let tmp = parent.join(format!("{file_name}{TMP_SUFFIX}"));
    remove_stale_tmp(&tmp)?;

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(FILE_MODE);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("cannot create {}: {e}", tmp.display()))?;
    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()
    })();
    drop(file);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "cannot rename {} to {}: {e}",
            tmp.display(),
            target.display()
        ));
    }
    #[cfg(unix)]
    if let Ok(dir_file) = std::fs::File::open(parent) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

fn ensure_config_dir(dir: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || !ft.is_dir() {
                return Err(format!(
                    "config directory {} must be a regular directory",
                    dir.display()
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(DIR_MODE))
                    .map_err(|e| format!("cannot set permissions on {}: {e}", dir.display()))?;
            }
            Ok(())
        }
        Err(e) => Err(format!("cannot stat {}: {e}", dir.display())),
    }
}

fn reject_non_regular_target(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || !ft.is_file() {
                return Err(format!(
                    "refusing to overwrite non-regular file {}",
                    path.display()
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot stat {}: {e}", path.display())),
    }
}

fn remove_stale_tmp(tmp: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(tmp) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || !ft.is_file() {
                return Err(format!(
                    "refusing to overwrite non-regular temporary file {}",
                    tmp.display()
                ));
            }
            std::fs::remove_file(tmp)
                .map_err(|e| format!("cannot remove stale {}: {e}", tmp.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot stat {}: {e}", tmp.display())),
    }
}

fn normalize_slashes(raw: &str) -> String {
    raw.replace('\\', "/")
}

fn is_reserved_name(file_name: &str) -> bool {
    file_name.to_ascii_lowercase().ends_with(TMP_SUFFIX)
        || RESERVED_FILES
            .iter()
            .any(|reserved| file_name.eq_ignore_ascii_case(reserved))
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
        .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return Err(invalid());
    }
    let file_name = *parts.last().ok_or_else(invalid)?;
    if is_reserved_name(file_name) {
        return Err(format!("Reserved config file cannot be used as a profile: {raw:?}").into());
    }
    if !is_json_or_jsonc(file_name) && !is_legacy_bak(file_name) {
        return Err(invalid());
    }
    let display_file = parts.join("/");
    let path = parts
        .iter()
        .fold(config_dir.to_path_buf(), |acc, p| acc.join(p));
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
    if slashed.split('/').any(|p| p == "..") {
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
    if file_name.ends_with(TMP_SUFFIX) {
        return Err(format!("Reserved temp file cannot be used as a profile: {trimmed:?}").into());
    }
    if !has_external_extension(file_name) {
        return Err(format!(
            "External config profile must end with .json, .jsonc, or .bak: {trimmed:?}"
        )
        .into());
    }
    for reserved in RESERVED_FILES {
        if path == config_dir.join(reserved) {
            return Err(
                format!("Reserved config file cannot be used as a profile: {trimmed:?}").into(),
            );
        }
    }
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

pub(crate) fn verify_regular_parents(root: &Path, target: &Path) -> Result<(), ApiError> {
    let Ok(rel) = target.strip_prefix(root) else {
        return Ok(());
    };
    let components: Vec<_> = rel.components().collect();
    if components.len() <= 1 {
        return Ok(());
    }
    let mut cur = root.to_path_buf();
    for comp in &components[..components.len() - 1] {
        cur.push(comp);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                let ft = meta.file_type();
                if ft.is_symlink() || !ft.is_dir() {
                    return Err(format!(
                        "Refusing to traverse non-regular config directory: {}",
                        cur.display()
                    )
                    .into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("Cannot stat {}: {e}", cur.display()).into()),
        }
    }
    Ok(())
}

pub(crate) fn verify_regular_config_dir(dir: &Path) -> Result<bool, ApiError> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || !ft.is_dir() {
                return Err(format!(
                    "Config directory {} must be a regular directory.",
                    dir.display()
                )
                .into());
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("Cannot stat {}: {e}", dir.display()).into()),
    }
}

pub(crate) fn regular_metadata_opt(
    path: &Path,
    label: &str,
) -> Result<Option<std::fs::Metadata>, ApiError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || !ft.is_file() {
                return Err(format!("Refusing to access non-regular config file: {label}").into());
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Cannot stat {label}: {e}").into()),
    }
}

fn regular_metadata_req(path: &Path, label: &str) -> Result<std::fs::Metadata, ApiError> {
    regular_metadata_opt(path, label)?
        .ok_or_else(|| ApiError::coded(ERR_NOT_FOUND, format!("Config profile not found: {label}")))
}

pub(crate) fn load_manifest(config_dir: &Path) -> Result<ProfileManifest, ApiError> {
    if !verify_regular_config_dir(config_dir)? {
        return Ok(ProfileManifest::default());
    }
    let manifest_path = config_dir.join(PROFILES_FILE);
    if regular_metadata_opt(&manifest_path, PROFILES_FILE)?.is_none() {
        return Ok(ProfileManifest::default());
    }
    ref_config::load_profiles_manifest(config_dir)
        .map(|opt| opt.unwrap_or_default())
        .map_err(|e| ApiError::from(format!("Invalid {PROFILES_FILE}: {e}")))
}

fn save_manifest(config_dir: &Path, manifest: &ProfileManifest) -> Result<(), ApiError> {
    let manifest_path = config_dir.join(PROFILES_FILE);
    if manifest.active.is_none() && manifest.files.is_empty() && manifest.subscriptions.is_empty() {
        match std::fs::symlink_metadata(&manifest_path) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.file_type().is_file() => {
                std::fs::remove_file(&manifest_path)
                    .map_err(|e| ApiError::from(format!("Cannot remove {PROFILES_FILE}: {e}")))?;
            }
            Ok(_) => {
                return Err(format!("Refusing to remove non-regular {PROFILES_FILE}").into());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot stat {PROFILES_FILE}: {e}").into()),
        }
        return Ok(());
    }
    let mut bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| ApiError::from(format!("Cannot serialize {PROFILES_FILE}: {e}")))?;
    bytes.push(b'\n');
    write_cow_json(&manifest_path, &bytes).map_err(ApiError::from)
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
    if !verify_regular_config_dir(dir)? {
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(dir)
        .map_err(|e| ApiError::from(format!("Cannot read {}: {e}", dir.display())))?;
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
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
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

fn active_profile(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
) -> Result<ResolvedProfile, ApiError> {
    let raw = manifest.active.as_deref().unwrap_or(ACTIVE_FILE);
    resolve_profile(config_dir, home, raw)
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
        last_error: state.and_then(|s| s.last_error.clone()),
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
    let is_symlink = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    if is_symlink {
        return path.to_path_buf();
    }
    if let Ok(rel) = path.strip_prefix(config_dir) {
        return config_dir.join(rel);
    }
    if let Ok(canon_dir) = std::fs::canonicalize(config_dir)
        && let Ok(canon_path) = std::fs::canonicalize(path)
        && let Ok(rel) = canon_path.strip_prefix(&canon_dir)
    {
        return config_dir.join(rel);
    }
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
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
    let mut seen_paths: BTreeSet<PathBuf> = BTreeSet::new();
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

    insert_profile(active.clone());
    for item in discover_root_profiles(config_dir)? {
        insert_profile(item);
    }
    for raw in &manifest.files {
        match resolve_profile(config_dir, home, raw) {
            Ok(res) => insert_profile(res),
            Err(err) => {
                let msg = format!("Invalid profile entry {raw:?} in {PROFILES_FILE}: {err}");
                tracing::warn!("{msg}");
                warnings.push(msg);
            }
        }
    }
    for spec in &manifest.subscriptions {
        match resolve_profile(config_dir, home, &spec.file) {
            Ok(res) => insert_profile(res),
            Err(err) => {
                let msg = format!(
                    "Invalid subscription entry {:?} in {PROFILES_FILE}: {err}",
                    spec.file
                );
                tracing::warn!("{msg}");
                warnings.push(msg);
            }
        }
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
    if resolved.auto_discovered {
        return false;
    }
    let in_files = manifest.files.iter().any(|f| {
        resolve_profile(config_dir, home, f)
            .ok()
            .is_some_and(|r| r.state_key == resolved.state_key)
    });
    let in_subs = manifest
        .subscriptions
        .iter()
        .any(|s| spec_matches_key(config_dir, home, s, &resolved.state_key));
    if in_files || in_subs {
        return false;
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
    let before = manifest.files.len();
    manifest.files.retain(|f| {
        resolve_profile(config_dir, home, f)
            .ok()
            .is_none_or(|r| r.state_key != state_key)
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

fn manifest_tracks_key(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
    state_key: &str,
) -> bool {
    let matches_active = manifest.active.as_deref().is_some_and(|raw| {
        resolve_profile(config_dir, home, raw)
            .ok()
            .is_some_and(|r| r.state_key == state_key)
    });
    let matches_files = manifest.files.iter().any(|raw| {
        resolve_profile(config_dir, home, raw)
            .ok()
            .is_some_and(|r| r.state_key == state_key)
    });
    let matches_subs = manifest
        .subscriptions
        .iter()
        .any(|s| spec_matches_key(config_dir, home, s, state_key));
    matches_active || matches_files || matches_subs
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

fn url_stem_hint(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let seg = parsed.path_segments()?.next_back()?;
    let trimmed = seg.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let stem = if lower.ends_with(".jsonc") {
        &trimmed[..trimmed.len() - 6]
    } else if lower.ends_with(".json") {
        &trimmed[..trimmed.len() - 5]
    } else {
        trimmed
    };
    slugify_profile_name(stem)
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
    let hub_clone = hub.clone();
    let cwd_owned = cwd.to_string();
    tokio::task::spawn_blocking(move || hub_clone.load_config(Path::new(&cwd_owned)).proxy)
        .await
        .map_err(|e| ApiError::from(format!("loading proxy config failed: {e}")))
}

async fn build_info(
    hub: &Arc<Hub>,
    config_dir: PathBuf,
    selected_raw: Option<String>,
    cwd: String,
) -> Result<Value, ApiError> {
    let hub_clone = hub.clone();
    let info = tokio::task::spawn_blocking(move || -> Result<ConfigFilesInfo, ApiError> {
        let is_mock = hub_clone.opts.sandbox_cwd.is_some();
        let home = if is_mock {
            None
        } else {
            hub_clone.opts.home.as_deref()
        };
        let manifest = load_manifest(&config_dir)?;
        let states = load_states(&config_dir).map_err(ApiError::from)?;
        let CollectedProfiles {
            active,
            discovered,
            warnings: mut extra_warnings,
        } = collect_manifest_profiles(&config_dir, home, &manifest)?;

        let selected = match selected_raw
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => resolve_profile(&config_dir, home, raw)?,
            None => active.clone(),
        };

        let selected_dedup_key = normalized_dedup_key(&config_dir, &selected.path);
        let is_selected_registered = discovered.contains_key(&selected.state_key)
            || discovered
                .values()
                .any(|p| normalized_dedup_key(&config_dir, &p.path) == selected_dedup_key);
        if !is_selected_registered {
            if !selected.is_external {
                verify_regular_parents(&config_dir, &selected.path)?;
            }
            regular_metadata_req(&selected.path, &selected.display_file)?;
        }

        let mut subs_by_key: BTreeMap<String, ConfigSubscription> = BTreeMap::new();
        for spec in &manifest.subscriptions {
            if let Ok(r) = resolve_profile(&config_dir, home, &spec.file) {
                subs_by_key.insert(
                    r.state_key.clone(),
                    build_subscription_view(spec, states.get(&r.state_key)),
                );
            }
        }

        let mut files = Vec::with_capacity(discovered.len());
        let mut selected_decoded: Option<DecodedProfile> = None;

        for (key, prof) in &discovered {
            let is_selected = key == &selected.state_key
                || normalized_dedup_key(&config_dir, &prof.path) == selected_dedup_key;
            if !prof.is_external
                && let Err(err) = verify_regular_parents(&config_dir, &prof.path)
            {
                if is_selected {
                    return Err(err);
                }
                extra_warnings.push(err.message);
                continue;
            }
            let meta = match regular_metadata_opt(&prof.path, &prof.display_file) {
                Ok(meta) => meta,
                Err(err) => {
                    if is_selected {
                        return Err(err);
                    }
                    extra_warnings.push(err.message);
                    continue;
                }
            };
            let decoded = match &meta {
                Some(_) => match std::fs::read(&prof.path) {
                    Ok(bytes) => decode_profile_bytes(&bytes),
                    Err(e) => {
                        let err = ApiError::from(format!("Cannot read {}: {e}", prof.display_file));
                        if is_selected {
                            return Err(err);
                        }
                        extra_warnings.push(err.message);
                        continue;
                    }
                },
                None => DecodedProfile::empty(),
            };
            let sub_view = subs_by_key.get(key).cloned();
            let is_active = key == &active.state_key;
            files.push(build_entry(
                prof,
                is_active,
                meta.as_ref(),
                &decoded,
                sub_view,
            ));
            if is_selected {
                selected_decoded = Some(decoded);
            }
        }

        if selected_decoded.is_none() {
            let meta = regular_metadata_req(&selected.path, &selected.display_file)?;
            let bytes = std::fs::read(&selected.path).map_err(|e| {
                ApiError::from(format!("Cannot read {}: {e}", selected.display_file))
            })?;
            let decoded = decode_profile_bytes(&bytes);
            files.push(build_entry(
                &selected,
                false,
                Some(&meta),
                &decoded,
                subs_by_key.get(&selected.state_key).cloned(),
            ));
            selected_decoded = Some(decoded);
        }

        files.sort_by(|a, b| {
            (!a.active, a.file != ACTIVE_FILE, a.file.as_str()).cmp(&(
                !b.active,
                b.file != ACTIVE_FILE,
                b.file.as_str(),
            ))
        });

        let selected_content = selected_decoded.expect("selected_decoded populated");
        let env_status = build_env_status(&selected_content.parsed, is_mock);
        let has_jsonc_override = manifest.active.is_none()
            && regular_metadata_opt(&config_dir.join(JSONC_OVERRIDE_FILE), JSONC_OVERRIDE_FILE)?
                .is_some();
        let env_override = env_config_override(is_mock);
        let globals = global_dirs_for_overrides(&config_dir, home, is_mock);
        let project_overrides = ref_config::project_config_files(
            home,
            &globals,
            hub_clone.opts.sandbox_cwd.as_deref(),
            Path::new(&cwd),
        )
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();

        let merged = hub_clone.load_config(Path::new(&cwd));
        let mut warnings = merged.warnings;
        warnings.extend(extra_warnings);
        Ok(ConfigFilesInfo {
            config_dir: config_dir.to_string_lossy().into_owned(),
            files,
            selected_file: selected.display_file,
            raw_text: selected_content.raw_text,
            parsed: selected_content.parsed,
            parse_error: selected_content.parse_error,
            env_status,
            has_jsonc_override,
            env_config_override: env_override,
            project_overrides,
            warnings,
        })
    })
    .await
    .map_err(|e| ApiError::from(format!("reading config files failed: {e}")))??;

    Ok(serde_json::to_value(info).expect("ConfigFilesInfo serializes"))
}

pub(crate) async fn get_config_files(
    hub: &Arc<Hub>,
    file: Option<String>,
    cwd: String,
) -> Result<Value, ApiError> {
    let config_dir = require_config_dir(hub)?;
    let _guard = hub.config_files_lock.lock().await;
    build_info(hub, config_dir, file, cwd).await
}

pub(crate) async fn save_config_file(
    hub: &Arc<Hub>,
    file: String,
    content: String,
    cwd: String,
) -> Result<Value, ApiError> {
    let config_dir = require_config_dir(hub)?;
    let home = effective_home(hub).map(Path::to_path_buf);
    let resolved = resolve_profile(&config_dir, home.as_deref(), &file)?;
    require_object(&content)?;

    let _guard = hub.config_files_lock.lock().await;
    let dir_for_write = config_dir.clone();
    let res_clone = resolved.clone();
    let bytes = content.into_bytes();
    tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
        let mut manifest = load_manifest(&dir_for_write)?;
        if !res_clone.is_external {
            verify_regular_parents(&dir_for_write, &res_clone.path)?;
        }
        reject_non_regular_target(&res_clone.path).map_err(ApiError::from)?;

        let unsubscribed = remove_from_subscriptions(
            &dir_for_write,
            home.as_deref(),
            &mut manifest,
            &res_clone.state_key,
        );
        if unsubscribed {
            ensure_registered_if_needed(
                &dir_for_write,
                home.as_deref(),
                &mut manifest,
                &res_clone,
            );
            save_manifest(&dir_for_write, &manifest)?;
        }

        write_cow_json(&res_clone.path, &bytes).map_err(ApiError::from)?;

        if unsubscribed {
            match load_states(&dir_for_write) {
                Ok(mut states) => {
                    if states.remove(&res_clone.state_key).is_some()
                        && let Err(err) = save_states(&dir_for_write, &states)
                    {
                        tracing::warn!(
                            "failed to save {SUBSCRIPTIONS_STATE_FILE} after unsubscribing {}: {err}",
                            res_clone.display_file
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        "failed to load {SUBSCRIPTIONS_STATE_FILE} after unsubscribing {}: {err}",
                        res_clone.display_file
                    );
                }
            }
        } else if ensure_registered_if_needed(
            &dir_for_write,
            home.as_deref(),
            &mut manifest,
            &res_clone,
        ) {
            save_manifest(&dir_for_write, &manifest)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| ApiError::from(format!("saving config failed: {e}")))??;

    build_info(hub, config_dir, Some(resolved.display_file), cwd).await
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

    let home = effective_home(hub).map(Path::to_path_buf);
    let _guard = hub.config_files_lock.lock().await;
    let dir_for_write = config_dir.clone();

    let selected = tokio::task::spawn_blocking(move || -> Result<String, ApiError> {
        let mut manifest = load_manifest(&dir_for_write)?;
        let active = active_profile(&dir_for_write, home.as_deref(), &manifest)?;
        let explicit_file = file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let label_trimmed = normalize_opt_name(label.as_deref());

        let target = if let Some(raw_file) = explicit_file {
            let res = resolve_profile(&dir_for_write, home.as_deref(), &raw_file)?;
            if !res.is_external {
                verify_regular_parents(&dir_for_write, &res.path)?;
            }
            if regular_metadata_opt(&res.path, &res.display_file)?.is_some() {
                return Err(format!("Config profile already exists: {}", res.display_file).into());
            }
            res
        } else if manifest.active.is_none()
            && label_trimmed.is_none()
            && regular_metadata_opt(&dir_for_write.join(ACTIVE_FILE), ACTIVE_FILE)?.is_none()
        {
            resolve_profile(&dir_for_write, home.as_deref(), ACTIVE_FILE)?
        } else {
            let stem = label_trimmed.as_deref().and_then(slugify_profile_name);
            generate_unique_profile(&dir_for_write, home.as_deref(), &manifest, stem)?
        };

        let mut map = if let Some(raw) = content {
            require_object(&raw)?
        } else if clone_current {
            if !active.is_external {
                verify_regular_parents(&dir_for_write, &active.path)?;
            }
            match regular_metadata_opt(&active.path, &active.display_file)? {
                Some(_) => {
                    let bytes = std::fs::read(&active.path).map_err(|e| {
                        ApiError::from(format!("Cannot read {}: {e}", active.display_file))
                    })?;
                    let raw = std::str::from_utf8(&bytes).map_err(|e| {
                        ApiError::from(format!("Invalid UTF-8 in {}: {e}", active.display_file))
                    })?;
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

        if !target.is_external {
            verify_regular_parents(&dir_for_write, &target.path)?;
        }
        write_cow_json(&target.path, new_text.as_bytes()).map_err(ApiError::from)?;
        if ensure_registered_if_needed(&dir_for_write, home.as_deref(), &mut manifest, &target) {
            save_manifest(&dir_for_write, &manifest)?;
        }
        Ok(target.display_file)
    })
    .await
    .map_err(|e| ApiError::from(format!("creating config failed: {e}")))??;

    build_info(hub, config_dir, Some(selected), cwd).await
}

async fn create_subscribed_config_file(
    hub: &Arc<Hub>,
    config_dir: PathBuf,
    label: Option<String>,
    file: Option<String>,
    sub_in: ConfigSubscriptionInput,
    cwd: String,
) -> Result<Value, ApiError> {
    let url = validate_subscription_url(&sub_in.url).map_err(ApiError::from)?;
    validate_interval_minutes(sub_in.interval_minutes).map_err(ApiError::from)?;
    let sub_name = normalize_opt_name(sub_in.name.as_deref());
    let home = effective_home(hub).map(Path::to_path_buf);

    let target = {
        let _guard = hub.config_files_lock.lock().await;
        let dir = config_dir.clone();
        let home_opt = home.clone();
        let label_c = label.clone();
        let sub_name_c = sub_name.clone();
        let url_c = url.clone();
        tokio::task::spawn_blocking(move || -> Result<ResolvedProfile, ApiError> {
            let manifest = load_manifest(&dir)?;
            let res =
                if let Some(raw_file) = file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    resolve_profile(&dir, home_opt.as_deref(), raw_file)?
                } else {
                    let stem = sub_name_c
                        .as_deref()
                        .and_then(slugify_profile_name)
                        .or_else(|| label_c.as_deref().and_then(slugify_profile_name))
                        .or_else(|| url_stem_hint(&url_c))
                        .or_else(|| Some("subscription".to_string()));
                    generate_unique_profile(&dir, home_opt.as_deref(), &manifest, stem)?
                };
            if !res.is_external {
                verify_regular_parents(&dir, &res.path)?;
            }
            if regular_metadata_opt(&res.path, &res.display_file)?.is_some() {
                return Err(format!("Config profile already exists: {}", res.display_file).into());
            }
            if manifest
                .subscriptions
                .iter()
                .any(|s| spec_matches_key(&dir, home_opt.as_deref(), s, &res.state_key))
            {
                return Err(
                    format!("Config profile is already subscribed: {}", res.display_file).into(),
                );
            }
            Ok(res)
        })
        .await
        .map_err(|e| ApiError::from(format!("preparing subscription failed: {e}")))??
    };

    let proxy = load_proxy_for_cwd(hub, &cwd).await?;
    let fetched = subscriptions::fetch_subscription(&url, &proxy, None, None)
        .await
        .map_err(|err| {
            ApiError::from(format!("Failed to fetch remote config subscription: {err}"))
        })?;
    let FetchOutcome::Updated {
        bytes,
        etag,
        last_modified,
        sha256,
    } = fetched
    else {
        return Err("Unexpected 304 Not Modified while creating subscription.".into());
    };

    let _guard = hub.config_files_lock.lock().await;
    let dir_for_write = config_dir.clone();
    let target_c = target.clone();
    let spec = SubscriptionSpec {
        name: sub_name,
        file: target.display_file.clone(),
        url,
        auto_update: sub_in.auto_update,
        interval_minutes: sub_in.interval_minutes,
        update_on_startup: sub_in.update_on_startup,
    };
    tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
        let mut manifest = load_manifest(&dir_for_write)?;
        if !target_c.is_external {
            verify_regular_parents(&dir_for_write, &target_c.path)?;
        }
        if regular_metadata_opt(&target_c.path, &target_c.display_file)?.is_some() {
            return Err(format!("Config profile already exists: {}", target_c.display_file).into());
        }
        if manifest
            .subscriptions
            .iter()
            .any(|s| spec_matches_key(&dir_for_write, home.as_deref(), s, &target_c.state_key))
        {
            return Err(format!(
                "Config profile is already subscribed: {}",
                target_c.display_file
            )
            .into());
        }

        write_cow_json(&target_c.path, &bytes).map_err(ApiError::from)?;
        remove_from_files(
            &dir_for_write,
            home.as_deref(),
            &mut manifest,
            &target_c.state_key,
        );
        manifest.subscriptions.push(spec);
        save_manifest(&dir_for_write, &manifest)?;

        let now = ref_proto::now_ms();
        let mut states = load_states(&dir_for_write).map_err(ApiError::from)?;
        states.insert(
            target_c.state_key,
            SubscriptionState {
                last_checked_at: Some(now),
                last_updated_at: Some(now),
                etag,
                last_modified,
                content_sha256: Some(sha256),
                last_error: None,
            },
        );
        save_states(&dir_for_write, &states).map_err(ApiError::from)?;
        Ok(())
    })
    .await
    .map_err(|e| ApiError::from(format!("saving subscription failed: {e}")))??;

    build_info(hub, config_dir, Some(target.display_file), cwd).await
}

pub(crate) async fn select_config_file(
    hub: &Arc<Hub>,
    file: String,
    cwd: String,
) -> Result<Value, ApiError> {
    let config_dir = require_config_dir(hub)?;
    let home = effective_home(hub).map(Path::to_path_buf);
    let resolved = resolve_profile(&config_dir, home.as_deref(), &file)?;
    let _guard = hub.config_files_lock.lock().await;

    let dir_for_sel = config_dir.clone();
    let target = resolved.clone();
    tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
        let mut manifest = load_manifest(&dir_for_sel)?;
        if !target.is_external {
            verify_regular_parents(&dir_for_sel, &target.path)?;
        }
        regular_metadata_req(&target.path, &target.display_file)?;
        let selected_bytes = std::fs::read(&target.path)
            .map_err(|e| ApiError::from(format!("Cannot read {}: {e}", target.display_file)))?;
        let selected_text = std::str::from_utf8(&selected_bytes).map_err(|e| {
            ApiError::from(format!("Invalid UTF-8 in {}: {e}", target.display_file))
        })?;
        require_object(selected_text)?;

        manifest.active = if target.state_key == ACTIVE_FILE {
            None
        } else {
            Some(target.display_file.clone())
        };
        ensure_registered_if_needed(&dir_for_sel, home.as_deref(), &mut manifest, &target);
        save_manifest(&dir_for_sel, &manifest)
    })
    .await
    .map_err(|e| ApiError::from(format!("selecting config failed: {e}")))??;

    build_info(hub, config_dir, Some(resolved.display_file), cwd).await
}

pub(crate) async fn set_config_subscription(
    hub: &Arc<Hub>,
    file: String,
    subscription: Option<ConfigSubscriptionInput>,
    cwd: String,
) -> Result<Value, ApiError> {
    let config_dir = require_config_dir(hub)?;
    let home = effective_home(hub).map(Path::to_path_buf);
    let resolved = resolve_profile(&config_dir, home.as_deref(), &file)?;

    let Some(sub_in) = subscription else {
        let _guard = hub.config_files_lock.lock().await;
        let dir = config_dir.clone();
        let target = resolved.clone();
        tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
            let mut manifest = load_manifest(&dir)?;
            let mut manifest_changed =
                remove_from_subscriptions(&dir, home.as_deref(), &mut manifest, &target.state_key);
            if !target.is_external {
                verify_regular_parents(&dir, &target.path)?;
            }
            if regular_metadata_opt(&target.path, &target.display_file)?.is_some()
                && ensure_registered_if_needed(&dir, home.as_deref(), &mut manifest, &target)
            {
                manifest_changed = true;
            }
            if manifest_changed {
                save_manifest(&dir, &manifest)?;
            }
            let mut states = load_states(&dir).map_err(ApiError::from)?;
            if states.remove(&target.state_key).is_some() {
                save_states(&dir, &states).map_err(ApiError::from)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| ApiError::from(format!("clearing subscription failed: {e}")))??;
        return build_info(hub, config_dir, Some(resolved.display_file), cwd).await;
    };

    let url = validate_subscription_url(&sub_in.url).map_err(ApiError::from)?;
    validate_interval_minutes(sub_in.interval_minutes).map_err(ApiError::from)?;
    let sub_name = normalize_opt_name(sub_in.name.as_deref());

    let same_url = {
        let _guard = hub.config_files_lock.lock().await;
        let dir = config_dir.clone();
        let home_opt = home.clone();
        let key = resolved.state_key.clone();
        let url_c = url.clone();
        let sub_name_c = sub_name.clone();
        let auto_update = sub_in.auto_update;
        let interval_minutes = sub_in.interval_minutes;
        let update_on_startup = sub_in.update_on_startup;
        tokio::task::spawn_blocking(move || -> Result<bool, ApiError> {
            let mut manifest = load_manifest(&dir)?;
            let idx = manifest
                .subscriptions
                .iter()
                .position(|s| spec_matches_key(&dir, home_opt.as_deref(), s, &key));
            let Some(i) = idx else {
                return Ok(false);
            };
            if manifest.subscriptions[i].url.trim() != url_c {
                return Ok(false);
            }
            manifest.subscriptions[i].name = sub_name_c;
            manifest.subscriptions[i].auto_update = auto_update;
            manifest.subscriptions[i].interval_minutes = interval_minutes;
            manifest.subscriptions[i].update_on_startup = update_on_startup;
            save_manifest(&dir, &manifest)?;
            Ok(true)
        })
        .await
        .map_err(|e| ApiError::from(format!("updating subscription failed: {e}")))??
    };

    if same_url {
        return build_info(hub, config_dir, Some(resolved.display_file), cwd).await;
    }

    let proxy = load_proxy_for_cwd(hub, &cwd).await?;
    let fetched = subscriptions::fetch_subscription(&url, &proxy, None, None)
        .await
        .map_err(|err| {
            ApiError::from(format!("Failed to fetch remote config subscription: {err}"))
        })?;
    let FetchOutcome::Updated {
        bytes,
        etag,
        last_modified,
        sha256,
    } = fetched
    else {
        return Err("Unexpected 304 Not Modified while setting subscription.".into());
    };

    let _guard = hub.config_files_lock.lock().await;
    let dir = config_dir.clone();
    let target = resolved.clone();
    let spec = SubscriptionSpec {
        name: sub_name,
        file: resolved.display_file.clone(),
        url,
        auto_update: sub_in.auto_update,
        interval_minutes: sub_in.interval_minutes,
        update_on_startup: sub_in.update_on_startup,
    };
    tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
        let mut manifest = load_manifest(&dir)?;
        if !target.is_external {
            verify_regular_parents(&dir, &target.path)?;
        }
        write_cow_json(&target.path, &bytes).map_err(ApiError::from)?;
        remove_from_files(&dir, home.as_deref(), &mut manifest, &target.state_key);
        remove_from_subscriptions(&dir, home.as_deref(), &mut manifest, &target.state_key);
        manifest.subscriptions.push(spec);
        save_manifest(&dir, &manifest)?;

        let now = ref_proto::now_ms();
        let mut states = load_states(&dir).map_err(ApiError::from)?;
        states.insert(
            target.state_key,
            SubscriptionState {
                last_checked_at: Some(now),
                last_updated_at: Some(now),
                etag,
                last_modified,
                content_sha256: Some(sha256),
                last_error: None,
            },
        );
        save_states(&dir, &states).map_err(ApiError::from)?;
        Ok(())
    })
    .await
    .map_err(|e| ApiError::from(format!("saving subscription failed: {e}")))??;

    build_info(hub, config_dir, Some(resolved.display_file), cwd).await
}

pub(crate) async fn refresh_config_subscription(
    hub: &Arc<Hub>,
    file: String,
    cwd: String,
) -> Result<Value, ApiError> {
    let config_dir = require_config_dir(hub)?;
    let home = effective_home(hub).map(Path::to_path_buf);
    let resolved = resolve_profile(&config_dir, home.as_deref(), &file)?;

    let spec = {
        let _guard = hub.config_files_lock.lock().await;
        let dir = config_dir.clone();
        let key = resolved.state_key.clone();
        let display = resolved.display_file.clone();
        tokio::task::spawn_blocking(move || -> Result<SubscriptionSpec, ApiError> {
            let manifest = load_manifest(&dir)?;
            manifest
                .subscriptions
                .into_iter()
                .find(|s| spec_matches_key(&dir, home.as_deref(), s, &key))
                .ok_or_else(|| {
                    ApiError::coded(
                        ERR_NOT_FOUND,
                        format!("Config profile is not subscribed: {display}"),
                    )
                })
        })
        .await
        .map_err(|e| ApiError::from(format!("reading subscription failed: {e}")))??
    };

    let proxy = load_proxy_for_cwd(hub, &cwd).await?;
    subscriptions::refresh_one_subscription(hub, &config_dir, &spec, &proxy)
        .await
        .map_err(|err| {
            ApiError::from(format!(
                "Failed to refresh remote config subscription ({}): {err}",
                resolved.display_file
            ))
        })?;

    let _guard = hub.config_files_lock.lock().await;
    build_info(hub, config_dir, Some(resolved.display_file), cwd).await
}

fn pick_next_active(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
    deleted_key: &str,
) -> Result<Option<String>, ApiError> {
    let discovered = collect_manifest_profiles(config_dir, home, manifest)?.discovered;
    let mut best: Option<(i64, String)> = None;
    let mut ref_json_valid = false;

    for (key, prof) in discovered {
        if key == deleted_key {
            continue;
        }
        if !prof.is_external && verify_regular_parents(config_dir, &prof.path).is_err() {
            continue;
        }
        let Ok(Some(meta)) = regular_metadata_opt(&prof.path, &prof.display_file) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(&prof.path) else {
            continue;
        };
        let is_valid = std::str::from_utf8(&bytes)
            .ok()
            .is_some_and(|raw| require_object(raw).is_ok());
        if !is_valid {
            tracing::warn!("skipping corrupt config profile {}", prof.display_file);
            continue;
        }
        if key == ACTIVE_FILE {
            ref_json_valid = true;
            continue;
        }
        let mtime = modified_ms(&meta);
        match &best {
            Some((best_mtime, best_name))
                if mtime < *best_mtime
                    || (mtime == *best_mtime
                        && prof.display_file.as_str() >= best_name.as_str()) => {}
            _ => best = Some((mtime, prof.display_file)),
        }
    }

    if ref_json_valid {
        return Ok(None);
    }
    Ok(best.map(|(_, name)| name))
}

pub(crate) async fn delete_config_file(
    hub: &Arc<Hub>,
    file: String,
    cwd: String,
) -> Result<Value, ApiError> {
    let config_dir = require_config_dir(hub)?;
    let home = effective_home(hub).map(Path::to_path_buf);
    let resolved = resolve_profile(&config_dir, home.as_deref(), &file)?;
    let _guard = hub.config_files_lock.lock().await;

    let dir_for_del = config_dir.clone();
    let target = resolved.clone();
    let next_selected = tokio::task::spawn_blocking(move || -> Result<Option<String>, ApiError> {
        let mut manifest = load_manifest(&dir_for_del)?;
        let mut states = load_states(&dir_for_del).map_err(ApiError::from)?;
        let cur_active = active_profile(&dir_for_del, home.as_deref(), &manifest)?;
        let is_current_active = cur_active.state_key == target.state_key;
        let is_tracked =
            manifest_tracks_key(&dir_for_del, home.as_deref(), &manifest, &target.state_key);
        let has_state = states.contains_key(&target.state_key);

        if target.is_external {
            if !is_tracked && !has_state {
                return Err(ApiError::coded(
                    ERR_NOT_FOUND,
                    format!("Config profile not found: {}", target.display_file),
                ));
            }
        } else if is_tracked || has_state || is_current_active {
            let can_remove_from_disk = match verify_regular_parents(&dir_for_del, &target.path) {
                Ok(()) => match regular_metadata_opt(&target.path, &target.display_file) {
                    Ok(meta) => meta.is_some(),
                    Err(err) => {
                        tracing::warn!(
                            "unregistering {} without deleting non-regular path on disk: {err}",
                            target.display_file
                        );
                        false
                    }
                },
                Err(err) => {
                    tracing::warn!(
                        "unregistering {} without deleting under non-regular parent: {err}",
                        target.display_file
                    );
                    false
                }
            };
            if can_remove_from_disk {
                std::fs::remove_file(&target.path).map_err(|e| {
                    ApiError::from(format!("Cannot remove {}: {e}", target.display_file))
                })?;
            }
        } else {
            verify_regular_parents(&dir_for_del, &target.path)?;
            if regular_metadata_opt(&target.path, &target.display_file)?.is_none() {
                return Err(ApiError::coded(
                    ERR_NOT_FOUND,
                    format!("Config profile not found: {}", target.display_file),
                ));
            }
            std::fs::remove_file(&target.path).map_err(|e| {
                ApiError::from(format!("Cannot remove {}: {e}", target.display_file))
            })?;
        }

        let mut manifest_changed = false;
        manifest_changed |= remove_from_files(
            &dir_for_del,
            home.as_deref(),
            &mut manifest,
            &target.state_key,
        );
        manifest_changed |= remove_from_subscriptions(
            &dir_for_del,
            home.as_deref(),
            &mut manifest,
            &target.state_key,
        );
        if states.remove(&target.state_key).is_some() {
            save_states(&dir_for_del, &states).map_err(ApiError::from)?;
        }

        let next_active = if is_current_active {
            let picked =
                pick_next_active(&dir_for_del, home.as_deref(), &manifest, &target.state_key)?;
            if manifest.active != picked {
                manifest.active = picked.clone();
                manifest_changed = true;
            }
            picked
        } else {
            manifest.active.clone()
        };

        if manifest_changed {
            save_manifest(&dir_for_del, &manifest)?;
        }
        Ok(next_active)
    })
    .await
    .map_err(|e| ApiError::from(format!("deleting config failed: {e}")))??;

    build_info(hub, config_dir, next_selected, cwd).await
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
    fn cleanup_incomplete_removes_only_regular_tmp_json_files() {
        let dir = tmp_dir("cleanup");
        std::fs::create_dir_all(&dir).unwrap();
        let keep_active = dir.join("ref.json");
        let keep_bak = dir.join("ref.json.1.bak");
        let stale_1 = dir.join("ref.json.tmp.json");
        let stale_2 = dir.join("ref.json.1.bak.tmp.json");
        let dir_tmp = dir.join("nested.tmp.json");
        std::fs::write(&keep_active, "{}\n").unwrap();
        std::fs::write(&keep_bak, "{}\n").unwrap();
        std::fs::write(&stale_1, "partial").unwrap();
        std::fs::write(&stale_2, "partial").unwrap();
        std::fs::create_dir_all(&dir_tmp).unwrap();

        #[cfg(unix)]
        let (sym_tmp, sym_target) = {
            let target = dir.join("outside.json");
            std::fs::write(&target, "important").unwrap();
            let link = dir.join("link.tmp.json");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            (link, target)
        };

        cleanup_incomplete(&dir);

        assert!(keep_active.exists());
        assert!(keep_bak.exists());
        assert!(!stale_1.exists());
        assert!(!stale_2.exists());
        assert!(dir_tmp.is_dir());
        #[cfg(unix)]
        {
            assert!(sym_tmp.symlink_metadata().is_ok());
            assert_eq!(std::fs::read_to_string(&sym_target).unwrap(), "important");
            // Symlinked config_dir itself must never be traversed by cleanup_incomplete.
            let real_dir = dir.join("real-cfg");
            std::fs::create_dir_all(&real_dir).unwrap();
            let inner_tmp = real_dir.join("ref.json.tmp.json");
            std::fs::write(&inner_tmp, "keep-behind-symlink").unwrap();
            let sym_dir = dir.join("sym-cfg");
            std::os::unix::fs::symlink(&real_dir, &sym_dir).unwrap();
            cleanup_incomplete(&sym_dir);
            assert!(inner_tmp.exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_cow_json_sets_permissions_cleans_stale_tmp_and_rejects_symlinks() {
        let root = tmp_dir("cow");
        let cfg_dir = root.join("config");
        let target = cfg_dir.join("ref.json");
        write_cow_json(&target, b"{\"a\":1}\n").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"a\":1}\n");
        assert!(!cfg_dir.join("ref.json.tmp.json").exists());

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
        }

        // Stale regular .tmp.json is replaced cleanly.
        std::fs::write(cfg_dir.join("ref.json.tmp.json"), "stale").unwrap();
        write_cow_json(&target, b"{\"a\":2}\n").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"a\":2}\n");
        assert!(!cfg_dir.join("ref.json.tmp.json").exists());

        #[cfg(unix)]
        {
            let outside = root.join("secret.txt");
            std::fs::write(&outside, "keep").unwrap();
            let sym_target = cfg_dir.join("ref.json.1.bak");
            std::os::unix::fs::symlink(&outside, &sym_target).unwrap();
            assert!(write_cow_json(&sym_target, b"{}").is_err());
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");

            let sym_tmp = cfg_dir.join("ref.json.tmp.json");
            std::os::unix::fs::symlink(&outside, &sym_tmp).unwrap();
            assert!(write_cow_json(&target, b"{}").is_err());
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        }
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
