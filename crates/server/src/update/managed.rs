//! Managed Windows updates. The maintenance library owns all product and
//! registry writes. The server owns transport, live processes and sessions.
mod handoff;
mod process;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, ensure};
use ref_config::ProxyConfig;
use ref_proto::UpdatePhase;
use ref_win_install::package::MAX_ARCHIVE_BYTES;
use ref_win_install::{Decision, Digest, Id, Locked, PackageSpec, txn};
use serde::{Deserialize, Serialize};

use super::apply::{self, UpdatePlan};
use super::github::GithubRelease;
use super::install::{self, InstallLayout, PackageKind};
use super::{resume, semver};
use crate::hub::Hub;
use crate::util::lock;

/// A preparation is cancelled on every pre-GO failure, including failures to
/// write the session handoff. Never abort after GO or guess an apply decision.
pub(super) struct ManagedStage {
    root: Locked,
    tx: Id,
    generation: u64,
    sha: Digest,
    updater: PathBuf,
    armed: bool,
}

impl Drop for ManagedStage {
    fn drop(&mut self) {
        if self.armed && let Err(e) = txn::abort(&self.root, self.tx) {
            tracing::error!("cannot cancel update preparation: {e}; check .ref-setup before retrying");
        }
    }
}

fn phase(hub: &Hub, phase: UpdatePhase) {
    lock(&hub.update.state).phase = phase;
    hub.broadcast_update_status(&hub.update.status_for(true));
}

