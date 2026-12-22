//! Profile manifest (`profiles.json`) types, JSONC parsing, and path resolution.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Manifest file name inside a global config directory (e.g. `~/.config/ref/profiles.json`).
pub const PROFILES_FILE: &str = "profiles.json";

/// Default refresh interval for remote profile subscriptions.
pub const DEFAULT_SUBSCRIPTION_INTERVAL_MINUTES: u32 = 60;

/// Minimum refresh interval for remote profile subscriptions.
pub const MIN_SUBSCRIPTION_INTERVAL_MINUTES: u32 = 5;

fn default_interval_minutes() -> u32 {
    DEFAULT_SUBSCRIPTION_INTERVAL_MINUTES
}

/// Declarative remote subscription entry in `profiles.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub file: String,
    pub url: String,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default = "default_interval_minutes")]
    pub interval_minutes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_on_startup: Option<bool>,
}

/// Profile manifest separating active selection and subscription metadata from config content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileManifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<SubscriptionSpec>,
}

/// Parse a `profiles.json` document (JSONC comments and trailing commas supported).
///
/// The top-level value must be a JSON object. A blank `active` string is normalized to `None`.
pub fn parse_profiles_manifest(raw: &str) -> Result<ProfileManifest, String> {
    let value = crate::jsonc::parse_jsonc(raw).map_err(|e| e.to_string())?;
    if !value.is_object() {
        return Err("manifest must be a JSON object".to_string());
    }
    let mut manifest: ProfileManifest = serde_json::from_value(value).map_err(|e| e.to_string())?;
    manifest.active = manifest
        .active
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(manifest)
}

/// Load `config_dir/profiles.json`, returning `Ok(None)` if the file does not exist.
pub fn load_profiles_manifest(config_dir: &Path) -> Result<Option<ProfileManifest>, String> {
    let path = config_dir.join(PROFILES_FILE);
    let raw = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    parse_profiles_manifest(&raw).map(Some)
}

/// Load only the top-level `active` field from `config_dir/profiles.json`.
///
/// Missing file returns `Ok(None)`. Malformed `subscriptions` or `files` entries do not block
/// loading `active`; a non-object manifest or non-string `active` returns `Err`.
pub fn load_active_profile(config_dir: &Path) -> Result<Option<String>, String> {
    let path = config_dir.join(PROFILES_FILE);
    let raw = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    let value = crate::jsonc::parse_jsonc(&raw).map_err(|e| e.to_string())?;
    let Some(obj) = value.as_object() else {
        return Err("manifest must be a JSON object".to_string());
    };
    match obj.get("active") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(_) => Err("active must be a string".to_string()),
    }
}

/// Resolve a profile path against `home` (for `~`, `~/`, `~\`) or `config_dir` (for relative paths).
pub fn resolve_profile_path(config_dir: &Path, home: Option<&Path>, raw: &str) -> PathBuf {
    if raw == "~" {
        return home.map_or_else(|| PathBuf::from(raw), Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return home.map_or_else(|| PathBuf::from(raw), |h| h.join(rest));
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        config_dir.join(path)
    }
}
