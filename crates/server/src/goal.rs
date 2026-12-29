//! Session goal validation, persistence normalization, fresh disk injection, and helpers.

use crate::hub::Hub;
use crate::prompt::xml_escape;
use crate::session::{Session, SessionState};
use base64::Engine as _;
use ref_config::{Action, Config};
use ref_proto::{
    GoalFileContent, GoalInjection, GoalUpdate, ImageData, Message, MessageSource, Role,
    SessionGoal,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

const MAX_TEXT_FILE_BYTES: u64 = 64 * 1024;
const MAX_TOTAL_TEXT_BYTES: usize = 128 * 1024;
const MAX_IMAGE_FILE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES: usize = 20 * 1024 * 1024;

const VALIDATE_SAMPLE_BYTES: usize = 64 * 1024;
/// Enough leading bytes for `ref_tools::image_mime` (RIFF/WebP header is 12 bytes).
const IMAGE_PROBE_BYTES: usize = 64;

fn is_valid_utf8_text(bytes: &[u8], truncated: bool) -> bool {
    if bytes.contains(&0) {
        return false;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(e) => truncated && e.error_len().is_none(),
    }
}

/// Ensures every model-supplied goal file path is allowed by `read` permission rules.
pub(crate) fn check_read_permissions(
    cfg: &Config,
    agent: &str,
    files: &[String],
) -> Result<(), String> {
    for raw in files {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        match cfg.permission_for(agent, "read", trimmed) {
            Action::Allow => {}
            Action::Deny => {
                return Err(format!(
                    "Error: permission denied by configuration for `read` on goal file: {trimmed}"
                ));
            }
            Action::Ask => {
                return Err(format!(
                    "Error: goal file is protected by `read` permission (ask) and cannot be bound directly: {trimmed}"
                ));
            }
        }
    }
    Ok(())
}

/// Resolves `raw` against `cwd` (expanding `~` with `home`), verifies it is a regular file,
/// and checks that it is either a supported image or valid non-binary UTF-8 text.
fn resolve_and_validate_file(cwd: &Path, home: Option<&Path>, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Goal file path must not be empty.".into());
    }
    let expanded = crate::util::expand_home(trimmed, home);
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    };
    let meta = std::fs::metadata(&joined)
        .map_err(|e| format!("Cannot access goal file {trimmed}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("Goal path is not a regular file: {trimmed}"));
    }
    let canonical = dunce::canonicalize(&joined).unwrap_or(joined);
    let file = std::fs::File::open(&canonical)
        .map_err(|e| format!("Cannot open goal file {trimmed}: {e}"))?;
    let mut buf = Vec::new();
    file.take(VALIDATE_SAMPLE_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Cannot read goal file {trimmed}: {e}"))?;
    let truncated = buf.len() > VALIDATE_SAMPLE_BYTES;
    if truncated {
        buf.truncate(VALIDATE_SAMPLE_BYTES);
    }
    if ref_tools::image_mime(&buf).is_some() || is_valid_utf8_text(&buf, truncated) {
        return Ok(canonical.to_string_lossy().into_owned());
    }
    Err(format!(
        "Goal file is not valid UTF-8 text or supported image (PNG/JPEG/GIF/WebP): {trimmed}"
    ))
}

fn normalize_with_existing(
    cwd: &Path,
    home: Option<&Path>,
    goal: SessionGoal,
    existing: &[String],
) -> Result<Option<SessionGoal>, String> {
    let existing_set: HashSet<&str> = existing.iter().map(String::as_str).collect();
    let text = goal.text.trim().to_string();
    let mut files = Vec::with_capacity(goal.files.len());
    let mut seen = HashSet::new();
    for raw in &goal.files {
        let trimmed = raw.trim();
        // Keep already-bound paths even if deleted later so text edits or removals still work.
        if existing_set.contains(trimmed) {
            if seen.insert(trimmed.to_string()) {
                files.push(trimmed.to_string());
            }
            continue;
        }
        let resolved = resolve_and_validate_file(cwd, home, raw)?;
        if seen.insert(resolved.clone()) {
            files.push(resolved);
        }
    }
    let normalized = SessionGoal { text, files };
    Ok((!normalized.is_empty()).then_some(normalized))
}

/// Trims goal text, validates and deduplicates `files` in order, returning `None` if empty.
pub(crate) fn normalize_goal(
    cwd: &Path,
    home: Option<&Path>,
    goal: SessionGoal,
) -> Result<Option<SessionGoal>, String> {
    normalize_with_existing(cwd, home, goal, &[])
}

/// Applies a partial [`GoalUpdate`] on top of `current`, validating only newly added files.
pub(crate) fn apply_update(
    cwd: &Path,
    home: Option<&Path>,
    current: Option<&SessionGoal>,
    update: GoalUpdate,
) -> Result<Option<SessionGoal>, String> {
    let text = update
        .text
        .unwrap_or_else(|| current.map_or_else(String::new, |g| g.text.clone()));
    let files = update
        .files
        .unwrap_or_else(|| current.map_or_else(Vec::new, |g| g.files.clone()));
    let existing = current.map_or(&[][..], |g| g.files.as_slice());
    normalize_with_existing(cwd, home, SessionGoal { text, files }, existing)
}

fn find_removable_index(
    files: &[String],
    cwd: &Path,
    home: Option<&Path>,
    trimmed: &str,
) -> Result<usize, String> {
    if let Some(i) = files.iter().position(|f| f == trimmed) {
        return Ok(i);
    }
    let expanded = crate::util::expand_home(trimmed, home);
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    };
    let canonical = dunce::canonicalize(&joined)
        .unwrap_or(joined)
        .to_string_lossy()
        .into_owned();
    if let Some(i) = files.iter().position(|f| *f == canonical) {
        return Ok(i);
    }
    let has_sep = trimmed.contains('/') || trimmed.contains('\\');
    if !has_sep {
        let matches: Vec<usize> = files
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                Path::new(f.as_str()).file_name().and_then(|n| n.to_str()) == Some(trimmed)
            })
            .map(|(i, _)| i)
            .collect();
        match matches.as_slice() {
            [only] => return Ok(*only),
            [] => {}
            many => {
                let list: Vec<&str> = many.iter().map(|&i| files[i].as_str()).collect();
                return Err(format!(
                    "Goal file name \"{trimmed}\" is ambiguous. Candidates: {}",
                    list.join(", ")
                ));
            }
        }
    }
    Err(format!("Goal file is not in the current goal: {trimmed}"))
}

