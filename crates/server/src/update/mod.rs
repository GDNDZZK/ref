//! Built-in update engine: version comparison, GitHub release checker, paginated catalog,
//! silent session suspend/resume, and multi-frontend auto-updater (`--apply-update`).

pub mod apply;
pub mod github;
pub mod install;
pub mod resume;
pub mod semver;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ref_config::{Config, UpdateCheckMode};
use ref_proto::{ReleaseListPage, ReleaseSummary, ToastLevel, UpdatePhase, UpdateStatusInfo};

use crate::api::ApiError;
use crate::hub::Hub;
use crate::util::lock;

pub use apply::{cleanup_stale_artifacts, run_apply_update};
pub use resume::restore_after_update;

/// Pause after broadcasting `ServerFrame::UpdateApplying` so WebSocket frames flush before exit.
const APPLY_FLUSH_GRACE: Duration = Duration::from_millis(200);

const WRITABLE_UNKNOWN: u8 = 0;
const WRITABLE_FALSE: u8 = 1;
const WRITABLE_TRUE: u8 = 2;

#[derive(Debug, Clone, Default)]
struct UpdateState {
    latest_release: Option<github::GithubRelease>,
    checked_at: Option<i64>,
    phase: UpdatePhase,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    error: Option<String>,
    just_updated_from: Option<String>,
}
/// Coordinates update checks, release catalog queries, and single-flight binary updates.
pub struct UpdateManager {
    state: Mutex<UpdateState>,
    is_mock: bool,
    state_dir: Option<PathBuf>,
    layout: Option<install::InstallLayout>,
    api_base: Mutex<Option<String>>,
    writable_cache: AtomicU8,
}

impl UpdateManager {
    pub fn new(is_mock: bool, state_dir: Option<PathBuf>) -> Self {
        let layout = if is_mock {
            None
        } else {
            install::detect_install_layout()
        };
        Self {
            state: Mutex::new(UpdateState::default()),
            is_mock,
            state_dir,
            layout,
            api_base: Mutex::new(None),
            writable_cache: AtomicU8::new(WRITABLE_UNKNOWN),
        }
    }

    fn api_base(&self) -> String {
        let override_base = lock(&self.api_base).clone();
        github::api_base_url(override_base.as_deref())
    }

    #[cfg(test)]
    pub(crate) fn set_api_base(&self, base: impl Into<String>) {
        *lock(&self.api_base) = Some(base.into());
    }

    fn cached_writable(&self) -> Option<bool> {
        match self.writable_cache.load(Ordering::Relaxed) {
            WRITABLE_FALSE => Some(false),
            WRITABLE_TRUE => Some(true),
            _ => None,
        }
    }

    fn set_cached_writable(&self, writable: bool) {
        self.writable_cache.store(
            if writable {
                WRITABLE_TRUE
            } else {
                WRITABLE_FALSE
            },
            Ordering::Relaxed,
        );
    }

    fn clear_cached_writable(&self) {
        self.writable_cache
            .store(WRITABLE_UNKNOWN, Ordering::Relaxed);
    }

    pub fn set_just_updated_from(&self, from: Option<String>) {
        lock(&self.state).just_updated_from = from;
    }

    pub fn set_post_update_error(&self, err: String) {
        let mut st = lock(&self.state);
        st.phase = UpdatePhase::Error;
        st.error = Some(err);
    }

    /// Returns current status tailored to whether the requesting connection is local loopback.
    pub fn status_for(&self, is_local: bool) -> UpdateStatusInfo {
        let st = lock(&self.state).clone();
        self.build_status(&st, is_local)
    }

    /// Clears `just_updated_from`, broadcasts updated status, and returns the status for this connection.
    pub fn ack_updated(&self, hub: &Hub, is_local: bool) -> UpdateStatusInfo {
        let (local_status, conn_status) = {
            let mut st = lock(&self.state);
            st.just_updated_from = None;
            (
                self.build_status(&st, true),
                self.build_status(&st, is_local),
            )
        };
        hub.broadcast_update_status(&local_status);
        conn_status
    }

