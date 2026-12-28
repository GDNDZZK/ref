//! No argv, secrets or plan on disk. Parent retains the same exclusive writer
//! object until GO succeeds. The helper is read-only until it consumes GO.
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
    SetHandleInformation,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
use windows_sys::Win32::System::Pipes::{
    CreatePipe, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, PeekNamedPipe,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, InitializeProcThreadAttributeList,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTUPINFOEXW, UpdateProcThreadAttribute,
};

use super::ManagedPlan;

const MAX_PLAN: usize = 512 * 1024;
const READY_TIMEOUT: Duration = Duration::from_secs(90);

fn ok(result: i32) -> io::Result<()> {
    if result == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn pipe(capacity: u32) -> io::Result<(File, File)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: successful CreatePipe transfers both distinct handles to us.
    unsafe {
        ok(CreatePipe(&mut read, &mut write, null(), capacity))?;
        Ok((File::from_raw_handle(read), File::from_raw_handle(write)))
    }
}

fn duplicate(raw: HANDLE, inherit: bool) -> io::Result<OwnedHandle> {
    let mut copy = null_mut();
    // SAFETY: DuplicateHandle validates the source. Only own the newly created
    // handle, never take ownership of arbitrary CLI-supplied handle numbers.
    unsafe {
        let me = GetCurrentProcess();
        ok(DuplicateHandle(me, raw, me, &mut copy, 0, inherit as i32, DUPLICATE_SAME_ACCESS))?;
        Ok(OwnedHandle::from_raw_handle(copy))
    }
}

fn launch(exe: &Path, writer: &File, input: &File, output: &File) -> Result<OwnedHandle> {
    let image: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut size = 0;
    // SAFETY: null list asks for allocation size. Word storage provides the
    // alignment required by the opaque Win32 attribute list.
    unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
    ensure!(size > 0, "missing process attribute list size");
    let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = storage.as_mut_ptr().cast();
    let copies = [
        duplicate(writer.as_raw_handle(), true)?,
        duplicate(input.as_raw_handle(), true)?,
        duplicate(output.as_raw_handle(), true)?,
    ];
    let handles = copies.each_ref().map(AsRawHandle::as_raw_handle);
    let [lock, read, write] = handles.map(|h| h as usize);
    #[cfg(not(test))]
    let args = "--apply-owned ";
    // The test executable has libtest's main, not the server's CLI. Pass the
    // capabilities through a non-matching skip filter for just the child test.
    #[cfg(test)]
    let args = "--exact update::managed::handoff::tests::inherited_round_trip --skip child-handles:";
    let mut command: Vec<u16> = format!("updater.exe {args}{lock},{read},{write}")
        .encode_utf16().chain([0]).collect();
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: list, handles, image and writable command remain alive until
    // CreateProcessW returns. The explicit absolute image avoids PATH search.
    unsafe {
        let list = startup.lpAttributeList;
        ok(InitializeProcThreadAttributeList(list, 1, 0, &mut size))?;
        let result = ok(UpdateProcThreadAttribute(
            list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(), size_of_val(&handles), null_mut(), null(),
        )).and_then(|()| ok(CreateProcessW(
            image.as_ptr(), command.as_mut_ptr(), null(), null(), 1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
            null(), null(), &startup.StartupInfo, &mut process,
        )));
        DeleteProcThreadAttributeList(list);
        result?;
        drop(OwnedHandle::from_raw_handle(process.hThread));
        Ok(OwnedHandle::from_raw_handle(process.hProcess))
    }
}

pub(super) struct Handoff {
    command: File,
    _child: OwnedHandle,
}

impl Handoff {
    pub(super) fn go(mut self) -> Result<()> {
        self.command.write_all(b"G").context("cannot signal GO")
    }
}

