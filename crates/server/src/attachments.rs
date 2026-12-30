//! Original human prompt images. A blob reference is private persisted state,
//! never a client capability. Callers bind a public id to a message first.

mod fs;
mod gc;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(all(test, windows))]
use tests::write_probe::{Step, at};

use crate::markdown_preview::{PreviewError, checked_attachment, observer_attachment};
use crate::store::Store;
use base64::{Engine, engine::general_purpose::STANDARD};
use ref_config::{Action, Config};
use ref_proto::{ImageData, Message, MessageSource, NamedImage, Part, Role};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Semaphore;

pub(crate) use fs::{Dir as StateDir, Entry as StateFile, Issue as SlotIssue, data_dir as state_dir};
pub(crate) use gc::{Opened, open, pin_handoff, retire_checked, retire_handoff, verify_handoff};

const PREFIX: &str = "blob:v1:";
const MAX_BYTES: usize = 20 << 20;
const MAX_TOTAL: usize = 40 << 20;
const MAX_IMAGES: usize = 32;
static WORKERS: Semaphore = Semaphore::const_new(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Invalid,
    Limit,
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

fn digest_from_parts(first: &str, second: &str, leaf: &str) -> Option<String> {
    let (tail, ext) = leaf.split_once('.')?;
    (hex(first, 2) && hex(second, 2) && hex(tail, 60) && FORMATS.iter().any(|f| f.1 == ext))
        .then(|| format!("{first}{second}{tail}"))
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

    fn verify(&self, file: &fs::Entry) -> Result<Vec<u8>, Failure> {
        let bytes = file.read(self.size)?;
        if bytes.len() as u64 != self.size
            || mime_of(&bytes) != Some(self.mime())
            || digest(&bytes) != self.hex
        {
            return Err(Damaged);
        }
        Ok(bytes)
    }
}

fn human_images(m: &Message) -> impl Iterator<Item = (usize, &ImageData)> {
    let human = m.role == Role::User && matches!(m.source, MessageSource::Human);
    m.parts.iter().enumerate().filter_map(move |(part, p)| match p {
        Part::Image { image, .. } if human => Some((part, image)),
        _ => None,
    })
}

pub(crate) fn valid_import(m: &Message) -> bool {
    human_images(m).all(|(_, img)| !img.is_stub())
}

fn checked(bytes: &[u8]) -> Result<ImageData, Failure> {
    transcode(|| checked_attachment(bytes))
}

fn observer_copy(bytes: &[u8]) -> Result<ImageData, Failure> {
    transcode(|| observer_attachment(bytes))
}

fn transcode(
    f: impl FnOnce() -> Result<ImageData, PreviewError> + std::panic::UnwindSafe,
) -> Result<ImageData, Failure> {
    std::panic::catch_unwind(f)
        .map_err(|_| Invalid)?
        .map_err(|e| match e {
            PreviewError::Limit => Limit,
            _ => Invalid,
        })
}

pub(crate) struct Depot {
    root: Arc<fs::Dir>,
    lease: Arc<gc::Lease>,
    marker: fs::Id,
    identity: String,
}

impl Depot {
    fn check(&self) -> Result<(), Failure> {
        self.lease.verify().map_err(|_| Unavailable)?;
        let marker = self.root.open(".store-id").map_err(|_| Unavailable)?;
        if marker.id != self.marker
            || marker.read(32).map_err(|_| Unavailable)? != self.identity.as_bytes()
        {
            return Err(Unavailable);
        }
        Ok(())
    }

    fn writer(&self) -> Result<fs::Entry, Failure> {
        #[cfg(all(test, windows))]
        at(Step::Prelock);
        self.check()?;
        #[cfg(all(test, windows))]
        at(Step::LockOpen);
        let writer = fs::lock(self.root.parent(), fs::WRITER, true)?;
        #[cfg(all(test, windows))]
        at(Step::Postlock);
        self.check()?;
        Ok(writer)
    }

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
        let writer = self.writer()?;
        let check = || {
            writer.verify()?;
            self.check()
        };
        #[cfg(all(test, windows))]
        at(Step::Guard);
        check()?;
        #[cfg(all(test, windows))]
        at(Step::Shard);
        let dir = fs::shard(&self.root, &key.hex[..2], &key.hex[2..4], true)?;
        let leaf = key.leaf();
        #[cfg(all(test, windows))]
        at(Step::ReshardCheck);
        check()?;
        #[cfg(all(test, windows))]
        at(Step::Lookup);
        match dir.open(&leaf) {
            Ok(file) => {
                #[cfg(all(test, windows))]
                at(Step::ReuseVerify);
                key.verify(&file)?;
                #[cfg(all(test, windows))]
                at(Step::ResyncPre);
                file.resync()?;
            }
            Err(Missing) => {
                #[cfg(all(test, windows))]
                at(Step::Stage);
                dir.publish(&leaf, &bytes, check)?;
                #[cfg(all(test, windows))]
                at(Step::Reopen);
                key.verify(&{
                    let file = dir.open(&leaf)?;
                    #[cfg(all(test, windows))]
                    at(Step::Readback);
                    file
                })?;
            }
            Err(e) => return Err(e),
        }
        #[cfg(all(test, windows))]
        at(Step::After);
        check()?;
        #[cfg(all(test, windows))]
        at(Step::Forget);
        gc::forget(self, &key.hex, check)?;
        #[cfg(all(test, windows))]
        at(Step::Final);
        check()?;
        Ok(key.stub())
    }

    pub(crate) fn read(&self, key: &Key) -> Result<Vec<u8>, Failure> {
        self.check()?;
        // Only a missing shard or leaf *under the same, still mounted root*
        // means Missing. Never deliver bytes from a replaced repository.
        let result = fs::shard(&self.root, &key.hex[..2], &key.hex[2..4], false)
            .and_then(|dir| dir.open(&key.leaf()))
            .and_then(|entry| key.verify(&entry));
        self.check()?;
        result
    }

    pub(crate) fn model_uri(&self, key: &Key, cfg: &Config, agent: &str) -> Option<String> {
        if cfg.tool_disabled(agent, "read") {
            return None;
        }
        let path = key.path(&self.root.path);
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
        let uri = file_uri(&canonical)?;
        // The caller may have spent time resizing the visual copy. Recheck
        // before disclosing a path; never reuse an earlier positive lookup.
        self.read(key).ok()?;
        (dunce::canonicalize(&path).ok()? == canonical).then_some(uri)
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
    let permit = WORKERS.try_acquire().map_err(|_| Busy)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f(store.attachments().ok().as_deref())
    })
    .await
    .map_err(|_| Unavailable)?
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