    fn build_status(&self, st: &UpdateState, is_local: bool) -> UpdateStatusInfo {
        let current_version = ref_proto::APP_VERSION.to_string();
        let is_release_build = ref_proto::is_release_build();
        let release_target = ref_proto::RELEASE_TARGET.map(str::to_string);

        let (latest_version, latest_tag, latest_url, latest_prerelease, has_update, has_assets) =
            match &st.latest_release {
                Some(rel) => {
                    let norm = semver::normalize_version(&rel.tag_name);
                    let newer = semver::is_newer(&rel.tag_name, &current_version);
                    let has_assets = match (ref_proto::RELEASE_TARGET, &self.layout) {
                        (Some(t), Some(layout)) => install::release_has_matching_assets(
                            &rel.assets,
                            layout.kind,
                            &rel.tag_name,
                            t,
                        ),
                        _ => false,
                    };
                    (
                        Some(norm),
                        Some(rel.tag_name.clone()),
                        Some(rel.html_url.clone()),
                        rel.prerelease,
                        newer,
                        has_assets,
                    )
                }
                None => (None, None, None, false, false, false),
            };

        let should_probe_writable = has_update && is_release_build && !self.is_mock && has_assets;
        let writable = if !should_probe_writable {
            false
        } else if Self::is_busy_phase(st.phase) {
            self.cached_writable().unwrap_or(true)
        } else if let Some(cached) = self.cached_writable() {
            cached
        } else {
            let ok = self
                .layout
                .as_ref()
                .is_some_and(|l| install::probe_writable(&l.install_dir).is_ok());
            self.set_cached_writable(ok);
            ok
        };
        let (can_apply_update, cannot_apply_reason) =
            install::evaluate_eligibility(&install::EligibilityInput {
                current_version: &current_version,
                target_tag: latest_tag.as_deref(),
                explicit_tag: false,
                is_release_build,
                is_mock: self.is_mock,
                is_local,
                layout: self.layout.as_ref(),
                writable,
                has_matching_assets: has_assets,
            });

        UpdateStatusInfo {
            current_version,
            is_release_build,
            release_target,
            latest_version,
            latest_tag,
            latest_url,
            latest_prerelease,
            has_update,
            can_apply_update,
            cannot_apply_reason,
            phase: st.phase,
            downloaded_bytes: st.downloaded_bytes,
            total_bytes: st.total_bytes,
            error: st.error.clone(),
            checked_at: st.checked_at,
            just_updated_from: st.just_updated_from.clone(),
        }
    }

    fn is_busy_phase(phase: UpdatePhase) -> bool {
        matches!(
            phase,
            UpdatePhase::Downloading
                | UpdatePhase::Verifying
                | UpdatePhase::Extracting
                | UpdatePhase::Applying
        )
    }

    /// Startup background check (called once on non-mock server startup when `update.check == Startup`).
    /// If `cfg.update.auto_download` is enabled and eligible, pre-downloads and verifies in background
    /// without applying until the user confirms.
    pub async fn startup_check(&self, hub: &Arc<Hub>, cfg: &Config) {
        if self.is_mock || cfg.update.check != UpdateCheckMode::Startup {
            return;
        }
        let include_pre = default_include_prerelease(ref_proto::APP_VERSION, cfg.update.prerelease);
        let base = self.api_base();
        let res = github::check_latest_release(
            &base,
            &cfg.proxy,
            self.state_dir.as_deref(),
            false,
            include_pre,
            ref_proto::now_ms(),
        )
        .await;
        match res {
            Ok((release, checked_at)) => {
                let status = {
                    let mut st = lock(&self.state);
                    st.latest_release = release.clone();
                    st.checked_at = Some(checked_at);
                    if !Self::is_busy_phase(st.phase)
                        && st.phase != UpdatePhase::Error
                        && st.phase != UpdatePhase::Checking
                    {
                        st.phase = UpdatePhase::Idle;
                        self.clear_cached_writable();
                    }
                    self.build_status(&st, true)
                };
                hub.broadcast_update_status(&status);

                if cfg.update.auto_download
                    && status.can_apply_update
                    && let (Some(rel), Some(layout), Some(target)) =
                        (release, self.layout.clone(), ref_proto::RELEASE_TARGET)
                {
                    self.predownload_in_background(hub, &rel, &layout, target, &cfg.proxy)
                        .await;
                }
            }
            Err(e) => {
                tracing::debug!("startup update check failed: {e:#}");
            }
        }
    }

