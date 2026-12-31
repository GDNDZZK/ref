//! Built-in update engine: version comparison, GitHub release checker, paginated catalog,
//! silent session suspend/resume, and multi-frontend auto-updater (`--apply-update`).

pub mod apply;
pub mod github;
pub mod install;
#[cfg(windows)]
mod managed;
pub mod resume;
pub mod semver;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ref_config::{Config, UpdateCheckMode};
use ref_proto::{
    Part, ReleaseListPage, ReleaseSummary, ToastLevel, ToolState, UpdatePhase, UpdateStatusInfo,
};
use tokio::sync::{OwnedRwLockWriteGuard, RwLock};

use crate::api::ApiError;
use crate::hub::Hub;
use crate::util::lock;

pub use apply::{cleanup_stale_artifacts, run_apply_update};
#[cfg(windows)]
pub use managed::run_managed;
#[cfg(windows)]
pub(crate) use managed::{ParentPrivacy, check_private, parent_privacy, user_dacl};
pub use resume::restore_after_update;

#[cfg(all(test, windows, ref_setup_fixture))]
fn fixture_owner(app: &std::path::Path) -> ref_win_install::Identity {
    use ref_win_install::{Scope, classify, txn};

    let Scope::Managed(owner) = classify(app, install::windows_target()) else {
        panic!("expected installed fixture");
    };
    assert_eq!(txn::current_version(&owner).unwrap(), "0.0.1");
    owner
}

/// Pause after broadcasting `ServerFrame::UpdateApplying` so WebSocket frames flush before exit.
const APPLY_FLUSH_GRACE: Duration = Duration::from_millis(200);

const WRITABLE_UNKNOWN: u8 = 0;
const WRITABLE_FALSE: u8 = 1;
const WRITABLE_TRUE: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestoreNotice {
    Missed, // No owner inspected the handoff.
    Before, // Inspection failed before issuing any mutation.
}

#[derive(Debug, Clone, Default)]
struct UpdateState {
    latest_release: Option<github::GithubRelease>,
    checked_at: Option<i64>,
    phase: UpdatePhase,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    error: Option<String>,
    just_updated_from: Option<String>,
    restoring: bool,
    restore_id: Option<Arc<()>>,
    restore_notice: Option<RestoreNotice>,
    restore_epoch: Arc<()>,
    restore_tail: std::sync::Weak<()>,
}

/// Combined outcome of [`UpdateManager::check_update`], pairing the status snapshot with an
/// optional lightweight release catalog built from the fetched/cached `index.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckUpdateOutcome {
    pub status: UpdateStatusInfo,
    pub catalog: Option<ReleaseListPage>,
}

const HANDOFF_BUSY: &str = "Session handoff is busy. Please retry.";

/// Shared by session edits; handoff must own all queues before draining any.
pub(crate) type SessionEdit = tokio::sync::OwnedRwLockReadGuard<()>;

/// Coordinates update checks, release catalog queries, and single-flight binary updates.
pub struct UpdateManager {
    state: Mutex<UpdateState>,
    is_mock: bool,
    state_dir: Option<PathBuf>,
    layout: Option<install::InstallLayout>,
    #[cfg(windows)]
    scope: install::CheckedScope,
    api_base: Mutex<Option<String>>,
    writable_cache: AtomicU8,
    meta_cache: github::MetaCache,
    status_tx: tokio::sync::watch::Sender<UpdateStatusInfo>,
    pending_update_tool: Mutex<Option<resume::PendingUpdateTool>>,
    edits: Arc<RwLock<()>>,
    departing: AtomicBool,
    quarantined: AtomicBool,
    recovery: Mutex<Option<Arc<resume::Recovery>>>,
    #[cfg(test)]
    claim_step: Arc<resume::Breakpoint>,
}

impl UpdateManager {
    pub fn new(is_mock: bool, state_dir: Option<PathBuf>) -> Self {
        #[cfg(windows)]
        let scope = if is_mock {
            Ok(None)
        } else {
            install::detect_scope()
        };
        let layout = if is_mock {
            None
        } else {
            install::detect_install_layout()
        };
        let (status_tx, _) = tokio::sync::watch::channel(UpdateStatusInfo {
            current_version: ref_proto::APP_VERSION.to_string(),
            is_release_build: ref_proto::is_release_build(),
            release_target: ref_proto::RELEASE_TARGET.map(str::to_string),
            latest_version: None,
            latest_tag: None,
            latest_url: None,
            latest_prerelease: false,
            has_update: false,
            can_apply_update: false,
            cannot_apply_reason: None,
            phase: UpdatePhase::Idle,
            downloaded_bytes: 0,
            total_bytes: None,
            error: None,
            checked_at: None,
            just_updated_from: None,
        });
        let mgr = Self {
            state: Mutex::new(UpdateState {
                #[cfg(windows)]
                restoring: matches!(&scope, Ok(Some(_))),
                ..Default::default()
            }),
            is_mock,
            state_dir,
            layout,
            #[cfg(windows)]
            scope,
            api_base: Mutex::new(None),
            writable_cache: AtomicU8::new(WRITABLE_UNKNOWN),
            meta_cache: github::MetaCache::new(),
            status_tx,
            pending_update_tool: Mutex::new(None),
            edits: Arc::new(RwLock::new(())),
            departing: AtomicBool::new(false),
            quarantined: AtomicBool::new(false),
            recovery: Mutex::new(None),
            #[cfg(test)]
            claim_step: Arc::default(),
        };
        mgr.notify_status(&mgr.status_for(true));
        mgr
    }

    pub(crate) fn session_edit(&self) -> Result<SessionEdit, String> {
        let edit = self
            .edits
            .clone()
            .try_read_owned()
            .map_err(|_| HANDOFF_BUSY)?;
        // The updater may own the queues even after releasing the write guard.
        if self.departing.load(Ordering::Acquire) || self.quarantined.load(Ordering::Acquire) {
            return Err(HANDOFF_BUSY.into());
        }
        let state = lock(&self.state);
        if state.restoring && state.restore_id.is_none() {
            return Err(HANDOFF_BUSY.into());
        }
        Ok(edit)
    }

    fn begin_handoff(&self) -> Result<OwnedRwLockWriteGuard<()>, String> {
        let edit = self
            .edits
            .clone()
            .try_write_owned()
            .map_err(|_| HANDOFF_BUSY)?;
        if self.departing.load(Ordering::Acquire) || self.quarantined.load(Ordering::Acquire) {
            return Err(HANDOFF_BUSY.into());
        }
        Ok(edit)
    }

    /// Shutdown alone waits for in-flight edits or handoff, even after grant.
    pub(crate) async fn settle_edits(&self) -> OwnedRwLockWriteGuard<()> {
        self.edits.clone().write_owned().await
    }

    pub(crate) fn notify_status(&self, status: &UpdateStatusInfo) {
        self.status_tx.send_replace(status.clone());
    }

    pub fn subscribe_status(&self) -> tokio::sync::watch::Receiver<UpdateStatusInfo> {
        self.status_tx.subscribe()
    }

    pub fn is_busy(&self) -> bool {
        let state = lock(&self.state);
        self.restore_blocked(&state) || Self::is_busy_phase(state.phase)
    }

    fn restore_blocked(&self, state: &UpdateState) -> bool {
        state.restoring
            || state.restore_notice == Some(RestoreNotice::Missed)
            || self.quarantined.load(Ordering::Acquire)
    }

    pub(crate) fn last_open_allowed(&self) -> bool {
        let state = lock(&self.state);
        !self.departing.load(Ordering::Acquire)
            && !self.quarantined.load(Ordering::Acquire)
            && !state.restoring
            && state.restore_id.is_none()
            && state.restore_notice.is_none()
    }

    pub fn set_pending_update_tool(&self, tool: resume::PendingUpdateTool) {
        *lock(&self.pending_update_tool) = Some(tool);
    }

    pub fn take_pending_update_tool(&self) -> Option<resume::PendingUpdateTool> {
        lock(&self.pending_update_tool).take()
    }

    pub fn clear_pending_update_tool(&self) {
        *lock(&self.pending_update_tool) = None;
    }

    pub fn is_deferred_update_tool(
        &self,
        session_id: &str,
        msg_id: &str,
        part_index: usize,
    ) -> bool {
        lock(&self.pending_update_tool).as_ref().is_some_and(|pt| {
            pt.session_id == session_id && pt.message_id == msg_id && pt.part_index == part_index
        })
    }

    pub fn deferred_update_tool_for(&self, session_id: &str) -> Option<(String, usize)> {
        lock(&self.pending_update_tool)
            .as_ref()
            .filter(|pt| pt.session_id == session_id)
            .map(|pt| (pt.message_id.clone(), pt.part_index))
    }

    fn api_base(&self) -> String {
        let override_base = lock(&self.api_base).clone();
        github::api_base_url(override_base.as_deref())
    }

    #[cfg(test)]
    pub(crate) fn set_api_base(&self, base: impl Into<String>) {
        *lock(&self.api_base) = Some(base.into());
        self.meta_cache.invalidate();
    }

