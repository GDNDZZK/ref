//! Download, SHA-256 verification, safe archive extraction, updater handoff plan,
//! and `--apply-update <plan.json>` atomic swap + rollback + relaunch.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use ref_config::ProxyConfig;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::http::build_http_client;
use crate::hub::Hub;
use crate::update::github::{GithubAsset, GithubRelease};
use crate::update::install::InstallLayout;
#[cfg(not(windows))]
use crate::update::install::detect_install_layout;
#[cfg(windows)]
use crate::update::install::detect_install_layout_from;
use crate::update::resume::{UpdateResultFile, write_result};
use crate::util::write_atomic;

#[cfg(windows)]
mod portable;
#[cfg(windows)]
use portable::portable_archive;
#[cfg(windows)]
pub(super) use portable::{portable_root, validate_portable_plan};
#[cfg(windows)]
use ref_win_install::{
    PortableScratch, check_portable_slot, check_portable_tree, clear_portable_scratch,
};

#[cfg(windows)]
pub(super) fn managed_client_name(kind: &str) -> Result<&'static str> {
    match kind {
        "ref-gui" => Ok("ref-gui.exe"),
        "ref-web" => Ok("ref-web.exe"),
        "ref" | "ref-tui" => Ok("ref.exe"),
        _ => bail!("unknown ref client kind"),
    }
}

/// Staging directory name inside `install_dir`.
pub const STAGING_DIR_NAME: &str = ".ref-update-staging";
/// Backup directory name inside `install_dir` during atomic swap.
pub const BACKUP_DIR_NAME: &str = ".ref-backup";
/// Verified pre-download marker file inside `STAGING_DIR_NAME`.
const VERIFIED_MARKER_NAME: &str = ".verified.json";
/// Progress broadcast throttling thresholds.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);
const PROGRESS_BYTES: u64 = 256 * 1024;
/// How long `--apply-update` waits for server + clients to exit before swapping.
pub(super) const PROCESS_EXIT_WAIT: Duration = Duration::from_secs(15);
pub(super) const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// How long `--apply-update` passively waits for the relaunched server's instance file.
pub(super) const SERVER_READY_WAIT: Duration = Duration::from_secs(10);
/// Retry attempts for rename operations (transient Windows file lock release).
const RENAME_RETRIES: u32 = 10;
const RENAME_RETRY_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedDownload {
    pub tag: String,
    pub archive_name: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalClientPlan {
    pub kind: String,
    pub pid: u32,
    pub exe: PathBuf,
    pub relaunch_args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatePlan {
    pub server_pid: u32,
    pub server_exe: PathBuf,
    pub server_args: Vec<String>,
    pub server_cwd: PathBuf,
    pub clients: Vec<LocalClientPlan>,
    pub install_dir: PathBuf,
    pub staging_root: PathBuf,
    pub backup_dir: PathBuf,
    pub macos_app_only: bool,
    pub state_dir: PathBuf,
    pub from_version: String,
    pub to_version: String,
}

/// Computes the lowercase hex SHA-256 digest of a file on disk.
pub fn compute_file_sha256(path: &Path) -> Result<String> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("cannot read {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(encode_hex(&digest))
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Validates a single archive member path against Zip-Slip (absolute paths, drive prefixes, `..`).
pub fn validate_archive_entry(entry: &str) -> Result<(), String> {
    let clean = entry.trim_end_matches(['\r', '\n']);
    if clean.is_empty() {
        return Ok(());
    }
    if clean.starts_with('/') || clean.starts_with('\\') {
        return Err(format!("unsafe absolute archive path: {clean:?}"));
    }
    let bytes = clean.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(format!("unsafe drive-prefixed archive path: {clean:?}"));
    }
    for part in clean.split(['/', '\\']) {
        if part == ".." {
            return Err(format!(
                "unsafe parent traversal in archive path: {clean:?}"
            ));
        }
    }
    Ok(())
}

/// Downloads the target archive into `<install_dir>/.ref-update-staging/`,
/// streaming progress via `on_progress(downloaded_bytes, total_bytes)`, and verifies SHA-256
/// against the digest embedded in the release metadata.
/// Reuses an already-verified staged archive when present for the same tag + checksum.
pub async fn download_and_verify<F>(
    release: &GithubRelease,
    layout: &InstallLayout,
    target: &str,
    proxy: &ProxyConfig,
    mut on_progress: F,
) -> Result<(PathBuf, String)>
where
    F: FnMut(u64, Option<u64>),
{
    let archive_name = layout.expected_archive_name(&release.tag, target);
    let archive_asset = find_asset(&release.assets, &archive_name)
        .ok_or_else(|| anyhow!("release {} is missing asset {archive_name}", release.tag))?;
    let expected_sha = archive_asset.normalized_sha256().ok_or_else(|| {
        anyhow!(
            "release {} asset {archive_name} is missing a valid SHA-256 checksum",
            release.tag
        )
    })?;

    #[cfg(windows)]
    {
        portable_root(&layout.install_dir)?;
        anyhow::ensure!(!archive_name.contains(['/', '\\', ':']), "invalid ZIP name");
    }
    let staging_dir = layout.install_dir.join(STAGING_DIR_NAME);
    let archive_path = staging_dir.join(&archive_name);
    let marker_path = staging_dir.join(VERIFIED_MARKER_NAME);
    #[cfg(windows)]
    check_portable_slot(&staging_dir)?;

    // Reuse pre-downloaded verified archive if present and matching.
    if archive_path.is_file()
        && let Ok(raw) = std::fs::read(marker_path)
        && let Ok(marker) = serde_json::from_slice::<VerifiedDownload>(&raw)
        && marker.tag == release.tag
        && marker.archive_name == archive_name
        && marker.sha256 == expected_sha
    {
        #[cfg(windows)]
        portable_archive(&archive_path)?;
        let ap = archive_path.clone();
        let actual = tokio::task::spawn_blocking(move || compute_file_sha256(&ap))
            .await
            .map_err(|e| anyhow!("verification task failed: {e}"))??;
        if actual == expected_sha {
            let size = std::fs::metadata(&archive_path).map_or(0, |m| m.len());
            on_progress(size, Some(size));
            return Ok((archive_path, expected_sha));
        }
    }

    // Fresh staging directory for download.
    #[cfg(windows)]
    {
        clear_portable_scratch(&layout.install_dir, PortableScratch::Staging)?;
        std::fs::create_dir(&staging_dir)?;
    }
    #[cfg(not(windows))]
    if staging_dir.exists() {
        std::fs::remove_dir_all(&staging_dir)
            .with_context(|| format!("cannot clean {}", staging_dir.display()))?;
    }
    #[cfg(not(windows))]
    std::fs::create_dir_all(&staging_dir)
        .with_context(|| format!("cannot create {}", staging_dir.display()))?;

    let (resp, total) = asset_response(archive_asset, proxy).await?;
    on_progress(0, total);
    #[cfg(windows)]
    portable_root(&layout.install_dir)?;
    #[cfg(windows)]
    check_portable_tree(&staging_dir)?;
    #[cfg(windows)]
    let file = std::fs::File::create_new(&archive_path);
    #[cfg(not(windows))]
    let file = std::fs::File::create(&archive_path);
    let mut file = file.with_context(|| format!("cannot create {}", archive_path.display()))?;
    let downloaded = stream_asset(archive_asset, resp, &mut file, u64::MAX, |done| {
        on_progress(done, total);
    })
    .await?;
    #[cfg(windows)]
    file.sync_all()?;
    #[cfg(not(windows))]
    let _ = file.sync_all();
    drop(file);
    on_progress(downloaded, total);
    Ok((archive_path, expected_sha))
}

pub(super) async fn asset_response(
    archive_asset: &GithubAsset,
    proxy: &ProxyConfig,
) -> Result<(reqwest::Response, Option<u64>)> {
    let archive_name = &archive_asset.name;
    let url = Url::parse(&archive_asset.url)
        .with_context(|| format!("invalid asset URL {:?}", archive_asset.url))?;
    let client = build_http_client(&url, proxy, None)?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| anyhow!("downloading {archive_name} failed: {}", e.without_url()))?;
    if !resp.status().is_success() {
        bail!("downloading {archive_name} returned HTTP {}", resp.status());
    }
    let total = resp
        .content_length()
        .or_else(|| (archive_asset.size > 0).then_some(archive_asset.size));
    Ok((resp, total))
}

pub(super) async fn stream_asset(
    archive_asset: &GithubAsset,
    mut resp: reqwest::Response,
    file: &mut std::fs::File,
    limit: u64,
    mut on_progress: impl FnMut(u64),
) -> Result<u64> {
    let archive_name = &archive_asset.name;

    let mut downloaded: u64 = 0;
    let mut last_report_bytes: u64 = 0;
    let mut last_report_at = Instant::now();

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| anyhow!("error reading {archive_name}: {}", e.without_url()))?
    {
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        anyhow::ensure!(downloaded <= limit, "oversized archive");
        file.write_all(&chunk)
            .with_context(|| format!("cannot write {archive_name}"))?;
        if downloaded.saturating_sub(last_report_bytes) >= PROGRESS_BYTES
            || last_report_at.elapsed() >= PROGRESS_INTERVAL
        {
            on_progress(downloaded);
            last_report_bytes = downloaded;
            last_report_at = Instant::now();
        }
    }
    file.flush()
        .with_context(|| format!("cannot flush {archive_name}"))?;
    Ok(downloaded)
}

