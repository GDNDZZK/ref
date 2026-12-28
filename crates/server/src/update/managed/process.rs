use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use ref_win_install::{Decision, ErrorKind, Identity, Locked, Outcome, txn};
use windows_sys::Win32::Foundation::{FILETIME, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};

use crate::update::apply::{
    PROCESS_EXIT_WAIT, PROCESS_POLL_INTERVAL, SERVER_READY_WAIT, UpdatePlan,
    build_detached_command, managed_client_name,
};

pub(super) struct ProcessRef {
    handle: OwnedHandle,
    created: u64,
}

impl ProcessRef {
    fn exited(&self) -> Result<bool> {
        // SAFETY: a live process handle with SYNCHRONIZE access.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error().into()),
        }
    }
}

#[derive(Debug)]
struct ProcessGone;

impl std::fmt::Display for ProcessGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("process no longer exists")
    }
}

/// A verifiable foreign frontend may disconnect, but never belongs to our
/// relaunch list. Failure to query a claimed local process is not a mismatch.
fn owned_process(pid: u32, expected: &Path) -> Result<Option<ProcessRef>> {
    let mut name = vec![0u16; 32768];
    let mut len = name.len() as u32;
    let [mut birth, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: check OpenProcess before taking ownership. Name and time buffers
    // are writable for the entire query; no process modification rights.
    let handle = unsafe {
        let raw = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if raw.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER as i32)
            {
                return Err(error).context(ProcessGone);
            }
            return Err(error).context("cannot verify ref process");
        }
        let handle = OwnedHandle::from_raw_handle(raw);
        if QueryFullProcessImageNameW(raw, 0, name.as_mut_ptr(), &mut len) == 0
            || GetProcessTimes(raw, &mut birth, &mut exit, &mut kernel, &mut user) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        handle
    };
    let path = PathBuf::from(OsString::from_wide(&name[..len as usize]));
    // Never open an untrusted process's path (it may be outside this tree).
    if dunce::simplified(&path) != dunce::simplified(expected) {
        return Ok(None);
    }
    Ok(Some(ProcessRef {
        handle,
        created: (u64::from(birth.dwHighDateTime) << 32) | u64::from(birth.dwLowDateTime),
    }))
}

pub(in crate::update) fn is_receiver(app: &Path, receiver: Option<(u32, u64)>) -> Result<bool> {
    let Some((pid, created)) = receiver else {
        return Ok(true);
    };
    ensure!(pid != 0 && created != 0, "invalid restart receiver");
    let server = match owned_process(pid, &app.join("ref-server.exe")) {
        Ok(Some(server)) => server,
        Ok(None) => bail!("unexpected receiver image"),
        Err(e) if e.is::<ProcessGone>() => return Ok(true),
        Err(e) => return Err(e),
    };
    ensure!(
        created == server.created,
        "restart receiver identity changed"
    );
    Ok(pid == std::process::id() || server.exited()?)
}

pub(super) fn verify_server(pid: u32, image: &Path, created: u64) -> Result<()> {
    let server = owned_process(pid, image)?.context("wrong update server image")?;
    ensure!(
        server.created == created && !server.exited()?,
        "update server changed"
    );
    Ok(())
}

pub(super) fn capture(plan: &mut UpdatePlan) -> Result<Vec<u64>> {
    let server = owned_process(plan.server_pid, &plan.server_exe)?.context("foreign server")?;
    let mut times = vec![server.created];
    for client in std::mem::take(&mut plan.clients) {
        let expected = plan.install_dir.join(managed_client_name(&client.kind)?);
        if let Some(process) = owned_process(client.pid, &expected)? {
            times.push(process.created);
            plan.clients.push(client);
        }
    }
    Ok(times)
}

pub(super) fn verify(plan: &mut UpdatePlan, times: &[u64], app: &Path) -> Result<Vec<ProcessRef>> {
    plan.install_dir = app.to_owned();
    plan.server_exe = app.join("ref-server.exe");
    let mut refs =
        vec![owned_process(plan.server_pid, &plan.server_exe)?.context("wrong server image")?];
    for client in &mut plan.clients {
        client.exe = app.join(managed_client_name(&client.kind)?);
        refs.push(owned_process(client.pid, &client.exe)?.context("wrong client image")?);
    }
    ensure!(
        refs.iter().map(|p| p.created).eq(times.iter().copied()),
        "ref process changed during handoff"
    );
    Ok(refs)
}

