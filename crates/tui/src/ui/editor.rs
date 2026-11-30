//! Multi-line prompt editor: CJK-aware cursor, soft wrap, selection, paste tokens, image
//! attachments, history and undo.

use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ref_proto::ImageData;
use unicode_segmentation::UnicodeSegmentation;

use super::theme;
use crate::text::{expand_tabs, gwidth, width};

/// Most undo snapshots kept.
/// The editor is laid out in at least this many columns, however narrow the screen.
pub const MIN_EDITOR_COLS: usize = 1;
const UNDO_LIMIT: usize = 200;
/// A paste of at least this many lines, or more than `PASTE_COLLAPSE_CHARS` characters, is
/// collapsed into a token.
const PASTE_COLLAPSE_LINES: usize = 3;
const PASTE_COLLAPSE_CHARS: usize = 150;
/// Start of the token that stands for an attached image, `[Image N]`.
const IMAGE_TOKEN_PREFIX: &str = "[Image ";

fn image_token(n: usize) -> String {
    format!("{IMAGE_TOKEN_PREFIX}{n}]")
}

#[derive(Debug, Clone)]
pub struct Paste {
    pub token: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Attachment {
    pub token: String,
    pub image: ImageData,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpan {
    pub start: usize,
    pub end: usize,
    pub name: String,
}

#[derive(Debug, Clone)]
struct Snapshot {
    text: String,
    cursor: usize,
    pastes: Arc<Vec<Paste>>,
    images: Arc<Vec<Attachment>>,
    commands: Arc<Vec<CommandSpan>>,
    paste_seq: usize,
    image_seq: usize,
}

fn pastes_eq(a: &[Paste], b: &[Paste]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.token == y.token && x.text == y.text)
}

fn images_eq(a: &[Attachment], b: &[Attachment]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.token == y.token
                && x.name == y.name
                && x.image.mime == y.image.mime
                && x.image.data == y.image.data
                && x.image.id == y.image.id
                && x.image.size == y.image.size
        })
}

#[derive(Debug, Clone, Default)]
pub struct Editor {
    pub text: String,
    /// Byte offset of the cursor (always on a grapheme boundary).
    pub cursor: usize,
    /// Selection anchor (byte offset), when selecting with shift+arrows.
    pub anchor: Option<usize>,
    pastes: Vec<Paste>,
    pub images: Vec<Attachment>,
    pub commands: Vec<CommandSpan>,
    paste_seq: usize,
    image_seq: usize,
    /// Preferred visual column for up/down.
    pref_col: Option<usize>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// True while coalescing consecutive single-char inserts into one undo step.
    coalescing: bool,
    /// Width used by the last layout (for up/down).
    pub last_width: usize,
    /// Scroll offset of visible rows.
    pub scroll: usize,
    /// Horizontal column scroll offset when drawn as a single-line input.
    pub hscroll: usize,
    /// A single-click press is being dragged (mouse selection).
    pub dragging: bool,
    /// Raw byte offset of the initial mouse-down (before token-boundary snapping).
    press_off: Option<usize>,
}

/// A visual row: byte range `[start, end)` of `text`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VRow {
    pub start: usize,
    pub end: usize,
    /// Last row of its logical line.
    pub last: bool,
}

pub struct Submit {
    pub text: String,
    pub images: Vec<(ImageData, Option<String>)>,
    pub commands: Vec<CommandSpan>,
}

