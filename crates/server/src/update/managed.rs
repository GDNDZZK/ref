//! Managed Windows updates. The maintenance library owns all product and
//! registry writes. The server owns transport, live processes and sessions.
mod handoff;
mod process;

pub(crate) use handoff::{check_private, user_dacl};
pub(super) use process::is_receiver;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, ensure};
use ref_config::ProxyConfig;
use ref_proto::UpdatePhase;
use ref_win_install::package::MAX_ARCHIVE_BYTES;
use ref_win_install::{Decision, Digest, Id, Identity, Locked, Outcome, PackageSpec, txn};
use serde::{Deserialize, Serialize};

use super::apply::{self, UpdatePlan};
use super::github::GithubRelease;
use super::install::{self, InstallLayout, PackageKind};
use super::resume::{ManagedResult, Restart};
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
    work: Option<txn::Workspace>,
    armed: bool,
}

impl ManagedStage {
    fn begin(root: Locked, spec: &PackageSpec, state: &Path) -> Result<Self> {
        resume::ensure_no_pending(state, root.owner())?;
        let work = txn::begin(&root, spec)?;
        Ok(Self {
            root,
            tx: work.tx_id,
            generation: work.generation,
            sha: spec.archive_sha256,
            updater: PathBuf::new(),
            work: Some(work),
            armed: true,
        })
    }

    fn cancel(&mut self) -> Result<()> {
        if !std::mem::take(&mut self.armed) {
            return Ok(());
        }
        let result = match self.work.take() {
            Some(work) if !work.cached => txn::discard(&self.root, work),
            other => {
                drop(other);
                txn::abort(&self.root, self.tx)
            }
        };
        result.map(drop).with_context(|| format!(
            "cannot settle update {}; preserve .ref-setup and run verified ref-maint.exe recover", self.tx
        ))
    }

    fn fail<T>(&mut self, error: anyhow::Error) -> Result<T> {
        match self.cancel() {
            Ok(()) => Err(error),
            Err(cleanup) => Err(cleanup.context(format!("{error:#}"))),
        }
    }

    fn finish(mut self, cache_only: bool) -> Result<Option<Self>> {
        let work = self.work.take().context("missing update workspace")?;
        if cache_only {
            if let Err(e) = txn::cache(&self.root, work) {
                return self.fail(e.into());
            }
            self.armed = false;
            return Ok(None);
        }
        self.updater = match txn::prepare(&self.root, work) {
            Ok(path) => path,
            Err(e) => return self.fail(e.into()),
        };
        if let Err(e) = txn::validate(&self.root, self.tx, self.generation, self.sha) {
            return self.fail(e.into());
        }
        Ok(Some(self))
    }
}

impl Drop for ManagedStage {
    fn drop(&mut self) {
        if let Err(e) = self.cancel() {
            tracing::error!("{e:#}");
        }
    }
}

#[derive(Debug)]
pub(super) struct CleanDownloadFailure;

impl std::fmt::Display for CleanDownloadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("managed download stopped")
    }
}

struct DownloadGuard<'a> {
    stage: &'a mut ManagedStage,
    hub: &'a Arc<Hub>,
    cache_only: bool,
    armed: bool,
}

impl Drop for DownloadGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let failure = self.stage.cancel().err();
        let message = match &failure {
            Some(e) => format!("{e:#}"),
            None => "Managed download cancelled".into(),
        };
        tracing::warn!(tx = %self.stage.tx, "{message}");
        let hub = self.hub;
        if hub.shutdown.is_cancelled() {
            return;
        }
        {
            let mut st = lock(&hub.update.state);
            if st.phase != UpdatePhase::Downloading {
                return;
            }
            st.downloaded_bytes = 0;
            st.total_bytes = None;
            if self.cache_only && failure.is_none() {
                st.phase = UpdatePhase::Idle;
            } else {
                st.phase = UpdatePhase::Error;
                st.error = Some(message.clone());
            }
        }
        if !self.cache_only {
            super::fail_pending_update_tool(hub, &message);
        }
        hub.broadcast_update_status(&hub.update.status_for(true));
    }
}

