use std::path::{Path, PathBuf};

// Parent and isolated children must use the same private root even after env_clear().
pub(crate) fn fixture_temp() -> PathBuf {
    checked_temp().expect("private fixture temp")
}

fn checked_temp() -> std::io::Result<PathBuf> {
    use std::io::ErrorKind::{InvalidData, InvalidInput};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    };
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

    fn dos_shape(text: &str) -> Option<(&str, usize)> {
        const DOS_ROOT_LEN: usize = 3;
        let (drive, rest) = text.split_at_checked(DOS_ROOT_LEN)?;
        if !drive.as_bytes()[0].is_ascii_alphabetic() || !drive.ends_with(":\\") {
            return None;
        }

        let depth = rest.split('\\').try_fold(0, |depth, part| {
            let invalid =
                part.is_empty() || part.contains([':', '/']) || part.ends_with(['.', ' ']);
            (!invalid).then_some(depth + 1)
        })?;
        Some((drive, depth))
    }

    // Setup builds as the runner but executes under a separate, restricted account.
    #[cfg(ref_setup_fixture)]
    let raw = Path::new(env!("REF_SETUP_FIXTURE_ROOT")).join("temporary");
    #[cfg(not(ref_setup_fixture))]
    let raw = Path::new(option_env!("TEMP").ok_or(InvalidInput)?);

    // Drop only the optional final separator so the last open targets TEMP itself.
    let text = raw.to_str().ok_or(InvalidInput)?;
    let text = text.strip_suffix('\\').unwrap_or(text);
    let (drive, depth) = dos_shape(text).ok_or(InvalidInput)?;
    let wide: Vec<_> = drive.encode_utf16().chain([0]).collect();
    // SAFETY: wide is a NUL-terminated DOS drive root.
    if !matches!(
        unsafe { GetDriveTypeW(wide.as_ptr()) },
        DRIVE_FIXED | DRIVE_REMOVABLE
    ) {
        return Err(InvalidInput.into());
    }

    // Trusted, stable TEMP only. Pin each directory before opening its child.
    let mut pins = Vec::new();
    for path in Path::new(text)
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let file = std::fs::File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(InvalidData.into());
        }
        pins.push(file);
    }

    let canonical = dunce::canonicalize(text)?;
    if canonical.to_str().and_then(dos_shape) != Some((drive, depth)) {
        return Err(InvalidData.into());
    }
    Ok(canonical)
}