pub(super) fn spawn_managed(exe: &Path, writer: &File, plan: &ManagedPlan) -> Result<Handoff> {
    let bytes = serde_json::to_vec(plan)?;
    ensure!(bytes.len() <= MAX_PLAN, "restart context too large");
    let (input, mut command) = pipe(MAX_PLAN as u32 + 16)?;
    let (mut status, output) = pipe(16)?;
    let child = launch(exe, writer, &input, &output)?;
    drop((input, output));
    command.write_all(&(bytes.len() as u32).to_le_bytes())?;
    command.write_all(&bytes)?;
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        let mut available = 0;
        // SAFETY: live read end of this one-use pipe, valid byte-count output.
        unsafe {
            ok(PeekNamedPipe(status.as_raw_handle(), null_mut(), 0, null_mut(), &mut available, null_mut()))
                .context("managed updater exited before READY")?;
        }
        if available > 0 {
            let mut ready = [0];
            status.read_exact(&mut ready)?;
            ensure!(ready == *b"R", "invalid updater READY");
            return Ok(Handoff { command, _child: child });
        }
        ensure!(Instant::now() < deadline, "timed out waiting for updater READY");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn inherited(value: &str, kind: u32) -> Result<File> {
    let raw = value.parse::<usize>()? as HANDLE;
    let mut flags = 0;
    // SAFETY: Win32 validates the supplied number; we do not dereference it.
    // Original handles remain process-scoped, but must never be passed on to
    // relaunched products. Only use owned, non-inheritable copies below.
    unsafe {
        ok(GetHandleInformation(raw, &mut flags))?;
        ensure!(flags & HANDLE_FLAG_INHERIT != 0 && GetFileType(raw) == kind, "invalid inherited handle");
        ok(SetHandleInformation(raw, HANDLE_FLAG_INHERIT, 0))?;
    }
    Ok(duplicate(raw, false)?.into())
}

pub(super) struct Channel {
    input: File,
    output: File,
}

impl Channel {
    pub(super) fn receive(args: &str) -> Result<(Self, File, ManagedPlan)> {
        let parts: Vec<_> = args.split(',').collect();
        ensure!(parts.len() == 3, "expected writer and two IPC handles");
        let writer = inherited(parts[0], FILE_TYPE_DISK)?;
        let mut input = inherited(parts[1], FILE_TYPE_PIPE)?;
        let output = inherited(parts[2], FILE_TYPE_PIPE)?;
        let (mut producer, mut consumer) = (0, 0);
        // SAFETY: both ends are checked pipes and the pid outputs are valid.
        unsafe {
            ok(GetNamedPipeClientProcessId(input.as_raw_handle(), &mut producer))?;
            ok(GetNamedPipeServerProcessId(output.as_raw_handle(), &mut consumer))?;
        }
        let mut length = [0; 4];
        input.read_exact(&mut length)?;
        let len = u32::from_le_bytes(length) as usize;
        ensure!(len > 0 && len <= MAX_PLAN, "invalid managed plan size");
        let mut bytes = vec![0; len];
        input.read_exact(&mut bytes)?;
        let plan: ManagedPlan = serde_json::from_slice(&bytes)?;
        ensure!(producer == consumer && producer == plan.process.server_pid, "wrong IPC peer");
        Ok((Self { input, output }, writer, plan))
    }

    pub(super) fn ready(mut self) -> Result<()> {
        self.output.write_all(b"R")?;
        let mut code = [0];
        self.input.read_exact(&mut code).context("lost updater parent before GO")?;
        ensure!(code == *b"G", "no authorization to apply");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_round_trip() -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        use crate::update::apply::UpdatePlan;
        use ref_win_install::{Digest, Id};

        if let Some(args) = std::env::args().find_map(|s| s.strip_prefix("child-handles:").map(str::to_owned)) {
            let (channel, writer, plan) = Channel::receive(&args)?;
            channel.ready()?;
            assert_eq!(writer.metadata()?.len(), 0);
            let err = File::open(&plan.process.state_dir).unwrap_err();
            assert_eq!(err.raw_os_error(), Some(32)); // parent has closed its copy
            return Ok(());
        }

        let image = std::env::current_exe()?;
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("ref-writer-{pid}-{}", crate::util::random_hex(12)));
        let writer = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).create_new(true).open(&path)?;
        let plan = ManagedPlan {
            install_id: Id([1; 16]),
            tx_id: Id([2; 16]),
            generation: 1,
            archive_sha: Digest([3; 32]),
            created: vec![1],
            process: UpdatePlan {
                server_pid: pid,
                server_exe: image.clone(),
                server_args: vec![],
                server_cwd: std::env::current_dir()?,
                clients: vec![],
                install_dir: Default::default(),
                staging_root: Default::default(),
                backup_dir: Default::default(),
                macos_app_only: false,
                state_dir: path.clone(),
                from_version: "1.0.0".into(),
                to_version: "2.0.0".into(),
            },
        };
        let handoff = spawn_managed(&image, &writer, &plan)?;
        let child = handoff._child.try_clone()?;
        drop(writer);
        handoff.go()?;
        let mut result = 1;
        // SAFETY: the test owns this process handle and exit-code storage.
        unsafe {
            assert_eq!(WaitForSingleObject(child.as_raw_handle(), 15_000), WAIT_OBJECT_0);
            ok(GetExitCodeProcess(child.as_raw_handle(), &mut result))?;
        }
        std::fs::remove_file(path)?;
        assert_eq!(result, 0);
        Ok(())
    }

    #[test]
    fn no_go_on_disconnect_or_wrong_byte() {
        for command in [None, Some(b'R'), Some(b'G')] {
            let (input, mut parent) = pipe(16).unwrap();
            let (mut status, output) = pipe(16).unwrap();
            if let Some(code) = command {
                parent.write_all(&[code]).unwrap();
            }
            drop(parent);
            let ready = Channel { input, output }.ready();
            assert_eq!(ready.is_ok(), command == Some(b'G'));
            let mut ack = [0];
            status.read_exact(&mut ack).unwrap();
            assert_eq!(ack, *b"R");
        }
    }

    #[test]
    fn rejects_non_inherited_or_non_pipe_handles() {
        assert!(Channel::receive("plan.json").is_err());
        assert!(Channel::receive("0,0,0").is_err());
        let (read, _write) = pipe(16).unwrap();
        let arg = (read.as_raw_handle() as usize).to_string();
        assert!(inherited(&arg, FILE_TYPE_PIPE).is_err());
        let copy = duplicate(read.as_raw_handle(), true).unwrap();
        let arg = (copy.as_raw_handle() as usize).to_string();
        assert!(inherited(&arg, FILE_TYPE_DISK).is_err());
        assert!(inherited(&arg, FILE_TYPE_PIPE).is_ok());
        assert!(inherited(&arg, FILE_TYPE_PIPE).is_err());
    }
}