// A detached blocking job still owns its workspace. Losing its waiter
// cannot establish clean cancellation or transfer transaction ownership.
async fn wait_blocking<T: Send + 'static>(
    hub: &Hub,
    cache_only: bool,
    job: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    struct Waiter<'a> {
        hub: &'a Hub,
        cache_only: bool,
        armed: bool,
    }
    impl Drop for Waiter<'_> {
        fn drop(&mut self) {
            if !self.armed {
                return;
            }
            let message = "Managed update waiter cancelled; verify preparation before retrying";
            tracing::warn!("{message}");
            if self.hub.shutdown.is_cancelled() {
                return;
            }
            if !self.cache_only {
                super::fail_pending_update_tool(self.hub, message);
            }
            {
                let mut state = lock(&self.hub.update.state);
                state.phase = UpdatePhase::Error;
                state.error = Some(message.into());
                state.downloaded_bytes = 0;
                state.total_bytes = None;
            }
            self.hub
                .broadcast_update_status(&self.hub.update.status_for(true));
        }
    }
    let mut waiter = Waiter {
        hub,
        cache_only,
        armed: true,
    };
    let result = tokio::task::spawn_blocking(job).await;
    waiter.armed = false;
    result?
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
    let owner = hub
        .update
        .checked_scope()
        .map_err(anyhow::Error::msg)?
        .context("managed installation required")?;
    let target = ref_proto::RELEASE_TARGET.context("release target required")?;
    ensure!(
        ref_proto::is_release_build()
            && !hub.update.is_mock
            && layout.kind == PackageKind::All
            && owner.app == layout.install_dir,
        "expected a managed all release"
    );
    install::managed_eligible(&owner, release, target).map_err(anyhow::Error::msg)?;
    let name = layout.expected_archive_name(&release.tag, target);
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == name)
        .context("missing all ZIP")?;
    let sha: Digest = asset
        .normalized_sha256()
        .context("missing SHA-256")?
        .parse()?;
    let spec = PackageSpec {
        tag: release.tag.clone(),
        display_version: semver::normalize_version(&release.tag),
        target: target.into(),
        archive_name: name,
        archive_sha256: sha,
    };
    let state = hub
        .update
        .state_dir
        .clone()
        .context("missing update state directory")?;
    let mut stage = wait_blocking(hub, cache_only, move || {
        let root = ref_win_install::lock(&owner, false)?;
        ensure!(
            txn::current_version(root.owner())? == ref_proto::APP_VERSION,
            "installed version changed"
        );
        ManagedStage::begin(root, &spec, &state)
    })
    .await?;
    if stage.work.as_ref().is_some_and(|w| !w.cached) {
        let mut guard = DownloadGuard {
            stage: &mut stage,
            hub,
            cache_only,
            armed: true,
        };
        let download = async {
            let work = guard
                .stage
                .work
                .as_mut()
                .context("missing download workspace")?;
            let (response, total) = apply::asset_response(asset, proxy).await?;
            ensure!(
                total.is_none_or(|n| n <= MAX_ARCHIVE_BYTES),
                "oversized archive"
            );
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
                asset,
                response,
                &mut work.archive,
                MAX_ARCHIVE_BYTES,
                progress,
            )
            .await?;
            work.archive.sync_all()?;
            progress(done);
            Ok::<_, anyhow::Error>(())
        };
        let result = tokio::select! {
            biased;
            _ = hub.shutdown.cancelled() => Err(anyhow!("server shutting down")),
            result = download => result,
        };
        guard.armed = false;
        if let Err(e) = result {
            return guard.stage.fail(e.context(CleanDownloadFailure));
        }
    }
    phase(hub, UpdatePhase::Verifying);
    if !cache_only {
        phase(hub, UpdatePhase::Extracting);
    }
    wait_blocking(hub, cache_only, move || stage.finish(cache_only)).await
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
    let mut stage = managed_stage(hub, release, layout, proxy, false)
        .await?
        .context("missing managed update preparation")?;
    phase(hub, UpdatePhase::Applying);
    let from_version = ref_proto::APP_VERSION.to_owned();
    let to_version = semver::normalize_version(&release.tag);
    let build = || -> Result<_> {
        let dir = resume::handoff_dir(state_dir, stage.root.owner().install_id, stage.tx)?;
        resume::reserve(&dir)?;
        let mut process = UpdatePlan {
            server_pid: std::process::id(),
            server_exe: layout.install_dir.join("ref-server.exe"),
            server_args: hub.opts.server_args.clone(),
            server_cwd: hub
                .opts
                .server_cwd
                .clone()
                .unwrap_or(std::env::current_dir()?),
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
        Ok((
            dir,
            ManagedPlan {
                install_id: stage.root.owner().install_id,
                tx_id: stage.tx,
                generation: stage.generation,
                archive_sha: stage.sha,
                process,
                created,
            },
        ))
    };
    let (dir, plan) = match build() {
        Ok(pair) => pair,
        Err(e) => return stage.fail(e),
    };
    let (mut stage, handoff) = wait_blocking(hub, false, move || {
        let launch = || -> Result<_> {
            let _image = txn::pin_helper(&stage.root, stage.tx)?;
            handoff::spawn_managed(&stage.updater, stage.root.writer(), &plan)
        };
        match launch() {
            Ok(channel) => Ok((stage, channel)),
            Err(e) => stage.fail(e),
        }
    })
    .await?;
    // No queue has been drained until the child has verified the complete
    // preparation and replied READY. No await/cancellation point before GO.
    let pending = lock(&hub.update.pending_update_tool).clone();
    let publish = |resume: &resume::UpdateResume| {
        let envelope = resume::ManagedResume {
            install_id: stage.root.owner().install_id,
            tx_id: stage.tx,
            resume: resume.clone(),
        };
        resume::publish_once(&resume::resume_path(&dir), &serde_json::to_vec(&envelope)?)
    };
    let suspended = match resume::suspend_with(hub, &from_version, &to_version, pending, publish) {
        Ok(suspended) => suspended,
        Err(e) => {
            handoff.reject();
            return stage.fail(e);
        }
    };
    match handoff.go() {
        Ok(()) => stage.armed = false,
        Err(handoff::GoFailure::NotSent(e)) => {
            resume::restore_suspended_queues(hub, suspended.sessions);
            let error = match resume::discard_ungranted(&dir, stage.tx) {
                Ok(()) => anyhow!("GO not sent: {e}"),
                Err(cleanup) => anyhow!("GO not sent: {e}; cannot remove stale resume: {cleanup}"),
            };
            return stage.fail(error);
        }
        Err(handoff::GoFailure::Uncertain(e)) => {
            stage.armed = false;
            let message = format!(
                "GO for {} uncertain: {e}; stop and verify .ref-setup offline",
                stage.tx
            );
            tracing::error!("{message}");
            hub.update.set_post_update_error(message);
            hub.broadcast_update_status(&hub.update.status_for(true));
            hub.shutdown.cancel();
            return Ok(());
        }
    }
    drop(stage);
    hub.broadcast_update_applying(from_version, to_version, true);
    tokio::time::sleep(super::APPLY_FLUSH_GRACE).await;
    hub.shutdown.cancel();
    Ok(())
}