pub(super) async fn managed_stage(
    hub: &Arc<Hub>,
    release: &GithubRelease,
    layout: &InstallLayout,
    proxy: &ProxyConfig,
    cache_only: bool,
) -> Result<Option<ManagedStage>> {
    let owner = hub.update.checked_scope().map_err(anyhow::Error::msg)?
        .context("managed installation required")?;
    let target = ref_proto::RELEASE_TARGET.context("release target required")?;
    ensure!(
        ref_proto::is_release_build() && !hub.update.is_mock && layout.kind == PackageKind::All
            && owner.app == layout.install_dir,
        "expected a managed all release"
    );
    install::managed_eligible(&owner, release, target).map_err(anyhow::Error::msg)?;
    let name = layout.expected_archive_name(&release.tag, target);
    let asset = release.assets.iter().find(|a| a.name == name).context("missing all ZIP")?;
    let sha: Digest = asset.normalized_sha256().context("missing SHA-256")?.parse()?;
    let spec = PackageSpec {
        tag: release.tag.clone(),
        display_version: semver::normalize_version(&release.tag),
        target: target.into(),
        archive_name: name,
        archive_sha256: sha,
    };
    let (mut stage, mut work) = tokio::task::spawn_blocking(move || -> Result<_> {
        let root = ref_win_install::lock(&owner, false)?;
        ensure!(txn::current_version(root.owner())? == ref_proto::APP_VERSION, "installed version changed");
        let work = txn::begin(&root, &spec)?;
        let stage = ManagedStage {
            root, tx: work.tx_id, generation: work.generation, sha,
            updater: PathBuf::new(), armed: true,
        };
        Ok((stage, work))
    }).await??;
    // Account for the bytes actually written, even if the request failed.
    if !work.cached {
        let download = async {
            let (response, total) = apply::asset_response(asset, proxy).await?;
            ensure!(total.is_none_or(|n| n <= MAX_ARCHIVE_BYTES), "oversized archive");
            let progress = |done| {
                {
                    let mut state = lock(&hub.update.state);
                    state.downloaded_bytes = done;
                    state.total_bytes = total;
                }
                hub.broadcast_update_status(&hub.update.status_for(true));
            };
            progress(0);
            let done = apply::stream_asset(
                asset, response, &mut work.archive, MAX_ARCHIVE_BYTES, progress,
            ).await?;
            work.archive.sync_all()?;
            progress(done);
            Ok::<_, anyhow::Error>(())
        }.await;
        if let Err(e) = download {
            stage.armed = false;
            txn::discard(&stage.root, work).context("Cannot account for incomplete download; check .ref-setup")?;
            return Err(e);
        }
    }
    phase(hub, UpdatePhase::Verifying);
    if !cache_only {
        phase(hub, UpdatePhase::Extracting);
    }
    tokio::task::spawn_blocking(move || {
        let mut stage = stage;
        if cache_only {
            txn::cache(&stage.root, work)?;
            stage.armed = false;
            Ok(None)
        } else {
            stage.updater = txn::prepare(&stage.root, work)?;
            txn::validate(&stage.root, stage.tx, stage.generation, stage.sha)?;
            Ok(Some(stage))
        }
    }).await?
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedPlan {
    install_id: Id,
    tx_id: Id,
    generation: u64,
    archive_sha: Digest,
    process: UpdatePlan,
    created: Vec<u64>,
}

pub(super) async fn run_pipeline(
    hub: &Arc<Hub>,
    release: &GithubRelease,
    layout: &InstallLayout,
    proxy: &ProxyConfig,
    state_dir: &Path,
) -> Result<()> {
    let stage = managed_stage(hub, release, layout, proxy, false).await?
        .context("missing managed update preparation")?;
    phase(hub, UpdatePhase::Applying);
    let from_version = ref_proto::APP_VERSION.to_owned();
    let to_version = semver::normalize_version(&release.tag);
    let dir = resume::handoff_dir(state_dir, stage.root.owner().install_id, stage.tx)?;
    std::fs::create_dir_all(dir.parent().context("invalid handoff path")?)?;
    std::fs::create_dir(&dir).context("cannot reserve update session directory")?;
    let mut process = UpdatePlan {
        server_pid: std::process::id(),
        server_exe: layout.install_dir.join("ref-server.exe"),
        server_args: hub.opts.server_args.clone(),
        server_cwd: hub.opts.server_cwd.clone().unwrap_or(std::env::current_dir()?),
        clients: apply::collect_managed_clients(hub, layout),
        install_dir: layout.install_dir.clone(),
        staging_root: PathBuf::new(),
        backup_dir: PathBuf::new(),
        macos_app_only: false,
        state_dir: state_dir.to_owned(),
        from_version: from_version.clone(),
        to_version: to_version.clone(),
    };
    let created = process::capture(&mut process)?;
    let plan = ManagedPlan {
        install_id: stage.root.owner().install_id,
        tx_id: stage.tx, generation: stage.generation, archive_sha: stage.sha,
        process, created,
    };
    let (mut stage, handoff) = tokio::task::spawn_blocking(move || -> Result<_> {
        let handoff = {
            let _image = txn::pin_helper(&stage.root, stage.tx)?;
            handoff::spawn_managed(&stage.updater, stage.root.writer(), &plan)?
        };
        Ok((stage, handoff))
    }).await??;
    // No queue has been drained until the child has verified the complete
    // preparation and replied READY. No await/cancellation point before GO.
    let pending = lock(&hub.update.pending_update_tool).clone();
    let suspended = resume::suspend_live_sessions(hub, &dir, &from_version, &to_version, pending)?;
    if let Err(e) = handoff.go() {
        let _ = std::fs::remove_file(resume::resume_path(&dir));
        resume::restore_suspended_queues(hub, suspended.sessions);
        return Err(e);
    }
    stage.armed = false;
    drop(stage);
    hub.broadcast_update_applying(from_version, to_version, true);
    tokio::time::sleep(super::APPLY_FLUSH_GRACE).await;
    hub.shutdown.cancel();
    Ok(())
}

fn report(dir: &Path, plan: &UpdatePlan, error: String) -> Result<()> {
    resume::write_result(dir, &resume::UpdateResultFile {
        created_at_ms: ref_proto::now_ms(),
        from_version: plan.from_version.clone(),
        to_version: plan.to_version.clone(),
        error,
    })
}

/// Hidden helper mode. No path, archive, version or PID from IPC supplies the
/// installation identity. `adopt` derives it from the verified updater image.
pub fn run_managed(handles: &str) -> Result<()> {
    let (channel, writer, mut plan) = handoff::Channel::receive(handles)?;
    let mut root = ref_win_install::adopt(plan.tx_id, writer)?;
    ensure!(root.owner().install_id == plan.install_id, "wrong installation");
    txn::validate(&root, plan.tx_id, plan.generation, plan.archive_sha)?;
    let ctx = &mut plan.process;
    ensure!(ctx.from_version == ref_proto::APP_VERSION && ref_proto::is_release_build(), "wrong updater version");
    let state_dir = ref_proto::state_dir().map_err(anyhow::Error::msg)?;
    ensure!(ctx.state_dir == state_dir, "wrong session state directory");
    let dir = resume::handoff_dir(&state_dir, plan.install_id, plan.tx_id)?;
    let processes = process::verify(ctx, &plan.created, &root.owner().app)?;
    channel.ready()?;

    let (outcome, failure) = match process::wait(&mut root, &processes) {
        Err(e) => (txn::abort(&root, plan.tx_id)?, Some(format!("Update cancelled: {e:#}"))),
        Ok(()) => {
            let outcome = txn::apply(&root, plan.tx_id)
                .context("cannot confirm installation; check .ref-setup and run verified ref-maint.exe recover")?;
            let failure = match outcome.decision {
                Decision::Committed => None,
                Decision::RolledBack => Some(format!(
                    "Update failed and was rolled back: {}",
                    outcome.failure.as_deref().unwrap_or("installation conflict")
                )),
                Decision::Cancelled => Some("Update was cancelled".to_owned()),
            };
            (outcome, failure)
        }
    };
    ensure!(outcome.tx_id == plan.tx_id && outcome.from_version == ctx.from_version
        && outcome.to_version == ctx.to_version, "unexpected maintenance result");
    // Release exclusive run access, then reacquire the same shared gate as a
    // normal product. Never launch a mixed tree after an uncertain write.
    let owner = root.owner().clone();
    drop(root);
    let _guard = ref_sys::install_gate::enter_product(&ctx.server_exe)?.context("missing installation")?;
    let last = txn::last(&owner)?.context("missing maintenance decision")?;
    ensure!(last.tx_id == outcome.tx_id && last.decision == outcome.decision, "stale maintenance decision");
    let expected = if outcome.decision == Decision::Committed { &ctx.to_version } else { &ctx.from_version };
    ensure!(txn::current_version(&owner)? == *expected, "unexpected installed version");
    if let Some(error) = &failure {
        let _ = report(&dir, ctx, error.clone());
    }
    if let Err(e) = process::relaunch_managed(&owner, ctx, &outcome, &processes) {
        let message = format!("{}; restart failed: {e:#}", failure.as_deref().unwrap_or("Update committed"));
        let _ = report(&dir, ctx, message.clone());
        return Err(anyhow!(message));
    }
    if let Some(error) = failure {
        return Err(anyhow!(error));
    }
    Ok(())
}
