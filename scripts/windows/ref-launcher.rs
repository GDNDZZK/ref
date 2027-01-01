//! Standalone Windows console launcher. Not part of the portable payload.

use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::process::{self, Command};

const START_FAILED: i32 = 127;
const WAIT_FAILED: i32 = 126;
const ERROR_SHARING_VIOLATION: i32 = 32;
const CTRL_C_EVENT: u32 = 0;
const CTRL_BREAK_EVENT: u32 = 1;
const FILE_SHARE_READ: u32 = 1;
const FILE_ID_INFO: i32 = 18;

#[repr(C)]
#[derive(Default, PartialEq, Eq)]
struct FileIdInfo {
    volume_serial: u64,
    file_id: [u8; 16],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(
        file: RawHandle,
        class: i32,
        info: *mut FileIdInfo,
        size: u32,
    ) -> i32;
    fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
}

unsafe extern "system" fn handle_ctrl(event: u32) -> i32 {
    i32::from(matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT))
}

fn invalid_layout() -> io::Error {
    io::Error::other("invalid ref installation layout")
}

fn open_file(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid_layout());
    }
    Ok(file)
}

fn file_id(file: &File) -> io::Result<FileIdInfo> {
    let mut info = FileIdInfo::default();
    // SAFETY: the handle is live and the class, buffer and size describe FILE_ID_INFO.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_ID_INFO,
            &mut info,
            size_of::<FileIdInfo>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn resolve_target(launcher: &Path) -> io::Result<PathBuf> {
    if !launcher.is_absolute() {
        return Err(invalid_layout());
    }
    let mut part = launcher;
    for name in ["ref.exe", "bin", ".ref-setup", "ref"] {
        let leaf = part.file_name().ok_or_else(invalid_layout)?;
        if !leaf.eq_ignore_ascii_case(name) {
            return Err(invalid_layout());
        }
        part = part.parent().ok_or_else(invalid_layout)?;
    }
    let bin = launcher.parent().ok_or_else(invalid_layout)?;
    let app = bin.ancestors().nth(2).ok_or_else(invalid_layout)?;
    Ok(app.join("ref.exe"))
}

fn run(launcher: &Path, target: &Path, args: impl Iterator<Item = OsString>) -> io::Result<i32> {
    // Clear any inherited ignore flag. Only our handler (not inherited) eats console events.
    // SAFETY: both calls use documented handlers with process lifetime and Win32 ABI.
    unsafe {
        if SetConsoleCtrlHandler(None, 0) == 0 || SetConsoleCtrlHandler(Some(handle_ctrl), 1) == 0 {
            return Err(io::Error::last_os_error());
        }
    }

    // File::options creates non-inheritable handles. Keep them through spawn,
    // then let the real TUI own its run guard without blocking self-update here.
    let mut child = {
        let app = target.parent().ok_or_else(invalid_layout)?;
        let _lock = open_file(&app.join(r".ref-setup\run.lock"))?;
        let _server = open_file(&app.join("ref-server.exe"))?;
        let self_exe = open_file(launcher)?;
        let tui = open_file(target)?;
        // Never recursively launch ourselves if target is linked back to this launcher.
        if file_id(&self_exe)? == file_id(&tui)? {
            return Err(invalid_layout());
        }
        Command::new(target).args(args).spawn()?
    };
    match child.wait().map(|status| status.code()) {
        Ok(Some(code)) => Ok(code),
        _ => Ok(failure(WAIT_FAILED, "could not wait for the installed TUI")),
    }
}

fn failure(code: i32, message: &str) -> i32 {
    // A closed stderr pipe must not replace the failure code or contaminate stdout.
    if writeln!(io::stderr().lock(), "ref: {message}").is_err() {
        process::exit(code);
    }
    code
}

fn main() {
    let result = env::current_exe().and_then(|launcher| {
        let target = resolve_target(&launcher)?;
        run(&launcher, &target, env::args_os().skip(1))
    });
    let code = match result {
        Ok(code) => code,
        Err(error) => {
            let message = if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
                "installation is busy; retry after maintenance"
            } else if error.kind() == io::ErrorKind::NotFound {
                r"installation file missing; retry later or run .\.ref-setup\ref-maint.exe recover from the ref installation directory"
            } else {
                "cannot start the installed TUI; check the installation"
            };
            failure(START_FAILED, message)
        }
    };
    process::exit(code);
}