fn report(dir: &Path, result: &ManagedResult) -> Result<()> {
    resume::publish_once(&resume::result_path(dir), &serde_json::to_vec(result)?)
        .context("cannot publish final restart feedback")
}

fn check_decision(owner: &Identity, result: &ManagedResult, decision: Decision) -> Result<()> {
    let last = txn::last(owner)?.context("missing maintenance decision")?;
    ensure!(
        last.tx_id == result.tx_id
            && last.decision == decision
            && last.from_version == result.from_version
            && last.to_version == result.to_version,
        "stale maintenance decision"
    );
    let expected = if decision == Decision::Committed {
        &result.to_version
    } else {
        &result.from_version
    };
    ensure!(
        txn::current_version(owner)? == *expected,
        "unexpected installed version"
    );
    Ok(())
}

fn decide(
    root: &mut Locked,
    processes: &[process::ProcessRef],
    result: &ManagedResult,
) -> Result<Outcome> {
    if let Err(e) = process::wait(root, processes) {
        txn::abort(root, result.tx_id).with_context(|| format!("{e:#}; cannot cancel update"))?;
        return Err(e);
    }
    let outcome = txn::apply(root, result.tx_id)?;
    ensure!(
        outcome.tx_id == result.tx_id
            && outcome.from_version == result.from_version
            && outcome.to_version == result.to_version,
        "unexpected maintenance result"
    );
    ensure!(outcome.decision != Decision::Cancelled, "update cancelled");
    Ok(outcome)
}

