//! Installation layout detection, writability probing, asset naming, and update eligibility.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::update::github::GithubAsset;
use crate::update::semver;

/// Release package flavor detected from the running installation directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageKind {
    All,
    Gui,
    Web,
    Tui,
}

impl PackageKind {
    pub fn asset_prefix(self) -> &'static str {
        match self {
            PackageKind::All => "ref-all",
            PackageKind::Gui => "ref-gui",
            PackageKind::Web => "ref-web",
            PackageKind::Tui => "ref-tui",
        }
    }
}

/// Detected on-disk installation layout for the running `ref-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallLayout {
    pub kind: PackageKind,
    pub install_dir: PathBuf,
    /// True when `ref-server` runs inside a standalone `ref.app` bundle (e.g. `/Applications/ref.app`),
    /// so the updater must replace ONLY `ref.app` and never touch sibling entries in `install_dir`.
    pub macos_app_only: bool,
}

impl InstallLayout {
    /// Expected release archive filename for `tag` and `target` (e.g. `ref-all-v0.2.7-x86_64-unknown-linux-gnu.tar.gz`).
    pub fn expected_archive_name(&self, tag: &str, target: &str) -> String {
        expected_archive_name(self.kind, tag, target)
    }
}

/// Expected archive filename for a package kind, release tag, and target triple.
pub fn expected_archive_name(kind: PackageKind, tag: &str, target: &str) -> String {
    let ext = if target.contains("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    format!("{}-{tag}-{target}.{ext}", kind.asset_prefix())
}

/// True when `assets` contains the expected package archive with a valid SHA-256 digest.
pub fn release_has_matching_assets(
    assets: &[GithubAsset],
    kind: PackageKind,
    tag: &str,
    target: &str,
) -> bool {
    let expected = expected_archive_name(kind, tag, target);
    assets
        .iter()
        .any(|a| a.name == expected && a.normalized_sha256().is_some())
}

#[cfg(windows)]
pub const fn windows_target() -> &'static str {
    match ref_proto::RELEASE_TARGET {
        Some(target) => target,
        None if cfg!(target_arch = "aarch64") => "aarch64-pc-windows-msvc",
        None if cfg!(target_arch = "x86_64") => "x86_64-pc-windows-msvc",
        None => "unsupported",
    }
}

/// Only Ok(None) can enter the legacy updater. An error is sticky for the
/// lifetime of the manager, even if a receipt is subsequently removed.
#[cfg(windows)]
pub(super) type CheckedScope = Result<Option<ref_win_install::Identity>, String>;

#[cfg(windows)]
pub(super) fn scope_from_owner(owner: Option<ref_win_install::Identity>) -> CheckedScope {
    let Some(owner) = owner else {
        return Ok(None);
    };
    let version = ref_win_install::txn::current_version(&owner).map_err(|e| e.to_string())?;
    if version != ref_proto::APP_VERSION || owner.target != windows_target() {
        return Err("Server does not match the installed generation; check .ref-setup".into());
    }
    Ok(Some(owner))
}

#[cfg(windows)]
pub(super) fn detect_scope() -> CheckedScope {
    use ref_win_install::{Scope, classify};

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("Cannot locate ref installation")?;
    match classify(dir, windows_target()) {
        Scope::Portable => Ok(None),
        Scope::Blocked(e) => Err(format!("Check {} and .ref-setup: {e}", dir.display())),
        Scope::Managed(owner) => scope_from_owner(Some(owner)),
    }
}