impl Editor {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.images.is_empty()
    }

    fn matches_snapshot(&self, s: &Snapshot) -> bool {
        s.text == self.text
            && s.paste_seq == self.paste_seq
            && s.image_seq == self.image_seq
            && pastes_eq(&s.pastes, &self.pastes)
            && images_eq(&s.images, &self.images)
            && s.commands.as_slice() == self.commands.as_slice()
    }

    fn capture_snapshot(&self) -> Snapshot {
        let pastes = self
            .undo
            .last()
            .filter(|s| pastes_eq(&s.pastes, &self.pastes))
            .map(|s| Arc::clone(&s.pastes))
            .unwrap_or_else(|| Arc::new(self.pastes.clone()));
        let images = self
            .undo
            .last()
            .filter(|s| images_eq(&s.images, &self.images))
            .map(|s| Arc::clone(&s.images))
            .unwrap_or_else(|| Arc::new(self.images.clone()));
        let commands = self
            .undo
            .last()
            .filter(|s| s.commands.as_slice() == self.commands.as_slice())
            .map(|s| Arc::clone(&s.commands))
            .unwrap_or_else(|| Arc::new(self.commands.clone()));
        Snapshot {
            text: self.text.clone(),
            cursor: self.cursor,
            pastes,
            images,
            commands,
            paste_seq: self.paste_seq,
            image_seq: self.image_seq,
        }
    }

    fn snapshot(&mut self) {
        if self.undo.last().is_some_and(|s| self.matches_snapshot(s)) {
            return;
        }
        let snap = self.capture_snapshot();
        self.undo.push(snap);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn swap_snapshot(&mut self, snap: Snapshot) -> Snapshot {
        let text = std::mem::replace(&mut self.text, snap.text);
        let cursor = self.cursor;
        let paste_seq = std::mem::replace(&mut self.paste_seq, snap.paste_seq);
        let image_seq = std::mem::replace(&mut self.image_seq, snap.image_seq);

        let pastes = if pastes_eq(&snap.pastes, &self.pastes) {
            Arc::clone(&snap.pastes)
        } else {
            let prev = std::mem::take(&mut self.pastes);
            self.pastes = Arc::try_unwrap(snap.pastes).unwrap_or_else(|a| (*a).clone());
            Arc::new(prev)
        };

        let images = if images_eq(&snap.images, &self.images) {
            Arc::clone(&snap.images)
        } else {
            let prev = std::mem::take(&mut self.images);
            self.images = Arc::try_unwrap(snap.images).unwrap_or_else(|a| (*a).clone());
            Arc::new(prev)
        };

        let commands = if snap.commands.as_slice() == self.commands.as_slice() {
            Arc::clone(&snap.commands)
        } else {
            let prev = std::mem::take(&mut self.commands);
            self.commands = Arc::try_unwrap(snap.commands).unwrap_or_else(|a| (*a).clone());
            Arc::new(prev)
        };

        self.cursor = snap.cursor.min(self.text.len());
        self.anchor = None;
        self.pref_col = None;
        self.coalescing = false;

        Snapshot {
            text,
            cursor,
            pastes,
            images,
            commands,
            paste_seq,
            image_seq,
        }
    }

    pub fn undo(&mut self) {
        if let Some(snap) = self.undo.pop() {
            let redo = self.swap_snapshot(snap);
            self.redo.push(redo);
        }
    }

    pub fn redo(&mut self) {
        if let Some(snap) = self.redo.pop() {
            let undo = self.swap_snapshot(snap);
            self.undo.push(undo);
        }
    }

    pub fn set_text(&mut self, t: &str) {
        self.snapshot();
        self.text = t.to_string();
        self.cursor = self.text.len();
        self.anchor = None;
        self.pref_col = None;
        self.hscroll = 0;
        self.commands.clear();
        self.gc_tokens();
        self.coalescing = false;
    }

    fn reset_fields(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.anchor = None;
        self.pastes.clear();
        self.images.clear();
        self.commands.clear();
        self.paste_seq = 0;
        self.image_seq = 0;
        self.pref_col = None;
        self.scroll = 0;
        self.hscroll = 0;
        self.dragging = false;
        self.press_off = None;
        self.coalescing = false;
    }

    pub fn clear(&mut self) {
        self.snapshot();
        self.reset_fields();
    }

    /// Replaces the entire editor contents with a single image attachment as one undo step.
    pub fn replace_with_image(&mut self, image: ImageData, name: Option<String>) {
        self.snapshot();
        self.reset_fields();
        self.attach_image_raw(image, name);
    }

    // -- selection ----------------------------------------------------------

    pub fn selection(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        if a == self.cursor {
            return None;
        }
        Some((a.min(self.cursor), a.max(self.cursor)))
    }

    pub fn selected_text(&self) -> Option<String> {
        self.selection().map(|(a, b)| self.text[a..b].to_string())
    }

    fn delete_selection_raw(&mut self) -> bool {
        if let Some((a, b)) = self.selection() {
            self.replace_text_range(a, b, "");
            self.cursor = a;
            self.anchor = None;
            self.gc_tokens();
            return true;
        }
        self.anchor = None;
        false
    }

    fn delete_selection(&mut self) -> bool {
        if self.selection().is_some() {
            self.snapshot();
            return self.delete_selection_raw();
        }
        self.anchor = None;
        false
    }

    /// Begin/extend (`extend = true`) or clear the selection before a movement.
    pub fn select_mode(&mut self, extend: bool) {
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
    }

    // -- editing ------------------------------------------------------------

    pub fn insert(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if !self.delete_selection() {
            self.snapshot_coalesced(s);
        }
        self.insert_raw(s);
        self.coalescing = is_coalescable_insert(s);
    }

    fn insert_raw(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let s = expand_tabs(&s);
        self.replace_text_range(self.cursor, self.cursor, &s);
        self.cursor += s.len();
        self.pref_col = None;
    }

    fn replace_text_range(&mut self, start: usize, end: usize, rep: &str) {
        self.text.replace_range(start..end, rep);
        adjust_command_spans(&mut self.commands, start, end, rep.len());
    }

    /// Snapshot unless continuing an active single-character typing run.
    fn snapshot_coalesced(&mut self, s: &str) {
        if !self.coalescing || !is_coalescable_insert(s) || self.undo.is_empty() {
            self.snapshot();
        }
    }

    pub fn newline(&mut self) {
        self.insert("\n");
    }

    fn prev_boundary(&self, i: usize) -> usize {
        self.text[..i]
            .grapheme_indices(true)
            .next_back()
            .map(|(j, _)| j)
            .unwrap_or(0)
    }

    fn next_boundary(&self, i: usize) -> usize {
        self.text[i..]
            .graphemes(true)
            .next()
            .map(|g| i + g.len())
            .unwrap_or(i)
    }

    /// Token (paste / image / command) ending exactly at `i` or containing it.
    fn token_around(&self, i: usize) -> Option<(usize, usize)> {
        if let Some(c) = self.commands.iter().find(|c| i > c.start && i <= c.end) {
            return Some((c.start, c.end));
        }
        let toks = self
            .pastes
            .iter()
            .map(|p| p.token.as_str())
            .chain(self.images.iter().map(|a| a.token.as_str()));
        for t in toks {
            let mut from = 0;
            while let Some(p) = self.text[from..].find(t) {
                let s = from + p;
                let e = s + t.len();
                if i > s && i <= e {
                    return Some((s, e));
                }
                from = e;
            }
        }
        None
    }

    /// Token range `(s, e)` strictly containing byte offset `i` (`s < i < e`).
    fn token_containing(&self, i: usize) -> Option<(usize, usize)> {
        self.token_ranges()
            .into_iter()
            .find(|&(s, e)| i > s && i < e)
    }

    /// Snaps `i` to the nearer boundary when it falls strictly inside a paste/image token.
    fn snap_out_of_token(&self, i: usize) -> usize {
        match self.token_containing(i) {
            Some((s, e)) if i - s <= e - i => s,
            Some((_, e)) => e,
            None => i,
        }
    }

    /// Snaps `pos` out of a token, moving in `dir` whenever nearest-boundary snapping would stall.
    fn snap_token_in_dir(&self, pos: usize, dir: i32) -> usize {
        let Some((s, e)) = self.token_containing(pos) else {
            return pos;
        };
        let near = if pos - s <= e - pos { s } else { e };
        let stalled = if dir < 0 {
            near >= self.cursor
        } else {
            near <= self.cursor
        };
        if stalled {
            if dir < 0 { s } else { e }
        } else {
            near
        }
    }
    pub fn backspace(&mut self) {
        self.coalescing = false;
        if self.delete_selection() {
            return;
        }
        if self.cursor == 0 {
            return;
        }
        self.snapshot();
        let (s, e) = self
            .token_around(self.cursor)
            .unwrap_or((self.prev_boundary(self.cursor), self.cursor));
        self.replace_text_range(s, e, "");
        self.cursor = s;
        self.pref_col = None;
        self.gc_tokens();
    }

    pub fn delete(&mut self) {
        self.coalescing = false;
        if self.delete_selection() {
            return;
        }
        if self.cursor >= self.text.len() {
            return;
        }
        self.snapshot();
        let n = self.next_boundary(self.cursor);
        let (s, e) = self
            .token_around(n)
            .filter(|(s, _)| *s >= self.cursor)
            .unwrap_or((self.cursor, n));
        self.replace_text_range(s, e, "");
        self.gc_tokens();
    }

    fn word_left_pos(&self) -> usize {
        if let Some((s, _)) = self.token_around(self.cursor) {
            return s;
        }
        let before = &self.text[..self.cursor];
        // Skip trailing whitespace and check if a token ends right before it.
        let trimmed_len = before.trim_end_matches(char::is_whitespace).len();
        if trimmed_len > 0
            && let Some((s, _)) = self.token_around(trimmed_len)
        {
            return s;
        }
        let mut idx = self.cursor;
        let mut seen_word = false;
        for (i, w) in before.split_word_bound_indices().rev() {
            let is_space = w.chars().all(char::is_whitespace);
            if is_space && seen_word {
                break;
            }
            if !is_space {
                if seen_word && w.chars().all(|c| !c.is_alphanumeric()) {
                    break;
                }
                seen_word = true;
            }
            idx = i;
            if seen_word && !w.chars().any(char::is_alphanumeric) {
                break;
            }
        }
        self.token_containing(idx).map_or(idx, |(s, _)| s)
    }

    fn word_right_pos(&self) -> usize {
        let after = &self.text[self.cursor..];
        let ws_bytes: usize = after
            .chars()
            .take_while(|c| c.is_whitespace())
            .map(char::len_utf8)
            .sum();
        let next_non_ws = self.cursor + ws_bytes;
        if let Some(&(_, e)) = self.token_ranges().iter().find(|&&(s, _)| s == next_non_ws) {
            return e;
        }
        let mut idx = self.cursor;
        let mut seen_word = false;
        for (i, w) in after.split_word_bound_indices() {
            let is_space = w.chars().all(char::is_whitespace);
            if is_space && seen_word {
                break;
            }
            idx = self.cursor + i + w.len();
            if !is_space {
                seen_word = true;
                if !w.chars().any(char::is_alphanumeric) {
                    break;
                }
            }
        }
        self.token_containing(idx).map_or(idx, |(_, e)| e)
    }

    pub fn delete_word_back(&mut self) {
        self.coalescing = false;
        if self.delete_selection() {
            return;
        }
        let p = self.word_left_pos();
        if p < self.cursor {
            self.snapshot();
            self.replace_text_range(p, self.cursor, "");
            self.cursor = p;
            self.gc_tokens();
        }
    }

    pub fn delete_word_forward(&mut self) {
        self.coalescing = false;
        if self.delete_selection() {
            return;
        }
        let p = self.word_right_pos();
        if p > self.cursor {
            self.snapshot();
            self.replace_text_range(self.cursor, p, "");
            self.gc_tokens();
        }
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map(|i| self.cursor + i)
            .unwrap_or(self.text.len())
    }

    pub fn kill_to_start(&mut self) {
        self.coalescing = false;
        let s = self.line_start();
        let s = if s == self.cursor && s > 0 { s - 1 } else { s };
        if s < self.cursor {
            self.snapshot();
            self.replace_text_range(s, self.cursor, "");
            self.cursor = s;
            self.anchor = None;
            self.gc_tokens();
        }
    }

    pub fn kill_to_end(&mut self) {
        self.coalescing = false;
        let e = self.line_end();
        let e = if e == self.cursor && e < self.text.len() {
            e + 1
        } else {
            e
        };
        if e > self.cursor {
            self.snapshot();
            self.replace_text_range(self.cursor, e, "");
            self.anchor = None;
            self.gc_tokens();
        }
    }

    // -- movement ------------------------------------------------------------

    pub fn left(&mut self) {
        self.coalescing = false;
        let p = self.prev_boundary(self.cursor);
        self.cursor = self.token_containing(p).map_or(p, |(s, _)| s);
        self.pref_col = None;
        if self.anchor.is_some() {
            self.snap_selection();
        }
    }

    pub fn right(&mut self) {
        self.coalescing = false;
        let p = self.next_boundary(self.cursor);
        self.cursor = self.token_containing(p).map_or(p, |(_, e)| e);
        self.pref_col = None;
        if self.anchor.is_some() {
            self.snap_selection();
        }
    }

    pub fn word_left(&mut self) {
        self.coalescing = false;
        self.cursor = self.word_left_pos();
        self.pref_col = None;
        if self.anchor.is_some() {
            self.snap_selection();
        }
    }

    pub fn word_right(&mut self) {
        self.coalescing = false;
        self.cursor = self.word_right_pos();
        self.pref_col = None;
        if self.anchor.is_some() {
            self.snap_selection();
        }
    }

    pub fn home(&mut self) {
        self.coalescing = false;
        self.cursor = self.line_start();
        self.pref_col = None;
    }

    pub fn end(&mut self) {
        self.coalescing = false;
        self.cursor = self.line_end();
        self.pref_col = None;
    }

    pub fn buf_start(&mut self) {
        self.coalescing = false;
        self.cursor = 0;
    }

    pub fn buf_end(&mut self) {
        self.coalescing = false;
        self.cursor = self.text.len();
    }

    /// Moves one visual row up; returns false if already on the first row.
    pub fn up(&mut self) -> bool {
        self.vmove(-1)
    }

    pub fn down(&mut self) -> bool {
        self.vmove(1)
    }

    fn vmove(&mut self, dir: i32) -> bool {
        self.coalescing = false;
        let rows = self.layout(self.last_width.max(MIN_EDITOR_COLS));
        let (r, col) = self.cursor_rc(&rows);
        let nr = r as i32 + dir;
        if nr < 0 || nr as usize >= rows.len() {
            return false;
        }
        let want = *self.pref_col.get_or_insert(col);
        let row = rows[nr as usize];
        let mut x = 0;
        let mut pos = row.start;
        for (i, g) in self.text[row.start..row.end].grapheme_indices(true) {
            if g == "\n" {
                break;
            }
            let w = gwidth(g);
            if x + w > want {
                break;
            }
            x += w;
            pos = row.start + i + g.len();
        }
        if !row.last && pos == row.end && row.end > row.start && self.token_around(pos).is_some() {
            pos = self.prev_boundary(row.end);
        }
        self.cursor = self.snap_token_in_dir(pos, dir);
        if self.anchor.is_some() {
            self.snap_selection();
        }
        true
    }

    pub fn on_first_row(&self) -> bool {
        let rows = self.layout(self.last_width.max(MIN_EDITOR_COLS));
        self.cursor_rc(&rows).0 == 0
    }

    pub fn on_last_row(&self) -> bool {
        let rows = self.layout(self.last_width.max(MIN_EDITOR_COLS));
        self.cursor_rc(&rows).0 + 1 >= rows.len()
    }

    // -- tokens ----------------------------------------------------------------

    /// Inserts a large paste as a collapsed token (or literally if small).
    pub fn paste(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let s = crate::text::sanitize(&s);
        let lines = s.lines().count();
        if lines >= PASTE_COLLAPSE_LINES || s.chars().count() > PASTE_COLLAPSE_CHARS {
            self.snapshot();
            self.delete_selection_raw();
            self.paste_seq += 1;
            let token = if lines > 1 {
                format!("[Pasted ~{lines} lines]")
            } else {
                format!("[Pasted {} chars]", s.chars().count())
            };
            // Disambiguate identical tokens.
            let token = if self.pastes.iter().any(|p| p.token == token) {
                format!("{} #{}]", token.trim_end_matches(']'), self.paste_seq)
            } else {
                token
            };
            self.pastes.push(Paste {
                token: token.clone(),
                text: s,
            });
            self.insert_raw(&token);
            self.coalescing = false;
        } else {
            self.insert(&s);
        }
    }

    pub fn attach_image(&mut self, image: ImageData, name: Option<String>) {
        self.snapshot();
        self.delete_selection_raw();
        self.attach_image_raw(image, name);
    }

    fn attach_image_raw(&mut self, image: ImageData, name: Option<String>) {
        let max_text_seq = image_token_numbers(&self.text)
            .into_iter()
            .max()
            .unwrap_or(0);
        self.image_seq = self.image_seq.max(max_text_seq) + 1;
        let token = image_token(self.image_seq);
        self.images.push(Attachment {
            token: token.clone(),
            image,
            name,
        });
        let pad = if self.cursor > 0 && !self.text[..self.cursor].ends_with([' ', '\n']) {
            " "
        } else {
            ""
        };
        self.insert_raw(&format!("{pad}{token} "));
        self.coalescing = false;
    }

    /// Puts a previously sent prompt back: fills an empty editor, otherwise appends it after a
    /// blank line. `[Image N]` tokens in `text` are bound to `images` in token-number order (the
    /// order the editor created them) and renumbered after the editor's own images; images
    /// without a token get one at the end. Cursor at the end.
    pub fn restore(&mut self, text: &str, images: Vec<(ImageData, Option<String>)>) {
        if text.trim().is_empty() && images.is_empty() {
            return;
        }
        self.snapshot();
        let mut nums: Vec<usize> = image_token_numbers(text);
        nums.sort_unstable();
        nums.dedup();
        let mut images = images.into_iter();
        // Two passes (via placeholders) so renumbering never hits a token renamed earlier.
        let mut restored = text.to_string();
        let mut bound = Vec::new();
        for (i, n) in nums.into_iter().enumerate() {
            let Some(img) = images.next() else { break };
            restored = restored.replace(&image_token(n), &format!("\u{0}{i}\u{0}"));
            bound.push(img);
        }
        let max_existing_seq = image_token_numbers(&self.text)
            .into_iter()
            .chain(image_token_numbers(&restored))
            .max()
            .unwrap_or(0);
        self.image_seq = self.image_seq.max(max_existing_seq);
        for (i, (image, name)) in bound.into_iter().enumerate() {
            self.image_seq += 1;
            let token = image_token(self.image_seq);
            restored = restored.replace(&format!("\u{0}{i}\u{0}"), &token);
            self.images.push(Attachment { token, image, name });
        }
        let keep = self.text.trim_end();
        let keep_len = keep.len();
        self.commands.retain(|c| c.end <= keep_len);
        self.text = if keep.is_empty() {
            restored
        } else {
            format!("{keep}\n\n{restored}")
        };
        self.cursor = self.text.len();
        self.anchor = None;
        self.pref_col = None;
        for (image, name) in images {
            self.attach_image_raw(image, name);
        }
        self.coalescing = false;
    }

    /// Drops tokens no longer present in the text.
    fn gc_tokens(&mut self) {
        let t = &self.text;
        self.pastes.retain(|p| t.contains(&p.token));
        self.images.retain(|a| t.contains(&a.token));
        self.commands.retain(|c| {
            c.start < c.end
                && c.end <= t.len()
                && t.is_char_boundary(c.start)
                && t.is_char_boundary(c.end)
                && t[c.start..c.end].starts_with('/')
        });
        if self.pastes.is_empty() {
            self.paste_seq = 0;
        }
        if self.images.is_empty() {
            self.image_seq = 0;
        }
        self.cursor = self.cursor.min(self.text.len());
        while !self.text.is_char_boundary(self.cursor) {
            self.cursor -= 1;
        }
    }

    /// Final text (paste tokens expanded), images (in token order), and bound command spans.
    /// Image tokens stay in the text so the model can refer to them.
    pub fn submit(&mut self) -> Submit {
        let mut text = self.text.clone();
        let mut commands = self.commands.clone();
        for p in &self.pastes {
            if let Some(pos) = text.find(&p.token) {
                let end = pos + p.token.len();
                text.replace_range(pos..end, &p.text);
                adjust_command_spans(&mut commands, pos, end, p.text.len());
            }
        }
        commands.sort_by_key(|c| c.start);
        let images = self
            .images
            .iter()
            .filter(|a| self.text.contains(&a.token))
            .map(|a| (a.image.clone(), a.name.clone()))
            .collect();
        self.reset_fields();
        self.undo.clear();
        self.redo.clear();
        Submit {
            text,
            images,
            commands,
        }
    }

    /// Ranges of tokens in the text (for highlighting).
    pub(crate) fn token_ranges(&self) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = self.commands.iter().map(|c| (c.start, c.end)).collect();
        for t in self
            .pastes
            .iter()
            .map(|p| p.token.as_str())
            .chain(self.images.iter().map(|a| a.token.as_str()))
        {
            let mut from = 0;
            while let Some(p) = self.text[from..].find(t) {
                out.push((from + p, from + p + t.len()));
                from += p + t.len();
            }
        }
        out
    }

    // -- mouse ----------------------------------------------------------------

    /// Byte offset under screen cell (x, y) for the editor drawn at `area`. Rows above or below
    /// the area map to the row just outside the view, so dragging there scrolls.
    pub fn offset_at(&self, area: Rect, x: u16, y: u16) -> usize {
        let rows = self.layout((area.width as usize).max(MIN_EDITOR_COLS));
        let ri = if y < area.y {
            self.scroll.saturating_sub(1)
        } else if y >= area.y + area.height {
            self.scroll + area.height as usize
        } else {
            self.scroll + (y - area.y) as usize
        };
        // `layout` yields at least one row (even for empty text).
        let r = rows[ri.min(rows.len() - 1)];
        let want = x.saturating_sub(area.x) as usize;
        let mut col = 0;
        let mut pos = r.start;
        for (i, g) in self.text[r.start..r.end].grapheme_indices(true) {
            let w = gwidth(g);
            if g == "\n" || col + w > want {
                break;
            }
            col += w;
            pos = r.start + i + g.len();
        }
        pos
    }

    /// Left press at byte offset `off`: 1 click places the cursor (dragging then selects),
    /// 2 select the word, 3 the line.
    pub fn mouse_down(&mut self, off: usize, clicks: u8) {
        self.coalescing = false;
        let off = off.min(self.text.len());
        self.pref_col = None;
        self.dragging = clicks <= 1;
        self.press_off = (clicks <= 1).then_some(off);
        match clicks {
            2 => {
                if let Some((s, e)) = self
                    .token_ranges()
                    .into_iter()
                    .find(|&(s, e)| off >= s && off < e)
                {
                    self.anchor = Some(s);
                    self.cursor = e;
                } else {
                    let (a, b) = self
                        .text
                        .split_word_bound_indices()
                        .map(|(i, w)| (i, i + w.len()))
                        .find(|&(a, b)| off >= a && off < b)
                        .unwrap_or((off, off));
                    self.anchor = Some(a);
                    self.cursor = b;
                }
            }
            3 => {
                self.anchor = Some(self.text[..off].rfind('\n').map_or(0, |i| i + 1));
                self.cursor = self.text[off..]
                    .find('\n')
                    .map_or(self.text.len(), |i| off + i);
            }
            _ => {
                self.anchor = None;
                self.cursor = self.snap_out_of_token(off);
            }
        }
        self.snap_selection();
    }

    /// Drag to byte offset `off` after a single-click press: selects from the press point.
    pub fn mouse_drag(&mut self, off: usize) {
        if !self.dragging {
            return;
        }
        self.coalescing = false;
        if self.anchor.is_none() {
            self.anchor = Some(self.press_off.unwrap_or(self.cursor));
        }
        self.cursor = off.min(self.text.len());
        self.snap_selection();
    }

    pub fn mouse_up(&mut self) {
        self.dragging = false;
        self.press_off = None;
        if self.anchor == Some(self.cursor) {
            self.anchor = None;
        }
    }

    /// Paste / image tokens are selected whole: ends inside one move outward.
    fn snap_selection(&mut self) {
        let Some(anchor) = self.anchor else { return };
        let fwd = anchor <= self.cursor;
        let (mut a, mut b) = if fwd {
            (anchor, self.cursor)
        } else {
            (self.cursor, anchor)
        };
        for (s, e) in self.token_ranges() {
            if a > s && a < e {
                a = s;
            }
            if b > s && b < e {
                b = e;
            }
        }
        if fwd {
            self.anchor = Some(a);
            self.cursor = b;
        } else {
            self.anchor = Some(b);
            self.cursor = a;
        }
    }

    // -- layout & drawing --------------------------------------------------------

    /// Soft-wrapped visual rows for `w` columns (word wrap, CJK aware).
    pub fn layout(&self, w: usize) -> Vec<VRow> {
        let w = w.max(2);
        let mut rows = Vec::new();
        let mut line_start = 0;
        for line in self.text.split('\n') {
            let base = line_start;
            let mut start = 0usize;
            let mut x = 0usize;
            let mut last_space: Option<usize> = None;
            for (i, g) in line.grapheme_indices(true) {
                let gw = gwidth(g);
                // Spaces may hang past the edge (they become the break point).
                if g == " " && x + gw > w - 1 {
                    x += gw;
                    last_space = Some(i + 1);
                    continue;
                }
                // Reserve one column for the cursor at the end of a full row.
                if x + gw > w - 1 && i > start {
                    let brk = match last_space {
                        Some(s) if s > start => s,
                        _ => i,
                    };
                    rows.push(VRow {
                        start: base + start,
                        end: base + brk,
                        last: false,
                    });
                    start = brk;
                    x = width(&line[start..i]);
                    last_space = None;
                }
                x += gw;
                if g == " " {
                    last_space = Some(i + 1);
                }
            }
            rows.push(VRow {
                start: base + start,
                end: base + line.len(),
                last: true,
            });
            line_start += line.len() + 1;
        }
        rows
    }

    /// (visual row, column) of the cursor.
    fn cursor_rc(&self, rows: &[VRow]) -> (usize, usize) {
        for (ri, r) in rows.iter().enumerate() {
            let inside = self.cursor >= r.start
                && (self.cursor < r.end
                    || (self.cursor == r.end && (r.last || ri + 1 == rows.len())));
            if inside {
                return (ri, width(&self.text[r.start..self.cursor]));
            }
        }
        (rows.len().saturating_sub(1), 0)
    }

    /// Height (rows) needed for width `w`.
    pub fn height(&self, w: usize) -> usize {
        self.layout(w).len()
    }

    /// Draws into `area`; returns the screen cursor position.
    pub fn draw(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        placeholder: &str,
        focused: bool,
    ) -> Option<(u16, u16)> {
        let w = area.width as usize;
        self.last_width = w;
        if area.height == 0 || w == 0 {
            return None;
        }
        if self.text.is_empty() {
            let ph = crate::text::truncate(placeholder, w.saturating_sub(1));
            buf.set_string(area.x, area.y, ph, theme::fg(theme::DIM));
            return focused.then_some((area.x, area.y));
        }
        let rows = self.layout(w);
        let (cr, cc) = self.cursor_rc(&rows);
        let h = area.height as usize;
        if cr < self.scroll {
            self.scroll = cr;
        }
        if cr >= self.scroll + h {
            self.scroll = cr + 1 - h;
        }
        self.scroll = self.scroll.min(rows.len().saturating_sub(h));
        let sel = self.selection();
        let toks = self.token_ranges();
        let base = theme::text();
        for (i, r) in rows.iter().enumerate().skip(self.scroll).take(h) {
            let y = area.y + (i - self.scroll) as u16;
            let mut x = area.x;
            for (gi, g) in self.text[r.start..r.end].grapheme_indices(true) {
                let off = r.start + gi;
                let gw = gwidth(g) as u16;
                if g == "\n" || gw == 0 {
                    continue;
                }
                let mut st = base;
                if toks.iter().any(|(a, b)| off >= *a && off < *b) {
                    st = Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD);
                }
                if sel.is_some_and(|(a, b)| off >= a && off < b) {
                    st = st.bg(theme::SELECTION);
                }
                if x + gw > area.x + area.width {
                    break;
                }
                buf.set_string(x, y, g, st);
                x += gw;
            }
        }
        if !focused || cr < self.scroll {
            return None;
        }
        let y = area.y + (cr - self.scroll) as u16;
        Some((
            (area.x + cc as u16).min(area.x + area.width.saturating_sub(1)),
            y,
        ))
    }

    /// Draws a horizontally scrolling single-line input into `area`; returns cursor `(x, y)`.
    pub fn draw_single_line(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        bg: Option<ratatui::style::Color>,
        placeholder: &str,
        focused: bool,
    ) -> Option<(u16, u16)> {
        let w = area.width as usize;
        self.last_width = w;
        if area.height == 0 || w == 0 {
            return None;
        }
        let with_bg = |st: Style| match bg {
            Some(c) => st.bg(c),
            None => st,
        };
        if self.text.is_empty() {
            self.hscroll = 0;
            let ph = crate::text::truncate(placeholder, w.saturating_sub(1));
            buf.set_string(area.x, area.y, ph, with_bg(theme::fg(theme::DIM)));
            return focused.then_some((area.x, area.y));
        }
        let mut cursor_col = 0usize;
        let mut total_col = 0usize;
        for (gi, g) in self.text.grapheme_indices(true) {
            let gw = if g == "\n" { 1 } else { gwidth(g) };
            if gi < self.cursor {
                cursor_col += gw;
            }
            total_col += gw;
        }
        let avail = w.saturating_sub(1);
        if cursor_col < self.hscroll || avail == 0 {
            self.hscroll = cursor_col;
        } else if cursor_col > self.hscroll + avail {
            self.hscroll = cursor_col - avail;
        }
        let max_hscroll = (total_col + 1).saturating_sub(w);
        self.hscroll = self.hscroll.min(max_hscroll);

        let sel = self.selection();
        let toks = self.token_ranges();
        let base = with_bg(theme::text());
        let mut col = 0usize;
        let mut x = area.x;
        let right = area.x.saturating_add(area.width);
        for (gi, g) in self.text.grapheme_indices(true) {
            let disp = if g == "\n" { " " } else { g };
            let gw = if g == "\n" { 1 } else { gwidth(g) };
            if gw == 0 {
                continue;
            }
            if col + gw <= self.hscroll {
                col += gw;
                continue;
            }
            if col < self.hscroll {
                // Wide glyph straddling left scroll edge: pad with space.
                if x < right {
                    buf.set_string(x, area.y, " ", base);
                    x += 1;
                }
                col += gw;
                continue;
            }
            if x.saturating_add(gw as u16) > right {
                break;
            }
            let mut st = base;
            if toks.iter().any(|(a, b)| gi >= *a && gi < *b) {
                st = with_bg(Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD));
            }
            if sel.is_some_and(|(a, b)| gi >= a && gi < b) {
                st = st.bg(theme::SELECTION);
            }
            buf.set_string(x, area.y, disp, st);
            x += gw as u16;
            col += gw;
        }
        if !focused {
            return None;
        }
        let cx = cursor_col.saturating_sub(self.hscroll);
        Some((
            (area.x.saturating_add(cx as u16)).min(right.saturating_sub(1)),
            area.y,
        ))
    }

    /// Byte offset under screen column `x` for a single-line editor drawn at `area`.
    pub fn offset_at_single_line(&self, area: Rect, x: u16) -> usize {
        let want = self.hscroll + x.saturating_sub(area.x) as usize;
        let mut col = 0usize;
        let mut pos = 0usize;
        for (i, g) in self.text.grapheme_indices(true) {
            let gw = if g == "\n" { 1 } else { gwidth(g) };
            if col + gw > want {
                break;
            }
            col += gw;
            pos = i + g.len();
        }
        pos
    }
    /// The `@word` being typed at the cursor: (byte start of `@`, query).
    pub fn mention(&self) -> Option<(usize, String)> {
        let before = &self.text[..self.cursor];
        let at = before.rfind('@')?;
        let q = &before[at + 1..];
        if q.contains(char::is_whitespace) {
            return None;
        }
        if at > 0 && !before[..at].ends_with(char::is_whitespace) {
            return None;
        }
        Some((at, q.to_string()))
    }

    /// Replace `[start, cursor)` with `s`.
    pub fn replace_before_cursor(&mut self, start: usize, s: &str) {
        if start > self.cursor {
            return;
        }
        self.replace_range(start, self.cursor, s);
    }

    fn floor_char_boundary(&self, idx: usize) -> usize {
        let mut i = idx.min(self.text.len());
        while i > 0 && !self.text.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    /// Replace `[start, end)` with `s`.
    pub fn replace_range(&mut self, start: usize, end: usize, s: &str) {
        let start = self.floor_char_boundary(start);
        let end = self.floor_char_boundary(end).max(start);
        self.snapshot();
        self.replace_text_range(start, end, s);
        self.cursor = start + s.len();
        self.anchor = None;
        self.pref_col = None;
        self.gc_tokens();
        self.coalescing = false;
    }

    /// Replaces `[start, end)` with `/name` and records it as a bound `CommandSpan`.
    pub fn insert_command_token(&mut self, start: usize, end: usize, name: &str) {
        let start = self.floor_char_boundary(start);
        let end = self.floor_char_boundary(end).max(start);
        let token = format!("/{name}");
        self.snapshot();
        self.replace_text_range(start, end, &token);
        let tok_end = start + token.len();
        self.commands.push(CommandSpan {
            start,
            end: tok_end,
            name: name.to_string(),
        });
        self.commands.sort_by_key(|c| c.start);
        self.cursor = tok_end;
        self.anchor = None;
        self.pref_col = None;
        self.gc_tokens();
        self.coalescing = false;
    }
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct History {
    pub items: Vec<String>,
    /// Index while browsing (None = editing a fresh draft).
    pos: Option<usize>,
    draft: String,
    draft_shell: bool,
    shell_only: bool,
    path: Option<std::path::PathBuf>,
}

const HISTORY_MAX: usize = 500;

impl History {
    pub fn with_path(path: std::path::PathBuf) -> Self {
        History {
            path: Some(path),
            ..Default::default()
        }
    }

    pub fn load(path: std::path::PathBuf) -> std::io::Result<Self> {
        let mut items = Vec::new();
        match std::fs::read_to_string(&path) {
            Ok(s) => {
                for (idx, l) in s.lines().enumerate() {
                    if l.trim().is_empty() {
                        continue;
                    }
                    let v: serde_json::Value = serde_json::from_str(l).map_err(|e| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!("line {}: {e}", idx + 1),
                        )
                    })?;
                    let t = v.get("text").and_then(|t| t.as_str()).ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!("line {}: missing text field", idx + 1),
                        )
                    })?;
                    items.push(t.to_string());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let n = items.len();
        if n > HISTORY_MAX {
            items.drain(..n - HISTORY_MAX);
        }
        Ok(History {
            items,
            pos: None,
            draft: String::new(),
            draft_shell: false,
            shell_only: false,
            path: Some(path),
        })
    }

    pub fn push(&mut self, t: &str) -> std::io::Result<()> {
        self.pos = None;
        self.shell_only = false;
        let t = t.trim_end();
        if t.is_empty() || self.items.last().is_some_and(|l| l == t) {
            return Ok(());
        }
        self.items.push(t.to_string());
        if let Some(p) = &self.path {
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            use std::io::Write;
            let rewrite = self.items.len() > HISTORY_MAX;
            if rewrite {
                let n = self.items.len();
                self.items.drain(..n - HISTORY_MAX);
                let body: String = self
                    .items
                    .iter()
                    .map(|i| format!("{}\n", serde_json::json!({ "text": i })))
                    .collect();
                std::fs::write(p, body)?;
            } else {
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(p)?;
                let mut line = serde_json::to_string(&serde_json::json!({ "text": t }))?;
                line.push('\n');
                f.write_all(line.as_bytes())?;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn prev(&mut self, current: &str) -> Option<String> {
        self.prev_mode(current, false)
    }

    #[cfg(test)]
    pub fn next(&mut self) -> Option<String> {
        self.next_mode().map(|(s, _)| s)
    }

    /// Steps backward in history; when `shell_mode` starts browsing, filters to `!`-prefixed entries.
    pub fn prev_mode(&mut self, current: &str, shell_mode: bool) -> Option<String> {
        if self.items.is_empty() {
            return None;
        }
        let shell_filter = if self.pos.is_none() {
            shell_mode
        } else {
            self.shell_only
        };
        let search_end = match self.pos {
            None => self.items.len(),
            Some(0) => return None,
            Some(i) => i,
        };
        let found = (0..search_end)
            .rev()
            .find(|&idx| !shell_filter || self.items[idx].starts_with('!'))?;
        if self.pos.is_none() {
            self.draft = current.to_string();
            self.draft_shell = shell_mode;
            self.shell_only = shell_mode;
        }
        self.pos = Some(found);
        self.items.get(found).cloned()
    }

    /// Steps forward in history; returns `(entry_text, restore_shell_mode)`.
    pub fn next_mode(&mut self) -> Option<(String, bool)> {
        let i = self.pos?;
        let shell_filter = self.shell_only;
        if let Some(found) = ((i + 1)..self.items.len())
            .find(|&idx| !shell_filter || self.items[idx].starts_with('!'))
        {
            self.pos = Some(found);
            let entry = self.items[found].clone();
            let is_shell = entry.starts_with('!');
            return Some((entry, is_shell));
        }
        self.pos = None;
        let restore_shell = self.draft_shell;
        self.draft_shell = false;
        self.shell_only = false;
        let draft = std::mem::take(&mut self.draft);
        let text = if restore_shell {
            format!("!{draft}")
        } else {
            draft
        };
        Some((text, restore_shell))
    }

    pub fn reset(&mut self) {
        self.pos = None;
        self.shell_only = false;
        self.draft_shell = false;
    }

    pub fn browsing(&self) -> bool {
        self.pos.is_some()
    }
}

/// Numbers `N` of the `[Image N]` tokens in `text` (in order of appearance).
fn image_token_numbers(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(IMAGE_TOKEN_PREFIX) {
        rest = &rest[i + IMAGE_TOKEN_PREFIX.len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0
            && rest[digits..].starts_with(']')
            && let Ok(n) = rest[..digits].parse()
        {
            out.push(n);
        }
    }
    out
}

fn adjust_command_spans(spans: &mut Vec<CommandSpan>, start: usize, end: usize, rep_len: usize) {
    let delta = rep_len as isize - (end - start) as isize;
    spans.retain_mut(|c| {
        if end <= c.start {
            c.start = (c.start as isize + delta) as usize;
            c.end = (c.end as isize + delta) as usize;
            true
        } else {
            start >= c.end
        }
    });
}

fn is_coalescable_insert(s: &str) -> bool {
    s.len() == 1 && s != " " && s != "\n" && s != "\r" && s != "\t"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(data: &str) -> ImageData {
        ImageData::new("image/png", data)
    }

    #[test]
    fn restore_fills_or_appends_and_rebinds_images() {
        let mut e = Editor::default();
        e.restore("fix it", vec![]);
        assert_eq!((e.text.as_str(), e.cursor), ("fix it", 6));
        // Appended after a blank line; image tokens renumbered after the editor's own.
        let mut e = Editor::default();
        e.insert("draft ");
        e.attach_image(img("a"), None);
        e.restore(
            "see [Image 2] and [Image 1]",
            vec![(img("x"), None), (img("y"), Some("y.png".into()))],
        );
        assert_eq!(e.text, "draft [Image 1]\n\nsee [Image 3] and [Image 2]");
        assert_eq!(e.cursor, e.text.len());
        let data: Vec<(&str, &str)> = e
            .images
            .iter()
            .map(|a| (a.token.as_str(), a.image.data.as_str()))
            .collect();
        assert_eq!(
            data,
            [("[Image 1]", "a"), ("[Image 2]", "x"), ("[Image 3]", "y")]
        );
        let sub = e.submit();
        assert_eq!(sub.images.len(), 3);
        // An image without a token in the text still comes back.
        let mut e = Editor::default();
        e.restore("look", vec![(img("z"), None)]);
        assert_eq!(e.text, "look [Image 1] ");
        assert_eq!(e.images.len(), 1);
    }

    #[test]
    fn insert_delete_cjk() {
        let mut e = Editor::default();
        e.insert("你好a");
        assert_eq!(e.cursor, e.text.len());
        e.left();
        e.backspace();
        assert_eq!(e.text, "你a");
        e.home();
        e.right();
        assert_eq!(e.cursor, "你".len());
        let rows = e.layout(20);
        assert_eq!(e.cursor_rc(&rows), (0, 2));
        e.end();
        e.insert("👍🏽");
        e.backspace();
        assert_eq!(e.text, "你a");
    }

    #[test]
    fn words_and_kill() {
        let mut e = Editor::default();
        e.insert("hello brave world");
        e.delete_word_back();
        assert_eq!(e.text, "hello brave ");
        e.word_left();
        assert_eq!(e.cursor, 6);
        e.kill_to_end();
        assert_eq!(e.text, "hello ");
        e.kill_to_start();
        assert_eq!(e.text, "");
    }

    #[test]
    fn wrap_and_vertical_move() {
        let mut e = Editor::default();
        e.insert("aaaa bbbb cccc\nxy");
        e.last_width = 10;
        let rows = e.layout(10);
        assert_eq!(rows.len(), 3);
        assert_eq!(&e.text[rows[0].start..rows[0].end], "aaaa bbbb ");
        assert!(e.up());
        assert!(e.up());
        assert!(!e.up());
        assert!(e.on_first_row());
    }

    #[test]
    fn paste_tokens() {
        let mut e = Editor::default();
        e.paste("line1\nline2\nline3\n");
        assert!(e.text.starts_with("[Pasted ~3 lines]"));
        e.insert(" end");
        let s = e.submit();
        assert_eq!(s.text, "line1\nline2\nline3\n end");
        // Backspace removes a token as a unit.
        let mut e = Editor::default();
        e.attach_image(ImageData::new("image/png", "AA"), None);
        e.backspace(); // trailing space
        e.backspace(); // token
        assert_eq!(e.text, "");
        assert!(e.images.is_empty());
    }

    #[test]
    fn mouse_selection_takes_tokens_whole() {
        let mut e = Editor::default();
        e.insert("see ");
        e.attach_image(ImageData::new("image/png", "AA"), None);
        e.insert("now");
        let tok = e.images[0].token.clone();
        let start = e.text.find(&tok).unwrap();
        // From inside the token to the end: the whole token is included.
        e.mouse_down(start + 2, 1);
        e.mouse_drag(e.text.len());
        e.mouse_up();
        assert_eq!(e.selection(), Some((start, e.text.len())));
        // Backwards from the start into the token: up to its end.
        e.mouse_down(0, 1);
        e.mouse_up();
        e.mouse_down(start + 1, 1);
        e.mouse_drag(1);
        assert_eq!(e.selection(), Some((1, start + tok.len())));
        e.mouse_up();
        // A click without a drag leaves no selection.
        e.mouse_down(2, 1);
        e.mouse_up();
        assert_eq!(e.selection(), None);
    }

    #[test]
    fn selection_and_undo() {
        let mut e = Editor::default();
        e.insert("abc def");
        e.select_mode(true);
        e.word_left();
        assert_eq!(e.selected_text().as_deref(), Some("def"));
        e.insert("X");
        assert_eq!(e.text, "abc X");
        e.undo();
        assert_eq!(e.text, "abc def");
    }

    #[test]
    fn mention_detection() {
        let mut e = Editor::default();
        e.insert("look at @src/ma");
        assert_eq!(e.mention(), Some((8, "src/ma".into())));
        e.insert(" x");
        assert_eq!(e.mention(), None);
    }

    #[test]
    fn history_cycle() {
        let mut h = History::default();
        h.push("one").unwrap();
        h.push("two").unwrap();
        assert_eq!(h.prev("draft").as_deref(), Some("two"));
        assert_eq!(h.prev("").as_deref(), Some("one"));
        assert_eq!(h.prev(""), None);
        assert_eq!(h.next().as_deref(), Some("two"));
        assert_eq!(h.next().as_deref(), Some("draft"));
    }

    #[test]
    fn history_load_and_push_surface_errors() {
        let dir = std::env::temp_dir().join(format!("ref-tui-hist-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Missing file is valid (fresh state).
        let missing = dir.join("missing.jsonl");
        assert!(History::load(missing).unwrap().items.is_empty());
        // Malformed line returns InvalidData.
        let bad = dir.join("bad.jsonl");
        std::fs::write(&bad, "{not json}\n").unwrap();
        let err = History::load(bad).err().expect("malformed line errors");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        // Push fails cleanly when target path is an existing directory.
        let mut h = History::with_path(dir.clone());
        assert!(h.push("hello").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vmove_never_stalls_on_wrapped_paste_or_image_tokens() {
        for w in [6usize, 8, 10] {
            let mut e = Editor::default();
            e.insert("top\n");
            e.paste("l1\nl2\nl3\nl4\nl5\n");
            e.insert("\nbot_tail");
            e.last_width = w;
            let rows = e.layout(w);
            assert!(rows.len() >= 4, "token wraps across multiple rows at w={w}");

            // Stepping `down()` from start reaches the bottom row without ever repeating a cursor pos.
            e.cursor = 0;
            e.pref_col = None;
            let mut steps = 0usize;
            while !e.on_last_row() {
                let prev = e.cursor;
                assert!(e.down());
                assert!(e.cursor > prev, "down stalled at {} (w={w})", e.cursor);
                steps += 1;
                assert!(steps <= rows.len());
            }
            // Stepping `up()` from both end-of-line and start-of-line reaches row 0 without stalling.
            for start_pos in [e.text.len(), e.text.rfind("bot_tail").unwrap()] {
                e.cursor = start_pos;
                e.pref_col = None;
                let mut up_steps = 0usize;
                while !e.on_first_row() {
                    let prev = e.cursor;
                    assert!(e.up());
                    assert!(e.cursor < prev, "up stalled at {} (w={w})", e.cursor);
                    up_steps += 1;
                    assert!(up_steps <= rows.len());
                }
            }
        }
        // Wrapped `[Image 1]` token at narrow width also advances cleanly in both directions.
        let mut e = Editor::default();
        e.attach_image(ImageData::new("image/png", "AA"), None);
        e.last_width = 6;
        e.cursor = 0;
        assert!(e.down());
        assert!(e.cursor >= "[Image 1]".len());
        assert!(e.up());
        assert_eq!(e.cursor, 0);
    }

    #[test]
    fn image_numbering_resets_only_when_empty() {
        let mut e = Editor::default();
        e.attach_image(img("1"), None);
        e.attach_image(img("2"), None);
        assert_eq!(e.text, "[Image 1] [Image 2] ");

        // Deleting [Image 1] keeps [Image 2]; next attach continues at [Image 3].
        e.cursor = "[Image 1]".len();
        e.backspace();
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.images[0].token, "[Image 2]");
        e.buf_end();
        e.attach_image(img("3"), None);
        assert_eq!(e.text, " [Image 2] [Image 3] ");
        assert_eq!(e.images[1].token, "[Image 3]");

        // Deleting all tokens via gc_tokens() resets numbering to [Image 1].
        e.kill_to_start();
        assert!(e.images.is_empty());
        e.attach_image(img("4"), None);
        assert_eq!(e.text, "[Image 1] ");
        assert_eq!(e.images[0].token, "[Image 1]");

        // submit() resets numbering to [Image 1].
        let sub = e.submit();
        assert_eq!(sub.images.len(), 1);
        e.attach_image(img("5"), None);
        assert_eq!(e.text, "[Image 1] ");
        assert_eq!(e.images[0].token, "[Image 1]");

        // clear() resets numbering to [Image 1].
        e.attach_image(img("6"), None);
        assert_eq!(e.images[1].token, "[Image 2]");
        e.clear();
        e.attach_image(img("7"), None);
        assert_eq!(e.text, "[Image 1] ");
        assert_eq!(e.images[0].token, "[Image 1]");
    }

    #[test]
    fn undo_redo_syncs_image_attachment_and_seq() {
        let mut e = Editor::default();
        e.attach_image(img("a"), Some("a.png".into()));
        assert_eq!(e.text, "[Image 1] ");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.image_seq, 1);

        e.undo();
        assert!(e.text.is_empty());
        assert!(e.images.is_empty());
        assert_eq!(e.image_seq, 0);
        assert!(e.is_empty());

        e.redo();
        assert_eq!(e.text, "[Image 1] ");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.images[0].token, "[Image 1]");
        assert_eq!(e.image_seq, 1);

        // Undoing back to empty lets the next attachment reuse [Image 1].
        e.undo();
        assert!(e.is_empty());
        e.attach_image(img("b"), None);
        assert_eq!(e.text, "[Image 1] ");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.images[0].image.data, "b");
        assert_eq!(e.image_seq, 1);
    }

    #[test]
    fn undo_after_deleting_image_or_clear_restores_attachment() {
        // Backspace deletes the token; undo restores both text and attachment.
        let mut e = Editor::default();
        e.attach_image(img("a"), None);
        e.backspace();
        e.backspace();
        assert!(e.is_empty());
        assert_eq!(e.image_seq, 0);
        e.undo();
        assert_eq!(e.text, "[Image 1]");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.image_seq, 1);
        e.undo();
        assert_eq!(e.text, "[Image 1] ");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.image_seq, 1);
        e.attach_image(img("b"), None);
        assert_eq!(e.text, "[Image 1] [Image 2] ");

        // Forward delete drops the token; undo restores attachment and seq.
        let mut e = Editor::default();
        e.attach_image(img("a"), None);
        e.buf_start();
        e.delete();
        assert_eq!(e.text, " ");
        assert!(e.images.is_empty());
        assert_eq!(e.image_seq, 0);
        e.undo();
        assert_eq!(e.text, "[Image 1] ");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.image_seq, 1);

        // clear() drops attachments; undo restores text, attachment, and seq.
        e.buf_end();
        e.insert("hi");
        e.clear();
        assert!(e.is_empty());
        assert_eq!(e.image_seq, 0);
        e.undo();
        assert_eq!(e.text, "[Image 1] hi");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.images[0].token, "[Image 1]");
        assert_eq!(e.image_seq, 1);
        let sub = e.submit();
        assert_eq!(sub.text, "[Image 1] hi");
        assert_eq!(sub.images.len(), 1);
    }

    #[test]
    fn undo_redo_syncs_pastes_and_shares_image_arc() {
        let mut e = Editor::default();
        e.paste("line1\nline2\nline3\n");
        assert_eq!(e.text, "[Pasted ~3 lines]");
        assert_eq!(e.pastes.len(), 1);
        assert_eq!(e.paste_seq, 1);
        e.undo();
        assert!(e.text.is_empty());
        assert!(e.pastes.is_empty());
        assert_eq!(e.paste_seq, 0);
        e.redo();
        assert_eq!(e.text, "[Pasted ~3 lines]");
        assert_eq!(e.pastes.len(), 1);
        assert_eq!(e.paste_seq, 1);
        assert_eq!(e.submit().text, "line1\nline2\nline3\n");

        // Typing 200 words with an attached image reuses the same Arc across snapshots.
        let mut e = Editor::default();
        e.attach_image(img("big-payload"), None);
        for i in 0..210 {
            e.insert(&format!("w{i} "));
        }
        let image_arcs: Vec<_> = e
            .undo
            .iter()
            .filter(|s| !s.images.is_empty())
            .map(|s| &s.images)
            .collect();
        assert!(image_arcs.len() >= 190);
        let first = image_arcs[0];
        assert!(image_arcs.iter().all(|a| Arc::ptr_eq(first, a)));
    }

    #[test]
    fn replace_before_cursor_gcs_overwritten_tokens_and_resets_image_seq() {
        let mut e = Editor::default();
        e.attach_image(img("1"), None);
        e.insert("/cmd arg");
        e.replace_before_cursor(0, "/other ");
        assert_eq!(e.text, "/other ");
        assert!(e.images.is_empty());
        assert_eq!(e.image_seq, 0);

        // Next attachment starts back at [Image 1].
        e.attach_image(img("2"), None);
        assert_eq!(e.text, "/other [Image 1] ");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.images[0].token, "[Image 1]");

        // Undo reverts attach_image and then replace_before_cursor, restoring [Image 1] + img("1").
        e.undo();
        assert_eq!(e.text, "/other ");
        assert!(e.images.is_empty());
        e.undo();
        assert_eq!(e.text, "[Image 1] /cmd arg");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.images[0].image.data, "1");
        assert_eq!(e.image_seq, 1);

        // Overwritten paste tokens are also garbage-collected.
        let mut e = Editor::default();
        e.paste("a\nb\nc\n");
        assert_eq!(e.pastes.len(), 1);
        e.replace_before_cursor(0, "done");
        assert!(e.pastes.is_empty());
    }

    #[test]
    fn single_char_typing_after_discrete_edits_and_moves_does_not_coalesce() {
        // After attach_image, typing char-by-char creates a separate undo step.
        let mut e = Editor::default();
        e.attach_image(img("a"), None);
        for ch in ["f", "i", "x"] {
            e.insert(ch);
        }
        assert_eq!(e.text, "[Image 1] fix");
        e.undo();
        assert_eq!(e.text, "[Image 1] ");
        assert_eq!(e.images.len(), 1);
        e.undo();
        assert!(e.is_empty());

        // After redo, typing char-by-char does not coalesce into the redone state.
        e.redo();
        assert_eq!(e.text, "[Image 1] ");
        for ch in ["o", "k"] {
            e.insert(ch);
        }
        assert_eq!(e.text, "[Image 1] ok");
        e.undo();
        assert_eq!(e.text, "[Image 1] ");
        assert_eq!(e.images.len(), 1);

        // After collapsed paste, typing char-by-char creates its own undo step.
        let mut e = Editor::default();
        e.paste("line1\nline2\nline3\n");
        for ch in ["!", "?"] {
            e.insert(ch);
        }
        assert_eq!(e.text, "[Pasted ~3 lines]!?");
        e.undo();
        assert_eq!(e.text, "[Pasted ~3 lines]");
        assert_eq!(e.pastes.len(), 1);
        e.undo();
        assert!(e.text.is_empty());
        assert!(e.pastes.is_empty());

        // After replace_before_cursor, restore, clear, and cursor movement.
        let mut e = Editor::default();
        e.insert("hello");
        e.replace_before_cursor(0, "/cmd");
        for ch in ["a", "b"] {
            e.insert(ch);
        }
        assert_eq!(e.text, "/cmdab");
        e.undo();
        assert_eq!(e.text, "/cmd");

        e.restore("old", vec![(img("r"), None)]);
        for ch in ["x", "y"] {
            e.insert(ch);
        }
        assert_eq!(e.text, "/cmd\n\nold [Image 1] xy");
        e.undo();
        assert_eq!(e.text, "/cmd\n\nold [Image 1] ");

        e.clear();
        for ch in ["n", "e", "w"] {
            e.insert(ch);
        }
        assert_eq!(e.text, "new");
        e.undo();
        assert!(e.is_empty());

        let mut e = Editor::default();
        for ch in ["a", "b"] {
            e.insert(ch);
        }
        e.left();
        for ch in ["X", "Y"] {
            e.insert(ch);
        }
        assert_eq!(e.text, "aXYb");
        e.undo();
        assert_eq!(e.text, "ab");
    }

    #[test]
    fn paste_seq_resets_when_pastes_empty_and_submit_avoids_throwaway_snapshot() {
        let mut e = Editor::default();
        e.paste("l1\nl2\nl3\n");
        e.paste("l1\nl2\nl3\n");
        assert_eq!(e.text, "[Pasted ~3 lines][Pasted ~3 lines #2]");
        assert_eq!(e.paste_seq, 2);

        // Removing all paste tokens via gc_tokens() resets paste_seq to 0.
        e.kill_to_start();
        assert!(e.pastes.is_empty());
        assert_eq!(e.paste_seq, 0);
        e.paste("l1\nl2\nl3\n");
        assert_eq!(e.text, "[Pasted ~3 lines]");
        assert_eq!(e.paste_seq, 1);

        // submit() resets paste_seq and dragging without leaving undo/redo snapshots.
        e.dragging = true;
        let sub = e.submit();
        assert_eq!(sub.text, "l1\nl2\nl3\n");
        assert_eq!(e.paste_seq, 0);
        assert!(!e.dragging);
        assert!(e.undo.is_empty());
        assert!(e.redo.is_empty());

        // clear() resets paste_seq, while undo still restores the pre-clear paste state.
        e.paste("a\nb\nc\n");
        e.paste("a\nb\nc\n");
        assert_eq!(e.paste_seq, 2);
        e.clear();
        assert_eq!(e.paste_seq, 0);
        assert!(e.pastes.is_empty());
        e.paste("a\nb\nc\n");
        assert_eq!(e.text, "[Pasted ~3 lines]");
        assert_eq!(e.paste_seq, 1);
        e.undo();
        assert!(e.text.is_empty());
        e.undo();
        assert_eq!(e.text, "[Pasted ~3 lines][Pasted ~3 lines #2]");
        assert_eq!(e.paste_seq, 2);
        assert_eq!(e.pastes.len(), 2);
    }

    #[test]
    fn attach_and_restore_skip_image_tokens_present_in_recalled_text() {
        let mut e = Editor::default();
        e.set_text("[Image 1] explain");
        assert!(e.images.is_empty());
        e.attach_image(img("new"), None);
        assert_eq!(e.text, "[Image 1] explain [Image 2] ");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.images[0].token, "[Image 2]");
        assert_eq!(e.image_seq, 2);

        // restore() also skips [Image N] tokens already in recalled text.
        let mut e = Editor::default();
        e.set_text("[Image 1] explain");
        e.restore("see [Image 1]", vec![(img("r"), None)]);
        assert_eq!(e.text, "[Image 1] explain\n\nsee [Image 2]");
        assert_eq!(e.images.len(), 1);
        assert_eq!(e.images[0].token, "[Image 2]");
        assert_eq!(e.image_seq, 2);
    }

    #[test]
    fn command_span_atomic_edit_snapping_and_offset_tracking() {
        let mut e = Editor::default();
        e.insert("please /rev and /dep");
        // Bind second token first, then first token.
        e.insert_command_token(16, 20, "deploy");
        assert_eq!(e.text, "please /rev and /deploy");
        assert_eq!(
            e.commands,
            vec![CommandSpan {
                start: 16,
                end: 23,
                name: "deploy".into(),
            }]
        );
        e.insert_command_token(7, 11, "review");
        assert_eq!(e.text, "please /review and /deploy");
        assert_eq!(
            e.commands,
            vec![
                CommandSpan {
                    start: 7,
                    end: 14,
                    name: "review".into(),
                },
                CommandSpan {
                    start: 19,
                    end: 26,
                    name: "deploy".into(),
                },
            ]
        );
        assert!(e.token_ranges().contains(&(7, 14)));
        assert!(e.token_ranges().contains(&(19, 26)));

        // Cursor snapping with Left/Right/mouse_down/word_left/word_right.
        e.cursor = 14;
        e.left();
        assert_eq!(e.cursor, 7);
        e.right();
        assert_eq!(e.cursor, 14);
        e.mouse_down(9, 1);
        assert_eq!(e.cursor, 7);
        e.mouse_down(12, 1);
        assert_eq!(e.cursor, 14);
        e.cursor = e.text.len();
        while e.cursor > 0 {
            e.word_left();
            assert!(e.cursor <= 7 || e.cursor >= 14);
            assert!(e.cursor <= 19 || e.cursor >= 26);
        }
        while e.cursor < e.text.len() {
            e.word_right();
            assert!(e.cursor <= 7 || e.cursor >= 14);
            assert!(e.cursor <= 19 || e.cursor >= 26);
        }

        // Editing before and after shifts offsets accurately.
        e.buf_start();
        e.insert("hey ");
        assert_eq!(e.text, "hey please /review and /deploy");
        assert_eq!(e.commands[0].start, 11);
        assert_eq!(e.commands[0].end, 18);
        assert_eq!(e.commands[1].start, 23);
        assert_eq!(e.commands[1].end, 30);
        e.buf_end();
        e.insert(" now");
        assert_eq!(e.commands[0].start, 11);
        assert_eq!(e.commands[1].end, 30);

        // Damaging internal characters of the first token clears only that span and shifts the second.
        e.replace_range(12, 15, "");
        assert_eq!(e.text, "hey please /iew and /deploy now");
        assert_eq!(
            e.commands,
            vec![CommandSpan {
                start: 20,
                end: 27,
                name: "deploy".into(),
            }]
        );
        // Undo restores the damaged span; redo removes it again.
        e.undo();
        assert_eq!(e.commands.len(), 2);
        assert_eq!(e.commands[0].start, 11);
        e.redo();
        assert_eq!(e.commands.len(), 1);
        assert_eq!(e.commands[0].start, 20);

        // Atomic Backspace and Delete remove the entire token and clear its span.
        e.cursor = 27;
        e.backspace();
        assert_eq!(e.text, "hey please /iew and  now");
        assert!(e.commands.is_empty());
        e.undo();
        assert_eq!(e.commands.len(), 1);
        e.cursor = 20;
        e.delete();
        assert_eq!(e.text, "hey please /iew and  now");
        assert!(e.commands.is_empty());

        // Paste expansion on submit() shifts CommandSpan offsets accurately.
        e.clear();
        assert!(e.commands.is_empty());
        e.paste("line1\nline2\nline3\n");
        e.insert(" /rev");
        let start = e.text.find("/rev").unwrap();
        e.insert_command_token(start, start + 4, "review");
        let sub = e.submit();
        assert_eq!(sub.text, "line1\nline2\nline3\n /review");
        assert_eq!(sub.commands.len(), 1);
        assert_eq!(
            &sub.text[sub.commands[0].start..sub.commands[0].end],
            "/review"
        );
    }
}
