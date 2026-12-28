//! Standalone Windows console launcher. Not part of the portable payload.

use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::process::{self, Command};

const START_FAILED: i32 = 127;
const WAIT_FAILED: i32 = 126;
const ERROR_SHARING_VIOLATION: i32 = 32;
const CTRL_C_EVENT: u32 = 0;
const CTRL_BREAK_EVENT: u32 = 1;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_SHARE_READ: u32 = 1;
const FILE_STANDARD_INFO: i32 = 1;

// MetadataExt::number_of_links is not available on stable Rust.
#[repr(C)]
#[derive(Default)]
struct FileStandardInfo {
    allocation_size: i64,
    end_of_file: i64,
    links: u32,
    delete_pending: u8,
    directory: u8,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(
        file: RawHandle,
        class: i32,
        info: *mut FileStandardInfo,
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

fn open_regular(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid_layout());
    }

    let mut info = FileStandardInfo::default();
    // SAFETY: the handle is live and the class, buffer and size describe FILE_STANDARD_INFO.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_STANDARD_INFO,
            &mut info,
            size_of::<FileStandardInfo>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // In particular, the TUI must not be a hard link back to this launcher.
    if info.links != 1 {
        return Err(invalid_layout());
    }
    Ok(file)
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
    for dir in bin.ancestors() {
        let metadata = fs::symlink_metadata(dir)?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid_layout());
        }
    }
    let app = bin.ancestors().nth(2).ok_or_else(invalid_layout)?;
    open_regular(launcher)?;
    Ok(app.join("ref.exe"))
}

fn run(target: &Path, args: impl Iterator<Item = OsString>) -> io::Result<i32> {
    // Clear any inherited ignore flag. Only our handler (not inherited) eats console events.
    // SAFETY: both calls use documented handlers with process lifetime and Win32 ABI.
    unsafe {
        if SetConsoleCtrlHandler(None, 0) == 0 || SetConsoleCtrlHandler(Some(handle_ctrl), 1) == 0 {
            return Err(io::Error::last_os_error());
        }
    }

    // File::options creates non-inheritable handles. Keep all three through spawn,
    // then let the real TUI own its run guard without blocking self-update here.
    let mut child = {
        let app = target.parent().ok_or_else(invalid_layout)?;
        let _lock = open_regular(&app.join(r".ref-setup\run.lock"))?;
        let _server = open_regular(&app.join("ref-server.exe"))?;
        let _tui = open_regular(target)?;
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
    let result = env::current_exe()
        .and_then(|launcher| resolve_target(&launcher))
        .and_then(|target| run(&target, env::args_os().skip(1)));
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