    async fn predownload_in_background(
        &self,
        hub: &Arc<Hub>,
        release: &github::GithubRelease,
        layout: &install::InstallLayout,
        target: &str,
        proxy: &ref_config::ProxyConfig,
    ) {
        {
            let mut st = lock(&self.state);
            if Self::is_busy_phase(st.phase) {
                return;
            }
            st.phase = UpdatePhase::Downloading;
            st.downloaded_bytes = 0;
            st.total_bytes = None;
            st.error = None;
        }
        let status = self.status_for(true);
        hub.broadcast_update_status(&status);

        let archive_name = layout.expected_archive_name(&release.tag_name, target);
        let dl = apply::download_and_verify(release, layout, target, proxy, |done, total| {
            let local_status = {
                let mut st = lock(&self.state);
                st.downloaded_bytes = done;
                st.total_bytes = total;
                self.build_status(&st, true)
            };
            hub.broadcast_update_status(&local_status);
        })
        .await;

        let (archive_path, expected_sha) = match dl {
            Ok(v) => v,
            Err(e) => {
                tracing::debug!("background update pre-download failed: {e:#}");
                let local_status = {
                    let mut st = lock(&self.state);
                    st.phase = UpdatePhase::Idle;
                    st.downloaded_bytes = 0;
                    st.total_bytes = None;
                    self.build_status(&st, true)
                };
                hub.broadcast_update_status(&local_status);
                return;
            }
        };

        {
            let mut st = lock(&self.state);
            st.phase = UpdatePhase::Verifying;
        }
        hub.broadcast_update_status(&self.status_for(true));

        if let Err(e) = apply::verify_staged_archive(
            &archive_path,
            &release.tag_name,
            &archive_name,
            &expected_sha,
        )
        .await
        {
            tracing::warn!("background update pre-download verification failed: {e:#}");
        }

        // Return to Idle; user still confirms before applying.
        let local_status = {
            let mut st = lock(&self.state);
            st.phase = UpdatePhase::Idle;
            self.build_status(&st, true)
        };
        hub.broadcast_update_status(&local_status);
    }