/// Verifies the SHA-256 digest of `archive_path` against `expected_sha` and writes the verified marker.
pub async fn verify_staged_archive(
    archive_path: &Path,
    tag: &str,
    archive_name: &str,
    expected_sha: &str,
) -> Result<()> {
    #[cfg(windows)]
    portable_archive(archive_path)?;
    let ap = archive_path.to_path_buf();
    let actual = tokio::task::spawn_blocking(move || compute_file_sha256(&ap))
        .await
        .map_err(|e| anyhow!("verification task failed: {e}"))??;
    #[cfg(windows)]
    portable_archive(archive_path)?;
    if actual != expected_sha {
        #[cfg(windows)]
        std::fs::remove_file(archive_path).context("cannot remove invalid archive")?;
        #[cfg(not(windows))]
        let _ = std::fs::remove_file(archive_path);
        bail!("SHA-256 mismatch for {archive_name}: expected {expected_sha}, got {actual}");
    }
    if let Some(staging_dir) = archive_path.parent() {
        let marker = VerifiedDownload {
            tag: tag.to_string(),
            archive_name: archive_name.to_string(),
            sha256: expected_sha.to_string(),
        };
        #[cfg(windows)]
        {
            let path = staging_dir.join(VERIFIED_MARKER_NAME);
            let bytes = serde_json::to_vec_pretty(&marker)?;
            match std::fs::File::create_new(&path) {
                Ok(mut file) => {
                    file.write_all(&bytes)?;
                    file.sync_all()?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    anyhow::ensure!(std::fs::read(path)? == bytes, "verified marker changed");
                }
                Err(e) => return Err(e.into()),
            }
        }
        #[cfg(not(windows))]
        if let Ok(bytes) = serde_json::to_vec_pretty(&marker) {
            let _ = write_atomic(&staging_dir.join(VERIFIED_MARKER_NAME), &bytes, false);
        }
    }
    Ok(())
}

fn find_asset<'a>(assets: &'a [GithubAsset], name: &str) -> Option<&'a GithubAsset> {
    assets.iter().find(|a| a.name == name)
}

/// Safely extracts `archive_path` into `<staging_dir>/extracted/` with Zip-Slip validation,
/// returning the single top-level extracted release folder path.
pub fn extract_archive(
    archive_path: &Path,
    expected_folder_name: &str,
    macos_app_only: bool,
) -> Result<PathBuf> {
    #[cfg(windows)]
    portable_archive(archive_path)?;
    let staging_dir = archive_path
        .parent()
        .ok_or_else(|| anyhow!("archive path has no parent directory"))?;
    let extract_dir = staging_dir.join("extracted");
    #[cfg(windows)]
    {
        let app = staging_dir.parent().context("missing installation root")?;
        clear_portable_scratch(app, PortableScratch::Extracted)?;
        std::fs::create_dir(&extract_dir)?;
    }
    #[cfg(not(windows))]
    if extract_dir.exists() {
        std::fs::remove_dir_all(&extract_dir)
            .with_context(|| format!("cannot clean {}", extract_dir.display()))?;
    }
    #[cfg(not(windows))]
    std::fs::create_dir_all(&extract_dir)
        .with_context(|| format!("cannot create {}", extract_dir.display()))?;

    let is_zip = archive_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"));

    if is_zip {
        extract_zip(archive_path, &extract_dir)?;
    } else {
        extract_tar_gz(archive_path, &extract_dir)?;
    }

    #[cfg(windows)]
    portable_archive(archive_path)?;
    let candidate = extract_dir.join(expected_folder_name);
    let root = if candidate.is_dir() {
        candidate
    } else {
        let mut dirs = Vec::new();
        for entry in std::fs::read_dir(&extract_dir)
            .with_context(|| format!("cannot read {}", extract_dir.display()))?
        {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                dirs.push(entry.path());
            }
        }
        if dirs.len() == 1 {
            dirs.remove(0)
        } else {
            bail!("extracted archive did not contain expected folder {expected_folder_name:?}");
        }
    };

    if macos_app_only {
        if !root.join("ref.app").is_dir() {
            bail!("extracted archive is missing ref.app bundle");
        }
    } else {
        let exe = format!("ref-server{}", std::env::consts::EXE_SUFFIX);
        let has_server = std::fs::symlink_metadata(root.join(exe)).is_ok()
            || root.join("ref.app/Contents/MacOS/ref-server").is_file();
        if !has_server {
            bail!("extracted archive is missing ref-server binary");
        }
    }

    Ok(root)
}