    #[cfg(windows)]
    fn checked_scope(&self) -> install::CheckedScope {
        if self.is_mock {
            return Ok(None);
        }
        let cached = self.scope.as_ref().map_err(Clone::clone)?;
        let fresh = install::detect_scope()?;
        if cached == &fresh {
            Ok(fresh)
        } else {
            Err("Installation identity changed; restart and check .ref-setup".into())
        }
    }

    #[cfg(windows)]
    fn update_scope(&self) -> install::CheckedScope {
        let scope = self.checked_scope()?;
        if let Some(owner) = &scope {
            ref_win_install::txn::update_allowed(owner).map_err(|e| e.to_string())?;
            let state = self
                .state_dir
                .as_deref()
                .ok_or("Cannot locate the update state directory")?;
            resume::ensure_no_pending(state, owner).map_err(|e| format!("{e:#}"))?;
        }
        Ok(scope)
    }

    fn probe_layout(&self, layout: &install::InstallLayout) -> bool {
        #[cfg(windows)]
        match self.update_scope() {
            Err(_) => return false,
            Ok(Some(owner)) => return install::managed_writable(&owner.app),
            Ok(None) => {
                if apply::portable_root(&layout.install_dir).is_err()
                    || ref_win_install::check_portable_slot(
                        &layout.install_dir.join(apply::STAGING_DIR_NAME),
                    )
                    .is_err()
                {
                    return false;
                }
            }
        }
        install::probe_writable(&layout.install_dir).is_ok()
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

    /// Clears `just_updated_from`, broadcasts updated status, and returns the status for this
    /// connection.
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
                    let norm = semver::normalize_version(&rel.tag);
                    let newer = semver::is_newer(&rel.tag, &current_version);
                    let has_assets = match (ref_proto::RELEASE_TARGET, &self.layout) {
                        (Some(t), Some(layout)) => install::release_has_matching_assets(
                            &rel.assets,
                            layout.kind,
                            &rel.tag,
                            t,
                        ),
                        _ => false,
                    };
                    (
                        Some(norm),
                        Some(rel.tag.clone()),
                        Some(rel.html_url.clone()),
                        rel.prerelease,
                        newer,
                        has_assets,
                    )
                }
                None => (None, None, None, false, false, false),
            };

        let quarantined = self.quarantined.load(Ordering::Acquire);
        let blocked = if quarantined || st.restore_notice == Some(RestoreNotice::Missed) {
            Some(resume::SLOT_ERROR.to_owned())
        } else if st.restoring {
            Some("Waiting for update restart feedback".to_owned())
        } else {
            None
        };
        #[cfg(windows)]
        let blocked = blocked.or_else(|| {
            if Self::is_busy_phase(st.phase) {
                Some("Update already in progress".to_owned())
            } else if self.is_mock {
                None
            } else {
                match (
                    self.update_scope(),
                    &st.latest_release,
                    ref_proto::RELEASE_TARGET,
                ) {
                    (Err(e), _, _) => Some(e),
                    (Ok(Some(owner)), Some(release), Some(target)) if has_update => {
                        install::managed_eligible(&owner, release, target).err()
                    }
                    _ => None,
                }
            }
        });
        let should_probe_writable = has_update && is_release_build && !self.is_mock && has_assets;
        let should_probe_writable = should_probe_writable && blocked.is_none();
        let writable = if !should_probe_writable {
            false
        } else if Self::is_busy_phase(st.phase) {
            self.cached_writable().unwrap_or(true)
        } else if let Some(cached) = self.cached_writable() {
            cached
        } else {
            let ok = self.layout.as_ref().is_some_and(|l| self.probe_layout(l));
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
        let (can_apply_update, cannot_apply_reason) = {
            match blocked {
                Some(reason) => (false, Some(reason)),
                None => (can_apply_update, cannot_apply_reason),
            }
        };

        // A missed restore must survive late check results, not overwrite
        // another task's phase, progress or real error in the shared state.
        let notice = st.phase == UpdatePhase::Idle && (quarantined || st.restore_notice.is_some());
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
            phase: if notice { UpdatePhase::Error } else { st.phase },
            downloaded_bytes: st.downloaded_bytes,
            total_bytes: st.total_bytes,
            error: st
                .error
                .clone()
                .or_else(|| notice.then(|| resume::SLOT_ERROR.to_owned())),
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

    /// Startup background check (called once on non-mock server startup when
    /// `update.check == Startup`). If `cfg.update.auto_download` is enabled and eligible,
    /// pre-downloads and verifies in background without applying until the user confirms.
    pub async fn startup_check(&self, hub: &Arc<Hub>, cfg: &Config) {
        if self.is_mock || cfg.update.check != UpdateCheckMode::Startup || self.is_busy() {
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
            Some(&self.meta_cache),
        )
        .await;
        match res {
            Ok(checked) => {
                let release = checked.latest;
                let checked_at = checked.checked_at;
                let status = {
                    let mut st = lock(&self.state);
                    if self.restore_blocked(&st) {
                        return;
                    }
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
                    && (!cfg!(windows)
                        || (status.phase != UpdatePhase::Error && status.error.is_none()))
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
            let blocked = cfg!(windows) && (st.phase == UpdatePhase::Error || st.error.is_some());
            if self.restore_blocked(&st)
                || st.restore_notice.is_some()
                || Self::is_busy_phase(st.phase)
                || blocked
            {
                return;
            }
            st.phase = UpdatePhase::Downloading;
            st.downloaded_bytes = 0;
            st.total_bytes = None;
            st.error = None;
        }
        let status = self.status_for(true);
        hub.broadcast_update_status(&status);

        #[cfg(windows)]
        let managed = match self.checked_scope() {
            Ok(Some(_)) => Some(managed::managed_stage(hub, release, layout, proxy, true).await),
            Ok(None) => None,
            Err(e) => Some(Err(anyhow::Error::msg(e))),
        };
        #[cfg(windows)]
        if let Some(result) = managed {
            {
                let mut st = lock(&self.state);
                st.downloaded_bytes = 0;
                st.total_bytes = None;
                st.phase = UpdatePhase::Idle;
                if let Err(e) = result {
                    tracing::warn!("managed update pre-download failed: {e:#}");
                    if !e.is::<managed::CleanDownloadFailure>() {
                        st.phase = UpdatePhase::Error;
                        st.error = Some(format!("{e:#}"));
                    }
                }
            }
            hub.broadcast_update_status(&self.status_for(true));
            return;
        }

        let archive_name = layout.expected_archive_name(&release.tag, target);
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

        if let Err(e) =
            apply::verify_staged_archive(&archive_path, &release.tag, &archive_name, &expected_sha)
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
    ) -> Result<CheckUpdateOutcome, ApiError> {
        let cfg = crate::ops::load_config(hub, cwd).await?;
        let include_pre = resolve_include_prerelease(include_prerelease, cfg.update.prerelease);

        let busy = {
            let mut st = lock(&self.state);
            if self.restore_blocked(&st) || Self::is_busy_phase(st.phase) {
                true
            } else {
                st.phase = UpdatePhase::Checking;
                st.error = None;
                false
            }
        };
        if busy {
            return Ok(CheckUpdateOutcome {
                status: self.status_for(is_local),
                catalog: None,
            });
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

        if force {
            self.meta_cache.invalidate();
        }
        let base = self.api_base();
        let res = github::check_latest_release(
            &base,
            &cfg.proxy,
            self.state_dir.as_deref(),
            force,
            include_pre,
            ref_proto::now_ms(),
            Some(&self.meta_cache),
        )
        .await;

        match res {
            Ok(checked) => {
                let (local_status, conn_status) = {
                    let mut st = lock(&self.state);
                    st.latest_release = checked.latest;
                    st.checked_at = Some(checked.checked_at);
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
                let catalog = checked.index.as_ref().map(|idx| {
                    github::build_release_catalog(idx, include_pre, ref_proto::APP_VERSION)
                });
                Ok(CheckUpdateOutcome {
                    status: conn_status,
                    catalog,
                })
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
                Ok(CheckUpdateOutcome {
                    status: conn_status,
                    catalog: None,
                })
            }
        }
    }

    /// Returns a paginated GitHub release list, or the full lightweight catalog when
    /// `summary_only` is `true`.
    pub async fn list_releases(
        &self,
        hub: &Arc<Hub>,
        cwd: &str,
        page: Option<u32>,
        per_page: Option<u32>,
        include_prerelease: Option<bool>,
        summary_only: bool,
    ) -> Result<ReleaseListPage, ApiError> {
        let cfg = crate::ops::load_config(hub, cwd).await?;
        let include_pre = resolve_include_prerelease(include_prerelease, cfg.update.prerelease);
        let base = self.api_base();
        if summary_only {
            let catalog = github::list_release_catalog(
                &base,
                &cfg.proxy,
                self.state_dir.as_deref(),
                include_pre,
                ref_proto::APP_VERSION,
                Some(&self.meta_cache),
            )
            .await
            .map_err(|e| format!("{e:#}"))?;
            if let Some(index) = catalog.index.as_ref() {
                self.sync_status_from_catalog(hub, &cfg, &base, index).await;
            }
            return Ok(catalog.page);
        }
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
            Some(&self.meta_cache),
        )
        .await
        .map_err(|e| format!("{e:#}").into())
    }

    fn needs_catalog_sync(st: &UpdateState, expected_tag: &str) -> bool {
        if Self::is_busy_phase(st.phase) || st.phase == UpdatePhase::Checking {
            return false;
        }
        let baseline = st
            .latest_release
            .as_ref()
            .map(|r| r.tag.as_str())
            .filter(|tag| semver::is_newer(tag, ref_proto::APP_VERSION))
            .unwrap_or(ref_proto::APP_VERSION);
        semver::is_newer(expected_tag, baseline)
    }

    /// Reconciles `UpdateManager` status when a fresh `index.json` catalog reveals a newer
    /// release on the server's default update channel, and broadcasts the update to clients.
    async fn sync_status_from_catalog(
        &self,
        hub: &Hub,
        cfg: &Config,
        base: &str,
        index: &github::ReleaseIndex,
    ) {
        let default_pre = default_include_prerelease(ref_proto::APP_VERSION, cfg.update.prerelease);
        let Some(expected_tag) = github::latest_tag_for_channel(index, default_pre) else {
            return;
        };
        {
            let st = lock(&self.state);
            if self.restore_blocked(&st) || !Self::needs_catalog_sync(&st, expected_tag) {
                return;
            }
        }

        let now_ms = ref_proto::now_ms();
        let release = match github::resolve_latest_from_index(
            base,
            &cfg.proxy,
            self.state_dir.as_deref(),
            index,
            default_pre,
            now_ms,
            Some(&self.meta_cache),
        )
        .await
        {
            Ok(Some(rel)) => rel,
            Ok(None) => {
                tracing::debug!(
                    "catalog latest-release sync: metadata for {expected_tag} not found"
                );
                return;
            }
            Err(e) => {
                tracing::debug!("failed to sync latest release from catalog: {e:#}");
                return;
            }
        };

        let local_status = {
            let mut st = lock(&self.state);
            if self.restore_blocked(&st) || !Self::needs_catalog_sync(&st, &release.tag) {
                return;
            }
            st.latest_release = Some(release);
            st.checked_at = Some(now_ms);
            if st.phase == UpdatePhase::Idle {
                self.clear_cached_writable();
            }
            self.build_status(&st, true)
        };
        hub.broadcast_update_status(&local_status);
    }

    /// Fetches full release metadata and release notes for a specific `tag`.
    pub async fn get_release_notes(
        &self,
        hub: &Arc<Hub>,
        cwd: &str,
        tag: &str,
    ) -> Result<ReleaseSummary, ApiError> {
        let cfg = crate::ops::load_config(hub, cwd).await?;
        let base = self.api_base();
        let kind = self.layout.as_ref().map(|l| l.kind);
        github::get_release_summary(
            &base,
            &cfg.proxy,
            tag,
            ref_proto::APP_VERSION,
            ref_proto::RELEASE_TARGET,
            kind,
            Some(&self.meta_cache),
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
            github::fetch_release_by_tag(&base, &cfg.proxy, explicit_tag, Some(&self.meta_cache))
                .await
                .map_err(|e| format!("{e:#}"))?
        } else if let Some(current) = github::fetch_release_by_tag_opt(
            &base,
            &cfg.proxy,
            ref_proto::APP_VERSION,
            Some(&self.meta_cache),
        )
        .await
        .map_err(|e| format!("{e:#}"))?
        {
            current
        } else {
            let include_pre = resolve_include_prerelease(include_prerelease, cfg.update.prerelease);
            let checked = github::check_latest_release(
                &base,
                &cfg.proxy,
                self.state_dir.as_deref(),
                false,
                include_pre,
                ref_proto::now_ms(),
                Some(&self.meta_cache),
            )
            .await
            .map_err(|e| format!("{e:#}"))?;
            checked
                .latest
                .ok_or_else(|| ApiError::from("No release found on GitHub."))?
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
        caller_tool: Option<resume::PendingUpdateTool>,
    ) -> Result<UpdateStatusInfo, ApiError> {
        // Single-flight guard: return current status if an update is already in progress.
        {
            let st = lock(&self.state);
            if self.restore_blocked(&st) || Self::is_busy_phase(st.phase) {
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
        #[cfg(windows)]
        self.update_scope()?;
        let Some(layout) = self.layout.clone() else {
            return Err("Cannot detect installation layout for auto-update.".into());
        };
        let writable = self.probe_layout(&layout);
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
            self.meta_cache.invalidate();
            github::fetch_release_by_tag(&base, &cfg.proxy, explicit.trim(), Some(&self.meta_cache))
                .await
                .map_err(|e| format!("{e:#}"))?
        } else {
            let cached = lock(&self.state).latest_release.clone();
            match cached {
                Some(r) => r,
                None => {
                    self.meta_cache.invalidate();
                    let checked = github::check_latest_release(
                        &base,
                        &cfg.proxy,
                        self.state_dir.as_deref(),
                        true,
                        include_pre,
                        ref_proto::now_ms(),
                        Some(&self.meta_cache),
                    )
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                    let mut st = lock(&self.state);
                    st.latest_release = checked.latest.clone();
                    st.checked_at = Some(checked.checked_at);
                    checked
                        .latest
                        .ok_or_else(|| ApiError::from("No release found on GitHub."))?
                }
            }
        };

        #[cfg(windows)]
        if let Some(owner) = self.update_scope()? {
            install::managed_eligible(&owner, &release, target)?;
        }
        let has_assets = install::release_has_matching_assets(
            &release.assets,
            layout.kind,
            &release.tag,
            target,
        );
        let (eligible, reason) = install::evaluate_eligibility(&install::EligibilityInput {
            current_version: ref_proto::APP_VERSION,
            target_tag: Some(&release.tag),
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

        let archive_name = layout.expected_archive_name(&release.tag, target);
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

        let from_version = ref_proto::APP_VERSION.to_string();
        let to_version = semver::normalize_version(&release.tag);

        // Transition atomically to Downloading (re-checking single-flight under lock).
        let initial_status = {
            let mut st = lock(&self.state);
            if self.restore_blocked(&st) || Self::is_busy_phase(st.phase) {
                return Ok(self.build_status(&st, true));
            }
            st.phase = UpdatePhase::Downloading;
            st.downloaded_bytes = 0;
            st.total_bytes = total_hint;
            st.error = None;
            if let Some(mut tool) = caller_tool {
                tool.from_version = from_version;
                tool.to_version = to_version;
                self.set_pending_update_tool(tool);
            }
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
                #[cfg(windows)]
                if hub_clone.shutdown.is_cancelled()
                    && matches!(&hub_clone.update.scope, Ok(Some(_)))
                {
                    return;
                }
                fail_pending_update_tool(&hub_clone, &msg);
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

fn fail_pending_update_tool(hub: &Hub, msg: &str) {
    let Some(pending) = hub.update.take_pending_update_tool() else {
        return;
    };
    let Some(session) = hub.session(&pending.session_id) else {
        return;
    };
    let still_running = {
        let st = session.lock();
        st.find_message(&pending.message_id)
            .and_then(|mi| st.messages[mi].parts.get(pending.part_index))
            .is_some_and(|p| {
                matches!(
                    p,
                    Part::Tool {
                        state: ToolState::Running,
                        ..
                    }
                )
            })
    };
    if still_running {
        crate::engine::finish_tool(
            hub,
            &session,
            &pending.message_id,
            pending.part_index,
            ToolState::Error,
            ref_tools::ToolOutput::err(format!("Update failed: {msg}")),
        );
        crate::ops::persist(hub, &session);
    }
}

/// Spawns the background startup update check task for a non-mock server.
pub fn spawn_startup_check(hub: Arc<Hub>) {
    if hub.update.is_mock {
        return;
    }
    tokio::spawn(check_startup_config(hub));
}

async fn check_startup_config(hub: Arc<Hub>) {
    let cwd = hub
        .opts
        .server_cwd
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let guard = hub.config_files_lock.lock().await;
    let result = tokio::task::spawn_blocking({
        let hub_cfg = hub.clone();
        move || hub_cfg.try_load_config(&cwd)
    })
    .await;
    drop(guard);
    if let Ok(Ok(cfg)) = result {
        hub.update.startup_check(&hub, &cfg).await;
    }
}

async fn run_apply_pipeline(
    hub: &Arc<Hub>,
    release: &github::GithubRelease,
    layout: &install::InstallLayout,
    target: &str,
    proxy: &ref_config::ProxyConfig,
    state_dir: &std::path::Path,
) -> anyhow::Result<()> {
    #[cfg(windows)]
    if hub
        .update
        .checked_scope()
        .map_err(anyhow::Error::msg)?
        .is_some()
    {
        return managed::run_pipeline(hub, release, layout, proxy, state_dir).await;
    }

    let archive_name = layout.expected_archive_name(&release.tag, target);
    let expected_folder = format!("{}-{}-{target}", layout.kind.asset_prefix(), release.tag);

    // 1. Download archive.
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
    apply::verify_staged_archive(&archive_path, &release.tag, &archive_name, &expected_sha).await?;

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
    let to_version = semver::normalize_version(&release.tag);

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
    #[cfg(windows)]
    apply::validate_portable_plan(&plan)?;

    let pending_tool = {
        let mut guard = lock(&hub.update.pending_update_tool);
        if let Some(pt) = guard.as_mut() {
            pt.from_version = from_version.clone();
            pt.to_version = to_version.clone();
        }
        guard.clone()
    };

    const STOPPING: &str = "Server shutdown interrupted session handoff.";
    anyhow::ensure!(!hub.shutdown.is_cancelled(), STOPPING);
    let suspended =
        resume::suspend_for_apply(hub, state_dir, &from_version, &to_version, pending_tool)?;

    // Keep the slot and exclusive edit guard until the launch decision is final.
    let launch = if hub.shutdown.is_cancelled() {
        Err(STOPPING)
    } else {
        apply::spawn_updater_process(&plan).map_err(|_| "Could not start the updater.")
    };
    if let Err(reason) = launch {
        fail_pending_update_tool(hub, reason);
        if suspended.rollback().is_err() {
            anyhow::bail!("{reason} Handoff rollback incomplete. Verify state before retrying.");
        }
        anyhow::bail!("{reason}");
    }

    // A started helper owns the handoff even if clearing its pending marker fails.
    suspended.commit();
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

    #[tokio::test]
    async fn session_edits_exclude_handoff_until_departure() {
        use futures_util::poll;
        use std::task::Poll;

        let update = UpdateManager::new(true, None);
        let first = update.session_edit().unwrap();
        let second = update.session_edit().unwrap();
        assert!(update.begin_handoff().is_err());

        let mut settling = std::pin::pin!(update.settle_edits());
        assert!(poll!(&mut settling).is_pending());
        drop(first);
        assert!(poll!(&mut settling).is_pending());
        drop(second);
        let Poll::Ready(fence) = poll!(&mut settling) else {
            panic!("shutdown blocked after last edit");
        };
        assert!(update.session_edit().is_err());
        assert!(update.begin_handoff().is_err());
        drop(fence);

        let handoff = update.begin_handoff().unwrap();
        assert!(update.session_edit().is_err());
        assert!(update.begin_handoff().is_err());
        drop(handoff);
        assert!(update.session_edit().is_ok());

        let handoff = update.begin_handoff().unwrap();
        let mut shutdown = std::pin::pin!(update.settle_edits());
        assert!(poll!(&mut shutdown).is_pending());
        update.departing.store(true, Ordering::Release);
        drop(handoff);
        assert!(poll!(&mut shutdown).is_ready());
        assert!(update.session_edit().is_err());
        assert!(update.begin_handoff().is_err());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn startup_download_preserves_error() {
        let dir = std::env::temp_dir().join(crate::util::random_hex(16));
        let hub = make_test_hub(&dir, "https://example.invalid", false, "restart");
        let release = github::GithubRelease {
            tag: "v9.0.0".into(),
            name: None,
            body: None,
            published_at: None,
            html_url: String::new(),
            prerelease: false,
            assets: Vec::new(),
        };
        let layout = install::InstallLayout {
            kind: install::PackageKind::All,
            install_dir: dir.clone(),
            macos_app_only: false,
        };
        hub.update.set_post_update_error("restart failed".into());
        for restoring in [false, true] {
            lock(&hub.update.state).restoring = restoring;
            hub.update
                .predownload_in_background(
                    &hub,
                    &release,
                    &layout,
                    install::windows_target(),
                    &ref_config::ProxyConfig::Direct,
                )
                .await;
            let status = hub.update.status_for(true);
            assert_eq!(status.phase, UpdatePhase::Error);
            assert_eq!(status.error.as_deref(), Some("restart failed"));
            if restoring {
                assert!(!status.can_apply_update);
            }
        }
        hub.store.close().unwrap();
        if dir.exists() {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(all(windows, ref_setup_fixture))]
    #[test]
    fn managed_preflight_precedes_probe() {
        let app = std::path::Path::new(env!("REF_SETUP_FIXTURE_ROOT"))
            .join("handoff")
            .join("ref");
        let mut manager = UpdateManager::new(false, None);
        manager.scope = Ok(Some(fixture_owner(&app)));
        manager.set_cached_writable(true);
        let layout = install::InstallLayout {
            kind: install::PackageKind::All,
            install_dir: app,
            macos_app_only: false,
        };
        assert!(manager.checked_scope().is_err());
        assert!(!manager.probe_layout(&layout));
        let status = manager.status_for(true);
        assert!(!status.can_apply_update);
        assert_eq!(status.cannot_apply_reason, manager.checked_scope().err());
        lock(&manager.state).phase = UpdatePhase::Downloading;
        let busy = manager.status_for(true);
        assert!(!busy.can_apply_update);
        assert_eq!(
            busy.cannot_apply_reason.as_deref(),
            Some("Update already in progress")
        );
    }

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

        let index_json = serde_json::to_string(&github::ReleaseIndex {
            schema_version: 1,
            generated_at: "2026-04-01T00:05:00Z".into(),
            latest_stable: Some("v99.2.6".into()),
            latest_all: Some("v99.2.7-rc.8".into()),
            releases: vec![
                github::ReleaseIndexEntry {
                    tag: "v99.2.7-rc.8".into(),
                    prerelease: true,
                    published_at: Some("2026-04-01T00:00:00Z".into()),
                    path: "releases/99/2/7/rc.8.json".into(),
                },
                github::ReleaseIndexEntry {
                    tag: "v99.2.6".into(),
                    prerelease: false,
                    published_at: Some("2026-03-01T00:00:00Z".into()),
                    path: "releases/99/2/6/release.json".into(),
                },
            ],
        })
        .unwrap();
        let rc_json = serde_json::to_string(&github::GithubRelease {
            tag: "v99.2.7-rc.8".into(),
            name: Some("v99.2.7-rc.8".into()),
            body: Some("RC notes".into()),
            published_at: Some("2026-04-01T00:00:00Z".into()),
            html_url: "https://github.com/GDNDZZK/ref/releases/tag/v99.2.7-rc.8".into(),
            prerelease: true,
            assets: Vec::new(),
        })
        .unwrap();
        let stable_json = serde_json::to_string(&github::GithubRelease {
            tag: "v99.2.6".into(),
            name: Some("v99.2.6".into()),
            body: Some("Stable notes".into()),
            published_at: Some("2026-03-01T00:00:00Z".into()),
            html_url: "https://github.com/GDNDZZK/ref/releases/tag/v99.2.6".into(),
            prerelease: false,
            assets: Vec::new(),
        })
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let server_stop = stop.clone();
        let index_body = Arc::new(index_json);
        let rc_body = Arc::new(rc_json);
        let stable_body = Arc::new(stable_json);
        let server = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    r = listener.accept() => r,
                    _ = server_stop.cancelled() => break,
                };
                let Ok((mut stream, _)) = accepted else {
                    break;
                };
                let index_body = index_body.clone();
                let rc_body = rc_body.clone();
                let stable_body = stable_body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, reason, body) = match path {
                        "/index.json" => (200, "OK", index_body.as_str()),
                        "/releases/99/2/7/rc.8.json" => (200, "OK", rc_body.as_str()),
                        "/releases/99/2/6/release.json" => (200, "OK", stable_body.as_str()),
                        _ => (404, "Not Found", r#"{"message":"Not Found"}"#),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
            .list_releases(&hub_pre, &cwd, Some(1), Some(10), None, false)
            .await
            .unwrap();
        assert!(page_pre.include_prerelease);
        let tags_pre: Vec<&str> = page_pre.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(tags_pre, vec!["v99.2.7-rc.8", "v99.2.6"]);

        // Explicit `Some(false)` overrides `cfg.update.prerelease = true`.
        let page_override_false = hub_pre
            .update
            .list_releases(&hub_pre, &cwd, Some(1), Some(10), Some(false), false)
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
            .list_releases(&hub_stable, &cwd, Some(1), Some(10), None, false)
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
            .list_releases(&hub_stable, &cwd, Some(1), Some(10), Some(true), false)
            .await
            .unwrap();
        assert!(page_override_true.include_prerelease);
        let tags_override_true: Vec<&str> = page_override_true
            .releases
            .iter()
            .map(|r| r.tag.as_str())
            .collect();
        assert_eq!(tags_override_true, vec!["v99.2.7-rc.8", "v99.2.6"]);

        let catalog = hub_pre
            .update
            .list_releases(&hub_pre, &cwd, None, None, None, true)
            .await
            .unwrap();
        assert!(!catalog.has_more);
        assert_eq!(catalog.releases.len(), 2);
        assert_eq!(catalog.releases[0].body, "");
        assert_eq!(catalog.releases[0].published_at, "2026-04-01T00:00:00Z");
        let notes = hub_pre
            .update
            .get_release_notes(&hub_pre, &cwd, "v99.2.7-rc.8")
            .await
            .unwrap();
        assert_eq!(notes.body, "RC notes");
        stop.cancel();
        let _ = server.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pending_update_tool_helpers_and_status_watch() {
        let dir =
            std::env::temp_dir().join(format!("ref-update-watch-{}", crate::util::random_hex(8)));
        let _ = std::fs::remove_dir_all(&dir);
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        let hub = Hub::new(opts);

        let pt = resume::PendingUpdateTool {
            session_id: "ses_1".into(),
            message_id: "msg_1".into(),
            call_id: "call_1".into(),
            part_index: 3,
            from_version: "0.2.6".into(),
            to_version: "0.2.7".into(),
        };
        assert!(!hub.update.is_deferred_update_tool("ses_1", "msg_1", 3));
        assert_eq!(hub.update.deferred_update_tool_for("ses_1"), None);

        hub.update.set_pending_update_tool(pt.clone());
        assert!(hub.update.is_deferred_update_tool("ses_1", "msg_1", 3));
        assert!(!hub.update.is_deferred_update_tool("ses_1", "msg_1", 2));
        assert_eq!(
            hub.update.deferred_update_tool_for("ses_1"),
            Some(("msg_1".into(), 3))
        );
        assert_eq!(hub.update.deferred_update_tool_for("ses_2"), None);
        assert_eq!(hub.update.take_pending_update_tool(), Some(pt.clone()));
        assert!(!hub.update.is_deferred_update_tool("ses_1", "msg_1", 3));

        hub.update.set_pending_update_tool(pt);
        hub.update.clear_pending_update_tool();
        assert_eq!(hub.update.deferred_update_tool_for("ses_1"), None);

        let mut rx = hub.update.subscribe_status();
        let mut next = hub.update.status_for(true);
        next.phase = UpdatePhase::Verifying;
        hub.broadcast_update_status(&next);
        rx.changed().await.unwrap();
        assert_eq!(rx.borrow().phase, UpdatePhase::Verifying);

        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn drift_stops_update_before_network() {
        use crate::subscription_store::{self as store, CommitPlan, Record};
        use crate::subscriptions::SubscriptionState;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        #[cfg(target_os = "linux")]
        fn watch_note(path: &std::path::Path) -> (std::fs::File, i32) {
            use std::os::fd::{AsRawFd, FromRawFd};
            use std::os::unix::ffi::OsStrExt;

            let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: the flags are valid; a successful call returns a new fd.
            let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            assert!(
                fd >= 0,
                "inotify_init1: {}",
                std::io::Error::last_os_error()
            );
            // SAFETY: this is the sole owner of the new descriptor.
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            // SAFETY: the live descriptor and NUL-terminated path outlive the call.
            let wd = unsafe {
                libc::inotify_add_watch(
                    file.as_raw_fd(),
                    name.as_ptr(),
                    libc::IN_OPEN | libc::IN_ACCESS,
                )
            };
            assert!(
                wd >= 0,
                "inotify_add_watch: {}",
                std::io::Error::last_os_error()
            );
            (file, wd)
        }

        #[cfg(target_os = "linux")]
        fn check_note(watch: &(std::fs::File, i32), expect_read: bool) {
            use std::io::{ErrorKind, Read};

            let mut reader = &watch.0;
            let mut buf = [0u8; 4096];
            let mut accessed = false;
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => panic!("unexpected end of inotify stream"),
                    Ok(n) => n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => panic!("inotify read: {e}"),
                };
                let mut events = &buf[..n];
                while !events.is_empty() {
                    let header = size_of::<libc::inotify_event>();
                    assert!(events.len() >= header);
                    // SAFETY: the complete integer header is in bounds and
                    // is copied without assuming alignment of the byte array.
                    let event = unsafe {
                        events
                            .as_ptr()
                            .cast::<libc::inotify_event>()
                            .read_unaligned()
                    };
                    assert_eq!(event.wd, watch.1);
                    assert_eq!(event.len, 0, "unexpected directory event");
                    assert_ne!(event.mask, 0);
                    assert_eq!(event.mask & !(libc::IN_OPEN | libc::IN_ACCESS), 0);
                    assert!(expect_read, "unverified configuration opened fixture-note");
                    accessed |= event.mask & libc::IN_ACCESS != 0;
                    events = &events[header..];
                }
            }
            assert_eq!(accessed, expect_read);
        }

        const CHILD: &str = "REF_TEST_UPDATE_EXPLICIT_ROOT";
        let fixture = std::env::var_os(CHILD).map(PathBuf::from);
        let dir = fixture
            .clone()
            .unwrap_or_else(|| std::env::temp_dir().join(crate::util::random_hex(16)));
        let root = dir.join("xdg/ref");
        let explicit = std::env::var_os("REF_TEST_UPDATE_MODE");
        let control = explicit.as_deref() == Some(std::ffi::OsStr::new("control"));
        let file = "ref.jsonc"; // Must check the second fallback, not just ref.json.
        let url = "https://example.invalid/fixture";
        let raw = r#"{"proxy":"direct","model":"fixture/override","update":{"check":"startup"}}"#;
        {
            let guard = store::lock(&root, true).unwrap();
            let snap = store::snapshot(&guard, None, file).unwrap();
            let mut manifest = snap.manifest.clone();
            if fixture.is_some() {
                manifest.active = Some("team.json".into());
                std::fs::write(
                    root.join("team.json"),
                    r#"{"model":"fixture/team","proxy":"direct"}"#,
                )
                .unwrap();
                std::fs::write(root.join("fixture-note"), "fixture-substitution").unwrap();
            }
            manifest.subscriptions.push(ref_config::SubscriptionSpec {
                name: None,
                file: file.into(),
                url: url.into(),
                auto_update: false,
                interval_minutes: 60,
                update_on_startup: None,
            });
            let plan = CommitPlan {
                manifest,
                state: Some(SubscriptionState {
                    record: Some(Record::new(url, raw.into())),
                    content_sha256: Some(store::sha256(raw.as_bytes())),
                    ..Default::default()
                }),
                effective: Some(raw.as_bytes().to_vec()),
            };
            store::commit(&guard, &snap, plan).unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let hits = connections.clone();
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                hits.fetch_add(1, Ordering::SeqCst);
                drop(socket);
            }
        });
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.server_cwd = Some(dir.clone());
        opts.config_dir = Some(root.clone());
        opts.state_dir = Some(dir.join("state"));
        opts.is_mock = false;
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        if fixture.is_none() {
            opts.home = None;
            opts.config_loader = Arc::new(move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
                Config {
                    proxy: ref_config::ProxyConfig::Direct,
                    update: ref_config::UpdateConfig {
                        check: UpdateCheckMode::Startup,
                        ..Default::default()
                    },
                    ..Default::default()
                }
            });
        }
        let hub = Hub::new(opts);
        hub.update.set_api_base(format!("http://{addr}"));
        assert!(!hub.update.is_mock);
        #[cfg(target_os = "linux")]
        let note = fixture.as_ref().map(|_| {
            // Calibrate the exact expansion target without invoking the
            // protected layer, global discovery or the production Hub.
            let cwd = dir.join("calibration");
            std::fs::create_dir(&cwd).unwrap();
            let source = root.join("calibration.json");
            std::fs::write(&source, r#"{"instructions":["{file:fixture-note}"]}"#).unwrap();
            let watch = watch_note(&root.join("fixture-note"));
            ref_config::load_in(None, &[], Some(&cwd), &cwd, &|key| {
                (key == "REF_CONFIG").then(|| source.to_str().unwrap().to_owned())
            });
            check_note(&watch, true);
            std::fs::remove_file(source).unwrap();
            watch
        });
        #[cfg(not(target_os = "linux"))]
        if fixture.is_some() {
            eprintln!("Unverified: no fixture-note read observer on this platform");
        }
        let assert_unread = || {
            #[cfg(target_os = "linux")]
            if let Some(watch) = &note {
                check_note(watch, false);
            }
        };
        let clean = hub.try_load_config(&dir).unwrap();
        assert_unread();
        if fixture.is_some() {
            assert_eq!(
                clean.model.unwrap().model,
                if control { "team" } else { "override" }
            );
        }
        let path = root.join(file);
        let replacement = r#"{"proxy":"direct","model":"fixture/replaced","instructions":["{file:fixture-note}"]}"#;
        for replacement in [Some(replacement), Some("{"), None] {
            if let Some(text) = replacement {
                std::fs::write(&path, text).unwrap();
            } else {
                std::fs::remove_file(&path).unwrap();
            }
            if fixture.is_some() && control {
                assert_eq!(
                    hub.try_load_config(&dir).unwrap().model.unwrap().model,
                    "team"
                );
                assert_unread();
                continue;
            }
            assert!(hub.try_load_config(&dir).is_err());
            assert_unread();
            check_startup_config(hub.clone()).await;
            assert_unread();
            let result = hub
                .update
                .check_update(&hub, &dir.to_string_lossy(), true, None, true)
                .await;
            assert_unread();
            assert!(result.is_err());
            assert_eq!(calls.load(Ordering::SeqCst), usize::from(fixture.is_none()));
            assert_eq!(connections.load(Ordering::SeqCst), 0);
        }
        server.abort();
        drop(hub);
        if fixture.is_some() {
            std::fs::write(dir.join("done"), b"done").unwrap();
            return;
        }
        let _ = std::fs::remove_dir_all(&dir);
        for mode in ["control", "absolute", "relative", "both", "tilde"] {
            // dirs::home_dir on Windows uses a known folder, not HOME.
            if cfg!(windows) && mode == "tilde" {
                continue;
            }
            let child = std::env::temp_dir().join(crate::util::random_hex(16));
            std::fs::create_dir_all(child.join(".git")).unwrap();
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "update::tests::drift_stops_update_before_network",
                ])
                .current_dir(&child)
                .env_clear()
                .env(CHILD, &child)
                .env("REF_TEST_UPDATE_MODE", mode)
                .env("HOME", &child)
                .env("XDG_CONFIG_HOME", child.join("xdg"));
            #[cfg(windows)]
            if let Some(system) = std::env::var_os("SystemRoot") {
                command.env("SystemRoot", system);
            }
            match mode {
                "absolute" => {
                    command.env("REF_CONFIG", child.join("xdg/ref/ref.jsonc"));
                }
                "relative" => {
                    command.env("OPENCODE_CONFIG", "xdg/ref/ref.jsonc");
                }
                "both" => {
                    command
                        .env("OPENCODE_CONFIG", "xdg/ref/team.json")
                        .env("REF_CONFIG", "xdg/ref/ref.jsonc");
                }
                "tilde" => {
                    command.env("REF_CONFIG", "~/xdg/ref/ref.jsonc");
                }
                _ => {}
            }
            let mut process = command.spawn().unwrap();
            let until = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(status) = process.try_wait().unwrap() {
                    assert!(status.success(), "{mode}");
                    break;
                }
                if std::time::Instant::now() >= until {
                    let _ = process.kill();
                    process.wait().unwrap();
                    panic!("{mode} timed out");
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                std::fs::read(child.join("done")).unwrap(),
                b"done",
                "{mode}"
            );
            let _ = std::fs::remove_dir_all(child);
        }
    }

    #[tokio::test]
    async fn check_update_returns_catalog_on_success_and_omits_on_error_and_busy() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio_util::sync::CancellationToken;

        let index_hits = Arc::new(AtomicUsize::new(0));
        let fail_index = Arc::new(AtomicBool::new(false));
        let index_hits_c = index_hits.clone();
        let fail_index_c = fail_index.clone();

        let index_json = serde_json::to_string(&github::ReleaseIndex {
            schema_version: 1,
            generated_at: "2026-04-01T00:05:00Z".into(),
            latest_stable: Some("v99.2.6".into()),
            latest_all: Some("v99.2.7-rc.8".into()),
            releases: vec![
                github::ReleaseIndexEntry {
                    tag: "v99.2.7-rc.8".into(),
                    prerelease: true,
                    published_at: Some("2026-04-01T00:00:00Z".into()),
                    path: "releases/99/2/7/rc.8.json".into(),
                },
                github::ReleaseIndexEntry {
                    tag: "v99.2.6".into(),
                    prerelease: false,
                    published_at: Some("2026-03-01T00:00:00Z".into()),
                    path: "releases/99/2/6/release.json".into(),
                },
            ],
        })
        .unwrap();
        let rc_json = serde_json::to_string(&github::GithubRelease {
            tag: "v99.2.7-rc.8".into(),
            name: Some("v99.2.7-rc.8".into()),
            body: Some("RC notes".into()),
            published_at: Some("2026-04-01T00:00:00Z".into()),
            html_url: "https://github.com/GDNDZZK/ref/releases/tag/v99.2.7-rc.8".into(),
            prerelease: true,
            assets: Vec::new(),
        })
        .unwrap();
        let stable_json = serde_json::to_string(&github::GithubRelease {
            tag: "v99.2.6".into(),
            name: Some("v99.2.6".into()),
            body: Some("Stable notes".into()),
            published_at: Some("2026-03-01T00:00:00Z".into()),
            html_url: "https://github.com/GDNDZZK/ref/releases/tag/v99.2.6".into(),
            prerelease: false,
            assets: Vec::new(),
        })
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let server_stop = stop.clone();
        let index_body = Arc::new(index_json);
        let rc_body = Arc::new(rc_json);
        let stable_body = Arc::new(stable_json);
        let server = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    r = listener.accept() => r,
                    _ = server_stop.cancelled() => break,
                };
                let Ok((mut stream, _)) = accepted else {
                    break;
                };
                let index_hits_c = index_hits_c.clone();
                let fail_index_c = fail_index_c.clone();
                let index_body = index_body.clone();
                let rc_body = rc_body.clone();
                let stable_body = stable_body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, reason, body) = match path {
                        "/index.json" => {
                            index_hits_c.fetch_add(1, Ordering::SeqCst);
                            if fail_index_c.load(Ordering::SeqCst) {
                                (500, "Internal Server Error", "boom")
                            } else {
                                (200, "OK", index_body.as_str())
                            }
                        }
                        "/releases/99/2/7/rc.8.json" => (200, "OK", rc_body.as_str()),
                        "/releases/99/2/6/release.json" => (200, "OK", stable_body.as_str()),
                        _ => (404, "Not Found", r#"{"message":"Not Found"}"#),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "ref-update-check-outcome-{}",
            crate::util::random_hex(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().to_string();
        let cfg = Config {
            proxy: ref_config::ProxyConfig::Direct,
            update: ref_config::UpdateConfig {
                prerelease: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.state_dir = Some(dir.join("state"));
        opts.config_loader = Arc::new(move |_| cfg.clone());
        let hub = Hub::new(opts);
        hub.update.set_api_base(format!("http://{addr}"));

        // 1. Pre-release check returns matching catalog in one index fetch.
        let outcome_pre = hub
            .update
            .check_update(&hub, &cwd, true, Some(true), true)
            .await
            .unwrap();
        assert_eq!(outcome_pre.status.phase, UpdatePhase::Idle);
        assert_eq!(
            outcome_pre.status.latest_tag.as_deref(),
            Some("v99.2.7-rc.8")
        );
        let cat_pre = outcome_pre.catalog.expect("catalog should be present");
        assert!(cat_pre.include_prerelease);
        let tags_pre: Vec<&str> = cat_pre.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(tags_pre, vec!["v99.2.7-rc.8", "v99.2.6"]);
        assert_eq!(index_hits.load(Ordering::SeqCst), 1);

        // 2. Stable check filters catalog accordingly.
        let outcome_stable = hub
            .update
            .check_update(&hub, &cwd, true, Some(false), true)
            .await
            .unwrap();
        assert_eq!(outcome_stable.status.latest_tag.as_deref(), Some("v99.2.6"));
        let cat_stable = outcome_stable.catalog.expect("stable catalog");
        assert!(!cat_stable.include_prerelease);
        let tags_stable: Vec<&str> = cat_stable.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(tags_stable, vec!["v99.2.6"]);

        // 3. Busy phase returns current status with catalog = None and zero HTTP calls.
        let hits_before_busy = index_hits.load(Ordering::SeqCst);
        {
            lock(&hub.update.state).phase = UpdatePhase::Downloading;
        }
        let outcome_busy = hub
            .update
            .check_update(&hub, &cwd, true, Some(false), true)
            .await
            .unwrap();
        assert_eq!(outcome_busy.status.phase, UpdatePhase::Downloading);
        assert!(outcome_busy.catalog.is_none());
        assert_eq!(index_hits.load(Ordering::SeqCst), hits_before_busy);
        {
            lock(&hub.update.state).phase = UpdatePhase::Idle;
        }

        // 4. Error path returns Error phase and omits catalog.
        fail_index.store(true, Ordering::SeqCst);
        let outcome_err = hub
            .update
            .check_update(&hub, &cwd, true, Some(false), true)
            .await
            .unwrap();
        assert_eq!(outcome_err.status.phase, UpdatePhase::Error);
        assert!(outcome_err.catalog.is_none());

        stop.cancel();
        let _ = server.await;
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_test_release(tag: &str, prerelease: bool) -> github::GithubRelease {
        github::GithubRelease {
            tag: tag.into(),
            name: Some(tag.into()),
            body: Some(format!("Notes for {tag}")),
            published_at: Some("2026-04-01T00:00:00Z".into()),
            html_url: format!("https://github.com/GDNDZZK/ref/releases/tag/{tag}"),
            prerelease,
            assets: Vec::new(),
        }
    }

    fn make_test_index(
        latest_stable: Option<&str>,
        latest_all: Option<&str>,
        releases: &[(&str, bool, &str)],
    ) -> github::ReleaseIndex {
        github::ReleaseIndex {
            schema_version: 1,
            generated_at: "2026-04-01T00:05:00Z".into(),
            latest_stable: latest_stable.map(str::to_string),
            latest_all: latest_all.map(str::to_string),
            releases: releases
                .iter()
                .map(|&(tag, prerelease, path)| github::ReleaseIndexEntry {
                    tag: tag.into(),
                    prerelease,
                    published_at: Some("2026-04-01T00:00:00Z".into()),
                    path: path.into(),
                })
                .collect(),
        }
    }

    fn make_test_hub(dir: &std::path::Path, base: &str, prerelease: bool, tag: &str) -> Arc<Hub> {
        let cfg = Config {
            proxy: ref_config::ProxyConfig::Direct,
            update: ref_config::UpdateConfig {
                prerelease,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut opts = crate::HubOptions::new(dir.join(format!("data-{tag}")));
        opts.home = None;
        opts.state_dir = Some(dir.join(format!("state-{tag}")));
        opts.config_loader = Arc::new(move |_| cfg.clone());
        let hub = Hub::new(opts);
        hub.update.set_api_base(base);
        hub
    }

    type MockResp = (u16, Option<&'static str>, String);

    async fn start_mock_catalog_server<F>(
        handler: F,
    ) -> (
        String,
        tokio_util::sync::CancellationToken,
        tokio::task::JoinHandle<()>,
    )
    where
        F: Fn(&str, Option<&str>) -> MockResp + Send + Sync + 'static,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio_util::sync::CancellationToken;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let server_stop = stop.clone();
        let handler = Arc::new(handler);
        let server = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    r = listener.accept() => r,
                    _ = server_stop.cancelled() => break,
                };
                let Ok((mut stream, _)) = accepted else {
                    break;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let if_none_match = req.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("if-none-match")
                            .then(|| v.trim().to_string())
                    });
                    let (status, etag, body) = handler(path, if_none_match.as_deref());
                    let reason = match status {
                        200 => "OK",
                        304 => "Not Modified",
                        404 => "Not Found",
                        500 => "Internal Server Error",
                        _ => "Error",
                    };
                    let mut resp = format!("HTTP/1.1 {status} {reason}\r\n");
                    if let Some(tag) = etag {
                        resp.push_str(&format!("ETag: {tag}\r\n"));
                    }
                    if status != 304 {
                        resp.push_str("Content-Type: application/json\r\n");
                        resp.push_str(&format!("Content-Length: {}\r\n", body.len()));
                    } else {
                        resp.push_str("Content-Length: 0\r\n");
                    }
                    resp.push_str("Connection: close\r\n\r\n");
                    if status != 304 {
                        resp.push_str(&body);
                    }
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), stop, server)
    }

    #[tokio::test]
    async fn missed_restore_survives_late_check() {
        let dir = std::env::temp_dir().join(crate::util::random_hex(16));
        let tag = "v99.2.6";
        let index = make_test_index(
            Some(tag),
            Some(tag),
            &[(tag, false, "releases/99/2/6/release.json")],
        );
        let release = make_test_release(tag, false);
        let (base, stop, server) = start_mock_catalog_server(move |path, _| {
            let body = if path == "/index.json" {
                serde_json::to_string(&index)
            } else {
                serde_json::to_string(&release)
            };
            (200, None, body.unwrap())
        })
        .await;
        let hub = make_test_hub(&dir, &base, false, "missed");
        let conn = hub.add_conn();
        {
            let mut st = conn.lock();
            st.hello = true;
            st.frontend = true;
        }
        let mut watch = hub.update.subscribe_status();
        let cwd = dir.to_string_lossy();
        let check = hub.update.check_update(&hub, &cwd, true, Some(false), true);
        tokio::pin!(check);
        let wait = Duration::from_secs(15);
        tokio::time::timeout(wait, async {
            tokio::select! {
                biased;
                r = watch.changed() => r.unwrap(),
                _ = &mut check => panic!("check never suspended"),
            }
        })
        .await
        .unwrap();
        assert_eq!(watch.borrow().phase, UpdatePhase::Checking);
        restore_after_update(&hub).await;
        let missed = |s: &UpdateStatusInfo| {
            !s.can_apply_update && s.cannot_apply_reason.as_deref() == Some(resume::SLOT_ERROR)
        };
        assert!(missed(&watch.borrow()) && watch.borrow().error.is_none());
        assert!(conn.out.drain().into_iter().any(|frame| matches!(frame,
            ref_proto::ServerFrame::UpdateStatus { status } if missed(&status) && status.phase == UpdatePhase::Checking)));
        let outcome = tokio::time::timeout(wait, check).await.unwrap().unwrap();
        assert!(outcome.catalog.is_some());
        for status in [
            outcome.status,
            hub.update.status_for(false),
            hub.update.subscribe_status().borrow().clone(),
        ] {
            assert!(missed(&status) && status.phase == UpdatePhase::Error);
            assert!(status.error.as_deref() == Some(resume::SLOT_ERROR));
        }
        assert!(hub.update.is_busy() && !hub.update.last_open_allowed());
        assert!(lock(&hub.update.recovery).is_none());
        stop.cancel();
        server.await.unwrap();
        hub.store.close().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn restore_does_not_replace_active_progress() {
        let dir = std::env::temp_dir().join(crate::util::random_hex(16));
        let hub = make_test_hub(&dir, "https://example.invalid", false, "busy");
        {
            let mut st = lock(&hub.update.state);
            st.phase = UpdatePhase::Applying;
            st.downloaded_bytes = 100;
        }
        restore_after_update(&hub).await;
        let status = hub.update.status_for(true);
        assert_eq!(status.phase, UpdatePhase::Applying);
        assert!(status.error.is_none() && status.downloaded_bytes == 100);
        assert!(status.cannot_apply_reason.as_deref() == Some(resume::SLOT_ERROR));
        hub.update.set_post_update_error("first cause".into());
        assert!(hub.update.status_for(false).error.as_deref() == Some("first cause"));
        assert!(hub.update.is_busy() && hub.update.session_edit().is_ok());
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn needs_catalog_sync_guards_busy_phases_and_prevents_downgrades() {
        let mut st = UpdateState::default();
        assert!(!UpdateManager::needs_catalog_sync(&st, "v0.0.1"));
        assert!(!UpdateManager::needs_catalog_sync(
            &st,
            ref_proto::APP_VERSION
        ));
        assert!(UpdateManager::needs_catalog_sync(&st, "v99.2.6"));

        st.latest_release = Some(make_test_release("v0.0.1", false));
        assert!(!UpdateManager::needs_catalog_sync(&st, "v0.0.2"));

        st.latest_release = Some(make_test_release("v99.2.7-rc.8", true));
        assert!(UpdateManager::needs_catalog_sync(&st, "v99.2.8-rc.1"));
        assert!(!UpdateManager::needs_catalog_sync(&st, "v99.2.7-rc.8"));
        assert!(!UpdateManager::needs_catalog_sync(&st, "v99.2.6"));

        st.latest_release = Some(make_test_release("v99.9.9", false));
        assert!(!UpdateManager::needs_catalog_sync(&st, "v99.2.8-rc.1"));

        st.latest_release = None;
        for busy in [
            UpdatePhase::Checking,
            UpdatePhase::Downloading,
            UpdatePhase::Verifying,
            UpdatePhase::Extracting,
            UpdatePhase::Applying,
        ] {
            st.phase = busy;
            assert!(!UpdateManager::needs_catalog_sync(&st, "v99.2.6"));
        }
        st.phase = UpdatePhase::Error;
        assert!(UpdateManager::needs_catalog_sync(&st, "v99.2.6"));
    }

    #[tokio::test]
    async fn catalog_syncs_newer_release_status_and_skips_when_current() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let index_v1 = serde_json::to_string(&make_test_index(
            Some("v99.2.6"),
            Some("v99.2.7-rc.8"),
            &[
                ("v99.2.7-rc.8", true, "releases/99/2/7/rc.8.json"),
                ("v99.2.6", false, "releases/99/2/6/release.json"),
            ],
        ))
        .unwrap();
        let index_v2 = serde_json::to_string(&make_test_index(
            Some("v99.2.6"),
            Some("v99.2.8-rc.1"),
            &[
                ("v99.2.8-rc.1", true, "releases/99/2/8/rc.1.json"),
                ("v99.2.7-rc.8", true, "releases/99/2/7/rc.8.json"),
                ("v99.2.6", false, "releases/99/2/6/release.json"),
            ],
        ))
        .unwrap();
        let rc8_json = serde_json::to_string(&make_test_release("v99.2.7-rc.8", true)).unwrap();
        let rc1_json = serde_json::to_string(&make_test_release("v99.2.8-rc.1", true)).unwrap();

        let version = Arc::new(AtomicUsize::new(1));
        let release_hits = Arc::new(AtomicUsize::new(0));
        let version_c = version.clone();
        let release_hits_c = release_hits.clone();

        let (base, stop, server) = start_mock_catalog_server(move |path, inm| {
            if path == "/index.json" {
                if version_c.load(Ordering::SeqCst) == 1 {
                    if inm == Some("\"etag-1\"") {
                        return (304, None, String::new());
                    }
                    return (200, Some("\"etag-1\""), index_v1.clone());
                }
                if inm == Some("\"etag-2\"") {
                    return (304, None, String::new());
                }
                return (200, Some("\"etag-2\""), index_v2.clone());
            }
            release_hits_c.fetch_add(1, Ordering::SeqCst);
            match path {
                "/releases/99/2/7/rc.8.json" => (200, None, rc8_json.clone()),
                "/releases/99/2/8/rc.1.json" => (200, None, rc1_json.clone()),
                _ => (404, None, "Not Found".into()),
            }
        })
        .await;

        let dir = std::env::temp_dir().join(format!(
            "ref-update-catalog-sync-{}",
            crate::util::random_hex(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().to_string();
        let hub = make_test_hub(&dir, &base, true, "sync");

        // Initial check sees v99.2.7-rc.8.
        let initial = hub
            .update
            .check_update(&hub, &cwd, true, None, true)
            .await
            .unwrap();
        assert_eq!(initial.status.latest_tag.as_deref(), Some("v99.2.7-rc.8"));
        assert_eq!(release_hits.load(Ordering::SeqCst), 1);

        let mut rx = hub.update.subscribe_status();
        assert!(!rx.has_changed().unwrap());

        // Upstream publishes v99.2.8-rc.1; catalog fetch reconciles status and broadcasts.
        version.store(2, Ordering::SeqCst);
        let cat = hub
            .update
            .list_releases(&hub, &cwd, None, None, None, true)
            .await
            .unwrap();
        assert_eq!(cat.releases[0].tag, "v99.2.8-rc.1");
        assert_eq!(release_hits.load(Ordering::SeqCst), 2);
        assert!(rx.has_changed().unwrap());
        rx.changed().await.unwrap();
        assert_eq!(rx.borrow().latest_tag.as_deref(), Some("v99.2.8-rc.1"));
        assert_eq!(rx.borrow().latest_version.as_deref(), Some("99.2.8-rc.1"));
        assert!(rx.borrow().has_update);
        let st = hub.update.status_for(true);
        assert_eq!(st.latest_tag.as_deref(), Some("v99.2.8-rc.1"));
        assert!(st.has_update);

        // Already up-to-date catalog fetch performs 0 extra release JSON fetches and no broadcast.
        let cat2 = hub
            .update
            .list_releases(&hub, &cwd, None, None, None, true)
            .await
            .unwrap();
        assert_eq!(cat2.releases[0].tag, "v99.2.8-rc.1");
        assert_eq!(release_hits.load(Ordering::SeqCst), 2);
        assert!(!rx.has_changed().unwrap());

        stop.cancel();
        let _ = server.await;
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn catalog_sync_does_not_downgrade_newer_release() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let index_json = serde_json::to_string(&make_test_index(
            Some("v99.2.6"),
            Some("v99.2.8-rc.1"),
            &[
                ("v99.2.8-rc.1", true, "releases/99/2/8/rc.1.json"),
                ("v99.2.6", false, "releases/99/2/6/release.json"),
            ],
        ))
        .unwrap();
        let rc1_json = serde_json::to_string(&make_test_release("v99.2.8-rc.1", true)).unwrap();
        let stable_json = serde_json::to_string(&make_test_release("v99.2.6", false)).unwrap();
        let release_hits = Arc::new(AtomicUsize::new(0));
        let release_hits_c = release_hits.clone();

        let (base, stop, server) = start_mock_catalog_server(move |path, _| {
            if path == "/index.json" {
                return (200, Some("\"etag-nodown\""), index_json.clone());
            }
            release_hits_c.fetch_add(1, Ordering::SeqCst);
            match path {
                "/releases/99/2/8/rc.1.json" => (200, None, rc1_json.clone()),
                "/releases/99/2/6/release.json" => (200, None, stable_json.clone()),
                _ => (404, None, "Not Found".into()),
            }
        })
        .await;

        let dir = std::env::temp_dir().join(format!(
            "ref-update-catalog-nodown-{}",
            crate::util::random_hex(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().to_string();
        let hub = make_test_hub(&dir, &base, false, "nodown");

        if !default_include_prerelease(ref_proto::APP_VERSION, false) {
            // Explicit prerelease check sees v99.2.8-rc.1; stable catalog must not downgrade it.
            let checked = hub
                .update
                .check_update(&hub, &cwd, true, Some(true), true)
                .await
                .unwrap();
            assert_eq!(checked.status.latest_tag.as_deref(), Some("v99.2.8-rc.1"));
            let hits_before = release_hits.load(Ordering::SeqCst);
            let rx = hub.update.subscribe_status();
            let _ = hub
                .update
                .list_releases(&hub, &cwd, None, None, Some(false), true)
                .await
                .unwrap();
            assert_eq!(
                hub.update.status_for(true).latest_tag.as_deref(),
                Some("v99.2.8-rc.1")
            );
            assert_eq!(release_hits.load(Ordering::SeqCst), hits_before);
            assert!(!rx.has_changed().unwrap());

            // Browsing prereleases on a stable server still syncs status to default stable channel.
            let hub_stable = make_test_hub(&dir, &base, false, "stable-filter");
            let cat = hub_stable
                .update
                .list_releases(&hub_stable, &cwd, None, None, Some(true), true)
                .await
                .unwrap();
            assert_eq!(cat.releases[0].tag, "v99.2.8-rc.1");
            assert_eq!(
                hub_stable.update.status_for(true).latest_tag.as_deref(),
                Some("v99.2.6")
            );
        }

        // Seed a newer release directly so non-downgrade is verified on both prerelease and stable builds.
        {
            let mut st = lock(&hub.update.state);
            st.latest_release = Some(make_test_release("v99.9.9", true));
            let status = hub.update.build_status(&st, true);
            hub.update.notify_status(&status);
        }
        let hits_before = release_hits.load(Ordering::SeqCst);
        let rx = hub.update.subscribe_status();
        let _ = hub
            .update
            .list_releases(&hub, &cwd, None, None, None, true)
            .await
            .unwrap();
        assert_eq!(
            hub.update.status_for(true).latest_tag.as_deref(),
            Some("v99.9.9")
        );
        assert_eq!(release_hits.load(Ordering::SeqCst), hits_before);
        assert!(!rx.has_changed().unwrap());

        stop.cancel();
        let _ = server.await;
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn catalog_sync_skips_when_update_phase_is_busy() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let index_json = serde_json::to_string(&make_test_index(
            Some("v99.2.6"),
            Some("v99.2.8-rc.1"),
            &[
                ("v99.2.8-rc.1", true, "releases/99/2/8/rc.1.json"),
                ("v99.2.6", false, "releases/99/2/6/release.json"),
            ],
        ))
        .unwrap();
        let release_hits = Arc::new(AtomicUsize::new(0));
        let release_hits_c = release_hits.clone();

        let (base, stop, server) = start_mock_catalog_server(move |path, _| {
            if path == "/index.json" {
                return (200, Some("\"etag-busy\""), index_json.clone());
            }
            release_hits_c.fetch_add(1, Ordering::SeqCst);
            (404, None, "Not Found".into())
        })
        .await;

        let dir = std::env::temp_dir().join(format!(
            "ref-update-catalog-busy-{}",
            crate::util::random_hex(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().to_string();
        let hub = make_test_hub(&dir, &base, true, "busy");

        for phase in [UpdatePhase::Downloading, UpdatePhase::Checking] {
            {
                let mut st = lock(&hub.update.state);
                st.phase = phase;
                st.latest_release = None;
                let status = hub.update.build_status(&st, true);
                hub.update.notify_status(&status);
            }
            let rx = hub.update.subscribe_status();
            let cat = hub
                .update
                .list_releases(&hub, &cwd, None, None, None, true)
                .await
                .unwrap();
            assert_eq!(cat.releases.len(), 2);
            {
                let st = lock(&hub.update.state);
                assert_eq!(st.phase, phase);
                assert!(st.latest_release.is_none());
            }
            assert_eq!(release_hits.load(Ordering::SeqCst), 0);
            assert!(!rx.has_changed().unwrap());
        }
        lock(&hub.update.state).phase = UpdatePhase::Idle;

        stop.cancel();
        let _ = server.await;
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn catalog_succeeds_when_sync_release_fetch_fails() {
        let index_json = serde_json::to_string(&make_test_index(
            Some("v99.2.6"),
            Some("v99.2.8-rc.1"),
            &[
                ("v99.2.8-rc.1", true, "releases/99/2/8/rc.1.json"),
                ("v99.2.6", false, "releases/99/2/6/release.json"),
            ],
        ))
        .unwrap();
        let (base, stop, server) = start_mock_catalog_server(move |path, _| {
            if path == "/index.json" {
                return (200, Some("\"etag-err\""), index_json.clone());
            }
            (500, None, "boom".into())
        })
        .await;

        let dir = std::env::temp_dir().join(format!(
            "ref-update-catalog-err-{}",
            crate::util::random_hex(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().to_string();
        let hub = make_test_hub(&dir, &base, true, "err");
        let rx = hub.update.subscribe_status();

        let cat = hub
            .update
            .list_releases(&hub, &cwd, None, None, None, true)
            .await
            .unwrap();
        assert_eq!(cat.releases.len(), 2);
        assert_eq!(cat.releases[0].tag, "v99.2.8-rc.1");
        assert!(hub.update.status_for(true).latest_tag.is_none());
        assert!(!rx.has_changed().unwrap());

        stop.cancel();
        let _ = server.await;
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