    /// Triggers an update check against GitHub Releases.
    pub async fn check_update(
        &self,
        hub: &Arc<Hub>,
        cwd: &str,
        force: bool,
        include_prerelease: Option<bool>,
        is_local: bool,
    ) -> Result<UpdateStatusInfo, ApiError> {
        let cfg = crate::ops::load_config(hub, cwd).await?;
        let include_pre = resolve_include_prerelease(include_prerelease, cfg.update.prerelease);

        let busy = {
            let mut st = lock(&self.state);
            if Self::is_busy_phase(st.phase) {
                true
            } else {
                st.phase = UpdatePhase::Checking;
                st.error = None;
                false
            }
        };
        if busy {
            return Ok(self.status_for(is_local));
        }
        struct CheckingGuard<'a> {
            state: &'a Mutex<UpdateState>,
            armed: bool,
        }
        impl Drop for CheckingGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let mut st = lock(self.state);
                    if st.phase == UpdatePhase::Checking {
                        st.phase = UpdatePhase::Idle;
                    }
                }
            }
        }
        let mut guard = CheckingGuard {
            state: &self.state,
            armed: true,
        };
        hub.broadcast_update_status(&self.status_for(true));

        let base = self.api_base();
        let res = github::check_latest_release(
            &base,
            &cfg.proxy,
            self.state_dir.as_deref(),
            force,
            include_pre,
            ref_proto::now_ms(),
        )
        .await;

        match res {
            Ok((release, checked_at)) => {
                let (local_status, conn_status) = {
                    let mut st = lock(&self.state);
                    st.latest_release = release;
                    st.checked_at = Some(checked_at);
                    if st.phase == UpdatePhase::Checking {
                        st.phase = UpdatePhase::Idle;
                        st.error = None;
                        self.clear_cached_writable();
                    }
                    guard.armed = false;
                    (
                        self.build_status(&st, true),
                        self.build_status(&st, is_local),
                    )
                };
                hub.broadcast_update_status(&local_status);
                Ok(conn_status)
            }
            Err(e) => {
                let msg = format!("{e:#}");
                let (local_status, conn_status) = {
                    let mut st = lock(&self.state);
                    if st.phase == UpdatePhase::Checking {
                        st.phase = UpdatePhase::Error;
                        st.error = Some(msg);
                    }
                    guard.armed = false;
                    (
                        self.build_status(&st, true),
                        self.build_status(&st, is_local),
                    )
                };
                hub.broadcast_update_status(&local_status);
                Ok(conn_status)
            }
        }
    }

    /// Returns a paginated GitHub release list.
    pub async fn list_releases(
        &self,
        hub: &Arc<Hub>,
        cwd: &str,
        page: Option<u32>,
        per_page: Option<u32>,
        include_prerelease: Option<bool>,
    ) -> Result<ReleaseListPage, ApiError> {
        let cfg = crate::ops::load_config(hub, cwd).await?;
        let include_pre = resolve_include_prerelease(include_prerelease, cfg.update.prerelease);
        let base = self.api_base();
        let kind = self.layout.as_ref().map(|l| l.kind);
        github::list_releases(
            &base,
            &cfg.proxy,
            page,
            per_page,
            include_pre,
            ref_proto::APP_VERSION,
            ref_proto::RELEASE_TARGET,
            kind,
        )
        .await
        .map_err(|e| format!("{e:#}").into())
    }

    /// Fetches full release metadata and release notes for `tag`, or when `tag` is omitted,
    /// the currently installed version if published (otherwise the latest release).
    pub async fn release_notes(
        &self,
        hub: &Arc<Hub>,
        cwd: &str,
        tag: Option<&str>,
        include_prerelease: Option<bool>,
    ) -> Result<ReleaseSummary, ApiError> {
        let cfg = crate::ops::load_config(hub, cwd).await?;
        let base = self.api_base();
        let kind = self.layout.as_ref().map(|l| l.kind);
        let explicit = tag.map(str::trim).filter(|s| !s.is_empty());

        let release = if let Some(explicit_tag) = explicit {
            github::fetch_release_by_tag(&base, &cfg.proxy, explicit_tag)
                .await
                .map_err(|e| format!("{e:#}"))?
        } else if let Some(current) =
            github::fetch_release_by_tag_opt(&base, &cfg.proxy, ref_proto::APP_VERSION)
                .await
                .map_err(|e| format!("{e:#}"))?
        {
            current
        } else {
            let include_pre = resolve_include_prerelease(include_prerelease, cfg.update.prerelease);
            let (latest, _) = github::check_latest_release(
                &base,
                &cfg.proxy,
                self.state_dir.as_deref(),
                false,
                include_pre,
                ref_proto::now_ms(),
            )
            .await
            .map_err(|e| format!("{e:#}"))?;
            latest.ok_or_else(|| ApiError::from("No release found on GitHub."))?
        };

        Ok(github::to_summary(
            release,
            ref_proto::APP_VERSION,
            ref_proto::RELEASE_TARGET,
            kind,
        ))
    }

    /// Starts downloading, verifying, extracting, and applying an update in a single-flight task.
    pub async fn apply_update(
        &self,
        hub: &Arc<Hub>,
        cwd: &str,
        tag: Option<String>,
        include_prerelease: Option<bool>,
    ) -> Result<UpdateStatusInfo, ApiError> {
        // Single-flight guard: return current status if an update is already in progress.
        {
            let st = lock(&self.state);
            if Self::is_busy_phase(st.phase) {
                return Ok(self.build_status(&st, true));
            }
        }

        if self.is_mock {
            return Err("Auto-update is disabled in mock mode.".into());
        }
        let Some(target) = ref_proto::RELEASE_TARGET else {
            return Err("Auto-update is only supported in official release builds.".into());
        };
        if !ref_proto::is_release_build() {
            return Err("Auto-update is only supported in official release builds.".into());
        }
        let Some(layout) = self.layout.clone() else {
            return Err("Cannot detect installation layout for auto-update.".into());
        };
        let writable = install::probe_writable(&layout.install_dir).is_ok();
        self.set_cached_writable(writable);
        if !writable {
            return Err(format!(
                "Installation directory {} is not writable.",
                layout.install_dir.display()
            )
            .into());
        }

        let cfg = crate::ops::load_config(hub, cwd).await?;
        let include_pre = resolve_include_prerelease(include_prerelease, cfg.update.prerelease);
        let base = self.api_base();

        let explicit_tag = tag.as_deref().is_some_and(|t| !t.trim().is_empty());
        let release = if let Some(ref explicit) = tag
            && !explicit.trim().is_empty()
        {
            github::fetch_release_by_tag(&base, &cfg.proxy, explicit.trim())
                .await
                .map_err(|e| format!("{e:#}"))?
        } else {
            let cached = lock(&self.state).latest_release.clone();
            match cached {
                Some(r) => r,
                None => {
                    let (rel, checked_at) = github::check_latest_release(
                        &base,
                        &cfg.proxy,
                        self.state_dir.as_deref(),
                        true,
                        include_pre,
                        ref_proto::now_ms(),
                    )
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                    let mut st = lock(&self.state);
                    st.latest_release = rel.clone();
                    st.checked_at = Some(checked_at);
                    rel.ok_or_else(|| ApiError::from("No release found on GitHub."))?
                }
            }
        };

        let has_assets = install::release_has_matching_assets(
            &release.assets,
            layout.kind,
            &release.tag_name,
            target,
        );
        let (eligible, reason) = install::evaluate_eligibility(&install::EligibilityInput {
            current_version: ref_proto::APP_VERSION,
            target_tag: Some(&release.tag_name),
            explicit_tag,
            is_release_build: ref_proto::is_release_build(),
            is_mock: self.is_mock,
            is_local: true,
            layout: Some(&layout),
            writable,
            has_matching_assets: has_assets,
        });
        if !eligible {
            return Err(reason
                .unwrap_or_else(|| "Update is not eligible.".into())
                .into());
        }

        let archive_name = layout.expected_archive_name(&release.tag_name, target);
        let total_hint = release
            .assets
            .iter()
            .find(|a| a.name == archive_name)
            .and_then(|a| (a.size > 0).then_some(a.size));

        let state_dir = self
            .state_dir
            .clone()
            .or_else(|| ref_proto::state_dir().ok())
            .ok_or_else(|| ApiError::from("Cannot locate ref state directory."))?;

        // Transition atomically to Downloading (re-checking single-flight under lock).
        let initial_status = {
            let mut st = lock(&self.state);
            if Self::is_busy_phase(st.phase) {
                return Ok(self.build_status(&st, true));
            }
            st.phase = UpdatePhase::Downloading;
            st.downloaded_bytes = 0;
            st.total_bytes = total_hint;
            st.error = None;
            self.build_status(&st, true)
        };
        hub.broadcast_update_status(&initial_status);

        let hub_clone = hub.clone();
        let proxy = cfg.proxy.clone();
        tokio::spawn(async move {
            if let Err(e) =
                run_apply_pipeline(&hub_clone, &release, &layout, target, &proxy, &state_dir).await
            {
                let msg = format!("{e:#}");
                tracing::error!("update failed: {msg}");
                let status = {
                    let mut st = lock(&hub_clone.update.state);
                    st.phase = UpdatePhase::Error;
                    st.error = Some(msg.clone());
                    hub_clone.update.build_status(&st, true)
                };
                hub_clone.broadcast_update_status(&status);
                hub_clone.toast(ToastLevel::Error, format!("Update failed: {msg}"));
            }
        });

        Ok(initial_status)
    }
}

