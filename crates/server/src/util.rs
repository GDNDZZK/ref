//! Small helpers: ids, names, text truncation, atomic writes, time formatting.

use rand::Rng;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

/// Locks `m`; a poisoned mutex is recovered because a panicking holder must not take the
/// whole server down.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

const MSG_PREFIX: &str = "msg";
const SESSION_PREFIX: &str = "ses";

/// Id of a new message.
pub fn new_msg_id() -> String {
    new_id(MSG_PREFIX)
}

/// Id of a new session.
pub fn new_session_id() -> String {
    new_id(SESSION_PREFIX)
}

/// Hex digits of the epoch-millis part of an id.
const ID_TIME_HEX_DIGITS: usize = 12;

/// Random base62 characters at the end of an id.
const ID_RANDOM_CHARS: usize = 8;

/// Bits of the epoch-millis part of an id.
const ID_TIME_MASK: u64 = (1 << (ID_TIME_HEX_DIGITS * 4)) - 1;

const HEX: &[u8] = b"0123456789abcdef";

/// Longest accepted peer name, in characters.
pub(crate) const MAX_NAME_CHARS: usize = 64;

/// Time-sortable id: `<prefix>_` + 12 hex digits of epoch millis + 8 random base62 chars.
pub(crate) fn new_id(prefix: &str) -> String {
    let ms = ref_proto::now_ms().max(0) as u64;
    let mut s = format!(
        "{prefix}_{:0width$x}",
        ms & ID_TIME_MASK,
        width = ID_TIME_HEX_DIGITS
    );
    let mut rng = rand::rng();
    for _ in 0..ID_RANDOM_CHARS {
        s.push(BASE62[rng.random_range(0..BASE62.len())] as char);
    }
    s
}

pub fn random_hex(n: usize) -> String {
    let mut rng = rand::rng();
    (0..n)
        .map(|_| HEX[rng.random_range(0..HEX.len())] as char)
        .collect()
}

/// Validates and normalizes a peer name: trimmed, 1..=64 chars, no control characters.
pub(crate) fn normalize_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    let n = name.chars().count();
    if n == 0 {
        return Err("Session name must not be empty.".into());
    }
    if n > MAX_NAME_CHARS {
        return Err(format!(
            "Session name must be at most {MAX_NAME_CHARS} characters."
        ));
    }
    if name.chars().any(char::is_control) {
        return Err("Session name must not contain control characters.".into());
    }
    Ok(name.to_string())
}

/// First `max` characters of `s` (char-boundary safe), with `…` appended when truncated.
pub fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// Keeps the head and tail of a long text (byte budget), noting the omission.
pub(crate) fn truncate_middle(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    // The tail gets the larger share: it usually carries the error output.
    let head = floor_boundary(s, max_bytes * 2 / 5);
    let tail = ceil_boundary(s, s.len() - max_bytes * 3 / 5);
    format!(
        "{}\n\n[... {} bytes truncated ...]\n\n{}",
        &s[..head],
        tail - head,
        &s[tail..]
    )
}

/// Last `max_bytes` of a string (char-boundary safe).
pub(crate) fn tail_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    &s[ceil_boundary(s, s.len() - max_bytes)..]
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_boundary(s: &str, mut i: usize) -> usize {
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i.min(s.len())
}

/// Create `path` (non-recursively), using mode `0700` on Unix. Existing directories are not modified.
pub(crate) fn create_dir_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(path)
    }
}

/// Create `path` and any missing parents, using mode `0700` on Unix for newly created directories.
/// Existing directories are left untouched (never chmodded, never rejecting 775 or symlinks).
pub(crate) fn create_dir_all_private(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Atomic file write: temp file in the same directory + sync + rename. `private` => mode 0600 on Unix.
/// If `path` is an existing symlink to a file, writes alongside and replaces its target so the symlink stays intact.
pub(crate) fn write_atomic(path: &Path, data: &[u8], private: bool) -> std::io::Result<()> {
    use std::io::Write;
    // Windows: files under the user profile use the system default user permissions.
    let target = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => match std::fs::canonicalize(path) {
            Ok(real) => std::borrow::Cow::Owned(real),
            Err(_) => std::borrow::Cow::Borrowed(path),
        },
        _ => std::borrow::Cow::Borrowed(path),
    };
    if let Some(dir) = target.parent()
        && !dir.as_os_str().is_empty()
    {
        if private {
            create_dir_all_private(dir)?;
        } else {
            std::fs::create_dir_all(dir)?;
        }
    }
    let stem = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = target.with_file_name(format!(".{stem}.tmp-{}", random_hex(8)));
    let res = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            if private {
                opts.mode(0o600);
            }
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, target.as_ref())
    })();
    if res.is_err()
        && let Err(clean_err) = std::fs::remove_file(&tmp)
        && clean_err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(
            path = %tmp.display(),
            error = %clean_err,
            "failed to remove temporary file after atomic write error"
        );
    }
    res
}