pub(super) fn wait(root: &mut Locked, processes: &[ProcessRef]) -> Result<()> {
    let deadline = Instant::now() + PROCESS_EXIT_WAIT;
    for process in processes {
        while !process.exited()? {
            ensure!(
                Instant::now() < deadline,
                "timed out waiting for ref to exit; close all ref processes and retry"
            );
            std::thread::sleep(PROCESS_POLL_INTERVAL);
        }
    }
    loop {
        match root.exclusive_run() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind == ErrorKind::Busy && Instant::now() < deadline => {
                std::thread::sleep(PROCESS_POLL_INTERVAL);
            }
            Err(e) => {
                return Err(e).context("cannot acquire run.lock; close all instances and retry");
            }
        }
    }
}

fn relaunch_version<'a>(plan: &'a UpdatePlan, decision: Decision) -> Result<&'a str> {
    match decision {
        Decision::Committed => Ok(&plan.to_version),
        Decision::RolledBack => Ok(&plan.from_version),
        Decision::Cancelled => bail!("cancelled updates cannot restart automatically"),
    }
}

pub(super) fn relaunch_managed(
    owner: &Identity,
    plan: &UpdatePlan,
    outcome: &Outcome,
    processes: &[ProcessRef],
    receiver: &mut Option<(u32, u64)>,
) -> Result<()> {
    let expected = relaunch_version(plan, outcome.decision)?;
    ensure!(processes[0].exited()?, "old server still running");
    let _server = txn::pin_entry(owner, "ref-server.exe")?;
    let started = ref_proto::now_ms();
    let mut server =
        build_detached_command(&plan.server_exe, &plan.server_args, Some(&plan.server_cwd))
            .spawn()?;
    let pid = server.id();
    // A process was created. If its image cannot be verified, publish an
    // explicitly invalid receiver rather than authorizing a manual takeover.
    *receiver = Some((pid, 0));
    let child =
        owned_process(pid, &plan.server_exe)?.context("unexpected server image after restart")?;
    *receiver = Some((pid, child.created));
    let path = plan.state_dir.join("instances").join(format!("{pid}.json"));
    let deadline = Instant::now() + SERVER_READY_WAIT;
    loop {
        if child.exited()? || server.try_wait()?.is_some() {
            bail!("server exited during restart");
        }
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(info) = serde_json::from_slice::<ref_proto::InstanceInfo>(&bytes)
            && info.pid == pid
            && info.started_at >= started
        {
            ensure!(
                info.version == expected,
                "unexpected server version after restart"
            );
            break;
        }
        ensure!(Instant::now() < deadline, "server restart timed out");
        std::thread::sleep(PROCESS_POLL_INTERVAL);
    }
    for (client, old) in plan.clients.iter().zip(&processes[1..]) {
        if matches!(client.kind.as_str(), "ref-web" | "ref-gui") && old.exited()? {
            let _image = txn::pin_entry(owner, managed_client_name(&client.kind)?)?;
            build_detached_command(&client.exe, &client.relaunch_args, client.cwd.as_deref())
                .spawn()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_never_relaunches() {
        let plan = UpdatePlan {
            server_pid: 1,
            server_exe: PathBuf::new(),
            server_args: Vec::new(),
            server_cwd: PathBuf::new(),
            clients: Vec::new(),
            install_dir: PathBuf::new(),
            staging_root: PathBuf::new(),
            backup_dir: PathBuf::new(),
            macos_app_only: false,
            state_dir: PathBuf::new(),
            from_version: "1".into(),
            to_version: "2".into(),
        };
        assert!(relaunch_version(&plan, Decision::Cancelled).is_err());
        assert_eq!(relaunch_version(&plan, Decision::RolledBack).unwrap(), "1");
        assert_eq!(relaunch_version(&plan, Decision::Committed).unwrap(), "2");
    }

    #[test]
    fn verifies_image_and_creation_time_instead_of_trusting_pid() {
        let pid = std::process::id();
        let image = std::env::current_exe().unwrap();
        let process = owned_process(pid, &image).unwrap().unwrap();
        assert!(!process.exited().unwrap());
        assert!(process.created > 0);
        assert_eq!(
            owned_process(pid, &image).unwrap().unwrap().created,
            process.created
        );
        assert!(
            owned_process(pid, &image.with_file_name("foreign.exe"))
                .unwrap()
                .is_none()
        );
        assert!(owned_process(0, &image).is_err());
    }
}