fn extract_tar_gz(archive_path: &Path, extract_dir: &Path) -> Result<()> {
    let list_out = Command::new("tar")
        .arg("-tzf")
        .arg(archive_path)
        .output()
        .context("failed to run `tar -tzf`")?;
    if !list_out.status.success() {
        bail!(
            "`tar -tzf` failed: {}",
            String::from_utf8_lossy(&list_out.stderr).trim()
        );
    }
    let listing = String::from_utf8_lossy(&list_out.stdout);
    for line in listing.lines() {
        validate_archive_entry(line).map_err(anyhow::Error::msg)?;
    }

    let extract_out = Command::new("tar")
        .arg("-xzpf")
        .arg(archive_path)
        .arg("-C")
        .arg(extract_dir)
        .output()
        .context("failed to run `tar -xzpf`")?;
    if !extract_out.status.success() {
        bail!(
            "`tar -xzpf` failed: {}",
            String::from_utf8_lossy(&extract_out.stderr).trim()
        );
    }
    Ok(())
}

fn extract_zip(archive_path: &Path, extract_dir: &Path) -> Result<()> {
    // Prefer `tar` (Windows 10/11 bsdtar or Unix bsdtar) when available.
    if let Ok(list_out) = Command::new("tar").arg("-tf").arg(archive_path).output()
        && list_out.status.success()
    {
        let listing = String::from_utf8_lossy(&list_out.stdout);
        for line in listing.lines() {
            validate_archive_entry(line).map_err(anyhow::Error::msg)?;
        }
        let extract_out = Command::new("tar")
            .arg("-xf")
            .arg(archive_path)
            .arg("-C")
            .arg(extract_dir)
            .output()
            .context("failed to run `tar -xf`")?;
        if extract_out.status.success() {
            return Ok(());
        }
        #[cfg(not(windows))]
        bail!(
            "`tar -xf` failed: {}",
            String::from_utf8_lossy(&extract_out.stderr).trim()
        );
    }

    #[cfg(windows)]
    {
        extract_zip_powershell(archive_path, extract_dir)
    }

    #[cfg(not(windows))]
    {
        bail!("failed to extract zip archive: `tar` could not inspect the archive")
    }
}

#[cfg(windows)]
fn extract_zip_powershell(archive_path: &Path, extract_dir: &Path) -> Result<()> {
    let inspect = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -AssemblyName System.IO.Compression.FileSystem; \
             $z = [System.IO.Compression.ZipFile]::OpenRead($env:REF_ARCHIVE_PATH); \
             try { foreach ($e in $z.Entries) { Write-Output $e.FullName } } finally { $z.Dispose() }",
        ])
        .env("REF_ARCHIVE_PATH", archive_path)
        .output()
        .context("failed to inspect zip archive via PowerShell")?;
    if !inspect.status.success() {
        bail!(
            "PowerShell zip inspection failed: {}",
            String::from_utf8_lossy(&inspect.stderr).trim()
        );
    }
    let listing = String::from_utf8_lossy(&inspect.stdout);
    for line in listing.lines() {
        validate_archive_entry(line).map_err(anyhow::Error::msg)?;
    }

    let expand = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Expand-Archive -LiteralPath $env:REF_ARCHIVE_PATH -DestinationPath $env:REF_EXTRACT_DIR -Force",
        ])
        .env("REF_ARCHIVE_PATH", archive_path)
        .env("REF_EXTRACT_DIR", extract_dir)
        .output()
        .context("failed to extract zip archive via PowerShell Expand-Archive")?;
    if !expand.status.success() {
        bail!(
            "PowerShell Expand-Archive failed: {}",
            String::from_utf8_lossy(&expand.stderr).trim()
        );
    }
    Ok(())
}

/// Collects connected local loopback clients belonging to the same `install_dir`,
/// deduplicated by `client_pid`.
pub fn collect_local_clients(hub: &Hub, layout: &InstallLayout) -> Vec<LocalClientPlan> {
    let canonical_install =
        dunce::canonicalize(&layout.install_dir).unwrap_or_else(|_| layout.install_dir.clone());
    client_plans(hub, |kind, pid| {
        resolve_client_exe(kind, pid, layout, &canonical_install)
    })
}

#[cfg(windows)]
pub(super) fn collect_managed_clients(hub: &Hub, layout: &InstallLayout) -> Vec<LocalClientPlan> {
    // No layout guessing or traversal of unrelated user directories. The
    // actual image and process creation time are verified before READY.
    client_plans(hub, |kind, _| {
        Some(layout.install_dir.join(managed_client_name(kind).ok()?))
    })
}

fn client_plans(hub: &Hub, resolve: impl Fn(&str, u32) -> Option<PathBuf>) -> Vec<LocalClientPlan> {
    let self_pid = std::process::id();
    let mut seen = HashSet::new();
    let mut plans = Vec::new();

    for conn in hub.conns() {
        let (hello, is_local, frontend, client, pid, relaunch_args, client_cwd) = {
            let st = conn.lock();
            (
                st.hello,
                st.is_local,
                st.frontend,
                st.client.clone(),
                st.client_pid,
                st.relaunch_args.clone(),
                st.client_cwd.clone(),
            )
        };
        if !hello || !is_local || !frontend {
            continue;
        }
        let Some(pid) = pid else {
            continue;
        };
        if pid == 0 || pid == self_pid || !seen.insert(pid) {
            continue;
        }
        let Some(exe) = resolve(&client, pid) else {
            continue;
        };
        plans.push(LocalClientPlan {
            kind: client,
            pid,
            exe,
            relaunch_args,
            cwd: client_cwd.filter(|s| !s.is_empty()).map(PathBuf::from),
        });
    }
    plans
}

fn resolve_client_exe(
    client_kind: &str,
    pid: u32,
    layout: &InstallLayout,
    canonical_install: &Path,
) -> Option<PathBuf> {
    let suffix = std::env::consts::EXE_SUFFIX;
    let candidate = match client_kind {
        "ref-gui" => {
            let macos_bin = layout.install_dir.join("ref.app/Contents/MacOS/ref-gui");
            if macos_bin.is_file() {
                macos_bin
            } else {
                let flat = layout.install_dir.join(format!("ref-gui{suffix}"));
                if flat.is_file() { flat } else { return None }
            }
        }
        "ref-web" => {
            if layout.macos_app_only {
                return None;
            }
            let flat = layout.install_dir.join(format!("ref-web{suffix}"));
            if flat.is_file() { flat } else { return None }
        }
        "ref-tui" | "ref" => {
            if layout.macos_app_only {
                return None;
            }
            let flat = layout.install_dir.join(format!("ref{suffix}"));
            if flat.is_file() { flat } else { return None }
        }
        _ => return None,
    };

    // On Linux, verify `/proc/<pid>/exe` belongs to the same install_dir when readable.
    #[cfg(target_os = "linux")]
    if let Ok(proc_exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
        let canonical_proc = dunce::canonicalize(&proc_exe).unwrap_or(proc_exe);
        if !canonical_proc.starts_with(canonical_install) {
            return None;
        }
    }

    #[cfg(not(target_os = "linux"))]
    let _ = (pid, canonical_install);

    Some(candidate)
}