/// Spawns the background startup update check task for a non-mock server.
pub fn spawn_startup_check(hub: Arc<Hub>) {
    if hub.update.is_mock {
        return;
    }
    tokio::spawn(async move {
        let cwd = hub
            .opts
            .server_cwd
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let cfg = tokio::task::spawn_blocking({
            let hub_cfg = hub.clone();
            move || hub_cfg.load_config(&cwd)
        })
        .await
        .ok();
        if let Some(cfg) = cfg {
            hub.update.startup_check(&hub, &cfg).await;
        }
    });
}

async fn run_apply_pipeline(
    hub: &Arc<Hub>,
    release: &github::GithubRelease,
    layout: &install::InstallLayout,
    target: &str,
    proxy: &ref_config::ProxyConfig,
    state_dir: &std::path::Path,
) -> anyhow::Result<()> {
    let archive_name = layout.expected_archive_name(&release.tag_name, target);
    let expected_folder = format!(
        "{}-{}-{target}",
        layout.kind.asset_prefix(),
        release.tag_name
    );

    // 1. Download archive + SHA256SUMS.
    let (archive_path, expected_sha) =
        apply::download_and_verify(release, layout, target, proxy, |done, total| {
            let status = {
                let mut st = lock(&hub.update.state);
                st.downloaded_bytes = done;
                st.total_bytes = total;
                hub.update.build_status(&st, true)
            };
            hub.broadcast_update_status(&status);
        })
        .await?;

    // 2. Verify SHA-256.
    {
        let mut st = lock(&hub.update.state);
        st.phase = UpdatePhase::Verifying;
    }
    hub.broadcast_update_status(&hub.update.status_for(true));
    apply::verify_staged_archive(
        &archive_path,
        &release.tag_name,
        &archive_name,
        &expected_sha,
    )
    .await?;

    // 3. Extract safely with Zip-Slip validation.
    {
        let mut st = lock(&hub.update.state);
        st.phase = UpdatePhase::Extracting;
    }
    hub.broadcast_update_status(&hub.update.status_for(true));
    let ap = archive_path.clone();
    let macos_app_only = layout.macos_app_only;
    let staging_root = tokio::task::spawn_blocking(move || {
        apply::extract_archive(&ap, &expected_folder, macos_app_only)
    })
    .await
    .map_err(|e| anyhow::anyhow!("extraction task failed: {e}"))??;

    // 4. Build update plan and spawn detached updater helper.
    {
        let mut st = lock(&hub.update.state);
        st.phase = UpdatePhase::Applying;
    }
    hub.broadcast_update_status(&hub.update.status_for(true));

    let server_exe = std::env::current_exe()?;
    let server_cwd = hub
        .opts
        .server_cwd
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| layout.install_dir.clone());
    let from_version = ref_proto::APP_VERSION.to_string();
    let to_version = semver::normalize_version(&release.tag_name);

    let plan = apply::UpdatePlan {
        server_pid: std::process::id(),
        server_exe,
        server_args: hub.opts.server_args.clone(),
        server_cwd,
        clients: apply::collect_local_clients(hub, layout),
        install_dir: layout.install_dir.clone(),
        staging_root,
        backup_dir: layout.install_dir.join(apply::BACKUP_DIR_NAME),
        macos_app_only: layout.macos_app_only,
        state_dir: state_dir.to_path_buf(),
        from_version: from_version.clone(),
        to_version: to_version.clone(),
    };

    // Suspend live sessions to update-resume.json before spawning updater & exiting.
    let suspended = resume::suspend_live_sessions(hub, state_dir, &from_version, &to_version)?;

    // Spawn the detached temp updater binary. On failure, restore queues and remove resume file.
    if let Err(e) = apply::spawn_updater_process(&plan) {
        let _ = std::fs::remove_file(resume::resume_path(state_dir));
        resume::restore_suspended_queues(hub, suspended.sessions);
        return Err(e);
    }
    // Broadcast UpdateApplying to every connected client and give WS frames time to flush.
    hub.broadcast_update_applying(from_version, to_version, true);
    tokio::time::sleep(APPLY_FLUSH_GRACE).await;

    // Trigger graceful server shutdown (`ops::shutdown_all`).
    hub.shutdown.cancel();
    Ok(())
}