#[cfg(windows)]
pub(super) fn managed_release_eligible(
    owner: &ref_win_install::Identity,
    release: &super::github::GithubRelease,
    target: &str,
) -> Result<(), String> {
    let tag = &release.tag;
    if owner.target != target
        || tag.trim() != tag
        || semver::SemVer::parse(tag).is_none()
        || tag.contains("-dev")
    {
        return Err("Managed updates require a compatible Windows release".into());
    }
    let name = expected_archive_name(PackageKind::All, tag, target);
    let mut matches = release.assets.iter().filter(|a| a.name == name);
    if matches
        .next()
        .and_then(GithubAsset::normalized_sha256)
        .is_none()
        || matches.next().is_some()
    {
        return Err(format!("Expected one {name} with a valid SHA-256"));
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn managed_eligible(
    owner: &ref_win_install::Identity,
    release: &super::github::GithubRelease,
    target: &str,
) -> Result<(), String> {
    ref_win_install::txn::update_allowed(owner).map_err(|e| e.to_string())?;
    for legacy in [
        super::apply::STAGING_DIR_NAME,
        super::apply::BACKUP_DIR_NAME,
    ] {
        match std::fs::symlink_metadata(owner.app.join(legacy)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                return Err(format!(
                    "Inspect and move {legacy} out of the installation before updating"
                ));
            }
        }
    }
    managed_release_eligible(owner, release, target)
}

#[cfg(windows)]
pub(super) fn managed_writable(app: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT,
    };

    // Actual locked work creation and conflict checks still happen in txn.
    std::fs::OpenOptions::new()
        .access_mode(FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(app)
        .is_ok()
}

#[cfg(windows)]
pub(super) fn detect_install_layout_for_scope(scope: &CheckedScope) -> Option<InstallLayout> {
    match scope {
        Ok(Some(owner)) => Some(InstallLayout {
            kind: PackageKind::All,
            install_dir: owner.app.clone(),
            macos_app_only: false,
        }),
        Ok(None) => {
            let exe = std::env::current_exe().ok()?;
            detect_install_layout_from(&exe, std::env::consts::EXE_SUFFIX)
        }
        Err(_) => None,
    }
}

/// Detects the installation layout of the currently running `ref-server` executable.
pub fn detect_install_layout() -> Option<InstallLayout> {
    let exe = std::env::current_exe().ok()?;
    #[cfg(windows)]
    if let Some(owner) = detect_scope().ok()? {
        return Some(InstallLayout {
            kind: PackageKind::All,
            install_dir: owner.app,
            macos_app_only: false,
        });
    }
    detect_install_layout_from(&exe, std::env::consts::EXE_SUFFIX)
}

/// Detects the installation layout from a given `ref-server` executable path and binary suffix.
pub fn detect_install_layout_from(exe: &Path, exe_suffix: &str) -> Option<InstallLayout> {
    // macOS bundle layout: <root>/ref.app/Contents/MacOS/ref-server
    if let Some(macos_dir) = exe.parent()
        && macos_dir.file_name() == Some(OsStr::new("MacOS"))
        && let Some(contents_dir) = macos_dir.parent()
        && contents_dir.file_name() == Some(OsStr::new("Contents"))
        && let Some(app_dir) = contents_dir.parent()
        && app_dir
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|n| n.eq_ignore_ascii_case("ref.app"))
        && let Some(root) = app_dir.parent()
    {
        if entry_exists(&root.join("ref")) || entry_exists(&root.join("ref-web")) {
            return Some(InstallLayout {
                kind: PackageKind::All,
                install_dir: root.to_path_buf(),
                macos_app_only: false,
            });
        }
        if entry_exists(&root.join("ref-server")) {
            return Some(InstallLayout {
                kind: PackageKind::Gui,
                install_dir: root.to_path_buf(),
                macos_app_only: false,
            });
        }
        return Some(InstallLayout {
            kind: PackageKind::Gui,
            install_dir: root.to_path_buf(),
            macos_app_only: true,
        });
    }

    // Flat folder layout (Linux, Windows, or macOS CLI-only package).
    let dir = exe.parent()?;
    let has_gui =
        entry_exists(&dir.join(format!("ref-gui{exe_suffix}"))) || dir.join("ref.app").is_dir();
    let has_web = entry_exists(&dir.join(format!("ref-web{exe_suffix}")));
    let has_tui = entry_exists(&dir.join(format!("ref{exe_suffix}")));

    let count = u8::from(has_gui) + u8::from(has_web) + u8::from(has_tui);
    let kind = if count >= 2 {
        PackageKind::All
    } else if has_gui {
        PackageKind::Gui
    } else if has_web {
        PackageKind::Web
    } else if has_tui {
        PackageKind::Tui
    } else {
        return None;
    };

    Some(InstallLayout {
        kind,
        install_dir: dir.to_path_buf(),
        macos_app_only: false,
    })
}

