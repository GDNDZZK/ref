//! Original human prompt images. A blob reference is private persisted state,
//! never a client capability. Callers bind a public id to a message first.

mod repository;
#[cfg(test)]
pub(crate) mod tests;

use crate::markdown_preview::{PreviewError, checked_attachment, observer_attachment};
use crate::store::Store;
use crate::util::create_dir_private;
use base64::{Engine, engine::general_purpose::STANDARD};
use ref_config::{Action, Config};
use ref_proto::{ImageData, Message, MessageSource, NamedImage, Part, Role};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Semaphore;

pub(crate) use repository::open;

const PREFIX: &str = "blob:v1:";
const MAX_BYTES: usize = 20 << 20;
const MAX_TOTAL: usize = 40 << 20;
const MAX_IMAGES: usize = 32;
static WORKERS: Semaphore = Semaphore::const_new(16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Invalid,
    Limit,
    #[allow(dead_code)]
    Busy,
    Unavailable,
    Missing,
    Damaged,
}

use Failure::*;

impl Failure {
    pub(crate) fn message(self) -> String {
        match self {
            Invalid => "Invalid image. Send a PNG, JPEG, GIF or WebP image.",
            Limit => "Image limits exceeded. Try fewer or smaller images.",
            Busy => "Image processing is busy. Try again.",
            Unavailable => {
                "Attachment storage unavailable. Check the mount or restore a matching backup."
            }
            Missing => "Image attachment is missing.",
            Damaged => "Image attachment is damaged.",
        }
        .into()
    }
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

const FORMATS: [(&str, &str, image::ImageFormat); 4] = [
    ("image/png", "png", image::ImageFormat::Png),
    ("image/jpeg", "jpg", image::ImageFormat::Jpeg),
    ("image/gif", "gif", image::ImageFormat::Gif),
    ("image/webp", "webp", image::ImageFormat::WebP),
];

fn mime_of(bytes: &[u8]) -> Option<&'static str> {
    let format = image::guess_format(bytes).ok()?;
    FORMATS.iter().find(|f| f.2 == format).map(|f| f.0)
}

#[cfg(unix)]
fn hard_link_and_unlink(src: &Path, dst: &Path) -> io::Result<()> {
    std::fs::hard_link(src, dst)?;
    if let Err(e) = std::fs::remove_file(src)
        && e.kind() != ErrorKind::NotFound
    {
        tracing::warn!(
            path = %src.display(),
            error = %e,
            "failed to unlink temporary attachment file after hard link"
        );
    }
    Ok(())
}

fn rename_noreplace(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let src_c = std::ffi::CString::new(src.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "NUL in path"))?;
        let dst_c = std::ffi::CString::new(dst.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "NUL in path"))?;
        // SAFETY: both C strings are NUL-terminated and live throughout the syscall.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                src_c.as_ptr(),
                libc::AT_FDCWD,
                dst_c.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
            return hard_link_and_unlink(src, dst);
        }
        Err(err)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let src_c = std::ffi::CString::new(src.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "NUL in path"))?;
        let dst_c = std::ffi::CString::new(dst.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "NUL in path"))?;
        // SAFETY: both C strings are NUL-terminated and live throughout the call.
        let rc = unsafe { libc::renamex_np(src_c.as_ptr(), dst_c.as_ptr(), libc::RENAME_EXCL) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(libc::ENOTSUP | libc::ENOSYS | libc::EINVAL)
        ) {
            return hard_link_and_unlink(src, dst);
        }
        Err(err)
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        hard_link_and_unlink(src, dst)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
        let to_wide = |p: &Path| -> io::Result<Vec<u16>> {
            let mut wide: Vec<u16> = p.as_os_str().encode_wide().collect();
            if wide.contains(&0) {
                return Err(io::Error::new(ErrorKind::InvalidInput, "NUL in path"));
            }
            wide.push(0);
            Ok(wide)
        };
        let src_w = to_wide(src)?;
        let dst_w = to_wide(dst)?;
        // SAFETY: both strings are NUL-terminated and live for the call. No REPLACE_EXISTING flag.
        if unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_WRITE_THROUGH) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// Atomically publish `bytes` to `path` without overwriting an existing file.
/// Returns `ErrorKind::AlreadyExists` if another writer published `path` first.
pub(crate) fn publish_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "missing parent directory"))?;
    let tmp = parent.join(format!(".tmp-{}", crate::util::random_hex(24)));
    let write_res = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        rename_noreplace(&tmp, path)
    })();
    if write_res.is_err()
        && let Err(clean_err) = std::fs::remove_file(&tmp)
        && clean_err.kind() != ErrorKind::NotFound
    {
        tracing::warn!(
            path = %tmp.display(),
            error = %clean_err,
            "failed to remove temporary attachment file"
        );
    }
    write_res
}

