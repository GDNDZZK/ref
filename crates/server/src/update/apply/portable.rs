//! Fail closed before any destructive legacy action, including failure cleanup.
//! The legacy updater is still a top-level swap, never a recovery mechanism.
use std::os::windows::fs::MetadataExt;
use std::path::Path;

use anyhow::{Result, anyhow, ensure};
use ref_win_install::{Scope, classify};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use super::{BACKUP_DIR_NAME, STAGING_DIR_NAME, UpdatePlan};
use crate::update::install::windows_target;

fn plain(path: &Path, directory: bool, optional: bool) -> Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Err(e) if optional && e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && meta.is_dir() == directory,
        "unsafe legacy update path {}", path.display()
    );
    let real = dunce::canonicalize(path)?;
    ensure!(
        real.as_os_str().eq_ignore_ascii_case(dunce::simplified(path).as_os_str()),
        "aliased legacy update path {}", path.display()
    );
    Ok(())
}

fn safe_name(name: &std::ffi::OsStr) -> Result<()> {
    let name = name.to_str().ok_or_else(|| anyhow!("invalid legacy path"))?;
    let lower = name.to_ascii_lowercase();
    ensure!(
        !lower.ends_with(['.', ' ']) && !lower.contains([':', '/', '\\'])
            && !matches!(lower.as_str(), ".ref-setup" | STAGING_DIR_NAME | BACKUP_DIR_NAME)
            && !lower.starts_with(".ref-update-probe-"),
        "reserved update path {name}"
    );
    Ok(())
}

pub(crate) fn portable_root(app: &Path) -> Result<()> {
    ensure!(app.is_absolute() && app.parent().is_some(), "invalid install root");
    for parent in app.ancestors().collect::<Vec<_>>().into_iter().rev() {
        plain(parent, true, false)?;
        if let Some(name) = parent.file_name() {
            safe_name(name)?;
        }
    }
    ensure!(
        matches!(classify(app, windows_target()), Scope::Portable),
        "not a portable installation; check .ref-setup before updating"
    );
    for name in [BACKUP_DIR_NAME, STAGING_DIR_NAME] {
        plain(&app.join(name), true, true)?;
    }
    Ok(())
}

pub(super) fn portable_temp() -> Result<()> {
    let temp = dunce::canonicalize(std::env::temp_dir())?;
    portable_root(&temp)
}

pub(super) fn portable_archive(path: &Path) -> Result<()> {
    let staging = path.parent().ok_or_else(|| anyhow!("missing staging directory"))?;
    let app = staging.parent().ok_or_else(|| anyhow!("missing install directory"))?;
    ensure!(staging == app.join(STAGING_DIR_NAME), "invalid staging directory");
    portable_root(app)?;
    plain(path, false, false)
}

pub(super) fn validate_portable_plan(plan: &UpdatePlan) -> Result<()> {
    let app = &plan.install_dir;
    portable_root(app)?;
    ensure!(!plan.macos_app_only, "unexpected bundle plan");
    let extracted = app.join(STAGING_DIR_NAME).join("extracted");
    let name = plan.staging_root.file_name().ok_or_else(|| anyhow!("missing release name"))?;
    safe_name(name)?;
    ensure!(
        plan.backup_dir.as_os_str() == app.join(BACKUP_DIR_NAME).as_os_str()
            && plan.staging_root.as_os_str() == extracted.join(name).as_os_str()
            && plan.server_exe.as_os_str().eq_ignore_ascii_case(app.join("ref-server.exe").as_os_str()),
        "unexpected portable update paths"
    );
    plain(&plan.server_exe, false, false)?;
    plain(&extracted, true, false)?;
    plain(&plan.staging_root, true, false)?;
    plain(&plan.staging_root.join("ref-server.exe"), false, false)?;
    for entry in std::fs::read_dir(&plan.staging_root)? {
        let entry = entry?;
        safe_name(&entry.file_name())?;
        let dir = entry.file_type()?.is_dir();
        plain(&entry.path(), dir, false)?;
        plain(&app.join(entry.file_name()), dir, true)?;
        if dir && app.join(entry.file_name()).try_exists()? {
            ensure!(
                matches!(classify(&app.join(entry.file_name()), windows_target()), Scope::Portable),
                "cannot replace another installation"
            );
        }
    }
    for client in &plan.clients {
        let expected = super::managed_client_name(&client.kind)?;
        ensure!(client.exe == app.join(expected), "invalid client path");
        plain(&client.exe, false, false)?;
    }
    Ok(())
}

pub(super) fn validate_helper_path(plan: &UpdatePlan, path: &Path) -> Result<()> {
    portable_temp()?;
    let temp = std::env::temp_dir();
    let pid = plan.server_pid;
    let nonce = path.file_stem().and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(&format!("ref-update-plan-{pid}-")))
        .filter(|s| s.len() == 4 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| anyhow!("invalid updater nonce"))?;
    let exe = std::env::current_exe()?;
    ensure!(
        path == temp.join(format!("ref-update-plan-{pid}-{nonce}.json"))
            && exe == temp.join(format!("ref-updater-{pid}-{nonce}.exe"))
            && plan.state_dir == ref_proto::state_dir().map_err(anyhow::Error::msg)?,
        "invalid legacy updater context"
    );
    plain(path, false, false)?;
    ensure!(super::compute_file_sha256(&exe)? == super::compute_file_sha256(&plan.server_exe)?,
        "legacy updater and server do not match");
    Ok(())
}
