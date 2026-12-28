use super::{Config, MAX_BYTES, Permission, Result, Unavailable, limited_read};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

pub(super) fn path(src: &str) -> Result<PathBuf> {
    let uri = src
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("file:///"));
    let raw = if uri {
        if src.contains(['?', '#', '\\']) {
            return Err(Permission);
        }
        &src[if cfg!(windows) { 8 } else { 7 }..]
    } else {
        src
    };
    let mut decoded = String::new();
    for (index, segment) in raw.split('/').enumerate() {
        if index > 0 {
            decoded.push('/');
        }
        for escape in segment.split('%').skip(1) {
            let code = escape.get(..2).ok_or(Permission)?;
            if !code.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err(Permission);
            }
            if matches!(code.to_ascii_lowercase().as_str(), "2f" | "5c") {
                return Err(Permission);
            }
        }
        let piece = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .map_err(|_| Permission)?;
        decoded.push_str(&piece);
    }
    if decoded.is_empty() || decoded.chars().any(char::is_control) {
        return Err(Permission);
    }
    if decoded.starts_with("//") || decoded.starts_with('\\') {
        return Err(Permission);
    }
    let path = PathBuf::from(&decoded);
    if uri && !path.is_absolute() {
        return Err(Permission);
    }
    if cfg!(windows) {
        if path.has_root() && !path.is_absolute() {
            return Err(Permission);
        }
        let rest = if path.is_absolute() {
            &decoded[2..]
        } else {
            &decoded
        };
        if rest.contains(':') || rest.split(['/', '\\']).any(device_name) {
            return Err(Permission);
        }
    } else if decoded.contains('\\') || decoded.split('/').next().unwrap().contains(':') {
        return Err(Permission);
    }
    Ok(path)
}

fn device_name(part: &str) -> bool {
    let name = part
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        name.as_str(),
        "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
    ) || name
        .strip_prefix("COM")
        .or_else(|| name.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn check(cfg: &Config, agent: &str, path: &Path) -> Result<()> {
    let subject = path.to_str().ok_or(Permission)?;
    #[cfg(windows)]
    let action = cfg.preview_read_for(agent, subject);
    #[cfg(not(windows))]
    let action = cfg.permission_for(agent, "read", subject);
    if action == ref_config::Action::Allow {
        Ok(())
    } else {
        Err(Permission)
    }
}

pub(super) fn read_local(
    cwd: &Path,
    path: &Path,
    cfg: &Config,
    agent: &str,
    sandbox: Option<&Path>,
) -> Result<Vec<u8>> {
    check(cfg, agent, path)?;
    // Components removes redundant dots, but keeps `..` after potential symlinks.
    let input: PathBuf = cwd.join(path).components().collect();
    check(cfg, agent, &input)?;
    if let Some(root) = sandbox {
        let relative = input.strip_prefix(root).map_err(|_| Permission)?;
        if relative
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(Permission);
        }
    }
    #[cfg(unix)]
    let file = if sandbox.is_some() {
        // Never canonicalize through a mock link, even for a metadata lookup.
        walk_no_follow(&input).map_err(|_| Permission)?
    } else {
        let entry = resolve_entry(&input)?;
        check(cfg, agent, &entry)?;
        let target = resolve(&entry)?;
        check(cfg, agent, &target)?;
        let file = open_checked(&target)?;
        if resolve_entry(&input)? != entry || resolve(&entry)? != target {
            return Err(Permission);
        }
        file
    };
    #[cfg(windows)]
    let file = {
        let (target, handle) = pin_target(&input, sandbox.is_none(), cfg, agent)?;
        check(cfg, agent, &target)?;
        if let Some(root) = sandbox
            && !target.starts_with(root)
        {
            return Err(Permission);
        }
        reopen(&handle)?
    };
    let metadata = file.metadata().map_err(|_| Unavailable)?;
    if !metadata.is_file() {
        return Err(Permission);
    }
    if metadata.len() > MAX_BYTES as u64 {
        return Err(super::Limit);
    }
    limited_read(file)
}

#[cfg(unix)]
fn resolve(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).map_err(|_| Unavailable)
}

// Resolve `..` and directory symlinks, but authorize the last name before following it.
#[cfg(unix)]
fn resolve_entry(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().ok_or(Permission)?;
    let name = path.file_name().ok_or(Permission)?;
    Ok(resolve(parent)?.join(name))
}

/// Walk the canonical path without following a replacement symlink. Match the open
/// descriptor to the object we authorized, including its device, before reading.
#[cfg(unix)]
fn open_checked(target: &Path) -> Result<File> {
    use std::os::unix::fs::MetadataExt;

    let before = fs::symlink_metadata(target).map_err(|_| Unavailable)?;
    if !before.is_file() {
        return Err(Permission);
    }
    let file = walk_no_follow(target)?;
    let opened = file.metadata().map_err(|_| Unavailable)?;
    if (opened.dev(), opened.ino()) != (before.dev(), before.ino()) {
        return Err(Permission);
    }
    Ok(file)
}