fn entry_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Real writability probe: creates and removes a temporary probe file in `dir`.
pub fn probe_writable(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(
        ".ref-update-probe-{}-{}",
        std::process::id(),
        crate::util::random_hex(6)
    ));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|e| format!("directory {} is not writable: {e}", dir.display()))?;
    drop(file);
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// Inputs for the strict 5-condition `can_apply_update` eligibility check.
pub struct EligibilityInput<'a> {
    pub current_version: &'a str,
    pub target_tag: Option<&'a str>,
    pub explicit_tag: bool,
    pub is_release_build: bool,
    pub is_mock: bool,
    pub is_local: bool,
    pub layout: Option<&'a InstallLayout>,
    pub writable: bool,
    pub has_matching_assets: bool,
}

/// Evaluates the 5 strict eligibility conditions for auto-update:
/// 1. `has_update` is true (strictly newer SemVer, or explicit target tag != current)
/// 2. Release build (`is_release_build()` && NOT `--mock`)
/// 3. Local loopback connection (`conn.is_local`)
/// 4. Install directory detected and genuinely writable
/// 5. Target release assets include the expected archive with a valid SHA-256 digest
pub fn evaluate_eligibility(input: &EligibilityInput<'_>) -> (bool, Option<String>) {
    if input.is_mock {
        return (false, Some("Disabled in mock mode".into()));
    }
    if !input.is_release_build {
        return (false, Some("Development build".into()));
    }
    let Some(target_tag) = input.target_tag else {
        return (false, Some("No update available".into()));
    };
    let version_eligible = if input.explicit_tag {
        !semver::same_version(target_tag, input.current_version)
    } else {
        semver::is_newer(target_tag, input.current_version)
    };
    if !version_eligible {
        return (false, Some("Already up to date".into()));
    }
    if input.layout.is_none() {
        return (false, Some("Unknown installation layout".into()));
    }
    if !input.has_matching_assets {
        return (
            false,
            Some("No matching release assets for this platform".into()),
        );
    }
    if !input.writable {
        return (false, Some("Installation directory is not writable".into()));
    }
    if !input.is_local {
        return (false, Some("Remote connection".into()));
    }
    (true, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ref-update-install-{name}-{}-{}",
            std::process::id(),
            crate::util::random_hex(6)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_flat_layouts_unix_and_windows() {
        let dir = temp_dir("flat-tui");
        std::fs::write(dir.join("ref-server"), b"").unwrap();
        std::fs::write(dir.join("ref"), b"").unwrap();
        let layout = detect_install_layout_from(&dir.join("ref-server"), "").unwrap();
        assert_eq!(layout.kind, PackageKind::Tui);
        assert_eq!(layout.install_dir, dir);
        assert!(!layout.macos_app_only);

        std::fs::write(dir.join("ref-web"), b"").unwrap();
        let layout = detect_install_layout_from(&dir.join("ref-server"), "").unwrap();
        assert_eq!(layout.kind, PackageKind::All);
        let _ = std::fs::remove_dir_all(dir);

        let wdir = temp_dir("flat-win-gui");
        std::fs::write(wdir.join("ref-server.exe"), b"").unwrap();
        std::fs::write(wdir.join("ref-gui.exe"), b"").unwrap();
        let layout = detect_install_layout_from(&wdir.join("ref-server.exe"), ".exe").unwrap();
        assert_eq!(layout.kind, PackageKind::Gui);
        assert!(!layout.macos_app_only);
        let _ = std::fs::remove_dir_all(wdir);
    }

    #[test]
    fn detects_macos_bundle_layouts() {
        // Standalone /Applications/ref.app
        let root = temp_dir("macos-standalone");
        let macos = root.join("ref.app/Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        let exe = macos.join("ref-server");
        std::fs::write(&exe, b"").unwrap();
        let layout = detect_install_layout_from(&exe, "").unwrap();
        assert_eq!(layout.kind, PackageKind::Gui);
        assert_eq!(layout.install_dir, root);
        assert!(layout.macos_app_only);

        // Package folder ref-gui with sibling ref-server symlink/file
        std::fs::write(root.join("ref-server"), b"").unwrap();
        let layout = detect_install_layout_from(&exe, "").unwrap();
        assert_eq!(layout.kind, PackageKind::Gui);
        assert!(!layout.macos_app_only);

        // Package folder ref-all with sibling ref / ref-web
        std::fs::write(root.join("ref"), b"").unwrap();
        let layout = detect_install_layout_from(&exe, "").unwrap();
        assert_eq!(layout.kind, PackageKind::All);
        assert!(!layout.macos_app_only);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn expected_archive_names_and_assets() {
        assert_eq!(
            expected_archive_name(PackageKind::All, "v0.2.7", "x86_64-unknown-linux-gnu"),
            "ref-all-v0.2.7-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            expected_archive_name(PackageKind::Gui, "v0.2.7", "x86_64-pc-windows-msvc"),
            "ref-gui-v0.2.7-x86_64-pc-windows-msvc.zip"
        );
        let valid_sha = "0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef";
        let valid_assets = vec![GithubAsset {
            name: "ref-tui-v0.2.7-x86_64-unknown-linux-gnu.tar.gz".into(),
            url: "https://example.test/a".into(),
            size: 100,
            sha256: Some(valid_sha.into()),
        }];
        assert!(release_has_matching_assets(
            &valid_assets,
            PackageKind::Tui,
            "v0.2.7",
            "x86_64-unknown-linux-gnu"
        ));

        let missing_sha = vec![GithubAsset {
            name: "ref-tui-v0.2.7-x86_64-unknown-linux-gnu.tar.gz".into(),
            url: "https://example.test/a".into(),
            size: 100,
            sha256: None,
        }];
        assert!(!release_has_matching_assets(
            &missing_sha,
            PackageKind::Tui,
            "v0.2.7",
            "x86_64-unknown-linux-gnu"
        ));

        let invalid_sha = vec![GithubAsset {
            name: "ref-tui-v0.2.7-x86_64-unknown-linux-gnu.tar.gz".into(),
            url: "https://example.test/a".into(),
            size: 100,
            sha256: Some("not-a-valid-sha256".into()),
        }];
        assert!(!release_has_matching_assets(
            &invalid_sha,
            PackageKind::Tui,
            "v0.2.7",
            "x86_64-unknown-linux-gnu"
        ));
    }

    #[test]
    fn probe_writable_succeeds_and_cleans_up() {
        let dir = temp_dir("writable");
        assert!(probe_writable(&dir).is_ok());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn eligibility_enforces_all_five_conditions() {
        let layout = InstallLayout {
            kind: PackageKind::All,
            install_dir: PathBuf::from("/opt/ref"),
            macos_app_only: false,
        };
        let base = || EligibilityInput {
            current_version: "0.2.6",
            target_tag: Some("v0.2.7"),
            explicit_tag: false,
            is_release_build: true,
            is_mock: false,
            is_local: true,
            layout: Some(&layout),
            writable: true,
            has_matching_assets: true,
        };
        assert_eq!(evaluate_eligibility(&base()), (true, None));

        let mut i = base();
        i.is_mock = true;
        assert!(!evaluate_eligibility(&i).0);

        let mut i = base();
        i.is_release_build = false;
        assert!(!evaluate_eligibility(&i).0);

        let mut i = base();
        i.is_local = false;
        let (ok, reason) = evaluate_eligibility(&i);
        assert!(!ok);
        assert_eq!(reason.as_deref(), Some("Remote connection"));

        let mut i = base();
        i.writable = false;
        assert!(!evaluate_eligibility(&i).0);

        let mut i = base();
        i.target_tag = Some("v0.2.6");
        assert!(!evaluate_eligibility(&i).0);

        let mut i = base();
        i.target_tag = Some("v0.2.5");
        assert!(!evaluate_eligibility(&i).0);
        i.explicit_tag = true;
        assert!(evaluate_eligibility(&i).0);

        let mut i = base();
        i.has_matching_assets = false;
        assert!(!evaluate_eligibility(&i).0);

        // Skipping writability probe on dev builds or up-to-date states must preserve their reason.
        let mut i = base();
        i.is_release_build = false;
        i.writable = false;
        assert_eq!(
            evaluate_eligibility(&i),
            (false, Some("Development build".into()))
        );

        let mut i = base();
        i.target_tag = Some("v0.2.6");
        i.writable = false;
        assert_eq!(
            evaluate_eligibility(&i),
            (false, Some("Already up to date".into()))
        );
    }
}