/// Writes the update plan JSON, copies the current `ref-server` binary to a temporary updater
/// path, and spawns it detached with `--apply-update <plan_path>`.
pub fn spawn_updater_process(plan: &UpdatePlan) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        validate_portable_plan(plan)?;
        portable::portable_temp()?;
    }
    let temp_dir = std::env::temp_dir();
    let pid = std::process::id();
    let nonce = crate::util::random_hex(4);
    let plan_path = temp_dir.join(format!("ref-update-plan-{pid}-{nonce}.json"));
    let plan_bytes = serde_json::to_vec_pretty(plan)?;
    write_atomic(&plan_path, &plan_bytes, true)?;

    let updater_path = temp_dir.join(format!(
        "ref-updater-{pid}-{nonce}{}",
        std::env::consts::EXE_SUFFIX
    ));
    let copy_res = (|| -> Result<()> {
        std::fs::copy(&plan.server_exe, &updater_path).with_context(|| {
            format!(
                "cannot copy {} to {}",
                plan.server_exe.display(),
                updater_path.display()
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&updater_path)?.permissions();
            perms.set_mode(perms.mode() | 0o755);
            std::fs::set_permissions(&updater_path, perms)?;
        }
        Ok(())
    })();
    if let Err(e) = copy_res {
        let _ = std::fs::remove_file(plan_path);
        let _ = std::fs::remove_file(updater_path);
        return Err(e);
    }

    let args = vec![
        "--apply-update".to_string(),
        plan_path.to_string_lossy().into_owned(),
    ];
    if let Err(e) = spawn_detached(&updater_path, &args, None) {
        let _ = std::fs::remove_file(plan_path);
        let _ = std::fs::remove_file(updater_path);
        return Err(e).context("failed to spawn updater helper process");
    }
    Ok(plan_path)
}

pub(super) fn build_detached_command(exe: &Path, args: &[String], cwd: Option<&Path>) -> Command {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .env_remove("QT_SCALE_FACTOR")
        .env_remove("REF_GUI_QT_SCALE_BASE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = cwd
        && dir.is_dir()
    {
        cmd.current_dir(dir);
    }
    ref_sys::detach(&mut cmd);
    cmd
}

fn spawn_detached(exe: &Path, args: &[String], cwd: Option<&Path>) -> Result<u32> {
    let mut cmd = build_detached_command(exe, args, cwd);
    let child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn {}", exe.display()))?;
    Ok(child.id())
}

/// Entrypoint for `ref-server --apply-update <plan.json>`.
/// Waits for exit, then swaps top-level entries. Windows preserves the
/// evidence and never attempts relaunch after an unconfirmed swap.
pub fn run_apply_update(plan_path: &Path) -> Result<()> {
    let raw = std::fs::read(plan_path)
        .with_context(|| format!("cannot read update plan {}", plan_path.display()))?;
    let plan: UpdatePlan = serde_json::from_slice(&raw)
        .with_context(|| format!("invalid update plan {}", plan_path.display()))?;

    #[cfg(windows)]
    {
        validate_portable_plan(&plan)?;
        portable::verify_helper(&plan, plan_path)?;
    }
    let waited = wait_for_processes_to_exit(&plan);
    #[cfg(windows)]
    {
        portable::verify_helper(&plan, plan_path)?;
        anyhow::ensure!(
            std::fs::read(plan_path)? == raw,
            "portable update plan changed"
        );
        validate_portable_plan(&plan)?;
    }
    if let Err(err) = waited {
        let err_msg = format!("{err:#}");
        let reported = write_result(
            &plan.state_dir,
            &UpdateResultFile {
                created_at_ms: ref_proto::now_ms(),
                from_version: plan.from_version.clone(),
                to_version: plan.to_version.clone(),
                error: err_msg.clone(),
            },
        );
        if let Err(e) = reported {
            eprintln!("ref-server --apply-update: {err_msg}; cannot publish failure: {e:#}");
        }
        #[cfg(windows)]
        cleanup_plan_dirs(&plan, plan_path)
            .with_context(|| format!("{err_msg}; cleanup failed"))?;
        #[cfg(not(windows))]
        cleanup_plan_dirs(&plan, plan_path);
        relaunch_processes(&plan, true);
        cleanup_self_binary();
        bail!("update aborted before swap: {err_msg}");
    }

    let swap_result = swap_staged_files(&plan);
    #[cfg(windows)]
    if let Err(err) = swap_result {
        return report_portable_failure(
            &plan,
            format!("Swap failed; preserve staging, backup and plan for inspection: {err:#}"),
        );
    }
    #[cfg(not(windows))]
    if let Err(err) = swap_result {
        let err_msg = format!("{err:#}");
        if let Err(e) = write_result(
            &plan.state_dir,
            &UpdateResultFile {
                created_at_ms: ref_proto::now_ms(),
                from_version: plan.from_version.clone(),
                to_version: plan.to_version.clone(),
                error: err_msg.clone(),
            },
        ) {
            eprintln!(
                "ref-server --apply-update: {err_msg}; cannot write {}: {e:#}",
                crate::update::resume::result_path(&plan.state_dir).display()
            );
        }
        cleanup_plan_dirs(&plan, plan_path);
        relaunch_processes(&plan, true);
        cleanup_self_binary();
        bail!("update failed and was rolled back: {err_msg}");
    }

    #[cfg(windows)]
    finish_portable_swap(cleanup_plan_dirs(&plan, plan_path));
    #[cfg(not(windows))]
    cleanup_plan_dirs(&plan, plan_path);
    relaunch_after_swap(&plan);
    cleanup_self_binary();
    Ok(())
}

#[cfg(windows)]
fn report_portable_failure(plan: &UpdatePlan, message: String) -> Result<()> {
    let path = crate::update::resume::result_path(&plan.state_dir);
    if let Err(e) = write_result(
        &plan.state_dir,
        &UpdateResultFile {
            created_at_ms: ref_proto::now_ms(),
            from_version: plan.from_version.clone(),
            to_version: plan.to_version.clone(),
            error: message.clone(),
        },
    ) {
        eprintln!(
            "ref-server --apply-update: {message}; cannot write {}: {e:#}",
            path.display()
        );
        return Err(e.context(format!(
            "{message}; cannot publish failure to {}",
            path.display()
        )));
    }
    bail!("{message}")
}

#[cfg(windows)]
fn finish_portable_swap(cleanup: Result<()>) {
    if let Err(err) = cleanup {
        eprintln!(
            "ref-server --apply-update: warning: swap succeeded but cleanup failed: {err:#}"
        );
    }
}

fn wait_for_processes_to_exit(plan: &UpdatePlan) -> Result<()> {
    let mut pids = Vec::new();
    if plan.server_pid != 0 {
        pids.push(plan.server_pid);
    }
    for c in &plan.clients {
        // On Unix, TUI `ref` does not need to exit before binary swap (it reloads via `exec()`).
        // On Windows, every executable holding a lock must exit before rename.
        if c.pid != 0 && (cfg!(windows) || (c.kind != "ref-tui" && c.kind != "ref")) {
            pids.push(c.pid);
        }
    }
    let deadline = Instant::now() + PROCESS_EXIT_WAIT;
    loop {
        let alive: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|&pid| ref_sys::pid_alive(pid))
            .collect();
        if alive.is_empty() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let list = alive
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "timed out after {}s waiting for running processes to exit (still alive: {list})",
                PROCESS_EXIT_WAIT.as_secs()
            );
        }
        std::thread::sleep(PROCESS_POLL_INTERVAL);
    }
}
fn is_retryable_rename_err(e: &std::io::Error) -> bool {
    let win_lock = cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32));
    e.kind() == std::io::ErrorKind::PermissionDenied || win_lock
}

fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..RENAME_RETRIES {
        #[cfg(windows)]
        let result = portable::rename(from, to);
        #[cfg(not(windows))]
        let result = std::fs::rename(from, to);
        match result {
            Ok(()) => return Ok(()),
            Err(e) => {
                let retryable = is_retryable_rename_err(&e);
                last_err = Some(e);
                if !retryable || attempt + 1 == RENAME_RETRIES {
                    break;
                }
                std::thread::sleep(RENAME_RETRY_DELAY);
            }
        }
    }
    Err(last_err.expect("at least one rename attempt ran"))
}

fn swap_staged_files(plan: &UpdatePlan) -> Result<()> {
    #[cfg(windows)]
    let entry_names = {
        let names = portable::entries(plan)?;
        clear_portable_scratch(&plan.install_dir, PortableScratch::Backup)?;
        std::fs::create_dir(&plan.backup_dir)?;
        names
    };
    #[cfg(not(windows))]
    if plan.backup_dir.exists() {
        std::fs::remove_dir_all(&plan.backup_dir)
            .with_context(|| format!("cannot clean backup dir {}", plan.backup_dir.display()))?;
    }
    #[cfg(not(windows))]
    std::fs::create_dir_all(&plan.backup_dir)
        .with_context(|| format!("cannot create backup dir {}", plan.backup_dir.display()))?;

    #[cfg(not(windows))]
    let entry_names: Vec<OsString> = if plan.macos_app_only {
        vec![OsString::from("ref.app")]
    } else {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&plan.staging_root)
            .with_context(|| format!("cannot read staging dir {}", plan.staging_root.display()))?
        {
            let entry = entry?;
            let name = entry.file_name();
            if name == STAGING_DIR_NAME || name == BACKUP_DIR_NAME {
                continue;
            }
            names.push(name);
        }
        if names.is_empty() {
            bail!("staging directory is empty");
        }
        names
    };

    let mut backed_up: Vec<OsString> = Vec::new();
    let mut installed: Vec<OsString> = Vec::new();

    let step: Result<()> = (|| {
        // Move overlapping existing entries into backup_dir.
        for name in &entry_names {
            let dst = plan.install_dir.join(name);
            #[cfg(windows)]
            let exists = check_portable_slot(&dst)?;
            #[cfg(not(windows))]
            let exists = std::fs::symlink_metadata(&dst).is_ok();
            if exists {
                let bak = plan.backup_dir.join(name);
                rename_with_retry(&dst, &bak).with_context(|| {
                    format!("cannot back up {} to {}", dst.display(), bak.display())
                })?;
                backed_up.push(name.clone());
            }
        }
        // Move staged entries into install_dir.
        for name in &entry_names {
            let src = plan.staging_root.join(name);
            let dst = plan.install_dir.join(name);
            rename_with_retry(&src, &dst).with_context(|| {
                format!("cannot install {} to {}", src.display(), dst.display())
            })?;
            installed.push(name.clone());
        }
        Ok(())
    })();

    if let Err(err) = step {
        // Rollback installed entries first, then restore backed-up entries.
        // Attempt every entry and collect all rollback errors without aborting early.
        let mut rollback_errors = Vec::new();
        for name in installed.iter().rev() {
            let dst = plan.install_dir.join(name);
            let src = plan.staging_root.join(name);
            if let Err(e) = rename_with_retry(&dst, &src) {
                #[cfg(not(windows))]
                if remove_path_any(&dst).is_ok() {
                    continue;
                }
                rollback_errors.push(format!("cannot revert {}: {e}", dst.display()));
            }
        }
        for name in backed_up.iter().rev() {
            let bak = plan.backup_dir.join(name);
            let dst = plan.install_dir.join(name);
            if let Err(e) = rename_with_retry(&bak, &dst) {
                rollback_errors.push(format!("cannot restore {}: {e}", bak.display()));
            }
        }
        if rollback_errors.is_empty() {
            return Err(err);
        }
        return Err(err.context(format!("rollback errors: {}", rollback_errors.join("; "))));
    }

    Ok(())
}

#[cfg(not(windows))]
fn remove_path_any(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

#[cfg(windows)]
fn cleanup_plan_dirs(plan: &UpdatePlan, plan_path: &Path) -> Result<()> {
    portable::scratch(plan)?;
    portable::validate_helper_path(plan, plan_path)?;
    clear_portable_scratch(&plan.install_dir, PortableScratch::Backup)?;
    clear_portable_scratch(&plan.install_dir, PortableScratch::Staging)?;
    portable::validate_helper_path(plan, plan_path)?;
    anyhow::ensure!(
        std::fs::read(plan_path)? == serde_json::to_vec_pretty(plan)?,
        "plan changed"
    );
    std::fs::remove_file(plan_path)?;
    Ok(())
}

#[cfg(not(windows))]
fn cleanup_plan_dirs(plan: &UpdatePlan, plan_path: &Path) {
    let _ = std::fs::remove_dir_all(&plan.backup_dir);
    let staging_dir = plan.install_dir.join(STAGING_DIR_NAME);
    let _ = std::fs::remove_dir_all(staging_dir);
    let _ = std::fs::remove_file(plan_path);
}

fn is_relaunchable_client_kind(kind: &str) -> bool {
    matches!(kind, "ref-web" | "ref-gui")
}

fn should_relaunch_server(plan: &UpdatePlan) -> bool {
    let old_pid_exited = plan.server_pid == 0 || !ref_sys::pid_alive(plan.server_pid);
    old_pid_exited && !crate::instance::has_live_instance(&plan.state_dir.join("instances"))
}

fn should_relaunch_client(client: &LocalClientPlan) -> bool {
    is_relaunchable_client_kind(&client.kind)
        && (client.pid == 0 || !ref_sys::pid_alive(client.pid))
}

fn relaunch_after_swap(plan: &UpdatePlan) {
    relaunch_processes(plan, false);
}

fn relaunch_processes(plan: &UpdatePlan, skip_alive: bool) {
    // 1. Spawn ref-server with original args and cwd (skipping if an instance is still live).
    if !skip_alive || should_relaunch_server(plan) {
        let new_pid = match spawn_detached(
            &plan.server_exe,
            &plan.server_args,
            Some(plan.server_cwd.as_path()),
        ) {
            Ok(pid) => Some(pid),
            Err(e) => {
                eprintln!("ref-server --apply-update: failed to relaunch server: {e:#}");
                None
            }
        };

        // 2. Passively wait for `<state_dir>/instances/<new_pid>.json` (never open a WS connection!).
        if let Some(pid) = new_pid {
            let inst_file = plan.state_dir.join("instances").join(format!("{pid}.json"));
            let deadline = Instant::now() + SERVER_READY_WAIT;
            while Instant::now() < deadline {
                if inst_file.is_file() || !ref_sys::pid_alive(pid) {
                    break;
                }
                std::thread::sleep(PROCESS_POLL_INTERVAL);
            }
        }
    }

    // 3. Relaunch each recorded local `ref-web` and `ref-gui` with its original args and cwd.
    for client in &plan.clients {
        let should_launch = if skip_alive {
            should_relaunch_client(client)
        } else {
            is_relaunchable_client_kind(&client.kind)
        };
        if !should_launch {
            continue;
        }
        let _ = spawn_detached(&client.exe, &client.relaunch_args, client.cwd.as_deref());
    }
}

fn cleanup_self_binary() {
    #[cfg(unix)]
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(exe);
    }
}