/// `YYYY-MM-DD HH:MM:SS` in local time.
pub(crate) fn fmt_time(ms: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_millis_opt(ms).single() {
        Some(t) => t.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => ms.to_string(),
    }
}

/// Human duration like `3h 12m` / `45s`.
pub(crate) fn fmt_duration(secs: i64) -> String {
    let s = secs.max(0);
    let (d, h, m, sec) = (s / 86400, s / 3600 % 24, s / 60 % 60, s % 60);
    if d > 0 {
        format!("{d}d {h}h {m}m")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {sec}s")
    } else {
        format!("{sec}s")
    }
}

/// Expand a leading `~`, `~/`, or `~\`.
pub(crate) fn expand_home(p: &str, home: Option<&Path>) -> std::path::PathBuf {
    if p == "~"
        && let Some(h) = home
    {
        return h.to_path_buf();
    }
    if let Some(rest) = p.strip_prefix("~/")
        && let Some(h) = home
    {
        return if rest.is_empty() {
            h.to_path_buf()
        } else {
            h.join(rest)
        };
    }
    if let Some(rest) = p.strip_prefix("~\\")
        && let Some(h) = home
    {
        if rest.is_empty() {
            return h.to_path_buf();
        }
        #[cfg(windows)]
        return h.join(rest);
        #[cfg(not(windows))]
        return h.join(rest.replace('\\', "/"));
    }
    std::path::PathBuf::from(p)
}

/// A relative path written with `/` on every platform, as clients expect it in the protocol.
pub(crate) fn relative_slash(rel: &Path) -> String {
    let parts: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_are_joined_with_slashes() {
        let rel = Path::new("src").join("sub").join("a.rs");
        assert_eq!(relative_slash(&rel), "src/sub/a.rs");
        assert_eq!(relative_slash(Path::new("")), "");
        assert_eq!(relative_slash(Path::new("one")), "one");
    }

    #[test]
    fn ids_sortable_and_prefixed() {
        let a = new_id("ses");
        assert!(a.starts_with("ses_"));
        assert_eq!(a.len(), 4 + 20);
    }

    #[test]
    fn names() {
        assert_eq!(normalize_name("  ワーカー🚀 ").unwrap(), "ワーカー🚀");
        assert!(normalize_name("   ").is_err());
        assert!(normalize_name("a\nb").is_err());
        assert!(normalize_name(&"x".repeat(65)).is_err());
        assert!(normalize_name(&"é".repeat(64)).is_ok());
    }

    #[test]
    fn truncation() {
        assert_eq!(truncate_chars("héllo", 2), "hé…");
        assert_eq!(truncate_chars("hi", 5), "hi");
        let long = "a".repeat(1000);
        let t = truncate_middle(&long, 100);
        assert!(t.len() < 200 && t.contains("truncated"));
        assert_eq!(tail_bytes("héllo", 3), "llo");
    }

    #[test]
    fn expand_home_handles_slash_and_backslash() {
        let home = Path::new("/home/alice");
        assert_eq!(expand_home("~", Some(home)), Path::new("/home/alice"));
        assert_eq!(expand_home("~/", Some(home)), Path::new("/home/alice"));
        assert_eq!(expand_home("~\\", Some(home)), Path::new("/home/alice"));
        assert_eq!(
            expand_home("~/proj/out.md", Some(home)),
            home.join("proj").join("out.md")
        );
        assert_eq!(
            expand_home("~\\proj\\out.md", Some(home)),
            home.join("proj").join("out.md")
        );
        assert_eq!(expand_home("~/proj", None), Path::new("~/proj"));
        assert_eq!(expand_home("~bob/proj", Some(home)), Path::new("~bob/proj"));
    }
}