/// Removes matching files from `current` by exact path, canonical path, or unique file name.
pub(crate) fn remove_files(
    cwd: &Path,
    home: Option<&Path>,
    current: Option<&SessionGoal>,
    to_remove: &[String],
) -> Result<Option<SessionGoal>, String> {
    let text = current.map_or_else(String::new, |g| g.text.trim().to_string());
    let mut files = current.map_or_else(Vec::new, |g| g.files.clone());
    for raw in to_remove {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Goal file path must not be empty.".into());
        }
        let idx = find_removable_index(&files, cwd, home, trimmed)?;
        files.remove(idx);
    }
    let next = SessionGoal { text, files };
    Ok((!next.is_empty()).then_some(next))
}

fn append_unreadable(out: &mut String, escaped_path: &str, message: &str) {
    out.push_str(&format!(
        "<file path=\"{escaped_path}\" omitted=\"unreadable\">\n{message}\n</file>\n"
    ));
}

fn append_text_too_large(out: &mut String, escaped_path: &str, len: u64) {
    out.push_str(&format!(
        "<file path=\"{escaped_path}\" omitted=\"too_large\" bytes=\"{len}\">\nFile is too large to inline ({len} bytes; limit is {MAX_TEXT_FILE_BYTES} bytes per file / {MAX_TOTAL_TEXT_BYTES} bytes total). Use `read` with offset/limit if you need its contents.\n</file>\n"
    ));
}

fn append_image_too_large(out: &mut String, escaped_path: &str, mime: &str, len: u64) {
    out.push_str(&format!(
        "<file path=\"{escaped_path}\" type=\"image\" mime=\"{mime}\" omitted=\"too_large\" bytes=\"{len}\">\nImage is too large to attach ({len} bytes; limit is {MAX_IMAGE_FILE_BYTES} bytes per image / {MAX_TOTAL_IMAGE_BYTES} bytes total).\n</file>\n"
    ));
}