fn restart(
    owner: &Identity,
    plan: &UpdatePlan,
    outcome: &Outcome,
    processes: &[process::ProcessRef],
    result: &mut ManagedResult,
) -> Result<()> {
    let guard =
        ref_sys::install_gate::enter_product(&plan.server_exe)?.context("missing installation")?;
    ensure!(
        guard.owner() == owner,
        "installation changed before restart"
    );
    check_decision(owner, result, outcome.decision)?;
    process::relaunch_managed(owner, plan, outcome, processes, &mut result.receiver)
}

/// Hidden helper mode. No path, archive, version or PID from IPC supplies the
/// installation identity. `adopt` derives it from the verified updater image.
pub fn run_managed(nonce: &str) -> Result<()> {
    let (channel, writer, mut plan) = handoff::Channel::receive(nonce)?;
    let mut root = ref_win_install::adopt(plan.tx_id, writer)?;
    ensure!(
        root.owner().install_id == plan.install_id,
        "wrong installation"
    );
    txn::validate(&root, plan.tx_id, plan.generation, plan.archive_sha)?;
    let ctx = &mut plan.process;
    ensure!(
        ctx.from_version == ref_proto::APP_VERSION && ref_proto::is_release_build(),
        "wrong updater version"
    );
    let state_dir = ref_proto::state_dir().map_err(anyhow::Error::msg)?;
    ensure!(ctx.state_dir == state_dir, "wrong session state directory");
    let dir = resume::handoff_dir(&state_dir, plan.install_id, plan.tx_id)?;
    let processes = process::verify(ctx, &plan.created, &root.owner().app)?;
    channel.ready()?;

    let owner = root.owner().clone();
    let mut result = ManagedResult {
        install_id: owner.install_id,
        tx_id: plan.tx_id,
        from_version: ctx.from_version.clone(),
        to_version: ctx.to_version.clone(),
        created_at_ms: 0,
        decision: None,
        restart: Restart::NotAttempted,
        receiver: None,
        error: None,
    };
    // Keep exactly one writer reference across the exclusive -> shared run
    // transition and final publication. No fallible early return after GO.
    let _writer_lease;
    let status = match decide(&mut root, &processes, &result) {
        Err(e) => {
            let cancelled = check_decision(&owner, &result, Decision::Cancelled);
            let message = match cancelled {
                Ok(()) => {
                    result.decision = Some(Decision::Cancelled);
                    "Update cancelled; automatic restart skipped"
                }
                Err(_) => {
                    "Installation uncertain; preserve .ref-setup and run verified ref-maint.exe recover"
                }
            };
            result.error = Some(message.into());
            Err(e.context(message))
        }
        Ok(outcome) => {
            result.decision = Some(outcome.decision);
            let rolled_back = outcome.decision == Decision::RolledBack;
            let lease = root
                .writer()
                .try_clone()
                .map_err(anyhow::Error::from)
                .and_then(|file| {
                    handoff::private_disk(&file)?;
                    Ok(file)
                });
            let attempt = match lease {
                Ok(file) => {
                    _writer_lease = file;
                    drop(root);
                    restart(&owner, ctx, &outcome, &processes, &mut result)
                }
                Err(e) => Err(e),
            };
            match attempt {
                Ok(()) => {
                    result.restart = Restart::Started;
                    if rolled_back {
                        result.error =
                            Some("Update rolled back; previous version restarted".into());
                        Err(anyhow!("update rolled back"))
                    } else {
                        Ok(())
                    }
                }
                Err(e) => {
                    result.restart = Restart::Failed;
                    let message = if rolled_back {
                        "Update rolled back but restart failed"
                    } else {
                        "Update committed but restart failed"
                    };
                    result.error = Some(message.into());
                    Err(e.context(message))
                }
            }
        }
    };
    result.created_at_ms = ref_proto::now_ms();
    report(&dir, &result).with_context(|| {
        result
            .error
            .clone()
            .unwrap_or_else(|| "restart completed".into())
    })?;
    status
}

#[cfg(all(test, ref_setup_fixture))]
mod tests {
    use std::io::Write;

    use super::*;