/// Tailors a precomputed local `UpdateStatusInfo` for a specific connection's locality.
pub fn status_for_connection(base: &UpdateStatusInfo, is_local: bool) -> UpdateStatusInfo {
    if is_local {
        return base.clone();
    }
    let mut s = base.clone();
    s.can_apply_update = false;
    if base.has_update && base.can_apply_update {
        s.cannot_apply_reason = Some("Remote connection".into());
    }
    s
}

/// Default pre-release inclusion for release browsing: `true` when `current_version` is a
/// non-`-dev` pre-release (e.g. `0.2.7-rc.7`), otherwise `cfg_prerelease`.
pub(crate) fn default_include_prerelease(current_version: &str, cfg_prerelease: bool) -> bool {
    let pre = current_version
        .trim()
        .split_once('-')
        .and_then(|(_, rest)| rest.split('+').next());
    let is_dev = pre.is_some_and(|p| {
        p.eq_ignore_ascii_case("dev")
            || p.get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("dev."))
    });
    if is_dev {
        return cfg_prerelease;
    }
    semver::SemVer::parse(current_version).is_some_and(|v| v.is_prerelease()) || cfg_prerelease
}

fn resolve_include_prerelease(override_flag: Option<bool>, cfg_prerelease: bool) -> bool {
    override_flag
        .unwrap_or_else(|| default_include_prerelease(ref_proto::APP_VERSION, cfg_prerelease))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_include_prerelease_follows_current_channel() {
        assert!(default_include_prerelease("0.2.7-rc.7", false));
        assert!(default_include_prerelease("0.2.7-beta.1", false));
        assert!(!default_include_prerelease("0.2.7-dev", false));
        assert!(default_include_prerelease("0.2.7-dev", true));
        assert!(!default_include_prerelease("0.2.7-dev.1+abc", false));
        assert!(!default_include_prerelease("0.2.7", false));
        assert!(default_include_prerelease("0.2.7", true));
        assert!(!default_include_prerelease("not-semver", false));
        assert!(default_include_prerelease("not-semver", true));
    }

    #[tokio::test]
    async fn list_releases_none_honors_config_prerelease_default() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio_util::sync::CancellationToken;

        let releases_json = serde_json::to_string(&vec![
            github::GithubRelease {
                tag_name: "v99.2.7-rc.8".into(),
                name: Some("v99.2.7-rc.8".into()),
                body: Some("RC notes".into()),
                published_at: Some("2026-04-01T00:00:00Z".into()),
                html_url: "https://github.com/GDNDZZK/ref/releases/tag/v99.2.7-rc.8".into(),
                draft: false,
                prerelease: true,
                assets: Vec::new(),
            },
            github::GithubRelease {
                tag_name: "v99.2.6".into(),
                name: Some("v99.2.6".into()),
                body: Some("Stable notes".into()),
                published_at: Some("2026-03-01T00:00:00Z".into()),
                html_url: "https://github.com/GDNDZZK/ref/releases/tag/v99.2.6".into(),
                draft: false,
                prerelease: false,
                assets: Vec::new(),
            },
        ])
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let server_stop = stop.clone();
        let body = Arc::new(releases_json);
        let server = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    r = listener.accept() => r,
                    _ = server_stop.cancelled() => break,
                };
                let Ok((mut stream, _)) = accepted else {
                    break;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "ref-update-list-prerelease-{}",
            crate::util::random_hex(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().to_string();
        let make_hub = |prerelease: bool| {
            let cfg = Config {
                proxy: ref_config::ProxyConfig::Direct,
                update: ref_config::UpdateConfig {
                    prerelease,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut opts = crate::HubOptions::new(dir.join(format!("data-{prerelease}")));
            opts.home = None;
            opts.state_dir = Some(dir.join(format!("state-{prerelease}")));
            opts.config_loader = Arc::new(move |_| cfg.clone());
            let hub = Hub::new(opts);
            hub.update.set_api_base(format!("http://{addr}"));
            hub
        };

        let hub_pre = make_hub(true);
        let page_pre = hub_pre
            .update
            .list_releases(&hub_pre, &cwd, Some(1), Some(10), None)
            .await
            .unwrap();
        assert!(page_pre.include_prerelease);
        let tags_pre: Vec<&str> = page_pre.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(tags_pre, vec!["v99.2.7-rc.8", "v99.2.6"]);

        // Explicit `Some(false)` overrides `cfg.update.prerelease = true`.
        let page_override_false = hub_pre
            .update
            .list_releases(&hub_pre, &cwd, Some(1), Some(10), Some(false))
            .await
            .unwrap();
        assert!(!page_override_false.include_prerelease);
        let tags_override_false: Vec<&str> = page_override_false
            .releases
            .iter()
            .map(|r| r.tag.as_str())
            .collect();
        assert_eq!(tags_override_false, vec!["v99.2.6"]);

        let hub_stable = make_hub(false);
        let expected_default = default_include_prerelease(ref_proto::APP_VERSION, false);
        let page_stable = hub_stable
            .update
            .list_releases(&hub_stable, &cwd, Some(1), Some(10), None)
            .await
            .unwrap();
        assert_eq!(page_stable.include_prerelease, expected_default);
        if !expected_default {
            let tags_stable: Vec<&str> = page_stable
                .releases
                .iter()
                .map(|r| r.tag.as_str())
                .collect();
            assert_eq!(tags_stable, vec!["v99.2.6"]);
        }

        // Explicit `Some(true)` overrides `cfg.update.prerelease = false`.
        let page_override_true = hub_stable
            .update
            .list_releases(&hub_stable, &cwd, Some(1), Some(10), Some(true))
            .await
            .unwrap();
        assert!(page_override_true.include_prerelease);
        let tags_override_true: Vec<&str> = page_override_true
            .releases
            .iter()
            .map(|r| r.tag.as_str())
            .collect();
        assert_eq!(tags_override_true, vec!["v99.2.7-rc.8", "v99.2.6"]);

        stop.cancel();
        let _ = server.await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