enum GoalFileBody {
    Text(String),
    Image { mime: &'static str, bytes: Vec<u8> },
}

struct GoalFileRead {
    len: u64,
    body: GoalFileBody,
}

enum GoalReadError {
    Unreadable(String),
    NotRegularFile,
    NotText,
    TextTooLarge(u64),
    ImageTooLarge { mime: &'static str, len: u64 },
}

fn unreadable(err: std::io::Error) -> GoalReadError {
    GoalReadError::Unreadable(err.to_string())
}

fn read_goal_file(
    path: &Path,
    max_text: usize,
    max_image: usize,
) -> Result<GoalFileRead, GoalReadError> {
    let mut file = std::fs::File::open(path).map_err(unreadable)?;
    let meta = file.metadata().map_err(unreadable)?;
    if !meta.is_file() {
        return Err(GoalReadError::NotRegularFile);
    }
    let len = meta.len();
    let mut buf = Vec::new();
    file.by_ref()
        .take(IMAGE_PROBE_BYTES as u64)
        .read_to_end(&mut buf)
        .map_err(unreadable)?;
    if let Some(mime) = ref_tools::image_mime(&buf) {
        if len > max_image as u64 {
            return Err(GoalReadError::ImageTooLarge { mime, len });
        }
        let extra = max_image.saturating_sub(buf.len()) as u64 + 1;
        file.take(extra).read_to_end(&mut buf).map_err(unreadable)?;
        if buf.len() > max_image {
            return Err(GoalReadError::ImageTooLarge {
                mime,
                len: buf.len() as u64,
            });
        }
        return Ok(GoalFileRead {
            len,
            body: GoalFileBody::Image { mime, bytes: buf },
        });
    }
    if len > max_text as u64 {
        return Err(GoalReadError::TextTooLarge(len));
    }
    let extra = max_text.saturating_sub(buf.len()) as u64 + 1;
    file.take(extra).read_to_end(&mut buf).map_err(unreadable)?;
    if buf.len() > max_text {
        return Err(GoalReadError::TextTooLarge(buf.len() as u64));
    }
    if buf.contains(&0) {
        return Err(GoalReadError::NotText);
    }
    let text = String::from_utf8(buf).map_err(|_| GoalReadError::NotText)?;
    Ok(GoalFileRead {
        len,
        body: GoalFileBody::Text(text),
    })
}

/// Reads a single previously canonicalized goal file fresh from disk for UI preview.
///
/// Blocking: callers should run this inside `spawn_blocking`.
pub(crate) fn read_preview(path: &str) -> Result<GoalFileContent, String> {
    let canonical =
        dunce::canonicalize(path).map_err(|e| format!("Cannot read goal file {path}: {e}"))?;
    if canonical.to_string_lossy() != path {
        return Err(format!("Goal file {path} now resolves to another path."));
    }
    let read = read_goal_file(
        &canonical,
        MAX_TEXT_FILE_BYTES as usize,
        MAX_IMAGE_FILE_BYTES as usize,
    )
    .map_err(|err| match err {
        GoalReadError::Unreadable(msg) => format!("Cannot read goal file {path}: {msg}"),
        GoalReadError::NotRegularFile => format!("Goal file is not a regular file: {path}"),
        GoalReadError::NotText => {
            "Goal file is not valid UTF-8 text or a supported image (PNG/JPEG/GIF/WebP)."
                .to_string()
        }
        GoalReadError::TextTooLarge(len) => format!(
            "Goal file is too large to preview ({len} bytes; limit is {MAX_TEXT_FILE_BYTES} bytes)."
        ),
        GoalReadError::ImageTooLarge { len, .. } => format!(
            "Goal image is too large to preview ({len} bytes; limit is {MAX_IMAGE_FILE_BYTES} bytes)."
        ),
    })?;
    match read.body {
        GoalFileBody::Text(text) => Ok(GoalFileContent::Text {
            path: path.to_string(),
            bytes: read.len,
            text,
        }),
        GoalFileBody::Image { mime, bytes } => {
            let size = bytes.len() as u64;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let mut image = ImageData::new(mime, b64);
            image.size = Some(size);
            Ok(GoalFileContent::Image {
                path: path.to_string(),
                bytes: size,
                image,
            })
        }
    }
}

fn append_file(
    out: &mut String,
    images: &mut Vec<ImageData>,
    remaining_text_budget: &mut usize,
    remaining_image_budget: &mut usize,
    image_index: &mut usize,
    auto_resize: bool,
    path: &str,
) {
    let escaped = xml_escape(path);
    let max_text = (MAX_TEXT_FILE_BYTES as usize).min(*remaining_text_budget);
    let max_image = (MAX_IMAGE_FILE_BYTES as usize).min(*remaining_image_budget);
    let read = match read_goal_file(Path::new(path), max_text, max_image) {
        Ok(r) => r,
        Err(GoalReadError::Unreadable(msg)) => {
            append_unreadable(out, &escaped, &format!("Could not read file: {msg}"));
            return;
        }
        Err(GoalReadError::NotRegularFile) => {
            append_unreadable(out, &escaped, "Could not read file: not a regular file.");
            return;
        }
        Err(GoalReadError::NotText) => {
            append_unreadable(
                out,
                &escaped,
                "File is not valid UTF-8 text or supported image.",
            );
            return;
        }
        Err(GoalReadError::TextTooLarge(len)) => {
            append_text_too_large(out, &escaped, len);
            return;
        }
        Err(GoalReadError::ImageTooLarge { mime, len }) => {
            append_image_too_large(out, &escaped, mime, len);
            return;
        }
    };
    let len = read.len;
    match read.body {
        GoalFileBody::Image { mime, bytes } => {
            *remaining_image_budget = remaining_image_budget.saturating_sub(bytes.len());
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let raw = ImageData::new(mime, b64);
            let fitted = if auto_resize {
                ref_tools::imgfit::fit_image_data(&raw).unwrap_or(raw)
            } else {
                raw
            };
            let final_mime = fitted.mime.clone();
            *image_index += 1;
            images.push(fitted);
            out.push_str(&format!(
                "<file path=\"{escaped}\" type=\"image\" mime=\"{final_mime}\" bytes=\"{len}\">\nAttached as image #{image_index} below.\n</file>\n"
            ));
        }
        GoalFileBody::Text(text) => {
            *remaining_text_budget = remaining_text_budget.saturating_sub(text.len());
            out.push_str(&format!(
                "<file path=\"{escaped}\">\n{}\n</file>\n",
                text.trim_end()
            ));
        }
    }
}

/// Reads all configured goal files fresh from disk (never cached) and formats the injection block.
fn build_injection(goal: &SessionGoal, auto_resize: bool) -> Option<GoalInjection> {
    if goal.is_empty() {
        return None;
    }
    let mut out = String::from("<session_goal>\n");
    let text = goal.text.trim();
    if !text.is_empty() {
        out.push_str("<text>\n");
        out.push_str(text);
        out.push_str("\n</text>\n");
    }
    let mut images = Vec::new();
    let mut remaining_text_budget = MAX_TOTAL_TEXT_BYTES;
    let mut remaining_image_budget = MAX_TOTAL_IMAGE_BYTES;
    let mut image_index = 0usize;
    for path in &goal.files {
        append_file(
            &mut out,
            &mut images,
            &mut remaining_text_budget,
            &mut remaining_image_budget,
            &mut image_index,
            auto_resize,
            path,
        );
    }
    out.push_str("</session_goal>");
    Some(GoalInjection { text: out, images })
}

fn fresh_text_binding(m: &Message) -> Option<[u8; 32]> {
    let [ref_proto::Part::Text { text, time }] = m.parts.as_slice() else {
        return None;
    };
    if m.role != Role::User || m.source != MessageSource::Human || m.goal_context.is_some() {
        return None;
    }
    if text.trim().is_empty() {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(b"goal-text-v1");
    hash.update((m.id.len() as u64).to_le_bytes());
    hash.update(m.id.as_bytes());
    hash.update(m.time.to_le_bytes());
    hash.update(time.to_le_bytes());
    hash.update((text.len() as u64).to_le_bytes());
    hash.update(text.as_bytes());
    Some(hash.finalize().into())
}

fn epoch_summary(slice: &[Message]) -> Option<&str> {
    slice
        .first()
        .filter(|m| m.role == Role::User && m.source == MessageSource::Compaction)
        .map(|m| m.id.as_str())
}

fn fresh_candidate<'a>(st: &'a SessionState, slice: &[Message]) -> Option<&'a str> {
    let (window, summary, id, binding) = st.fresh_goal_text.as_ref()?;
    if st.window_start_seq != *window || summary.as_deref() != epoch_summary(slice) {
        return None;
    }
    let mut matches = st.messages.iter().chain(&st.queue).filter(|m| m.id == *id);
    let msg = matches.next()?;
    if matches.next().is_some() || fresh_text_binding(msg)? != *binding {
        return None;
    }
    Some(id)
}

/// Only an accepted Prompt RPC can supply this evidence, never history replay.
pub(crate) fn remember_fresh_text(st: &mut SessionState, msg: &Message) {
    if st.text_base.floor() <= st.window_start_seq || st.text_base.conflicted() {
        return;
    }
    let slice = &st.messages[crate::convert::effective_start(&st.messages)..];
    if slice
        .iter()
        .any(|m| m.role == Role::Assistant || m.goal_context.is_some())
    {
        return;
    }
    if fresh_candidate(st, slice).is_some() {
        return;
    }
    let summary = epoch_summary(slice).map(str::to_owned);
    st.fresh_goal_text = fresh_text_binding(msg)
        .map(|binding| (st.window_start_seq, summary, msg.id.clone(), binding));
}

fn find_injection_target(slice: &[Message]) -> Option<&str> {
    slice
        .iter()
        .find(|m| {
            m.role == Role::User
                && matches!(
                    m.source,
                    MessageSource::Human | MessageSource::Spawn { .. } | MessageSource::Peer { .. }
                )
        })
        .or_else(|| {
            slice
                .iter()
                .find(|m| m.role == Role::User && m.source == MessageSource::Compaction)
        })
        .map(|m| m.id.as_str())
}

fn eligible_target(st: &SessionState) -> Option<&str> {
    let start = crate::convert::effective_start(&st.messages);
    let slice = &st.messages[start..];
    let target = find_injection_target(slice)?;
    let first = st.writable_from()?;
    if first <= start || st.find_message(target)? >= first {
        return Some(target);
    }
    let candidate = fresh_candidate(st, slice)?;
    // Still queued is not delivered. A frozen original must never be edited.
    st.messages[first..]
        .iter()
        .find(|m| m.id == candidate)
        .map(|m| m.id.as_str())
}

/// The fallback alone requires proof that the frozen original and the replacement
/// stayed bound to the same goal and epoch across the disk read.
fn fallback_proof(hub: &Hub, s: &Arc<Session>, st: &SessionState) -> Option<[u8; 32]> {
    if st.closed || hub.shutdown.is_cancelled() || st.text_base.conflicted() {
        return None;
    }
    if !Arc::ptr_eq(&hub.session(&s.id)?, s) {
        return None;
    }
    let slice = &st.messages[crate::convert::effective_start(&st.messages)..];
    let original = find_injection_target(slice)?;
    let i = st.find_message(original)?;
    if i >= st.writable_from()? {
        return None;
    }
    let mut hash = Sha256::new();
    let evidence = (i, &st.messages[i], &st.fresh_goal_text, &st.info.goal);
    serde_json::to_writer(&mut hash, &evidence).ok()?;
    Some(hash.finalize().into())
}

/// Injects a fresh disk read of the session's goal into the first prompt of the current
/// context epoch (or its compaction summary if no subsequent user prompt exists yet).
pub(crate) async fn inject_for_epoch(hub: &Arc<Hub>, s: &Arc<Session>, auto_resize: bool) {
    let (goal, target_id, proof) = {
        let st = s.lock();
        let Some(goal) = st.info.goal.clone().filter(|g| !g.is_empty()) else {
            return;
        };
        let slice = &st.messages[crate::convert::effective_start(&st.messages)..];
        if slice
            .iter()
            .any(|m| m.role == Role::Assistant || m.goal_context.is_some())
        {
            return;
        }
        let Some(target) = eligible_target(&st) else {
            return;
        };
        let proof = if st.text_base.floor() <= st.window_start_seq
            || find_injection_target(slice) == Some(target)
        {
            None
        } else {
            let Some(proof) = fallback_proof(hub, s, &st) else {
                return;
            };
            Some(proof)
        };
        (goal, target.to_owned(), proof)
    };
    let inj = match tokio::task::spawn_blocking(move || build_injection(&goal, auto_resize)).await {
        Ok(Some(inj)) => inj,
        Ok(None) => return,
        Err(_) => {
            tracing::warn!("goal injection task failed");
            return;
        }
    };
    {
        let mut st = s.lock();
        let start = crate::convert::effective_start(&st.messages);
        if st.messages[start..]
            .iter()
            .any(|m| m.role == Role::Assistant || m.goal_context.is_some())
        {
            return;
        }
        let Some(idx) = st.messages[start..].iter().position(|m| m.id == target_id) else {
            return;
        };
        if st.writable_from().is_none_or(|first| start + idx < first) {
            return;
        }
        if let Some(proof) = proof
            && (eligible_target(&st) != Some(target_id.as_str())
                || fallback_proof(hub, s, &st) != Some(proof))
        {
            return;
        }
        st.fresh_goal_text = None;
        let msg = &mut st.messages[start + idx];
        msg.goal_context = Some(inj);
        hub.emit_message(&s.id, msg);
    }
    crate::ops::persist(hub, s);
}

pub(crate) fn format_goal(goal: Option<&SessionGoal>) -> String {
    let Some(goal) = goal.filter(|g| !g.is_empty()) else {
        return "Goal: (none)".to_string();
    };
    let mut out = String::from("Goal:\n");
    if goal.text.trim().is_empty() {
        out.push_str("Text: (none)\n");
    } else {
        out.push_str("Text: ");
        out.push_str(goal.text.trim());
        out.push('\n');
    }
    if goal.files.is_empty() {
        out.push_str("Files: (none)");
    } else {
        out.push_str("Files:\n");
        for f in &goal.files {
            out.push_str("- ");
            out.push_str(f);
            out.push('\n');
        }
        out.pop();
    }
    out
}

pub(crate) fn epoch_note(st: &SessionState) -> &'static str {
    let start = crate::convert::effective_start(&st.messages);
    let in_progress = st.messages[start..]
        .iter()
        .any(|m| m.role == Role::Assistant || m.goal_context.is_some());
    if in_progress {
        "\nNote: the current context epoch is already underway; changes take effect after the next compaction."
    } else {
        ""
    }
}