    #[tokio::test]
    async fn cancel_partial_download() -> Result<()> {
        let base = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
        let owner = super::super::fixture_owner(&base.join("handoff").join("ref"));
        let name = format!("ref-all-v0.0.2-{}.zip", owner.target);
        let archive = base.join(&name);
        let bytes = std::fs::read(&archive)?;
        let spec = PackageSpec {
            tag: "v0.0.2".into(),
            display_version: "0.0.2".into(),
            target: owner.target.clone(),
            archive_name: name,
            archive_sha256: apply::compute_file_sha256(&archive)?.parse()?,
        };
        let state = base.join("handoff").join("test-state");
        let begin = || -> Result<_> {
            ManagedStage::begin(ref_win_install::lock(&owner, false)?, &spec, &state)
        };
        let mut opts = crate::HubOptions::new(base.join("handoff").join("test-data"));
        opts.home = None;
        opts.state_dir = Some(state.clone());
        let hub = Hub::new(opts);
        phase(&hub, UpdatePhase::Downloading);
        let (running, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (finished, settled) = tokio::sync::oneshot::channel();
        let job = {
            let (owner, spec, state) = (owner.clone(), spec.clone(), state.clone());
            move || -> Result<()> {
                let stage =
                    ManagedStage::begin(ref_win_install::lock(&owner, false)?, &spec, &state)?;
                running.send(()).unwrap();
                wait.recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
                drop(stage);
                finished.send(()).unwrap();
                Ok(())
            }
        };
        let mut first = Box::pin(wait_blocking(&hub, false, job));
        assert!(futures_util::poll!(&mut first).is_pending());
        ready.await?;
        drop(first);
        assert_eq!(lock(&hub.update.state).phase, UpdatePhase::Error);
        assert!(ref_win_install::lock(&owner, false).is_err_and(|e| e.writer_busy()));
        release.send(()).unwrap();
        settled.await?;
        for cache_only in [true, false] {
            for count in [0, bytes.len() / 2, bytes.len()] {
                let mut stage = begin()?;
                let tx = stage.tx;
                phase(&hub, UpdatePhase::Downloading);
                let mut pending = Box::pin(async {
                    let guard = DownloadGuard {
                        stage: &mut stage,
                        hub: &hub,
                        cache_only,
                        armed: true,
                    };
                    guard
                        .stage
                        .work
                        .as_mut()
                        .unwrap()
                        .archive
                        .write_all(&bytes[..count])
                        .unwrap();
                    std::future::pending::<()>().await;
                    drop(guard);
                });
                assert!(futures_util::poll!(&mut pending).is_pending());
                drop(pending);
                assert!(!stage.armed && stage.work.is_none());
                drop(stage);
                let last = txn::last(&owner)?.unwrap();
                assert_eq!(last.tx_id, tx);
                assert_eq!(last.decision, Decision::Cancelled);
                let expected = if cache_only {
                    UpdatePhase::Idle
                } else {
                    UpdatePhase::Error
                };
                assert_eq!(lock(&hub.update.state).phase, expected);
            }
        }
        let mut stage = begin()?;
        stage.work.as_mut().unwrap().archive.write_all(b"partial")?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            tx.send(()).unwrap();
            std::future::pending::<()>().await;
            drop(stage);
        });
        rx.await?;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());

        let stage = begin()?;
        let queued = move || stage.finish(false);
        drop(queued);
        let mut stage = begin()?;
        stage.work.as_mut().unwrap().archive.write_all(&bytes)?;
        phase(&hub, UpdatePhase::Verifying);
        let (started, running) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (finished, settled) = tokio::sync::oneshot::channel();
        let mut outer = Box::pin(wait_blocking(&hub, true, move || {
            started.send(()).unwrap();
            wait.recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            assert!(stage.finish(true)?.is_none());
            finished.send(()).unwrap();
            Ok(())
        }));
        assert!(futures_util::poll!(&mut outer).is_pending());
        running.await?;
        drop(outer);
        assert_eq!(lock(&hub.update.state).phase, UpdatePhase::Error);
        release.send(()).unwrap();
        settled.await?;
        let mut cached = begin()?;
        assert!(cached.work.as_ref().unwrap().cached);
        assert!(cached.fail::<()>(anyhow!("explicit failure")).is_err());
        assert!(!cached.armed);
        drop(cached);
        let root = ref_win_install::lock(&owner, true)?;
        assert_eq!(txn::recover(&root)?.decision, Decision::Cancelled);
        assert!(txn::collect(&root)?.is_empty());
        Ok(())
    }
}