#[cfg(unix)]
fn walk_no_follow(target: &Path) -> Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    let mut file = File::open("/").map_err(|_| Unavailable)?;
    let mut parts = target.iter().skip(1).peekable();
    while let Some(part) = parts.next() {
        let name = CString::new(part.as_bytes()).map_err(|_| Permission)?;
        let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        if parts.peek().is_some() {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: both the directory fd and the NUL-terminated name live across openat.
        let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(Unavailable);
        }
        // SAFETY: openat returned a new owned descriptor.
        file = unsafe { File::from_raw_fd(fd) };
    }
    Ok(file)
}

#[cfg(windows)]
fn pin_target(path: &Path, follow: bool, cfg: &Config, agent: &str) -> Result<(PathBuf, File)> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, GetDriveTypeW,
    };

    // Keep ancestors pinned against replacement until we hold the target handle.
    // Inspect each reparse point itself before allowing any traversal through it.
    let mut pending = path.to_owned();
    let mut guards = Vec::new();
    for _ in 0..64 {
        let mut parts = pending.components();
        let Some(Component::Prefix(prefix)) = parts.next() else {
            return Err(Permission);
        };
        if !matches!(prefix.kind(), Prefix::Disk(_)) || parts.next() != Some(Component::RootDir) {
            return Err(Permission);
        }
        let mut current = PathBuf::from(prefix.as_os_str()).join("\\");
        let drive: Vec<u16> = current.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: drive is a NUL-terminated drive root. Only local disks and RAM disks.
        if !matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3 | 6) {
            return Err(Permission);
        }
        let mut next = None;
        while let Some(part) = parts.next() {
            if part == Component::ParentDir {
                current.pop();
                continue;
            }
            let name = part.as_os_str().to_str().ok_or(Permission)?;
            if name.contains(':') || device_name(name) || name.ends_with([' ', '.']) {
                return Err(Permission);
            }
            current.push(part);
            let last = parts.as_path().as_os_str().is_empty();
            if last {
                check(cfg, agent, &current)?;
            }
            let file = File::options()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
                .open(&current)
                .map_err(|_| Unavailable)?;
            let meta = file.metadata().map_err(|_| Unavailable)?;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                if !follow {
                    return Err(Permission);
                }
                let link = fs::read_link(&current).map_err(|_| Permission)?;
                current.pop();
                next = Some(current.join(dunce::simplified(&link)).join(parts.as_path()));
                guards.push(file);
                break;
            }
            if last {
                return Ok((handle_path(&file)?, file));
            }
            if !meta.is_dir() {
                return Err(Unavailable);
            }
            current = handle_path(&file)?;
            guards.push(file);
        }
        pending = next.ok_or(Permission)?;
    }
    Err(Permission)
}

#[cfg(windows)]
fn reopen(handle: &File) -> Result<File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_SHARE_READ, ReOpenFile};

    if !handle.metadata().map_err(|_| Unavailable)?.is_file() {
        return Err(Permission);
    }
    // SAFETY: the metadata handle stays live. ReOpenFile refers to the same file object.
    let raw = unsafe {
        ReOpenFile(
            handle.as_raw_handle(),
            FILE_GENERIC_READ,
            FILE_SHARE_READ,
            0,
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(Unavailable);
    }
    // SAFETY: the returned handle is valid and newly owned.
    Ok(unsafe { File::from_raw_handle(raw) })
}

#[cfg(windows)]
fn handle_path(file: &File) -> Result<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;

    let mut name = vec![0u16; 32768];
    // SAFETY: the handle is live and name has the declared writable capacity.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            name.as_mut_ptr(),
            name.len() as u32,
            0,
        )
    } as usize;
    if len == 0 || len >= name.len() {
        return Err(Permission);
    }
    let actual = PathBuf::from(OsString::from_wide(&name[..len]));
    Ok(dunce::simplified(&actual).to_owned())
}

#[cfg(all(windows, test))]
#[test]
fn windows_reopens_only_the_pinned_object() {
    let base = std::env::temp_dir().join(format!("preview-{}", crate::util::random_hex(8)));
    let parent = base.join("directory");
    fs::create_dir_all(&parent).unwrap();
    let file = parent.join("image");
    fs::write(&file, b"approved").unwrap();
    let (_, pinned) = pin_target(&file, true, &Config::default(), "build").unwrap();
    // Windows may reject the rename entirely. If allowed, put a different image in its place.
    if fs::rename(&parent, base.join("renamed")).is_ok() {
        fs::create_dir(&parent).unwrap();
        fs::write(&file, b"replacement").unwrap();
    }
    let read = limited_read(reopen(&pinned).unwrap()).unwrap();
    assert_eq!(read, b"approved");
    drop(pinned);
    fs::remove_dir_all(base).unwrap();
}