pub(crate) fn parse_opt_text(input: &Value, key: &str) -> Result<Option<String>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| format!("Error: parameter `{key}` must be a string.")),
    }
}

pub(crate) fn parse_opt_files(input: &Value, key: &str) -> Result<Option<Vec<String>>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for (i, item) in arr.iter().enumerate() {
                let Some(s) = item.as_str() else {
                    return Err(format!("Error: `{key}[{i}]` must be a string."));
                };
                out.push(s.to_string());
            }
            Ok(Some(out))
        }
        Some(_) => Err(format!(
            "Error: parameter `{key}` must be an array of strings."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_goal_binding_rejects_replay_changes() {
        let mut msg = crate::session::user_message(MessageSource::Human, "new".into(), vec![]);
        let binding = fresh_text_binding(&msg);
        assert!(binding.is_some());
        msg.time += 1;
        assert!(fresh_text_binding(&msg) != binding);
        msg.time -= 1;
        msg.parts = vec![ref_proto::Part::Text {
            text: "old".into(),
            time: msg.time,
        }];
        assert!(fresh_text_binding(&msg) != binding);
        msg.source = MessageSource::Reminder;
        assert!(fresh_text_binding(&msg).is_none());
        msg.source = MessageSource::Human;
        msg.parts.push(ref_proto::Part::Image {
            image: ImageData::default(),
            name: None,
        });
        assert!(fresh_text_binding(&msg).is_none());
    }

    fn temp_test_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ref-goal-unit-{tag}-{}-{}",
            std::process::id(),
            crate::util::random_hex(6)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_goal_file_text_size_boundary() {
        let dir = temp_test_dir("text-boundary");
        let limit = MAX_TEXT_FILE_BYTES as usize;
        let exact = dir.join("exact.txt");
        let over = dir.join("over.txt");
        std::fs::write(&exact, vec![b'a'; limit]).unwrap();
        std::fs::write(&over, vec![b'a'; limit + 1]).unwrap();

        match read_goal_file(&exact, limit, MAX_IMAGE_FILE_BYTES as usize) {
            Ok(read) => {
                assert_eq!(read.len, MAX_TEXT_FILE_BYTES);
                match read.body {
                    GoalFileBody::Text(text) => assert_eq!(text.len(), limit),
                    GoalFileBody::Image { .. } => panic!("expected text"),
                }
            }
            Err(_) => panic!("expected exact limit file to succeed"),
        }

        match read_goal_file(&over, limit, MAX_IMAGE_FILE_BYTES as usize) {
            Err(GoalReadError::TextTooLarge(n)) => assert_eq!(n, MAX_TEXT_FILE_BYTES + 1),
            _ => panic!("expected TextTooLarge for limit + 1"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_goal_file_returns_truncated_png_header_as_image() {
        let dir = temp_test_dir("truncated-png");
        let path = dir.join("broken.png");
        let header = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        std::fs::write(&path, header).unwrap();

        match read_goal_file(
            &path,
            MAX_TEXT_FILE_BYTES as usize,
            MAX_IMAGE_FILE_BYTES as usize,
        ) {
            Ok(read) => {
                assert_eq!(read.len, header.len() as u64);
                match read.body {
                    GoalFileBody::Image { mime, bytes } => {
                        assert_eq!(mime, "image/png");
                        assert_eq!(bytes, header);
                    }
                    GoalFileBody::Text(_) => panic!("expected image"),
                }
            }
            Err(_) => panic!("expected PNG header to be returned as image"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