#[cfg(windows)]
fn collect_managed(owner: &ref_win_install::Identity) -> Result<()> {
    let root = match ref_win_install::lock(owner, false) {
        Ok(root) => root,
        Err(e) if e.writer_busy() => {
            tracing::info!("deferring startup cleanup: writer in use");
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    // The library returns a single item only for a verified running helper.
    match ref_win_install::txn::collect(&root)?.as_slice() {
        [] => Ok(()),
        [_] => {
            tracing::info!("deferring startup cleanup: updater still running");
            Ok(())
        }
        _ => bail!("unexpected remaining installation debris"),
    }
}

#[cfg(windows)]
pub fn cleanup_stale_artifacts(expected: Option<&ref_win_install::Identity>) {
    if let Some(owner) = expected {
        if let Err(e) = collect_managed(owner) {
            tracing::warn!(
                error = %format!("{e:#}"),
                "startup cleanup failed; continuing without blocking"
            );
        }
        return;
    }
    match portable::portable_temp() {
        Ok(()) => cleanup_stale_temp_files(&std::env::temp_dir()),
        Err(e) => tracing::warn!("skipping temporary updater cleanup: {e:#}"),
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(layout) = detect_install_layout_from(&exe, std::env::consts::EXE_SUFFIX)
        && let Err(e) = clear_portable_scratch(&layout.install_dir, PortableScratch::Staging)
    {
        tracing::warn!("preserving portable staging: {e}");
    }
}

#[cfg(not(windows))]
pub fn cleanup_stale_artifacts() {
    cleanup_stale_temp_files(&std::env::temp_dir());
    if let Some(layout) = detect_install_layout() {
        let staging = layout.install_dir.join(STAGING_DIR_NAME);
        if staging.exists() {
            let _ = std::fs::remove_dir_all(staging);
        }
    }
}

fn parse_pid_from_temp_name(name: &str, prefix: &str) -> Option<u32> {
    let rest = name.strip_prefix(prefix)?;
    let pid_str = rest.split(['-', '.']).next()?;
    pid_str.parse::<u32>().ok()
}

fn cleanup_stale_temp_files(temp_dir: &Path) {
    let Ok(rd) = std::fs::read_dir(temp_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let pid = parse_pid_from_temp_name(name_str, "ref-updater-")
            .or_else(|| parse_pid_from_temp_name(name_str, "ref-update-plan-"));
        let Some(pid) = pid else {
            continue;
        };
        if !ref_sys::pid_alive(pid) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ref-update-apply-{name}-{}-{}",
            std::process::id(),
            crate::util::random_hex(6)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(windows)]
        let dir = dunce::canonicalize(&dir).expect("canonicalize update test directory");
        dir
    }

    #[cfg(windows)]
    fn portable_fixture(root: &Path) -> UpdatePlan {
        let mut plan = sample_plan(root, std::process::id());
        plan.server_exe = plan.install_dir.join("ref-server.exe");
        plan.staging_root = plan
            .install_dir
            .join(STAGING_DIR_NAME)
            .join("extracted")
            .join("ref-all-v2");
        std::fs::create_dir_all(&plan.staging_root).unwrap();
        std::fs::write(plan.staging_root.join("ref-server.exe"), b"new").unwrap();
        std::fs::write(&plan.server_exe, b"old").unwrap();
        std::fs::create_dir(&plan.backup_dir).unwrap();
        std::fs::write(plan.backup_dir.join("sentinel"), b"keep").unwrap();
        plan
    }

    #[cfg(windows)]
    #[test]
    fn swapped_with_failed_cleanup_warns_without_blocking_restart() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let root = temp_dir("cleanup-failure");
        let plan = portable_fixture(&root);
        let path = root.join("plan.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&plan).unwrap()).unwrap();
        swap_staged_files(&plan).unwrap();
        let lock = std::fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        let cleanup = std::fs::remove_file(&path).map_err(anyhow::Error::from);
        assert!(cleanup.is_err());
        finish_portable_swap(cleanup);
        assert!(crate::update::resume::consume_result(&plan.state_dir).is_none());
        assert_eq!(std::fs::read(&plan.server_exe).unwrap(), b"new");
        assert_eq!(
            std::fs::read(plan.backup_dir.join("ref-server.exe")).unwrap(),
            b"old"
        );
        assert!(path.exists());
        drop(lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn portable_plan_allows_git_ancestor_but_rejects_git_entry() {
        let root = temp_dir("git-ancestor").join("Git").join("tools");
        std::fs::create_dir_all(&root).unwrap();
        let plan = portable_fixture(&root);
        validate_portable_plan(&plan).unwrap();
        std::fs::create_dir(plan.staging_root.join("git")).unwrap();
        assert!(validate_portable_plan(&plan).is_err());
        std::fs::remove_dir_all(root.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn managed_never_calls_legacy_cleanup() {
        let root = temp_dir("managed-blocked");
        let plan = portable_fixture(&root);
        let path = root.join("plan.json");
        std::fs::write(&path, serde_json::to_vec(&plan).unwrap()).unwrap();
        let marker = plan.install_dir.join(".ref-setup");
        std::fs::create_dir(&marker).unwrap();
        std::fs::write(marker.join("identity.json"), b"damaged").unwrap();
        assert!(validate_portable_plan(&plan).is_err());
        assert!(run_apply_update(&path).is_err());
        assert!(cleanup_plan_dirs(&plan, &path).is_err());
        assert!(path.is_file());
        assert_eq!(
            std::fs::read(plan.backup_dir.join("sentinel")).unwrap(),
            b"keep"
        );
        assert_eq!(
            std::fs::read(plan.staging_root.join("ref-server.exe")).unwrap(),
            b"new"
        );
        assert_eq!(std::fs::read(&plan.server_exe).unwrap(), b"old");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn portable_plan_requires_fixed_paths_and_rejects_control_names() {
        let root = temp_dir("portable");
        let plan = portable_fixture(&root);
        validate_portable_plan(&plan).unwrap();
        let mut changed = plan.clone();
        changed.backup_dir = root.to_owned();
        assert!(validate_portable_plan(&changed).is_err());
        changed = plan.clone();
        changed.staging_root = root.join("other");
        assert!(validate_portable_plan(&changed).is_err());
        std::fs::create_dir(plan.staging_root.join(".REF-SETUP")).unwrap();
        assert!(validate_portable_plan(&plan).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn download_and_verify_rejects_missing_or_invalid_sha256() {
        let dir = temp_dir("bad-sha");
        let layout = InstallLayout {
            kind: crate::update::install::PackageKind::All,
            install_dir: dir.clone(),
            macos_app_only: false,
        };
        let target = "x86_64-unknown-linux-gnu";
        let archive_name = layout.expected_archive_name("v0.2.7", target);

        for bad_sha in [None, Some("badhash".to_string()), Some(String::new())] {
            let release = GithubRelease {
                tag: "v0.2.7".into(),
                name: Some("v0.2.7".into()),
                body: None,
                published_at: None,
                html_url: "https://example.test/release".into(),
                prerelease: false,
                assets: vec![GithubAsset {
                    name: archive_name.clone(),
                    url: "https://example.test/archive.tar.gz".into(),
                    size: 128,
                    sha256: bad_sha,
                }],
            };
            let err =
                download_and_verify(&release, &layout, target, &ProxyConfig::Direct, |_, _| {})
                    .await
                    .unwrap_err()
                    .to_string();
            assert!(err.contains("SHA-256"), "{err}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn computes_known_sha256() {
        let dir = temp_dir("sha");
        let f = dir.join("empty");
        std::fs::write(&f, b"").unwrap();
        assert_eq!(
            compute_file_sha256(&f).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn validates_archive_entries_against_zip_slip() {
        assert!(validate_archive_entry("ref-all-v0.2.7/ref-server").is_ok());
        assert!(validate_archive_entry("ref-all-v0.2.7/docs/README.md\r\n").is_ok());
        assert!(validate_archive_entry("/etc/passwd").is_err());
        assert!(validate_archive_entry("\\Windows\\System32").is_err());
        assert!(validate_archive_entry("C:\\evil.exe").is_err());
        assert!(validate_archive_entry("../escape").is_err());
        assert!(validate_archive_entry("ref-all/../../escape").is_err());
    }

    #[cfg(all(windows, ref_setup_fixture))]
    #[test]
    fn startup_cleanup_is_best_effort() {
        let app = Path::new(env!("REF_SETUP_FIXTURE_ROOT"))
            .join("handoff")
            .join("ref");
        let owner = super::super::fixture_owner(&app);
        // Best-effort startup cleanup does not re-gate startup or fail on errors.
        cleanup_stale_artifacts(Some(&owner));
        let writer = ref_win_install::lock(&owner, false).unwrap();
        collect_managed(&owner).unwrap();
        drop(writer);
        collect_managed(&owner).unwrap();
        let mut wrong = owner.clone();
        wrong.install_id.0[0] ^= 1;
        assert!(collect_managed(&wrong).is_err());
        cleanup_stale_artifacts(Some(&wrong));
    }

    #[cfg(windows)]
    #[test]
    fn portable_nested_install_is_untouched() {
        #[cfg(ref_setup_fixture)]
        let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"))
            .join("handoff")
            .join("portable-cases");
        #[cfg(not(ref_setup_fixture))]
        let root = temp_dir("nested");
        for (index, parent) in [
            "docs",
            STAGING_DIR_NAME,
            ".ref-update-staging/extracted",
            BACKUP_DIR_NAME,
        ]
        .into_iter()
        .enumerate()
        {
            let plan = portable_fixture(&root.join(index.to_string()));
            std::fs::create_dir(plan.staging_root.join("docs")).unwrap();
            validate_portable_plan(&plan).unwrap();
            let nested = plan.install_dir.join(parent).join("ref");
            std::fs::create_dir_all(&nested).unwrap();
            let marker = nested.join(".ReF-SeTuP");
            std::fs::write(&marker, b"keep").unwrap();
            assert!(swap_staged_files(&plan).is_err());
            if parent != "docs" {
                let area = if parent == BACKUP_DIR_NAME {
                    PortableScratch::Backup
                } else {
                    PortableScratch::Staging
                };
                assert!(clear_portable_scratch(&plan.install_dir, area).is_err());
            }
            assert_eq!(std::fs::read(marker).unwrap(), b"keep");
            assert_eq!(
                std::fs::read(plan.backup_dir.join("sentinel")).unwrap(),
                b"keep"
            );
            assert_eq!(std::fs::read(plan.server_exe).unwrap(), b"old");
        }
        let plan = portable_fixture(&root.join("independent"));
        std::fs::create_dir(plan.staging_root.join("docs")).unwrap();
        for other in ["docs2", "git"] {
            std::fs::create_dir_all(plan.install_dir.join(other).join("ref/.ref-setup")).unwrap();
        }
        swap_staged_files(&plan).unwrap();
        let backup = plan.backup_dir.join("ref-server.exe");
        assert!(rename_with_retry(&backup, &plan.server_exe).is_err());
        assert_eq!(std::fs::read(backup).unwrap(), b"old");
        assert_eq!(std::fs::read(plan.server_exe).unwrap(), b"new");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(all(windows, ref_setup_fixture))]
    #[test]
    fn portable_registered_install_is_untouched() {
        let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT")).join("handoff");
        let app = root.join("portable");
        let installed = app.join("docs").join("ref");
        let owner = super::super::fixture_owner(&installed);
        let mut plan = sample_plan(&root, std::process::id());
        plan.install_dir = app.clone();
        plan.server_exe = app.join("ref-server.exe");
        plan.backup_dir = app.join(BACKUP_DIR_NAME);
        plan.staging_root = app
            .join(STAGING_DIR_NAME)
            .join("extracted")
            .join("ref-all-v2");
        std::fs::create_dir_all(plan.staging_root.join("docs")).unwrap();
        std::fs::write(plan.staging_root.join("ref-server.exe"), b"new").unwrap();
        std::fs::write(&plan.server_exe, b"old").unwrap();
        assert!(swap_staged_files(&plan).is_err());
        assert!(!plan.backup_dir.exists());
        assert_eq!(std::fs::read(plan.server_exe).unwrap(), b"old");
        assert_eq!(super::super::fixture_owner(&installed), owner);
    }

    #[cfg(not(windows))]
    #[test]
    fn swap_and_rollback_preserve_install_dir() {
        let root = temp_dir("swap");
        let install_dir = root.join("install");
        let staging_root = root.join("staging");
        let backup_dir = install_dir.join(BACKUP_DIR_NAME);
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::create_dir_all(&staging_root).unwrap();

        std::fs::write(install_dir.join("ref-server"), b"old-server").unwrap();
        std::fs::write(install_dir.join("ref"), b"old-tui").unwrap();
        std::fs::write(install_dir.join("user-note.txt"), b"keep-me").unwrap();

        std::fs::write(staging_root.join("ref-server"), b"new-server").unwrap();
        std::fs::write(staging_root.join("ref"), b"new-tui").unwrap();

        let plan = UpdatePlan {
            server_pid: 0,
            server_exe: install_dir.join("ref-server"),
            server_args: Vec::new(),
            server_cwd: root.clone(),
            clients: Vec::new(),
            install_dir: install_dir.clone(),
            staging_root: staging_root.clone(),
            backup_dir,
            macos_app_only: false,
            state_dir: root.join("state"),
            from_version: "0.2.6".into(),
            to_version: "0.2.7".into(),
        };

        swap_staged_files(&plan).unwrap();
        assert_eq!(
            std::fs::read(install_dir.join("ref-server")).unwrap(),
            b"new-server"
        );
        assert_eq!(std::fs::read(install_dir.join("ref")).unwrap(), b"new-tui");
        assert_eq!(
            std::fs::read(install_dir.join("user-note.txt")).unwrap(),
            b"keep-me"
        );

        // Test macos_app_only rollback when staging is missing ref.app.
        let app_root = temp_dir("macos-rollback");
        let app_install = app_root.join("Applications");
        let app_staging = app_root.join("staging");
        std::fs::create_dir_all(app_install.join("ref.app/Contents")).unwrap();
        std::fs::write(app_install.join("ref.app/Contents/old"), b"old-app").unwrap();
        std::fs::create_dir_all(&app_staging).unwrap();
        // Deliberately omit ref.app in app_staging so install step fails and triggers rollback.
        let fail_plan = UpdatePlan {
            server_pid: 0,
            server_exe: app_install.join("ref.app/Contents/MacOS/ref-server"),
            server_args: Vec::new(),
            server_cwd: app_root.clone(),
            clients: Vec::new(),
            install_dir: app_install.clone(),
            staging_root: app_staging,
            backup_dir: app_install.join(BACKUP_DIR_NAME),
            macos_app_only: true,
            state_dir: app_root.join("state"),
            from_version: "0.2.6".into(),
            to_version: "0.2.7".into(),
        };
        assert!(swap_staged_files(&fail_plan).is_err());
        assert_eq!(
            std::fs::read(app_install.join("ref.app/Contents/old")).unwrap(),
            b"old-app"
        );

        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(app_root);
    }

    fn dead_pid() -> u32 {
        // 0x3FFF_FFFF is within i32::MAX (exercising the OS check on Unix) and not a multiple of 4
        // (never assigned on Windows), falling back to a scan if ever unexpectedly occupied.
        const CANDIDATE: u32 = 0x3FFF_FFFF;
        if !ref_sys::pid_alive(CANDIDATE) {
            return CANDIDATE;
        }
        (1..=u32::MAX)
            .rev()
            .find(|&pid| !ref_sys::pid_alive(pid))
            .expect("should find an unused pid")
    }

    fn sample_plan(root: &Path, server_pid: u32) -> UpdatePlan {
        let install_dir = root.join("install");
        UpdatePlan {
            server_pid,
            server_exe: install_dir.join("ref-server"),
            server_args: Vec::new(),
            server_cwd: root.to_path_buf(),
            clients: Vec::new(),
            install_dir: install_dir.clone(),
            staging_root: root.join("staging"),
            backup_dir: install_dir.join(BACKUP_DIR_NAME),
            macos_app_only: false,
            state_dir: root.join("state"),
            from_version: "0.2.7-rc.8".into(),
            to_version: "0.2.7-rc.9".into(),
        }
    }

    fn sample_instance(pid: u32) -> ref_proto::InstanceInfo {
        ref_proto::InstanceInfo {
            pid,
            port: 12345,
            bind: "127.0.0.1".into(),
            allow_hosts: vec!["127.0.0.1".into()],
            idle_timeout: 0,
            started_at: 0,
            version: "0.2.7-rc.8".into(),
            token: "tok".into(),
            observer_token: None,
        }
    }

    #[test]
    fn should_relaunch_server_checks_pid_and_live_instances() {
        let live_pid = std::process::id();
        let gone_pid = dead_pid();

        // Live server_pid -> skip relaunch.
        let root_live = temp_dir("relaunch-server-live-pid");
        let plan_live = sample_plan(&root_live, live_pid);
        assert!(!should_relaunch_server(&plan_live));

        // Exited server_pid or pid == 0 with no instances -> relaunch.
        let root_empty = temp_dir("relaunch-server-empty");
        let plan_gone = sample_plan(&root_empty, gone_pid);
        assert!(should_relaunch_server(&plan_gone));
        let plan_zero = sample_plan(&root_empty, 0);
        assert!(should_relaunch_server(&plan_zero));

        // Exited server_pid but a live instance file already exists -> skip relaunch.
        let root_inst_live = temp_dir("relaunch-server-live-inst");
        let plan_inst_live = sample_plan(&root_inst_live, gone_pid);
        let instances_live = plan_inst_live.state_dir.join("instances");
        crate::instance::write_instance(&instances_live, &sample_instance(live_pid)).unwrap();
        assert!(!should_relaunch_server(&plan_inst_live));

        // Exited server_pid with only a stale dead-pid instance file -> relaunch.
        let root_inst_dead = temp_dir("relaunch-server-dead-inst");
        let plan_inst_dead = sample_plan(&root_inst_dead, gone_pid);
        let instances_dead = plan_inst_dead.state_dir.join("instances");
        crate::instance::write_instance(&instances_dead, &sample_instance(gone_pid)).unwrap();
        assert!(should_relaunch_server(&plan_inst_dead));

        let _ = std::fs::remove_dir_all(root_live);
        let _ = std::fs::remove_dir_all(root_empty);
        let _ = std::fs::remove_dir_all(root_inst_live);
        let _ = std::fs::remove_dir_all(root_inst_dead);
    }

    #[test]
    fn should_relaunch_client_checks_kind_and_liveness() {
        let live_pid = std::process::id();
        let gone_pid = dead_pid();
        let make_client = |kind: &str, pid: u32| LocalClientPlan {
            kind: kind.into(),
            pid,
            exe: PathBuf::from(format!("/tmp/{kind}")),
            relaunch_args: Vec::new(),
            cwd: None,
        };

        // Live PID -> skip relaunch for both ref-gui and ref-web.
        assert!(!should_relaunch_client(&make_client("ref-gui", live_pid)));
        assert!(!should_relaunch_client(&make_client("ref-web", live_pid)));

        // Dead PID or pid == 0 -> relaunch ref-gui and ref-web.
        assert!(should_relaunch_client(&make_client("ref-gui", gone_pid)));
        assert!(should_relaunch_client(&make_client("ref-web", gone_pid)));
        assert!(should_relaunch_client(&make_client("ref-gui", 0)));
        assert!(should_relaunch_client(&make_client("ref-web", 0)));

        // Non web/gui clients -> never relaunch even when exited or pid == 0.
        assert!(!should_relaunch_client(&make_client("ref-tui", gone_pid)));
        assert!(!should_relaunch_client(&make_client("ref", 0)));
        assert!(!should_relaunch_client(&make_client("unknown", gone_pid)));
    }

    #[test]
    fn detached_command_strips_gui_scale_env_vars() {
        let dir = temp_dir("detached-cmd");
        let args = vec!["--port".to_string(), "12345".to_string()];
        let cmd = build_detached_command(Path::new("ref-gui"), &args, Some(&dir));

        let qt_scale = cmd
            .get_envs()
            .find(|&(k, _)| k == std::ffi::OsStr::new("QT_SCALE_FACTOR"))
            .map(|(_, v)| v);
        let scale_base = cmd
            .get_envs()
            .find(|&(k, _)| k == std::ffi::OsStr::new("REF_GUI_QT_SCALE_BASE"))
            .map(|(_, v)| v);

        assert_eq!(qt_scale, Some(None));
        assert_eq!(scale_base, Some(None));
        assert_eq!(cmd.get_current_dir(), Some(dir.as_path()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
