//! Dynamic loading of subdirectory `AGENTS.md` / `CLAUDE.md` files after successful `read`
//! tool calls. Deduplication and byte budgets derive solely from the current context epoch
//! (`convert::effective_start`), so compaction and undo reset them automatically.

use crate::engine::Prep;
use crate::hub::Hub;
use crate::session::{Session, user_message};
use ref_proto::{Message, MessageSource, Part, ToolState};
use serde_json::Value;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_FILE_BYTES: u64 = 64 * 1024;
const MAX_EPOCH_BYTES: usize = 128 * 1024;

const SKIP_DIRS: &[&str] = &["node_modules", ".git", "target", "dist", "build", ".venv"];
const INSTRUCTION_FILES: &[&str] = &["AGENTS.md", "CLAUDE.md"];
const HEADER_PREFIX: &str = "Loaded directory instructions for files read in this turn:\n";

/// Injects newly discovered subdirectory instructions for successful `read` calls in `msg_id`.
pub(crate) fn inject_after_batch(hub: &Arc<Hub>, s: &Arc<Session>, prep: &Prep, msg_id: &str) {
    let (read_paths, cwd, epoch_loaded, used_epoch_bytes) = {
        let st = s.lock();
        if st.pending_compact.is_some() {
            return;
        }
        let Some(mi) = st.find_message(msg_id) else {
            return;
        };
        let read_paths = collect_read_paths(&st.messages[mi].parts);
        if read_paths.is_empty() {
            return;
        }
        let (epoch_loaded, used_epoch_bytes) = epoch_state(&st.messages);
        (
            read_paths,
            st.info.cwd.clone(),
            epoch_loaded,
            used_epoch_bytes,
        )
    };

    let cwd_path = Path::new(&cwd);
    let home = hub.opts.home.as_deref();
    let mut already_loaded = epoch_loaded;
    already_loaded.extend(crate::prompt::instruction_paths(&prep.cfg, cwd_path, home));

    let candidates = discover_candidates(&read_paths, cwd_path, home, &already_loaded);
    if candidates.is_empty() {
        return;
    }

    let Some((paths, text)) = read_and_format(&candidates, used_epoch_bytes) else {
        return;
    };

    let mut st = s.lock();
    if st.pending_compact.is_some() {
        return;
    }
    let msg = user_message(MessageSource::Instructions { paths }, text, vec![]);
    hub.emit_message(&s.id, &msg);
    st.push_message(msg);
    hub.emit_info(&st);
}

/// Extracts target paths from successful `read` calls.
fn collect_read_paths(parts: &[Part]) -> Vec<String> {
    let mut out = Vec::new();
    for part in parts {
        let Part::Tool {
            name,
            raw_input,
            state: ToolState::Done,
            ..
        } = part
        else {
            continue;
        };
        if name != "read" {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(raw_input) else {
            continue;
        };
        if let Some(p) = val
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(p.to_string());
        }
    }
    out
}

/// Returns canonical paths already injected and total `Part::Text` bytes in the current epoch.
fn epoch_state(messages: &[Message]) -> (HashSet<PathBuf>, usize) {
    let epoch = &messages[crate::convert::effective_start(messages)..];
    let mut loaded = HashSet::new();
    let mut used_bytes = 0usize;
    for msg in epoch {
        let MessageSource::Instructions { paths } = &msg.source else {
            continue;
        };
        for p in paths {
            let path = PathBuf::from(p);
            let canon = dunce::canonicalize(&path).unwrap_or(path);
            loaded.insert(canon);
        }
        for part in &msg.parts {
            if let Part::Text { text, .. } = part {
                used_bytes = used_bytes.saturating_add(text.len());
            }
        }
    }
    (loaded, used_bytes)
}

fn is_range_suffix(suffix: &str) -> bool {
    if let Some(rest) = suffix.strip_prefix('-') {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    let Some((start, tail)) = suffix.split_once(['-', '+']) else {
        return !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit());
    };
    !start.is_empty()
        && start.bytes().all(|b| b.is_ascii_digit())
        && tail.bytes().all(|b| b.is_ascii_digit())
}