fn ensure_dir_no_parent_create(path: &Path) -> io::Result<()> {
    match create_dir_private(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    hex: String,
    mime: String,
    size: u64,
}

impl Key {
    pub(crate) fn parse(img: &ImageData) -> Result<Option<Self>, Failure> {
        if !img.is_stub() {
            return Ok(None);
        }
        let id = img
            .id
            .as_deref()
            .and_then(|s| s.strip_prefix(PREFIX))
            .ok_or(Damaged)?;
        let size = img.size.ok_or(Damaged)?;
        if !hex(id, 64)
            || !(1..=MAX_BYTES as u64).contains(&size)
            || !FORMATS.iter().any(|f| img.mime == f.0)
        {
            return Err(Damaged);
        }
        Ok(Some(Self {
            hex: id.into(),
            mime: img.mime.clone(),
            size,
        }))
    }

    pub(crate) fn mime(&self) -> &str {
        &self.mime
    }

    fn stub(&self) -> ImageData {
        ImageData {
            mime: self.mime.clone(),
            data: String::new(),
            id: Some(format!("{PREFIX}{}", self.hex)),
            size: Some(self.size),
        }
    }

    fn leaf(&self) -> String {
        let (_, ext, _) = FORMATS
            .iter()
            .find(|f| f.0 == self.mime())
            .expect("validated MIME");
        format!("{}.{ext}", &self.hex[4..])
    }

    fn path(&self, root: &Path) -> PathBuf {
        root.join(&self.hex[..2])
            .join(&self.hex[2..4])
            .join(self.leaf())
    }

    fn verify(&self, bytes: Vec<u8>) -> Result<Vec<u8>, Failure> {
        if bytes.len() as u64 != self.size
            || mime_of(&bytes) != Some(self.mime())
            || digest(&bytes) != self.hex
        {
            return Err(Damaged);
        }
        Ok(bytes)
    }
}

fn read_and_verify(path: &Path, key: &Key) -> Result<Vec<u8>, Failure> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(Missing),
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "failed to open attachment"
            );
            return Err(Unavailable);
        }
    };
    let mut bytes = Vec::new();
    if let Err(e) = file
        .take(key.size.saturating_add(1))
        .read_to_end(&mut bytes)
    {
        tracing::warn!(
            path = %path.display(),
            error = %e,
            "failed to read attachment"
        );
        return Err(Unavailable);
    }
    key.verify(bytes)
}

fn human_images(m: &Message) -> impl Iterator<Item = (usize, &ImageData)> {
    let human = m.role == Role::User && matches!(m.source, MessageSource::Human);
    m.parts
        .iter()
        .enumerate()
        .filter_map(move |(part, p)| match p {
            Part::Image { image, .. } if human => Some((part, image)),
            _ => None,
        })
}

pub(crate) fn valid_import(m: &Message) -> bool {
    human_images(m).all(|(_, img)| !img.is_stub())
}

fn checked(bytes: &[u8]) -> Result<(), Failure> {
    std::panic::catch_unwind(|| checked_attachment(bytes))
        .map_err(|_| Invalid)?
        .map_err(|e| match e {
            PreviewError::Limit => Limit,
            _ => Invalid,
        })
}

fn observer_copy(bytes: &[u8]) -> Result<ImageData, Failure> {
    std::panic::catch_unwind(|| observer_attachment(bytes))
        .map_err(|_| Invalid)?
        .map_err(|e| match e {
            PreviewError::Limit => Limit,
            _ => Invalid,
        })
}

pub(crate) struct Depot {
    root: PathBuf,
    #[allow(dead_code)]
    identity: String,
}

impl Depot {
    pub(crate) fn publish(&self, img: ImageData) -> Result<ImageData, Failure> {
        encoded_size(&img)?;
        let bytes = STANDARD.decode(&img.data).map_err(|_| Invalid)?;
        if bytes.len() > MAX_BYTES {
            return Err(Limit);
        }
        let mime = mime_of(&bytes).ok_or(Invalid)?;
        if !img.mime.eq_ignore_ascii_case(mime) {
            return Err(Invalid);
        }
        checked(&bytes)?;
        let key = Key {
            hex: digest(&bytes),
            mime: mime.into(),
            size: bytes.len() as u64,
        };
        let path = key.path(&self.root);
        match read_and_verify(&path, &key) {
            Ok(_) => return Ok(key.stub()),
            Err(Missing) => {}
            Err(e) => return Err(e),
        }
        let shard1 = self.root.join(&key.hex[..2]);
        let shard2 = shard1.join(&key.hex[2..4]);
        for dir in [&shard1, &shard2] {
            if let Err(e) = ensure_dir_no_parent_create(dir) {
                tracing::warn!(
                    path = %dir.display(),
                    error = %e,
                    "failed to create attachment shard directory"
                );
                return Err(Unavailable);
            }
        }
        match publish_new(&path, &bytes) {
            Ok(()) => Ok(key.stub()),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                read_and_verify(&path, &key)?;
                Ok(key.stub())
            }
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "failed to publish attachment"
                );
                Err(Unavailable)
            }
        }
    }

    pub(crate) fn read(&self, key: &Key) -> Result<Vec<u8>, Failure> {
        read_and_verify(&key.path(&self.root), key)
    }

    pub(crate) fn model_uri(&self, key: &Key, cfg: &Config, agent: &str) -> Option<String> {
        if cfg.tool_disabled(agent, "read") {
            return None;
        }
        let path = key.path(&self.root);
        let canonical = dunce::canonicalize(&path).ok()?;
        for p in [&path, &canonical] {
            let subject = p.to_str()?;
            if subject.chars().any(char::is_control)
                || cfg.permission_for(agent, "read", subject) != Action::Allow
            {
                return None;
            }
            #[cfg(windows)]
            if cfg.preview_read_for(agent, subject) != Action::Allow {
                return None;
            }
        }
        file_uri(&canonical)
    }
}