fn canonicalize_raw(raw: &str, cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let expanded = crate::util::expand_home(raw, home);
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    };
    dunce::canonicalize(joined).ok()
}

fn resolve_target(raw: &str, cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(canon) = canonicalize_raw(raw, cwd, home) {
        return Some(canon);
    }
    let (base, suffix) = raw.rsplit_once(':')?;
    if base.is_empty() || !is_range_suffix(suffix) {
        return None;
    }
    canonicalize_raw(base, cwd, home)
}

fn has_skipped_dir(rel: &Path) -> bool {
    rel.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| SKIP_DIRS.contains(&s))
    })
}

fn find_instruction_file(dir: &Path) -> Option<PathBuf> {
    for name in INSTRUCTION_FILES {
        let cand = dir.join(name);
        if cand.is_file() {
            return dunce::canonicalize(&cand).ok();
        }
    }
    None
}

/// Discovers new instruction files under `cwd` (strictly below `cwd`), sorted parent-to-child
/// and deduplicated against `already_loaded`.
fn discover_candidates(
    read_paths: &[String],
    cwd: &Path,
    home: Option<&Path>,
    already_loaded: &HashSet<PathBuf>,
) -> Vec<PathBuf> {
    let Ok(cwd_canon) = dunce::canonicalize(cwd) else {
        return Vec::new();
    };
    let mut found: Vec<(usize, PathBuf)> = Vec::new();
    for raw in read_paths {
        let Some(target_canon) = resolve_target(raw, &cwd_canon, home) else {
            continue;
        };
        if !target_canon.starts_with(&cwd_canon) {
            continue;
        }
        let start_dir = if target_canon.is_dir() {
            target_canon.clone()
        } else {
            match target_canon.parent() {
                Some(p) => p.to_path_buf(),
                None => continue,
            }
        };
        let mut dir = start_dir;
        while dir != cwd_canon && dir.starts_with(&cwd_canon) {
            let Ok(rel) = dir.strip_prefix(&cwd_canon) else {
                break;
            };
            if !has_skipped_dir(rel)
                && let Some(cand_canon) = find_instruction_file(&dir)
                && cand_canon != target_canon
            {
                found.push((rel.components().count(), cand_canon));
            }
            let Some(parent) = dir.parent() else {
                break;
            };
            dir = parent.to_path_buf();
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen = HashSet::new();
    found
        .into_iter()
        .map(|(_, p)| p)
        .filter(|p| !already_loaded.contains(p) && seen.insert(p.clone()))
        .collect()
}

fn too_large_block(escaped: &str, len: u64) -> String {
    format!(
        "<instructions path=\"{escaped}\" omitted=\"too_large\" bytes=\"{len}\">\n\
         File is too large to inline ({len} bytes; limit is {MAX_FILE_BYTES} bytes). \
         Use `read` with offset/limit if needed.\n</instructions>"
    )
}

fn budget_exceeded_block(escaped: &str, len: u64) -> String {
    format!(
        "<instructions path=\"{escaped}\" omitted=\"budget_exceeded\" bytes=\"{len}\">\n\
         Epoch dynamic instruction budget exceeded ({len} bytes). \
         Use `read` if you need these instructions.\n</instructions>"
    )
}

fn read_and_format(
    candidates: &[PathBuf],
    used_epoch_bytes: usize,
) -> Option<(Vec<String>, String)> {
    let mut remaining = MAX_EPOCH_BYTES.saturating_sub(used_epoch_bytes);
    let mut paths = Vec::new();
    let mut blocks = Vec::new();
    for path in candidates {
        let path_str = path.to_string_lossy().into_owned();
        let escaped = crate::prompt::xml_escape(&path_str);
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        if len > MAX_FILE_BYTES {
            blocks.push(too_large_block(&escaped, len));
            paths.push(path_str);
            continue;
        }
        if len > remaining as u64 {
            blocks.push(budget_exceeded_block(&escaped, len));
            paths.push(path_str);
            continue;
        }
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let mut buf = Vec::new();
        if file.take(MAX_FILE_BYTES + 1).read_to_end(&mut buf).is_err() {
            continue;
        }
        if buf.len() as u64 > MAX_FILE_BYTES {
            blocks.push(too_large_block(&escaped, buf.len() as u64));
            paths.push(path_str);
            continue;
        }
        if buf.len() > remaining {
            blocks.push(budget_exceeded_block(&escaped, buf.len() as u64));
            paths.push(path_str);
            continue;
        }
        if buf.contains(&0) {
            continue;
        }
        let Ok(content) = String::from_utf8(buf) else {
            continue;
        };
        if content.trim().is_empty() {
            continue;
        }
        remaining = remaining.saturating_sub(content.len());
        blocks.push(format!(
            "<instructions path=\"{escaped}\">\n{}\n</instructions>",
            content.trim_end()
        ));
        paths.push(path_str);
    }
    if blocks.is_empty() {
        return None;
    }
    Some((paths, format!("{HEADER_PREFIX}{}", blocks.join("\n\n"))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_proto::Role;

    fn tool_part(name: &str, raw_input: &str, state: ToolState) -> Part {
        Part::Tool {
            call_id: "c1".into(),
            name: name.into(),
            purpose: String::new(),
            input: Value::Null,
            raw_input: raw_input.into(),
            state,
            output: None,
            meta: None,
            images: vec![],
            time: 0,
            time_end: None,
            run_at: None,
            provider_data: None,
        }
    }

    #[test]
    fn collect_read_paths_filters_non_done_and_other_tools() {
        let parts = vec![
            tool_part("read", r#"{"path":"sub/a.rs"}"#, ToolState::Done),
            tool_part("read", r#"{"path":"sub/err.rs"}"#, ToolState::Error),
            tool_part("read", r#"{"path":"sub/denied.rs"}"#, ToolState::Denied),
            tool_part("read", r#"{"path":"sub/cancel.rs"}"#, ToolState::Cancelled),
            tool_part("read", r#"{"path":"   "}"#, ToolState::Done),
            tool_part("read", "{bad json", ToolState::Done),
            tool_part("find", r#"{"path":"sub"}"#, ToolState::Done),
            tool_part("grep", r#"{"pattern":"x","path":"sub"}"#, ToolState::Done),
            tool_part("bash", r#"{"command":"cat sub/a.rs"}"#, ToolState::Done),
            tool_part("edit", r#"{"path":"sub/a.rs"}"#, ToolState::Done),
            tool_part("write", r#"{"path":"sub/a.rs"}"#, ToolState::Done),
        ];
        assert_eq!(collect_read_paths(&parts), vec!["sub/a.rs"]);
    }

    #[test]
    fn epoch_state_resets_at_last_compaction_and_sums_text_bytes() {
        let dir = std::env::temp_dir().join(format!("ref-instr-{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let old_file = dir.join("old.md");
        let new_file = dir.join("new.md");
        std::fs::write(&old_file, "old").unwrap();
        std::fs::write(&new_file, "new").unwrap();
        let old_canon = dunce::canonicalize(&old_file).unwrap();
        let new_canon = dunce::canonicalize(&new_file).unwrap();

        let messages = vec![
            user_message(
                MessageSource::Instructions {
                    paths: vec![old_canon.to_string_lossy().into_owned()],
                },
                "old-epoch-text".into(),
                vec![],
            ),
            user_message(MessageSource::Compaction, "summary".into(), vec![]),
            user_message(
                MessageSource::Instructions {
                    paths: vec![new_canon.to_string_lossy().into_owned()],
                },
                "hello".into(),
                vec![],
            ),
        ];
        let (loaded, bytes) = epoch_state(&messages);
        assert!(!loaded.contains(&old_canon));
        assert!(loaded.contains(&new_canon));
        assert_eq!(bytes, "hello".len());
        assert_eq!(messages[2].role, Role::User);
        let _ = std::fs::remove_dir_all(dir);
    }
}