fn file_uri(path: &Path) -> Option<String> {
    let path = dunce::simplified(path);
    if !path.is_absolute() || path.to_str()?.chars().any(char::is_control) {
        return None;
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return None;
    }
    let uri = reqwest::Url::from_file_path(path)
        .ok()?
        .as_str()
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('<', "%3C")
        .replace('>', "%3E")
        .replace('[', "%5B")
        .replace(']', "%5D");
    let roundtrip = reqwest::Url::parse(&uri).ok()?;
    (roundtrip.host().is_none() && roundtrip.to_file_path().ok()?.as_os_str() == path.as_os_str())
        .then_some(uri)
}

fn encoded_size(img: &ImageData) -> Result<usize, Failure> {
    let n = img.data.len();
    if n == 0 || !n.is_multiple_of(4) {
        return Err(Invalid);
    }
    if n > MAX_BYTES.div_ceil(3) * 4 {
        return Err(Limit);
    }
    let padding = usize::from(img.data.ends_with('=')) + usize::from(img.data.ends_with("=="));
    let size = n / 4 * 3 - padding;
    (size <= MAX_BYTES).then_some(size).ok_or(Limit)
}

async fn blocking<T: Send + 'static>(
    store: Store,
    f: impl FnOnce(Option<&Depot>) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let permit = WORKERS.acquire().await.map_err(|_| Unavailable)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let depot = match store.attachments() {
            Ok(d) => Some(d),
            Err(reason) => {
                tracing::debug!(error = %reason, "attachment depot unavailable for worker");
                None
            }
        };
        f(depot.as_deref())
    })
    .await
    .map_err(|e| {
        tracing::warn!(error = %e, "attachment worker task failed");
        Unavailable
    })?
}

pub(crate) async fn work_for_model<T: Send + 'static>(
    store: Store,
    f: impl FnOnce(Option<&Depot>) -> Result<T, Failure> + Send + 'static,
) -> Result<T, String> {
    blocking(store, f).await.map_err(Failure::message)
}

async fn work<T: Send + 'static>(
    store: Store,
    f: impl FnOnce(&Depot) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    blocking(store, move |d| f(d.ok_or(Unavailable)?)).await
}

pub(crate) async fn ingest(store: Store, images: Vec<ImageData>) -> Result<Vec<ImageData>, String> {
    if images.is_empty() {
        return Ok(images);
    }
    work(store, move |depot| {
        if images.len() > MAX_IMAGES {
            return Err(Limit);
        }
        let mut remaining = MAX_TOTAL;
        for img in &images {
            remaining = remaining.checked_sub(encoded_size(img)?).ok_or(Limit)?;
        }
        images.into_iter().map(|img| depot.publish(img)).collect()
    })
    .await
    .map_err(Failure::message)
}

pub(crate) async fn resolve(
    store: Store,
    image: ImageData,
    observer: bool,
) -> Result<ImageData, Failure> {
    let Some(key) = Key::parse(&image)? else {
        return Ok(ImageData::new(image.mime, image.data));
    };
    work(store, move |depot| {
        let bytes = depot.read(&key)?;
        if observer {
            observer_copy(&bytes)
        } else {
            Ok(ImageData::new(key.mime, STANDARD.encode(bytes)))
        }
    })
    .await
}

pub(crate) async fn restore(
    store: Store,
    mut images: Vec<NamedImage>,
) -> Result<Vec<NamedImage>, Failure> {
    if images.iter().all(|i| !i.image.is_stub()) {
        for i in &mut images {
            i.image.id = None;
            i.image.size = None;
        }
        return Ok(images);
    }
    work(store, move |depot| {
        let mut remaining = MAX_TOTAL;
        for i in &mut images {
            if let Some(key) = Key::parse(&i.image)? {
                remaining = remaining.checked_sub(key.size as usize).ok_or(Limit)?;
                let bytes = depot.read(&key)?;
                i.image = ImageData::new(key.mime, STANDARD.encode(bytes));
            } else {
                // Do not revalidate legacy base64 against new admission rules.
                // The API checks the final mixed response including text/JSON.
                let size = i.image.data.len().saturating_mul(3) / 4;
                remaining = remaining.checked_sub(size).ok_or(Limit)?;
                i.image.id = None;
                i.image.size = None;
            }
        }
        Ok(images)
    })
    .await
}
