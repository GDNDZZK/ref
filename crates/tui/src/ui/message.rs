//! Renders one `Message` into rows (cached by the chat view).

use std::collections::{BTreeSet, HashMap};

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ref_proto::{
    AgentInfo, GoalInjection, Message, MessageSource, ModelInfo, Part, Role, SessionInfo, ToolState,
};
use serde_json::Value;

use ref_proto::TodoStatus;

use super::todo::{parse_todos, todo_rows};
use super::{Hit, JumpTarget, Row, ToolMatchKind, Zone, markdown, theme};
use crate::text::{self, width};
use crate::util::ABORTED_ERROR;

/// Max output lines shown in an expanded tool block before "show all".
const OUTPUT_PREVIEW_LINES: usize = 200;
/// Max diff lines shown in a collapsed `write`/`edit` preview before `… N more`.
const DIFF_PREVIEW_LINES: usize = 8;

pub struct Ctx<'a> {
    pub agents: &'a [AgentInfo],
    pub models: &'a [ModelInfo],
    /// ID of the session being rendered (used for Spawn back-links).
    pub session_id: &'a str,
    /// Working directory of the session being rendered (shortens instruction paths).
    pub session_cwd: &'a str,
    /// Known live sessions (gates clickable session links and name resolution).
    pub live: &'a [SessionInfo],
    /// Known history sessions (gates clickable session links and name resolution).
    pub history: &'a [SessionInfo],
    /// Cached cross-session resolutions (`query -> Some(session_id) | None`) for older history.
    pub resolved_sessions: &'a HashMap<String, Option<String>>,
    /// Part indices whose expansion is toggled relative to the default.
    pub toggled: Option<&'a BTreeSet<usize>>,
    /// Part indices whose full output is shown.
    pub show_all: Option<&'a BTreeSet<usize>>,
    /// Default expansion for tools / reasoning.
    pub details: bool,
    pub thinking: bool,
    pub now: i64,
    pub tick: u64,
    /// Compact rendering for split tiles (no blocks, no footer buttons).
    pub compact: bool,
    /// Agent of the session (user bar colour).
    pub session_agent: &'a str,
    /// Message precedes the last compaction: still shown, but no longer sent to the model.
    pub stale: bool,
    /// This is the last compaction message and older messages precede it (the model's context
    /// starts here).
    pub context_start: bool,
    /// Observer mode: hide write buttons/hints and resolve links against live sessions only.
    pub readonly: bool,
}

impl Ctx<'_> {
    fn expanded(&self, idx: usize, default: bool) -> bool {
        default ^ self.toggled.is_some_and(|t| t.contains(&idx))
    }
    fn shows_full_output(&self, idx: usize) -> bool {
        self.show_all.is_some_and(|t| t.contains(&idx))
    }
}

/// Ticks of a shimmer sweep spent off the label, and where the sweep starts relative to it.
const SHIMMER_PAD: i64 = 8;
const SHIMMER_LEAD_IN: i64 = 4;
/// Distance in characters over which the highlight fades out.
const SHIMMER_RADIUS: f32 = 3.0;
/// Rows are never laid out narrower than this.
const MIN_RENDER_WIDTH: usize = 20;

/// Columns a user message needs besides its text: bar, two spaces and a margin.
const USER_BOX_CHROME: usize = 5;
/// Columns left of the text in a user bubble: bar and two spaces.
const BUBBLE_INSET: usize = 3;
/// Longest image name shown in a badge.
const IMAGE_NAME_MAX: usize = 30;
/// Most lines of a user message shown in a split tile.
const COMPACT_USER_LINES: usize = 6;

/// Narrowest width of assistant content and of an expanded tool block.
const MIN_BLOCK_WIDTH: usize = 10;
/// Narrowest text inside an expanded tool block.
const MIN_BLOCK_INNER_WIDTH: usize = 4;
/// Split tiles narrower than this hide the tool status text.
const COMPACT_HIDE_STATUS_BELOW: usize = 50;
/// Most todo rows shown in a split tile.
const COMPACT_TODO_ROWS: usize = 8;
/// Last lines of a running tool's live output that are shown.
const LIVE_TAIL_LINES: usize = 20;
/// Ticks per phase of the blinking cursor.
const CURSOR_BLINK_TICKS: u64 = 6;
/// Faster throughputs are not shown (the duration is too short to be meaningful).
const MAX_DISPLAYED_TPS: f64 = 100_000.0;
/// A generic tool summary shows at most this many `key=value` args, each value this long.
const GENERIC_ARG_MAX: usize = 3;
const GENERIC_ARG_VALUE_MAX: usize = 40;
/// Longest value shown in the meta section of an expanded tool block.
const META_VALUE_MAX: usize = 60;

/// Left padding of assistant content.
const PAD: usize = 2;

pub fn render(m: &Message, cx: &Ctx<'_>, w: usize) -> Vec<Row> {
    let w = w.max(MIN_RENDER_WIDTH);
    let mut rows = match m.role {
        Role::User => render_user(m, cx, w),
        Role::Assistant => render_assistant(m, cx, w),
    };
    if cx.stale {
        dim_rows(&mut rows);
    }
    rows
}

/// How much text before the last compaction is faded towards the background.
const STALE_DIM: f32 = 0.3;

/// Fades foreground colours (backgrounds and click zones are kept).
fn dim_rows(rows: &mut [Row]) {
    let dark = Color::Rgb(0, 0, 0);
    for r in rows {
        for s in &mut r.line.spans {
            let fg = match s.style.fg {
                None | Some(Color::Reset) => theme::TEXT,
                Some(c) => c,
            };
            s.style.fg = Some(theme::blend(fg, dark, STALE_DIM));
        }
    }
}

/// Text of the hint under the divider where the model's context starts.
pub(crate) const CONTEXT_HINT: &str =
    "messages above stay visible but are no longer sent to the model";

/// Full-width `──── ◇ Context compacted · 14:02:11 · click to view summary ──── ⧉ copy` row.
fn compaction_divider(m: &Message, expanded: bool, w: usize) -> Row {
    let total = w.saturating_sub(1).max(MIN_RENDER_WIDTH);
    let border_style = theme::fg(theme::BORDER);
    let time = text::fmt_time(m.time);
    let right = vec![Span::raw(" "), copy_button()];
    let rw = text::spans_width(&right);
    let head = |hint: bool| {
        let mut v = vec![
            Span::styled(if expanded { "▾ " } else { "▸ " }, theme::fg(theme::DIM)),
            Span::styled("──── ", border_style),
            Span::styled("◇ ", theme::fg(theme::ACCENT)),
            Span::styled("Context compacted", theme::bold(theme::ACCENT)),
            Span::styled(format!(" · {time}"), theme::muted()),
        ];
        if hint {
            v.push(Span::styled(
                if expanded {
                    " · click to hide summary"
                } else {
                    " · click to view summary"
                },
                theme::muted(),
            ));
        }
        v.push(Span::raw(" "));
        v
    };
    let mut left = head(true);
    if text::spans_width(&left) + rw + 4 > total {
        left = head(false);
    }
    let left = truncate_spans(left, total.saturating_sub(rw));
    let fill = total.saturating_sub(text::spans_width(&left) + rw);
    let mut spans = left;
    spans.push(Span::styled("─".repeat(fill), border_style));
    spans.extend(right);
    let x0 = total as u16 - copy_width();
    Row::new(Line::from(spans))
        .decor()
        .zone(x0, x0 + copy_width(), Hit::Copy { msg: m.id.clone() })
        .hit(Hit::Toggle {
            msg: m.id.clone(),
            part: 0,
        })
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// Builds `left … right` within `w` columns, truncating `left` as needed.
pub fn compose(
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    w: usize,
) -> (Line<'static>, usize) {
    let rw: usize = text::spans_width(&right);
    let avail = w.saturating_sub(rw + if rw > 0 { 1 } else { 0 });
    let mut l = truncate_spans(left, avail);
    let lw: usize = text::spans_width(&l);
    let gap = w.saturating_sub(lw + rw);
    let right_x = lw + gap;
    if rw > 0 && rw <= w {
        l.push(Span::raw(" ".repeat(gap)));
        l.extend(right);
    }
    (Line::from(l), right_x)
}

pub fn truncate_spans(spans: Vec<Span<'static>>, max: usize) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut used = 0;
    let total: usize = text::spans_width(&spans);
    if total <= max {
        return spans;
    }
    for s in spans {
        let sw = width(&s.content);
        if used + sw < max {
            used += sw;
            out.push(s);
        } else {
            let t = text::truncate(&s.content, max - used);
            out.push(Span::styled(t, s.style));
            break;
        }
    }
    out
}

fn model_name(models: &[ModelInfo], m: &ref_proto::ModelRef) -> String {
    let base = models
        .iter()
        .find(|x| x.provider == m.provider && x.id == m.model)
        .map(|x| x.name.as_str())
        .unwrap_or(&m.model);
    if !m.provider.is_empty() && !base.is_empty() {
        format!("{}/{base}", m.provider)
    } else {
        base.to_string()
    }
}

fn titlecase(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn copy_button() -> Span<'static> {
    Span::styled(COPY_LABEL, theme::fg(theme::DIM))
}

/// Width of the copy button, for its click zone.
fn copy_width() -> u16 {
    width(COPY_LABEL) as u16
}

const COPY_LABEL: &str = "⧉ copy";
const UNDO_LABEL: &str = "↶ undo";
/// Gap between buttons in the meta row.
const BUTTON_GAP: &str = "  ";
/// Button on a queued prompt row (removes it from the queue).
pub const UNQUEUE_LABEL: &str = "✕ remove";

fn undo_button() -> Span<'static> {
    Span::styled(UNDO_LABEL, theme::fg(theme::DIM))
}

/// Shimmer: a soft highlight sweeping over `label`.
pub fn shimmer(label: &str, tick: u64, base: Color, hi: Color) -> Vec<Span<'static>> {
    let chars: Vec<char> = label.chars().collect();
    let n = chars.len() as i64;
    let period = n + SHIMMER_PAD;
    let pos = (tick as i64 % period) - SHIMMER_LEAD_IN;
    chars
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let d = (i as i64 - pos).abs() as f32;
            let t = (1.0 - d / SHIMMER_RADIUS).max(0.0);
            Span::styled(c.to_string(), Style::new().fg(theme::blend(base, hi, t)))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// user messages
// ---------------------------------------------------------------------------

/// Prefix of the envelope header line added to messages from another session.
const PEER_HEADER_PREFIX: &str = "[Message from session";
/// Prefix of the envelope footer line added to messages from another session.
const PEER_FOOTER_PREFIX: &str = "[Reply with send_message";
/// Prefix of the envelope header line added to the initial prompt of a created session.
const SPAWN_HEADER_PREFIX: &str = "[Session created by";
/// Prefix of the envelope footer line reminding a created session to report back.
const REPORT_REMINDER_PREFIX: &str = "[When you finish or get blocked";

/// Shared rich-text rendering entry point (Markdown, inline/display LaTeX math, syntect code
/// blocks, tables).
fn render_rich_text(src: &str, width: usize, base: Style) -> Vec<Row> {
    markdown::render(src, width, base)
}

/// Renders rich text inside a user bubble, filling the bubble background on spans without one.
fn bubble_rich_text_rows(src: &str, inner: usize, bubble: &Bubble) -> Vec<Row> {
    let bg = bubble.bg;
    let body_style = Style::new().fg(theme::TEXT).bg(bg);
    let mut rows = Vec::new();
    for mut r in render_rich_text(src, inner, body_style) {
        for s in &mut r.line.spans {
            if s.style.bg.is_none() {
                s.style = s.style.bg(bg);
            }
        }
        rows.push(bubble.wrap(r));
    }
    rows
}

/// Strips server-added `[Message from session ...]` / `[Session created by ...]` envelope lines
/// from `Peer` / `Spawn` message bodies for display, falling back to `raw` if nothing remains.
pub(crate) fn strip_session_envelope(source: &MessageSource, raw: &str) -> String {
    let (head_prefix, foot_prefix) = match source {
        MessageSource::Peer { .. } => (PEER_HEADER_PREFIX, PEER_FOOTER_PREFIX),
        MessageSource::Spawn { .. } => (SPAWN_HEADER_PREFIX, REPORT_REMINDER_PREFIX),
        _ => return raw.to_string(),
    };
    let mut lines: Vec<&str> = raw.lines().collect();
    if lines.first().is_some_and(|l| l.starts_with(head_prefix)) {
        lines.remove(0);
    }
    if lines.last().is_some_and(|l| l.starts_with(foot_prefix)) {
        lines.pop();
    }
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        raw.to_string()
    } else {
        lines.join("\n")
    }
}

fn render_user(m: &Message, cx: &Ctx<'_>, w: usize) -> Vec<Row> {
    let agent = m.agent.as_deref().unwrap_or(cx.session_agent);
    let bar_color = match &m.source {
        MessageSource::Human => theme::agent_color(cx.agents, agent),
        MessageSource::Peer { .. } | MessageSource::Spawn { .. } => theme::INFO,
        MessageSource::Reminder => theme::WARNING,
        MessageSource::Compaction => theme::ACCENT,
        MessageSource::Shell => theme::WARNING,
        MessageSource::Instructions { .. } => theme::SECONDARY,
    };
    if cx.compact {
        return render_user_compact(m, cx, w, bar_color);
    }
    let raw = m.raw_text();
    if m.source == MessageSource::Compaction {
        return compaction_rows(m, cx, &raw, w);
    }
    if let MessageSource::Instructions { paths } = &m.source {
        return instructions_rows(m, cx, paths, &raw, w);
    }

    let bg = theme::PANEL;
    let bubble = Bubble {
        bar: Span::styled("┃", Style::new().fg(bar_color).bg(bg)),
        bg,
        w,
    };
    let inner = w.saturating_sub(USER_BOX_CHROME).max(1);
    let mut rows = Vec::new();
    if let Some((from_id, from_name, is_spawn, target)) = match &m.source {
        MessageSource::Peer {
            from_id,
            from_name,
            msg_id,
        } => {
            let target = (!msg_id.is_empty()).then(|| JumpTarget::ToolMatch {
                kind: ToolMatchKind::PeerMessage,
                needle: msg_id.clone(),
            });
            Some((from_id.as_str(), from_name.as_str(), false, target))
        }
        MessageSource::Spawn { from_id, from_name } => {
            let target = (!cx.session_id.is_empty()).then(|| JumpTarget::ToolMatch {
                kind: ToolMatchKind::SpawnChild,
                needle: cx.session_id.to_string(),
            });
            Some((from_id.as_str(), from_name.as_str(), true, target))
        }
        _ => None,
    } {
        let clickable = session_exists(cx, from_id);
        let expanded = cx.expanded(0, false);
        let display_name =
            session_label_by_id(cx, from_id).unwrap_or_else(|| from_name.to_string());
        rows.push(session_source_header_row(
            &m.id,
            from_id,
            &display_name,
            is_spawn,
            clickable,
            target,
            expanded,
            w.saturating_sub(BUBBLE_INSET).max(1),
            &bubble,
        ));
        if !expanded {
            return rows;
        }
        if let Some(goal) = &m.goal_context {
            for r in goal_embedded_rows(&m.id, goal, cx, inner, 0) {
                rows.push(bubble.wrap_filled(r));
            }
            rows.push(bubble.wrap(Row::new(Line::default())).decor());
        }
        rows.extend(user_body_rows(m, &raw, inner, &bubble));
        rows.extend(image_badge_row(m, inner, &bubble));
        rows.push(user_meta_row(m, inner, &bubble, cx.readonly));
        return rows;
    }
    if let Some(goal) = &m.goal_context {
        rows.extend(goal_chip_rows(&m.id, goal, cx, w));
    }
    rows.push(bubble.wrap(Row::new(user_header(&m.source, bg))).decor());
    rows.extend(user_body_rows(m, &raw, inner, &bubble));
    rows.extend(image_badge_row(m, inner, &bubble));
    rows.push(user_meta_row(m, inner, &bubble, cx.readonly));
    rows
}

/// Compaction: full-width divider (expandable summary below it).
fn compaction_rows(m: &Message, cx: &Ctx<'_>, raw: &str, w: usize) -> Vec<Row> {
    let expanded = cx.expanded(0, false);
    let mut rows = vec![compaction_divider(m, expanded, w)];
    if cx.context_start {
        let hint = text::truncate(CONTEXT_HINT, w.saturating_sub(4));
        let pad = w.saturating_sub(1 + width(&hint)) / 2;
        rows.push(
            Row::new(Line::from(vec![
                Span::raw(" ".repeat(pad)),
                Span::styled(hint, theme::fg(theme::DIM).add_modifier(Modifier::ITALIC)),
            ]))
            .decor(),
        );
    }
    if expanded {
        if let Some(goal) = &m.goal_context {
            rows.extend(goal_embedded_rows(&m.id, goal, cx, w, PAD));
            rows.push(Row::new(Line::default()).decor());
        }
        for r in render_rich_text(raw, w.saturating_sub(PAD + 4), theme::muted()) {
            rows.push(r.indent(vec![
                Span::raw(" ".repeat(PAD)),
                Span::styled("│ ", theme::fg(theme::ACCENT)),
                Span::raw(" "),
            ]));
        }
    }
    rows
}

const INSTRUCTIONS_OPEN_PREFIX: &str = "<instructions ";
const INSTRUCTIONS_CLOSE_TAG: &str = "</instructions>";

struct InstructionBlock {
    path: String,
    omitted: Option<String>,
    body: String,
}

fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

fn parse_xml_attr(attrs: &str, key: &str) -> Option<String> {
    let mut rest = attrs;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let eq = rest.find('=')?;
        let k = rest[..eq].trim_end();
        let after_eq = rest[eq + 1..].trim_start();
        let inner = after_eq.strip_prefix('"')?;
        let end = inner.find('"')?;
        if k == key {
            return Some(xml_unescape(&inner[..end]));
        }
        rest = &inner[end + 1..];
    }
    None
}

fn parse_instruction_open_tag(line: &str) -> Option<(String, Option<String>)> {
    let trimmed = line.trim();
    let attrs = trimmed
        .strip_prefix(INSTRUCTIONS_OPEN_PREFIX)?
        .strip_suffix('>')?;
    let path = parse_xml_attr(attrs, "path")?;
    let omitted = parse_xml_attr(attrs, "omitted");
    Some((path, omitted))
}

fn parse_instruction_blocks(raw: &str) -> Vec<InstructionBlock> {
    let mut blocks = Vec::new();
    let mut current: Option<(String, Option<String>, Vec<&str>)> = None;
    for line in raw.lines() {
        if let Some((path, omitted, mut body)) = current.take() {
            if line.trim() == INSTRUCTIONS_CLOSE_TAG {
                blocks.push(InstructionBlock {
                    path,
                    omitted,
                    body: body.join("\n"),
                });
            } else {
                body.push(line);
                current = Some((path, omitted, body));
            }
            continue;
        }
        if let Some((path, omitted)) = parse_instruction_open_tag(line) {
            current = Some((path, omitted, Vec::new()));
        }
    }
    if let Some((path, omitted, body)) = current {
        blocks.push(InstructionBlock {
            path,
            omitted,
            body: body.join("\n"),
        });
    }
    blocks
}

fn shorten_instruction_path(path: &str, cwd: &str) -> String {
    let cwd_trim = cwd.trim_end_matches(['/', '\\']);
    if !cwd_trim.is_empty()
        && let Some(rest) = path.strip_prefix(cwd_trim)
        && let Some(rel) = rest.strip_prefix(['/', '\\'])
        && !rel.is_empty()
    {
        return rel.to_string();
    }
    text::tilde(path)
}

fn instructions_paths_summary(paths: &[String], cwd: &str) -> String {
    let short: Vec<String> = paths
        .iter()
        .map(|p| shorten_instruction_path(p, cwd))
        .collect();
    match short.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first}, {second}"),
        [first, rest @ ..] => format!("{first} (+{} more)", rest.len()),
    }
}

/// Collapsible header: `▸ Loaded instructions · path1, path2        ⧉ copy`.
fn instructions_header(m: &Message, summary: &str, expanded: bool, w: usize) -> Row {
    let total = w.saturating_sub(1).max(MIN_RENDER_WIDTH);
    let arrow = if expanded { "▾ " } else { "▸ " };
    let mut left = vec![
        Span::styled(arrow, theme::fg(theme::DIM)),
        Span::styled("Loaded instructions", theme::bold(theme::SECONDARY)),
    ];
    if !summary.is_empty() {
        left.push(Span::styled(" · ", theme::muted()));
        left.push(Span::styled(summary.to_string(), theme::text()));
    }
    let (line, rx) = compose(left, vec![copy_button()], total);
    let x0 = rx as u16;
    Row::new(line)
        .decor()
        .zone(x0, x0 + copy_width(), Hit::Copy { msg: m.id.clone() })
        .hit(Hit::Toggle {
            msg: m.id.clone(),
            part: 0,
        })
}

/// Loaded directory instructions (`AGENTS.md` / `CLAUDE.md`): collapsed strip with expandable
/// per-file Markdown blocks.
fn instructions_rows(m: &Message, cx: &Ctx<'_>, paths: &[String], raw: &str, w: usize) -> Vec<Row> {
    let expanded = cx.expanded(0, false);
    let summary = if expanded {
        paths
            .iter()
            .map(|p| shorten_instruction_path(p, cx.session_cwd))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        instructions_paths_summary(paths, cx.session_cwd)
    };
    let mut rows = vec![instructions_header(m, &summary, expanded, w)];
    if !expanded {
        return rows;
    }
    let lead = vec![
        Span::raw(" ".repeat(PAD)),
        Span::styled("│ ", theme::fg(theme::SECONDARY)),
        Span::raw(" "),
    ];
    let inner = w.saturating_sub(PAD + 4).max(1);
    let blocks = parse_instruction_blocks(raw);
    if blocks.is_empty() {
        for r in render_rich_text(raw, inner, theme::text()) {
            rows.push(r.indent(lead.clone()));
        }
        return rows;
    }
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 {
            rows.push(Row::new(Line::default()).indent(lead.clone()).decor());
        }
        let short_path = shorten_instruction_path(&block.path, cx.session_cwd);
        let mut hdr = vec![Span::styled(
            format!(" {short_path} "),
            Style::new().fg(theme::INFO).bg(theme::PANEL_HOVER),
        )];
        if let Some(reason) = &block.omitted {
            hdr.push(Span::raw(" "));
            hdr.push(Span::styled(
                format!("omitted: {reason}"),
                theme::fg(theme::WARNING),
            ));
        }
        rows.push(
            Row::new(Line::from(truncate_spans(hdr, inner)))
                .indent(lead.clone())
                .decor(),
        );
        let body_style = if block.omitted.is_some() {
            theme::muted()
        } else {
            theme::text()
        };
        for r in render_rich_text(&block.body, inner, body_style) {
            rows.push(r.indent(lead.clone()));
        }
    }
    rows
}

fn instructions_compact_rows(cx: &Ctx<'_>, paths: &[String], w: usize) -> Vec<Row> {
    let summary = instructions_paths_summary(paths, cx.session_cwd);
    let mut spans = vec![Span::styled(
        "Loaded instructions",
        theme::bold(theme::SECONDARY),
    )];
    if !summary.is_empty() {
        spans.push(Span::styled(" · ", theme::muted()));
        spans.push(Span::styled(summary, theme::text()));
    }
    vec![Row::new(Line::from(truncate_spans(spans, w))).decor()]
}

const SESSION_GOAL_OPEN: &str = "<session_goal>";
const SESSION_GOAL_CLOSE: &str = "</session_goal>";
const GOAL_TEXT_OPEN: &str = "<text>";
const GOAL_TEXT_CLOSE: &str = "</text>";
const GOAL_FILE_OPEN: &str = "<file";
const GOAL_FILE_CLOSE: &str = "</file>";

/// `omitted` reasons written by the server (`server/src/goal.rs`, `server/src/instructions.rs`).
const OMITTED_TOO_LARGE: &str = "too_large";
const OMITTED_BUDGET_EXCEEDED: &str = "budget_exceeded";
const OMITTED_UNREADABLE: &str = "unreadable";

/// Rail on the left of goal card content.
const GOAL_RAIL: &str = "│ ";
/// Indent of a file body under its header path; also the placeholder for a missing arrow.
const GOAL_FILE_BODY_INDENT: &str = "  ";
/// Columns goal card content needs besides `pad`: rail and a right margin.
const GOAL_CARD_CHROME: usize = 3;
/// Static title of a goal card embedded in a session / compaction message.
const GOAL_EMBEDDED_TITLE: &str = "◎ goal";

const BYTES_PER_KIB: u64 = 1024;
const BYTES_PER_MIB: u64 = BYTES_PER_KIB * BYTES_PER_KIB;

/// Toggle indices of a user message's goal card, counted down from `usize::MAX` so they stay
/// clear of real part indices and of the header toggle at part 0:
///   usize::MAX      chip (whole card; chip entry only)
///   usize::MAX - 1  file #0
///   usize::MAX - 2  file #1 …
const GOAL_CARD_PART: usize = usize::MAX;

fn goal_file_part(file_index: usize) -> usize {
    GOAL_CARD_PART - 1 - file_index
}

/// One `<file>` section of a goal injection.
struct GoalFile {
    path: String,
    omitted: Option<String>,
    bytes: Option<u64>,
    body: String,
}

impl GoalFile {
    /// Has a header to click and a body to reveal (WebUI `isFoldable`).
    fn foldable(&self) -> bool {
        !self.path.is_empty() && !self.body.is_empty()
    }
}

/// Goal prose and the files the server inlined, split out of `GoalInjection::text`.
struct ParsedGoal {
    text: String,
    files: Vec<GoalFile>,
}

/// Splits the server's `<session_goal>` block (WebUI `parseGoalInjection`). Text that is not
/// wrapped in it, or wrapped but without any `<text>` / `<file>` section, is plain goal text.
fn parse_goal_injection(raw: &str) -> ParsedGoal {
    let Some(inner) = raw
        .trim()
        .strip_prefix(SESSION_GOAL_OPEN)
        .and_then(|s| s.strip_suffix(SESSION_GOAL_CLOSE))
    else {
        return ParsedGoal {
            text: raw.to_string(),
            files: Vec::new(),
        };
    };
    let inner = inner.trim();
    let text = goal_text_section(inner);
    let files = goal_file_sections(inner);
    if text.is_none() && files.is_empty() {
        return ParsedGoal {
            text: inner.to_string(),
            files,
        };
    }
    ParsedGoal {
        text: text.unwrap_or_default(),
        files,
    }
}

/// First complete `<text>…</text>` section; `None` when there is none.
fn goal_text_section(inner: &str) -> Option<String> {
    let after_open = inner.find(GOAL_TEXT_OPEN)? + GOAL_TEXT_OPEN.len();
    let close = inner[after_open..].find(GOAL_TEXT_CLOSE)? + after_open;
    Some(strip_wrapper_newlines(&inner[after_open..close]).to_string())
}

/// Every complete `<file …>…</file>` section of `inner`, in order (WebUI `GOAL_FILE_RE`).
/// Search stops at a `<file` that is never closed: nothing after it could match either.
fn goal_file_sections(inner: &str) -> Vec<GoalFile> {
    let mut files = Vec::new();
    let mut rest = inner;
    while let Some(open) = rest.find(GOAL_FILE_OPEN) {
        let after_name = &rest[open + GOAL_FILE_OPEN.len()..];
        if !after_name.starts_with(char::is_whitespace) {
            rest = after_name;
            continue;
        }
        let Some(tag_end) = after_name.find('>') else {
            break;
        };
        let body_and_rest = &after_name[tag_end + 1..];
        let Some(close) = body_and_rest.find(GOAL_FILE_CLOSE) else {
            break;
        };
        files.push(goal_file(&after_name[..tag_end], &body_and_rest[..close]));
        rest = &body_and_rest[close + GOAL_FILE_CLOSE.len()..];
    }
    files
}

/// Builds one section from the attribute text between `<file` and `>`.
fn goal_file(attrs: &str, raw_body: &str) -> GoalFile {
    let bytes = parse_xml_attr(attrs, "bytes")
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|v| v.parse::<u64>().ok());
    GoalFile {
        path: parse_xml_attr(attrs, "path").unwrap_or_default(),
        omitted: parse_xml_attr(attrs, "omitted").filter(|v| !v.is_empty()),
        bytes,
        body: strip_wrapper_newlines(raw_body).to_string(),
    }
}

/// Drops the one newline the server writes on each side of a wrapped body (WebUI
/// `stripWrapperNewlines`).
fn strip_wrapper_newlines(body: &str) -> &str {
    let body = body
        .strip_prefix("\r\n")
        .or_else(|| body.strip_prefix('\n'))
        .unwrap_or(body);
    body.strip_suffix("\r\n")
        .or_else(|| body.strip_suffix('\n'))
        .unwrap_or(body)
}

/// Badge text for a file's `omitted` reason (WebUI `omittedMessageKey`, en locale).
fn goal_omitted_label(reason: &str) -> &'static str {
    match reason {
        OMITTED_TOO_LARGE => "too large",
        OMITTED_BUDGET_EXCEEDED => "budget exceeded",
        OMITTED_UNREADABLE => "unreadable",
        _ => "omitted",
    }
}

/// `512 B`, `68.4 KB`, `5.0 MB` (WebUI `formatBytes`).
fn fmt_bytes(bytes: u64) -> String {
    if bytes < BYTES_PER_KIB {
        format!("{bytes} B")
    } else if bytes < BYTES_PER_MIB {
        format!("{:.1} KB", bytes as f64 / BYTES_PER_KIB as f64)
    } else {
        format!("{:.1} MB", bytes as f64 / BYTES_PER_MIB as f64)
    }
}

fn disclosure_arrow(expanded: bool) -> &'static str {
    if expanded { "▾ " } else { "▸ " }
}

fn image_count_label(count: usize) -> String {
    if count == 1 {
        "1 image".to_string()
    } else {
        format!("{count} images")
    }
}

fn goal_injection_hint(goal: &GoalInjection) -> String {
    let file_count = goal
        .text
        .lines()
        .filter(|l| l.starts_with("<file path=\""))
        .count();
    let image_count = goal.images.len();
    let total_files = file_count.max(image_count);
    let non_image_files = total_files.saturating_sub(image_count);
    if total_files == 0 {
        return "◎ goal injected".to_string();
    }
    let img_word = if image_count == 1 { "image" } else { "images" };
    let file_word = if total_files == 1 { "file" } else { "files" };
    if image_count > 0 && non_image_files > 0 {
        format!("◎ goal injected ({total_files} {file_word}, {image_count} {img_word})")
    } else if image_count > 0 {
        format!("◎ goal injected ({image_count} {img_word})")
    } else {
        format!("◎ goal injected ({total_files} {file_word})")
    }
}

fn goal_hint_row(goal: &GoalInjection, w: usize, pad: usize) -> Row {
    let hint = text::truncate(&goal_injection_hint(goal), w.saturating_sub(pad).max(1));
    let mut spans = Vec::new();
    if pad > 0 {
        spans.push(Span::raw(" ".repeat(pad)));
    }
    spans.push(Span::styled(hint, theme::muted()));
    Row::new(Line::from(spans)).decor()
}

/// `▸ ◎ goal injected (…)` chip, and the card content once the chip is expanded.
fn goal_chip_rows(msg_id: &str, goal: &GoalInjection, cx: &Ctx<'_>, w: usize) -> Vec<Row> {
    let expanded = cx.expanded(GOAL_CARD_PART, false);
    let mut rows = vec![goal_chip_row(msg_id, goal, expanded, w)];
    if !expanded {
        return rows;
    }
    rows.extend(goal_card_content_rows(msg_id, goal, cx, w, 0));
    rows
}

fn goal_chip_row(msg_id: &str, goal: &GoalInjection, expanded: bool, w: usize) -> Row {
    let spans = vec![
        Span::styled(disclosure_arrow(expanded), theme::fg(theme::DIM)),
        Span::styled(goal_injection_hint(goal), theme::muted()),
    ];
    Row::new(Line::from(truncate_spans(spans, w)))
        .decor()
        .hit(Hit::Toggle {
            msg: msg_id.to_string(),
            part: GOAL_CARD_PART,
        })
}

/// Static `◎ goal` title and the card content, for session / compaction messages whose body
/// is expanded. The caller decides that by the message's own toggle; the card has none.
fn goal_embedded_rows(
    msg_id: &str,
    goal: &GoalInjection,
    cx: &Ctx<'_>,
    w: usize,
    pad: usize,
) -> Vec<Row> {
    let mut rows = vec![goal_embedded_title_row(goal, w, pad)];
    rows.extend(goal_card_content_rows(msg_id, goal, cx, w, pad));
    rows
}

fn goal_embedded_title_row(goal: &GoalInjection, w: usize, pad: usize) -> Row {
    let title = Span::styled(GOAL_EMBEDDED_TITLE, theme::bold(theme::MUTED));
    let mut spans = vec![title];
    if !goal.images.is_empty() {
        spans.push(Span::styled(
            format!(" · {}", image_count_label(goal.images.len())),
            theme::muted(),
        ));
    }
    let title_w = w.saturating_sub(pad).max(1);
    Row::new(Line::from(truncate_spans(spans, title_w)))
        .indent(vec![Span::raw(" ".repeat(pad))])
        .decor()
}

/// Goal text, file sections and image badge behind a `│` rail. Entry rows (chip, title) are the
/// caller's. `w` counts every column of the card including `pad`.
fn goal_card_content_rows(
    msg_id: &str,
    goal: &GoalInjection,
    cx: &Ctx<'_>,
    w: usize,
    pad: usize,
) -> Vec<Row> {
    let lead = vec![
        Span::raw(" ".repeat(pad)),
        Span::styled(GOAL_RAIL, theme::fg(theme::BORDER)),
    ];
    let inner = w.saturating_sub(pad + GOAL_CARD_CHROME).max(1);
    let parsed = parse_goal_injection(&goal.text);
    let mut rows = Vec::new();
    if !parsed.text.is_empty() {
        for r in render_rich_text(&parsed.text, inner, theme::muted()) {
            rows.push(r.indent(lead.clone()));
        }
    }
    for (i, file) in parsed.files.iter().enumerate() {
        let separated = !parsed.text.is_empty() || i > 0;
        if separated {
            rows.push(Row::new(Line::default()).indent(lead.clone()).decor());
        }
        rows.extend(goal_file_rows(msg_id, i, file, cx, &lead, inner));
    }
    if !goal.images.is_empty() {
        rows.push(goal_images_row(goal.images.len(), inner).indent(lead.clone()));
    }
    rows
}

/// Header (if the file has a path) and, when revealed, the body of goal file `index`.
fn goal_file_rows(
    msg_id: &str,
    index: usize,
    file: &GoalFile,
    cx: &Ctx<'_>,
    lead: &[Span<'static>],
    inner: usize,
) -> Vec<Row> {
    let foldable = file.foldable();
    let expanded = foldable && cx.expanded(goal_file_part(index), false);
    let mut rows = Vec::new();
    if !file.path.is_empty() {
        let header = goal_file_header_row(msg_id, index, file, expanded, cx.session_cwd, inner);
        rows.push(header.indent(lead.to_vec()));
    }
    let body_shown = if foldable {
        expanded
    } else {
        !file.body.is_empty()
    };
    if !body_shown {
        return rows;
    }
    // Under a header the body sits behind the arrow, in line with the path.
    let (body_lead, body_w) = if foldable {
        let mut body_lead = lead.to_vec();
        body_lead.push(Span::raw(GOAL_FILE_BODY_INDENT));
        let indent = width(GOAL_FILE_BODY_INDENT);
        (body_lead, inner.saturating_sub(indent).max(1))
    } else {
        (lead.to_vec(), inner)
    };
    for r in render_rich_text(&file.body, body_w, theme::muted()) {
        rows.push(r.indent(body_lead.clone()));
    }
    rows
}

/// `▸ path [ too large] [ 68.4 KB]`. The whole row toggles the body when the file is foldable.
fn goal_file_header_row(
    msg_id: &str,
    index: usize,
    file: &GoalFile,
    expanded: bool,
    cwd: &str,
    inner: usize,
) -> Row {
    let foldable = file.foldable();
    let marker = if foldable {
        disclosure_arrow(expanded)
    } else {
        GOAL_FILE_BODY_INDENT
    };
    // Sized before the path so the badges are never what gets truncated.
    let mut badges = Vec::new();
    if let Some(reason) = &file.omitted {
        badges.push(Span::raw(" "));
        badges.push(Span::styled(
            format!(" {} ", goal_omitted_label(reason)),
            Style::new().fg(theme::WARNING).bg(theme::PANEL_HOVER),
        ));
        if let Some(bytes) = file.bytes {
            badges.push(Span::styled(
                format!(" {}", fmt_bytes(bytes)),
                theme::muted(),
            ));
        }
    }
    let path_budget = inner
        .saturating_sub(width(marker))
        .saturating_sub(text::spans_width(&badges));
    let path = text::tail_fit(&shorten_instruction_path(&file.path, cwd), path_budget);
    let mut spans = vec![
        Span::styled(marker, theme::fg(theme::DIM)),
        Span::styled(path, theme::text()),
    ];
    spans.extend(badges);
    let row = Row::new(Line::from(truncate_spans(spans, inner))).decor();
    if !foldable {
        return row;
    }
    row.hit(Hit::Toggle {
        msg: msg_id.to_string(),
        part: goal_file_part(index),
    })
}

/// ` image  N images attached ` badge: the TUI cannot show the images themselves.
fn goal_images_row(count: usize, inner: usize) -> Row {
    let spans = vec![
        Span::styled(
            " image ",
            Style::new()
                .fg(theme::PANEL)
                .bg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {} attached ", image_count_label(count)),
            Style::new().fg(theme::MUTED).bg(theme::PANEL_HOVER),
        ),
    ];
    Row::new(Line::from(truncate_spans(spans, inner))).decor()
}

/// The coloured bar and background that frame the rows of a user message.
struct Bubble {
    bar: Span<'static>,
    bg: Color,
    /// Width of the whole message.
    w: usize,
}

impl Bubble {
    /// Indents `r` behind the bar and fills the rest of the row with the background.
    fn wrap(&self, r: Row) -> Row {
        let lw = text::line_width(&r.line);
        let bg = Style::new().bg(self.bg);
        let mut r = r.indent(vec![self.bar.clone(), Span::styled("  ", bg)]);
        r.line.spans.push(Span::styled(
            " ".repeat(self.w.saturating_sub(lw + BUBBLE_INSET)),
            bg,
        ));
        if r.end.is_none() {
            r.end = Some((BUBBLE_INSET + lw) as u16);
        }
        r
    }

    /// `wrap` for rows built without the bubble background: fills it in on spans that lack one.
    fn wrap_filled(&self, mut r: Row) -> Row {
        let bg = self.bg;
        for s in &mut r.line.spans {
            if s.style.bg.is_none() {
                s.style = s.style.bg(bg);
            }
        }
        self.wrap(r)
    }
}

/// Collapsible header row for a `Peer` / `Spawn` message, with a clickable session link on `from_name`.
#[allow(clippy::too_many_arguments)]
fn session_source_header_row(
    msg_id: &str,
    from_id: &str,
    from_name: &str,
    is_spawn: bool,
    clickable: bool,
    target: Option<JumpTarget>,
    expanded: bool,
    max_w: usize,
    bubble: &Bubble,
) -> Row {
    let bg = bubble.bg;
    let arrow = if expanded { "▾ " } else { "▸ " };
    let prefix = if is_spawn {
        "↘ created by \""
    } else {
        "↘ message from \""
    };
    let base = theme::bold(theme::INFO).bg(bg);
    let name = text::one_line(from_name);
    let mut spans = vec![
        Span::styled(arrow, theme::fg(theme::DIM).bg(bg)),
        Span::styled(prefix, base),
    ];
    let x0 = text::spans_width(&spans) as u16;
    let link_style = if clickable && !name.is_empty() {
        base.add_modifier(Modifier::UNDERLINED)
    } else {
        base
    };
    spans.push(Span::styled(name, link_style));
    let x1 = text::spans_width(&spans) as u16;
    spans.push(Span::styled("\"", base));
    let spans = truncate_spans(spans, max_w);
    let actual_w = text::spans_width(&spans) as u16;
    let x1 = x1.min(actual_w);
    let mut row = Row::new(Line::from(spans)).decor();
    if clickable && x1 > x0 {
        row = row.zone(
            x0,
            x1,
            Hit::OpenSession {
                session_id: from_id.to_string(),
                target,
            },
        );
    }
    row = row.hit(Hit::Toggle {
        msg: msg_id.to_string(),
        part: 0,
    });
    bubble.wrap(row)
}

/// Header line of a message that came from somewhere else; empty for the user's own.
fn user_header(source: &MessageSource, bg: Color) -> Line<'static> {
    let header = match source {
        MessageSource::Human
        | MessageSource::Compaction
        | MessageSource::Peer { .. }
        | MessageSource::Spawn { .. }
        | MessageSource::Instructions { .. } => return Line::default(),
        MessageSource::Reminder => Span::styled("⟳ reminder", theme::bold(theme::WARNING).bg(bg)),
        MessageSource::Shell => Span::styled("$ shell", theme::bold(theme::WARNING).bg(bg)),
    };
    Line::from(header)
}

/// The text of a user message (rich text for shell/peer/spawn), one bubble row per wrapped line.
fn user_body_rows(m: &Message, raw: &str, inner: usize, bubble: &Bubble) -> Vec<Row> {
    let bg = bubble.bg;
    let body_style = Style::new().fg(theme::TEXT).bg(bg);
    let has_image = m.parts.iter().any(|p| matches!(p, Part::Image { .. }));
    if matches!(
        m.source,
        MessageSource::Shell | MessageSource::Peer { .. } | MessageSource::Spawn { .. }
    ) {
        let display = strip_session_envelope(&m.source, raw);
        let mut rows = bubble_rich_text_rows(&display, inner, bubble);
        if rows.is_empty() && !has_image {
            let empty = Span::styled("(empty)", theme::muted().bg(bg));
            rows.push(bubble.wrap(Row::new(Line::from(empty))));
        }
        return rows;
    }
    let mut rows = Vec::new();
    let clean = text::sanitize(raw);
    let clean = clean.trim_matches('\n');
    if clean.is_empty() {
        if !has_image {
            let empty = Span::styled("(empty)", theme::muted().bg(bg));
            rows.push(bubble.wrap(Row::new(Line::from(empty))));
        }
        return rows;
    }
    for logical in clean.split('\n') {
        let wrapped =
            text::wrap_spans_flags(&[Span::styled(logical.to_string(), body_style)], inner);
        for (i, (l, sp)) in wrapped.into_iter().enumerate() {
            rows.push(bubble.wrap(Row::new(l).soft_sp(i > 0, sp)));
        }
    }
    rows
}

/// One row of `image name` badges for the attached images, if any.
fn image_badge_row(m: &Message, inner: usize, bubble: &Bubble) -> Option<Row> {
    let bg = bubble.bg;
    let images: Vec<String> = m
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Image { name, image } => Some(name.clone().unwrap_or_else(|| image.mime.clone())),
            _ => None,
        })
        .collect();
    if images.is_empty() {
        return None;
    }
    let mut spans = Vec::new();
    for (i, n) in images.iter().enumerate() {
        spans.push(Span::styled(
            " image ",
            Style::new()
                .fg(bg)
                .bg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {} ", text::truncate(n, IMAGE_NAME_MAX)),
            Style::new().fg(theme::MUTED).bg(theme::PANEL_HOVER),
        ));
        if i + 1 < images.len() {
            spans.push(Span::styled(" ", Style::new().bg(bg)));
        }
    }
    Some(bubble.wrap(Row::new(Line::from(truncate_spans(spans, inner))).decor()))
}

/// Meta row: time + [undo] + copy, right aligned.
fn user_meta_row(m: &Message, inner: usize, bubble: &Bubble, readonly: bool) -> Row {
    let bg = bubble.bg;
    let time = text::fmt_time(m.time);
    let gap = || Span::styled(BUTTON_GAP, Style::new().bg(bg));
    let human = m.source == MessageSource::Human && !readonly;
    let mut right = vec![Span::styled(time.clone(), theme::muted().bg(bg)), gap()];
    if human {
        right.push(undo_button());
        right.push(gap());
    }
    right.push(copy_button());
    // One column wider than the body so the button lines up with assistant footers / tool rows.
    let (line, rx) = compose(vec![], right, inner + 1);
    let mut x0 = (rx + width(&time) + width(BUTTON_GAP)) as u16;
    let mut row = Row::new(line);
    if human {
        let uw = width(UNDO_LABEL) as u16;
        row = row.zone(x0, x0 + uw, Hit::Undo { msg: m.id.clone() });
        x0 += uw + width(BUTTON_GAP) as u16;
    }
    let row = row.zone(x0, x0 + copy_width(), Hit::Copy { msg: m.id.clone() });
    let mut meta = bubble.wrap(row).decor();
    for s in &mut meta.line.spans {
        if s.style.bg.is_none() {
            s.style = s.style.bg(bg);
        }
    }
    meta
}

/// Wraps `text` into rows of `wrap_width` columns, each led by `lead_pad` spaces and a `┃ ` bar.
pub fn bar_rows(
    text: &str,
    style: Style,
    bar: Color,
    wrap_width: usize,
    lead_pad: usize,
) -> Vec<Row> {
    text::wrap_spans_flags(&[Span::styled(text.to_string(), style)], wrap_width)
        .into_iter()
        .enumerate()
        .map(|(i, (line, soft_space))| {
            let mut lead = Vec::new();
            if lead_pad > 0 {
                lead.push(Span::raw(" ".repeat(lead_pad)));
            }
            lead.push(Span::styled("┃ ", theme::fg(bar)));
            Row::new(line).soft_sp(i > 0, soft_space).indent(lead)
        })
        .collect()
}

fn render_user_compact(m: &Message, cx: &Ctx<'_>, w: usize, color: Color) -> Vec<Row> {
    if m.source == MessageSource::Compaction {
        // Compact divider: `── ◇ compacted 14:02:11 ─────`.
        let border_style = theme::fg(theme::BORDER);
        let left = truncate_spans(
            vec![
                Span::styled("── ", border_style),
                Span::styled("◇ ", theme::fg(theme::ACCENT)),
                Span::styled("compacted", theme::bold(theme::ACCENT)),
                Span::styled(format!(" {} ", text::fmt_clock(m.time)), theme::muted()),
            ],
            w,
        );
        let fill = w.saturating_sub(text::spans_width(&left));
        let mut spans = left;
        spans.push(Span::styled("─".repeat(fill), border_style));
        let mut rows = vec![Row::new(Line::from(spans)).decor()];
        if let Some(goal) = &m.goal_context {
            rows.push(goal_hint_row(goal, w, 0));
        }
        return rows;
    }
    if let MessageSource::Instructions { paths } = &m.source {
        return instructions_compact_rows(cx, paths, w);
    }
    let label = match &m.source {
        MessageSource::Human => "you".to_string(),
        MessageSource::Peer {
            from_id, from_name, ..
        } => {
            let label = session_label_by_id(cx, from_id).unwrap_or_else(|| from_name.clone());
            format!("from {label}")
        }
        MessageSource::Spawn { from_id, from_name } => {
            let label = session_label_by_id(cx, from_id).unwrap_or_else(|| from_name.clone());
            format!("by {label}")
        }
        MessageSource::Reminder => "reminder".into(),
        MessageSource::Compaction => unreachable!("returned above"),
        MessageSource::Shell => "shell".into(),
        MessageSource::Instructions { .. } => unreachable!("returned above"),
    };
    let raw = text::sanitize(&strip_session_envelope(&m.source, &m.raw_text()));
    let mut rows = Vec::new();
    let head = vec![
        Span::styled("┃ ", theme::fg(color)),
        Span::styled(label, theme::bold(color)),
        Span::styled(format!(" {}", text::fmt_clock(m.time)), theme::muted()),
    ];
    rows.push(Row::new(Line::from(truncate_spans(head, w))).decor());
    if let Some(goal) = &m.goal_context {
        rows.push(
            Row::new(Line::from(truncate_spans(
                vec![
                    Span::styled("┃ ", theme::fg(color)),
                    Span::styled(goal_injection_hint(goal), theme::muted()),
                ],
                w,
            )))
            .decor(),
        );
    }
    let lines: Vec<&str> = raw.trim().lines().collect();
    for l in lines.iter().take(COMPACT_USER_LINES) {
        rows.extend(bar_rows(l, theme::text(), color, w.saturating_sub(2), 0));
    }
    if lines.len() > COMPACT_USER_LINES {
        rows.push(
            Row::new(Line::from(Span::styled(
                format!(
                    "┃ {} {} more lines",
                    text::ELLIPSIS,
                    lines.len() - COMPACT_USER_LINES
                ),
                theme::muted(),
            )))
            .decor(),
        );
    }
    rows
}

// ---------------------------------------------------------------------------
// assistant messages
// ---------------------------------------------------------------------------

/// Whether a part starts / ends with a one-line row (header rows of tools and reasoning), as
/// `(top, bottom)`. One-line edges of neighbouring parts stack without a blank separator.
/// Expanding a tool or reasoning block only changes its bottom edge, so its header row never moves.
fn single_edges(p: &Part, idx: usize, cx: &Ctx<'_>) -> (bool, bool) {
    match p {
        // Todo rows carry their list inline: keep them visually separated from neighbours.
        Part::Tool { name, input, .. } if name == "todo" && !parse_todos(input).is_empty() => {
            (false, false)
        }
        Part::Tool { .. } => (true, !cx.expanded(idx, cx.details)),
        Part::Reasoning { .. } => (true, cx.compact || !cx.expanded(idx, cx.thinking)),
        _ => (false, false),
    }
}

/// The message is still being produced.
fn is_streaming(m: &Message) -> bool {
    m.time_end.is_none() && m.error.is_none()
}

fn render_assistant(m: &Message, cx: &Ctx<'_>, w: usize) -> Vec<Row> {
    let streaming = is_streaming(m);
    let mut rows: Vec<Row> = Vec::new();
    let mut prev_single: Option<bool> = None;
    let last_idx = m.parts.len().saturating_sub(1);
    let pad = if cx.compact { 0 } else { PAD };
    let inner = w
        .saturating_sub(pad + if cx.compact { 0 } else { 1 })
        .max(MIN_BLOCK_WIDTH);
    for (idx, part) in m.parts.iter().enumerate() {
        let is_streaming_tail = streaming && idx == last_idx;
        // Skip empty text parts entirely (except while they're the streaming tail).
        if let Part::Text { text: t, .. } | Part::Reasoning { text: t, .. } = part
            && t.trim().is_empty()
            && !is_streaming_tail
        {
            continue;
        }
        let (top, bottom) = single_edges(part, idx, cx);
        if let Some(ps) = prev_single
            && !(ps && top)
        {
            rows.push(Row::blank());
        }
        prev_single = Some(bottom);
        let part_rows = match part {
            Part::Text { text: t, .. } => {
                let mut r = render_rich_text(t, inner, theme::text());
                if is_streaming_tail {
                    append_cursor(&mut r, cx.tick, inner);
                }
                r
            }
            Part::Reasoning { .. } => render_reasoning(m, idx, part, cx, inner),
            Part::Tool {
                call_id,
                name,
                purpose,
                input,
                raw_input,
                state,
                output,
                meta,
                images,
                time,
                time_end,
                run_at,
                ..
            } => {
                let call = ToolCall {
                    call_id,
                    name,
                    purpose,
                    input,
                    raw_input,
                    state: *state,
                    output: output.as_deref(),
                    meta: meta.as_ref(),
                    image_count: images.len(),
                    time: *time,
                    time_end: *time_end,
                    run_at: *run_at,
                };
                render_tool(m, idx, &call, cx, inner)
            }
            Part::Image { name, image } => vec![
                Row::new(Line::from(vec![
                    Span::styled(
                        " image ",
                        Style::new()
                            .fg(theme::PANEL)
                            .bg(theme::ACCENT)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" {}", name.clone().unwrap_or_else(|| image.mime.clone())),
                        theme::muted(),
                    ),
                ]))
                .decor(),
            ],
        };
        for r in part_rows {
            rows.push(if pad > 0 {
                r.indent(vec![Span::raw(" ".repeat(pad))])
            } else {
                r
            });
        }
    }
    if m.parts.is_empty() && streaming {
        let mut spans = vec![Span::styled(
            format!("{} ", theme::spinner(cx.tick)),
            theme::fg(theme::PRIMARY),
        )];
        spans.extend(shimmer(
            "Waiting for response…",
            cx.tick,
            theme::MUTED,
            theme::TEXT,
        ));
        rows.push(
            Row::new(Line::from(spans))
                .decor()
                .indent(vec![Span::raw(" ".repeat(pad))]),
        );
    }

    let interrupted = m
        .error
        .as_deref()
        .is_some_and(|e| e.eq_ignore_ascii_case(ABORTED_ERROR));
    if let Some(err) = m.error.as_deref().filter(|_| !interrupted) {
        if !rows.is_empty() {
            rows.push(Row::blank());
        }
        let clean = text::sanitize(err);
        for (li, logical) in clean.trim().split('\n').enumerate() {
            let content = if li == 0 {
                format!("Error: {logical}")
            } else {
                logical.to_string()
            };
            rows.extend(bar_rows(
                &content,
                theme::fg(theme::ERROR),
                theme::ERROR,
                inner.saturating_sub(2),
                pad,
            ));
        }
    }
    if cx.compact {
        return rows;
    }

    if !rows.is_empty() {
        rows.push(Row::blank());
    }
    rows.push(assistant_footer(m, cx, inner, pad, interrupted));
    rows
}

/// Blinking cursor at the end of streaming text.
fn append_cursor(rows: &mut Vec<Row>, tick: u64, inner: usize) {
    let on = (tick / CURSOR_BLINK_TICKS).is_multiple_of(2);
    let cur = Span::styled(if on { "▍" } else { " " }, theme::fg(theme::PRIMARY));
    match rows.last_mut() {
        Some(last) if text::line_width(&last.line) < inner => last.line.spans.push(cur),
        _ => rows.push(Row::new(Line::from(cur))),
    }
    if let Some(last) = rows.last_mut() {
        let e = text::line_width(&last.line).saturating_sub(1) as u16;
        last.end = Some(e);
    }
}

/// Footer: agent · model · start → end (dur) · tokens        ⧉ copy
fn assistant_footer(m: &Message, cx: &Ctx<'_>, inner: usize, pad: usize, interrupted: bool) -> Row {
    let live = crate::state::message_live(m);
    let agent = m
        .agent
        .clone()
        .unwrap_or_else(|| cx.session_agent.to_string());
    let acolor = if m.error.is_some() && !interrupted {
        theme::MUTED
    } else {
        theme::agent_color(cx.agents, &agent)
    };
    let mut left = vec![
        Span::styled(
            if live {
                format!("{} ", theme::spinner(cx.tick))
            } else {
                "▣ ".to_string()
            },
            theme::fg(acolor),
        ),
        Span::styled(titlecase(&agent), theme::fg(acolor)),
    ];
    if let Some(model) = &m.model {
        left.push(Span::styled(
            format!(" · {}", model_name(cx.models, model)),
            theme::muted(),
        ));
        if let Some(v) = &model.variant {
            left.push(Span::styled(format!(" {v}"), theme::fg(theme::WARNING)));
        }
    }

    let start = text::fmt_time(m.time);
    match m.time_end {
        Some(end) => {
            left.push(Span::styled(
                format!(
                    " · {start} → {} ({})",
                    text::fmt_clock(end),
                    text::fmt_dur(end - m.time)
                ),
                theme::muted(),
            ));
        }
        None => {
            left.push(Span::styled(
                format!(" · {start} · {}", text::fmt_elapsed(cx.now - m.time)),
                theme::muted(),
            ));
        }
    }
    if let Some(u) = &m.usage {
        let input = u.input + u.cache_read + u.cache_write;
        left.push(Span::styled(
            format!(
                " · ↑{} ↓{}",
                text::fmt_tokens(input),
                text::fmt_tokens(u.output)
            ),
            theme::muted(),
        ));
        if u.output > 0
            && let Some(end) = m.time_end
            && end > m.time
        {
            let secs = (end - m.time) as f64 / text::MS_PER_SEC as f64;
            let tokens_per_sec = u.output as f64 / secs;
            if tokens_per_sec < MAX_DISPLAYED_TPS {
                left.push(Span::styled(
                    format!(" · {tokens_per_sec:.0} tok/s"),
                    theme::fg(theme::DIM),
                ));
            }
        }
    }
    if interrupted {
        left.push(Span::styled(" · interrupted", theme::fg(theme::WARNING)));
    }

    let right = vec![copy_button()];
    let (line, rx) = compose(left, right, inner);
    let x0 = rx as u16;
    Row::new(line)
        .zone(x0, x0 + copy_width(), Hit::Copy { msg: m.id.clone() })
        .indent(vec![Span::raw(" ".repeat(pad))])
        .decor()
}

fn render_reasoning(m: &Message, idx: usize, part: &Part, cx: &Ctx<'_>, w: usize) -> Vec<Row> {
    let Part::Reasoning {
        text: t,
        time,
        time_end,
        ..
    } = part
    else {
        return Vec::new();
    };
    let active = time_end.is_none() && is_streaming(m);
    let time = *time;
    let expanded = cx.expanded(idx, cx.thinking);
    let dur = match time_end {
        Some(e) if time > 0 => Some(text::fmt_dur(e - time)),
        None if active && time > 0 => Some(text::fmt_elapsed(cx.now - time)),
        _ => None,
    };
    let mut head: Vec<Span<'static>> = Vec::new();
    if cx.compact {
        head.push(Span::styled("✱ ", theme::fg(theme::DIM)));
    } else {
        head.push(Span::styled(
            if expanded { "▾ " } else { "▸ " },
            theme::fg(theme::DIM),
        ));
    }
    if active {
        head.extend(shimmer("Thinking", cx.tick, theme::MUTED, theme::PRIMARY));
    } else {
        head.push(Span::styled(
            "Thought",
            theme::fg(theme::MUTED).add_modifier(Modifier::ITALIC),
        ));
    }
    if let Some(d) = dur {
        head.push(Span::styled(format!(" · {d}"), theme::fg(theme::DIM)));
    }
    let hw = text::spans_width(&head);
    let hit = Hit::Toggle {
        msg: m.id.clone(),
        part: idx,
    };
    if expanded && !cx.compact {
        let mut rows = vec![Row::new(Line::from(head)).decor().hit(hit)];
        let st = theme::muted().add_modifier(Modifier::ITALIC);
        for r in render_rich_text(t, w.saturating_sub(2), st) {
            rows.push(r.indent(vec![Span::styled("│ ", theme::fg(theme::BORDER))]));
        }
        return rows;
    }

    // Collapsed: the LAST characters of the reasoning that fit on this same line.
    let flat = text::one_line(t);
    let avail = w.saturating_sub(hw + 2);
    let tail = text::tail_fit(&flat, avail);
    let mut spans = head;
    if !tail.is_empty() {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            tail,
            theme::fg(theme::DIM).add_modifier(Modifier::ITALIC),
        ));
    }
    let row = Row::new(Line::from(spans)).hit(hit).skip((hw + 2) as u16);
    vec![row]
}

/// One-line summary detail for a tool's input.
fn tool_detail(t: &ToolCall<'_>, cx: &Ctx<'_>) -> String {
    let (name, input) = (t.name, t.input);
    let string_arg = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_string);

    let d = match name {
        "bash" => string_arg("command").map(|c| format!("$ {}", c.lines().next().unwrap_or(""))),
        "read" | "write" | "delete" => string_arg("path"),
        "edit" => string_arg("path").map(|p| {
            let n = input
                .get("edits")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            if n > 1 { format!("{p} ({n} edits)") } else { p }
        }),
        "grep" => string_arg("pattern"),
        "find" => string_arg("pattern").or_else(|| string_arg("path")),
        "webfetch" => {
            string_arg("url").map(|u| match string_arg("format").filter(|f| f != "markdown") {
                Some(f) => format!("{u} ({f})"),
                None => u,
            })
        }
        "send_message" => cross_session_summary_label(t, cx).map(|label| format!("→ {label}")),
        "create_session" => cross_session_summary_label(t, cx)
            .map(|n| format!("{n} ({})", string_arg("agent").unwrap_or_default())),
        "read_session" | "resume_session" | "close_session" => cross_session_summary_label(t, cx),
        "context_window" => string_arg("session"),
        "todo" => {
            let t = parse_todos(input);
            (!t.is_empty()).then(|| {
                format!(
                    "{}/{} done",
                    t.iter()
                        .filter(|x| x.status == TodoStatus::Completed)
                        .count(),
                    t.len()
                )
            })
        }
        _ => None,
    };
    if let Some(d) = d {
        return text::one_line(&d);
    }
    // Generic: primitive args `key=value`.
    let mut parts = Vec::new();
    if let Some(o) = input.as_object() {
        for (k, v) in o {
            let vs = match v {
                Value::String(x) => text::one_line(x),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            parts.push(format!(
                "{k}={}",
                text::truncate(&vs, GENERIC_ARG_VALUE_MAX)
            ));
            if parts.len() >= GENERIC_ARG_MAX {
                break;
            }
        }
    }
    parts.join(" ")
}

/// Display width as the terminal buffer will lay it out (per grapheme, zero-width dropped).
fn cells_width(spans: &[Span<'_>]) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    spans
        .iter()
        .flat_map(|s| s.content.graphemes(true))
        .map(text::gwidth)
        .sum()
}

/// `╭─ label ───╮` / `├─ label ───┤`, exactly `bw` columns.
fn box_section(label: &str, first: bool, bw: usize) -> Row {
    let border_style = theme::fg(theme::BORDER);
    let (l, r) = if first {
        ("╭", "╮")
    } else {
        ("├", "┤")
    };
    // l + "─ " + label + " " + fill + r
    let label = text::truncate(label, bw.saturating_sub(6));
    let lw = cells_width(&[Span::raw(label.as_str())]);
    let fill = bw.saturating_sub(5 + lw);
    Row::new(Line::from(vec![
        Span::styled(format!("{l}─ "), border_style),
        Span::styled(label, theme::bold(theme::MUTED)),
        Span::styled(format!(" {}{r}", "─".repeat(fill)), border_style),
    ]))
    .decor()
}

/// `│ text … │`: content padded to `iw` columns (box width = iw + 4).
fn box_body(spans: Vec<Span<'static>>, iw: usize, soft: bool) -> Row {
    let border_style = theme::fg(theme::BORDER);
    let lw = cells_width(&spans);
    let mut s = vec![Span::styled("│ ", border_style)];
    s.extend(spans);
    s.push(Span::raw(" ".repeat(iw.saturating_sub(lw))));
    s.push(Span::styled(" │", border_style));
    Row::new(Line::from(s))
        .skip(2)
        .end((2 + iw) as u16)
        .soft(soft)
}

/// The fields of a `Part::Tool` that `render_tool` reads.
struct ToolCall<'a> {
    call_id: &'a str,
    name: &'a str,
    purpose: &'a str,
    input: &'a Value,
    raw_input: &'a str,
    state: ToolState,
    output: Option<&'a str>,
    meta: Option<&'a Value>,
    image_count: usize,
    time: i64,
    time_end: Option<i64>,
    run_at: Option<i64>,
}

fn render_tool(m: &Message, idx: usize, t: &ToolCall<'_>, cx: &Ctx<'_>, w: usize) -> Vec<Row> {
    let expanded = cx.expanded(idx, cx.details);
    let hit = Hit::Toggle {
        msg: m.id.clone(),
        part: idx,
    };
    let (header_line, zones) = tool_header(t, cx, w, expanded);
    let mut header_row = Row::new(header_line).decor();
    for z in zones {
        header_row = header_row.zone(z.x0, z.x1, z.hit);
    }
    header_row = header_row.hit(hit.clone());
    let mut rows = vec![header_row];
    // Todo lists are always shown inline (like opencode's todo block).
    if t.name == "todo" {
        let todos = parse_todos(t.input);
        let max = if cx.compact {
            COMPACT_TODO_ROWS
        } else {
            usize::MAX
        };
        for r in todo_rows(&todos, w.saturating_sub(2), max) {
            rows.push(r.hit(hit.clone()).indent(vec![Span::raw("  ")]));
        }
    }

    let out_text = t.output.map(text::sanitize).unwrap_or_default();
    if !expanded {
        rows.extend(error_preview(t, &out_text, w));
        if t.name == "question" && t.state == ToolState::Done {
            rows.extend(question_summary_rows(t, w, &hit));
        } else if matches!(t.name, "write" | "edit") {
            rows.extend(diff_preview_rows(t, w, &hit, cx.compact));
        }
        return rows;
    }
    let block = ToolBlock::new(&m.id, idx, cx.shows_full_output(idx), w);
    let diff = t
        .meta
        .and_then(|x| x.get("diff"))
        .and_then(Value::as_str)
        .filter(|d| !d.trim().is_empty());
    let diff_only = matches!(t.name, "write" | "edit") && diff.is_some();
    let mut block_rows = Vec::new();
    if !diff_only {
        block_rows.push(block.section("input", true));
        block_rows.extend(block.input_rows(t, cx));
        block_rows.extend(block.bash_config_rows(t));
    }
    // Diff (edit/write).
    if let Some(diff) = diff {
        block_rows.push(block.section("diff", diff_only));
        block_rows.extend(block.diff_rows(diff));
    }
    if let Some(warnings) = t
        .meta
        .and_then(|x| x.get("warnings"))
        .and_then(Value::as_array)
    {
        let items: Vec<String> = warnings
            .iter()
            .filter_map(Value::as_str)
            .map(text::sanitize)
            .filter(|s| !s.is_empty())
            .collect();
        if !items.is_empty() {
            block_rows.push(block.section("warnings", false));
            for w_text in items {
                block.push_text(&mut block_rows, &w_text, theme::fg(theme::WARNING), None);
            }
        }
    }
    if !diff_only || (t.state == ToolState::Error && !out_text.trim().is_empty()) {
        block_rows.extend(block.output_rows(t, &out_text));
    }
    if t.image_count > 0 {
        let note = format!("[{} image(s) attached]", t.image_count);
        let span = Span::styled(note, theme::fg(theme::ACCENT));
        block_rows.push(block.body(vec![span], false).decor());
    }
    if !diff_only {
        block_rows.extend(block.meta_rows(t.meta));
    }
    let border_style = theme::fg(theme::BORDER);
    block_rows.push(
        Row::new(Line::from(Span::styled(
            format!("╰{}╯", "─".repeat(block.bw.saturating_sub(2))),
            border_style,
        )))
        .decor(),
    );
    for r in block_rows {
        rows.push(r.indent(vec![Span::raw("  ")]));
    }
    rows
}

/// The one-line header of a tool call: state icon, name, purpose, detail and status.
fn tool_header(
    t: &ToolCall<'_>,
    cx: &Ctx<'_>,
    w: usize,
    expanded: bool,
) -> (Line<'static>, Vec<Zone>) {
    let (icon, icolor) = match t.state {
        ToolState::Streaming | ToolState::Running => {
            (theme::spinner(cx.tick).to_string(), theme::PRIMARY)
        }
        ToolState::AwaitingPermission => ("?".into(), theme::WARNING),
        ToolState::Delayed => ("◷".into(), theme::WARNING),
        ToolState::Done => ("✓".into(), theme::SUCCESS),
        ToolState::Error => ("✗".into(), theme::ERROR),
        ToolState::Denied | ToolState::Cancelled => ("⊘".into(), theme::MUTED),
    };
    let dim_state = matches!(t.state, ToolState::Denied | ToolState::Cancelled);
    let name_disp = if t.name.is_empty() { "tool" } else { t.name };
    let mut name_style = theme::bold(if dim_state { theme::MUTED } else { theme::TEXT });
    if t.state == ToolState::Denied {
        name_style = name_style.add_modifier(Modifier::CROSSED_OUT);
    }

    let mut left: Vec<Span<'static>> = vec![Span::styled(
        if expanded { "▾ " } else { "▸ " },
        theme::fg(theme::DIM),
    )];
    left.push(Span::styled(format!("{icon} "), theme::fg(icolor)));
    left.push(Span::styled(name_disp.to_string(), name_style));
    let purpose = text::one_line(t.purpose);
    if !purpose.is_empty() {
        left.push(Span::styled(
            format!("  {purpose}"),
            if dim_state {
                theme::muted()
            } else {
                theme::text()
            },
        ));
    }
    let detail = tool_detail(t, cx);
    if !detail.is_empty() && !cx.compact {
        left.push(Span::styled(format!("  {detail}"), theme::fg(theme::DIM)));
    }

    let (mut right, rel_zones) = tool_status_spans(t, cx, w);
    if cx.compact && w < COMPACT_HIDE_STATUS_BELOW {
        right.clear();
    }
    let rw = text::spans_width(&right);
    let (line, rx) = compose(left, right, w);
    let zones = if rw > 0 && rw <= w {
        rel_zones
            .into_iter()
            .map(|(x0, x1, hit)| Zone {
                x0: (rx + x0) as u16,
                x1: (rx + x1) as u16,
                hit,
            })
            .collect()
    } else {
        Vec::new()
    };
    (line, zones)
}

const DELAY_MIN_LEFT_BUTTONS: usize = 12;
const DELAY_MIN_LEFT_CLOCK: usize = 16;
const DELAY_MIN_LEFT_FALLBACK: usize = 8;

/// Right side of the header: status + action buttons / duration + start time.
fn tool_status_spans(
    t: &ToolCall<'_>,
    cx: &Ctx<'_>,
    w: usize,
) -> (Vec<Span<'static>>, Vec<(usize, usize, Hit)>) {
    let mut right: Vec<Span<'static>> = Vec::new();
    match t.state {
        ToolState::Streaming => right.push(Span::styled("writing…", theme::muted())),
        ToolState::AwaitingPermission => right.push(Span::styled(
            "awaiting permission",
            theme::fg(theme::WARNING),
        )),
        ToolState::Delayed => {
            let secs = t.run_at.map(|r| text::ceil_secs(r - cx.now)).unwrap_or(0);
            if cx.readonly {
                right.push(Span::styled(
                    format!("runs in {secs}s"),
                    theme::fg(theme::WARNING),
                ));
                if t.time > 0 && !cx.compact {
                    right.push(Span::styled(
                        format!("  {}", text::fmt_clock(t.time)),
                        theme::fg(theme::DIM),
                    ));
                }
                return (right, Vec::new());
            }
            if cx.compact {
                right.push(Span::styled(
                    format!("runs in {secs}s · esc to cancel"),
                    theme::fg(theme::WARNING),
                ));
                return (right, Vec::new());
            }
            let build_buttons =
                |include_clock: bool| -> (Vec<Span<'static>>, Vec<(usize, usize, Hit)>) {
                    let mut spans = vec![
                        Span::styled(format!("runs in {secs}s"), theme::fg(theme::WARNING)),
                        Span::raw("  "),
                    ];
                    let mut z = Vec::new();
                    let run_x0 = text::spans_width(&spans);
                    spans.push(Span::styled(
                        " ^Y ",
                        Style::new()
                            .fg(theme::PANEL)
                            .bg(theme::SUCCESS)
                            .add_modifier(Modifier::BOLD),
                    ));
                    spans.push(Span::styled(
                        " Run now ",
                        Style::new().fg(theme::TEXT).bg(theme::PANEL_HOVER),
                    ));
                    let run_x1 = text::spans_width(&spans);
                    z.push((
                        run_x0,
                        run_x1,
                        Hit::RunToolNow {
                            call_id: t.call_id.to_string(),
                        },
                    ));
                    spans.push(Span::raw(" "));
                    let cancel_x0 = text::spans_width(&spans);
                    spans.push(Span::styled(
                        " esc ",
                        Style::new()
                            .fg(theme::PANEL)
                            .bg(theme::ERROR)
                            .add_modifier(Modifier::BOLD),
                    ));
                    spans.push(Span::styled(
                        " Cancel ",
                        Style::new().fg(theme::TEXT).bg(theme::PANEL_HOVER),
                    ));
                    let cancel_x1 = text::spans_width(&spans);
                    z.push((cancel_x0, cancel_x1, Hit::CancelDelayedTool));
                    if include_clock && t.time > 0 {
                        spans.push(Span::styled(
                            format!("  {}", text::fmt_clock(t.time)),
                            theme::fg(theme::DIM),
                        ));
                    }
                    (spans, z)
                };
            if t.time > 0 {
                let (with_clock, z_clock) = build_buttons(true);
                if text::spans_width(&with_clock) + DELAY_MIN_LEFT_CLOCK <= w {
                    return (with_clock, z_clock);
                }
            }
            let (plain_btns, z_plain) = build_buttons(false);
            if text::spans_width(&plain_btns) + DELAY_MIN_LEFT_BUTTONS <= w {
                return (plain_btns, z_plain);
            }
            let full_fallback = format!("runs in {secs}s · esc to cancel");
            let label = if width(&full_fallback) + DELAY_MIN_LEFT_FALLBACK <= w {
                full_fallback
            } else {
                format!("runs in {secs}s")
            };
            right.push(Span::styled(label, theme::fg(theme::WARNING)));
            return (right, Vec::new());
        }
        ToolState::Running => right.push(Span::styled(
            format!("running {}", text::fmt_elapsed(cx.now - t.time)),
            theme::fg(theme::PRIMARY),
        )),
        ToolState::Done => {
            if let Some(e) = t.time_end {
                right.push(Span::styled(text::fmt_dur(e - t.time), theme::muted()));
            }
        }
        ToolState::Error => {
            right.push(Span::styled("error", theme::fg(theme::ERROR)));
            if let Some(e) = t.time_end {
                right.push(Span::styled(
                    format!(" {}", text::fmt_dur(e - t.time)),
                    theme::muted(),
                ));
            }
        }
        ToolState::Denied => right.push(Span::styled("denied", theme::muted())),
        ToolState::Cancelled => right.push(Span::styled("cancelled", theme::muted())),
    }
    if t.time > 0 && !cx.compact {
        right.push(Span::styled(
            format!("  {}", text::fmt_clock(t.time)),
            theme::fg(theme::DIM),
        ));
    }
    (right, Vec::new())
}

/// Errors: the first output line under the collapsed header.
fn error_preview(t: &ToolCall<'_>, out_text: &str, w: usize) -> Option<Row> {
    if t.state != ToolState::Error {
        return None;
    }
    let first = out_text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let l = Line::from(vec![
        Span::styled("  └ ", theme::fg(theme::DIM)),
        Span::styled(
            text::truncate(first, w.saturating_sub(4)),
            theme::fg(theme::ERROR),
        ),
    ]);
    Some(Row::new(l).skip(4))
}

/// Question tool (Done + `meta.answers`): compact `header = answer` rows under the collapsed header.
fn question_summary_rows(t: &ToolCall<'_>, w: usize, hit: &Hit) -> Vec<Row> {
    let Some(answers) = t
        .meta
        .and_then(|x| x.get("answers"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let Some(questions) = t.input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let iw = w.saturating_sub(2).max(1);
    let mut rows = Vec::new();
    for (i, q) in questions.iter().enumerate() {
        let header = q
            .get("header")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                q.get("question")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        let Some(header) = header else { continue };
        let chosen: Vec<&str> = answers
            .get(i)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let answered = !chosen.is_empty();
        let ans_text = if answered {
            chosen.join(", ")
        } else {
            "(not answered)".to_string()
        };
        let spans = vec![
            Span::styled(format!("{} = ", text::one_line(header)), theme::muted()),
            Span::styled(
                text::one_line(&ans_text),
                if answered {
                    theme::text()
                } else {
                    theme::fg(theme::WARNING)
                },
            ),
        ];
        for (li, wl) in text::wrap_spans(&spans, iw).into_iter().enumerate() {
            rows.push(
                Row::new(wl)
                    .soft(li > 0)
                    .hit(hit.clone())
                    .indent(vec![Span::raw("  ")]),
            );
        }
    }
    rows
}

/// Collapsed `write`/`edit` preview: +/- counts, first `DIFF_PREVIEW_LINES` diff rows, `… N more`,
/// and any `meta.warnings` underneath.
fn diff_preview_rows(t: &ToolCall<'_>, w: usize, hit: &Hit, compact: bool) -> Vec<Row> {
    let iw = w.saturating_sub(2).max(MIN_BLOCK_INNER_WIDTH);
    let mut rows = Vec::new();
    if let Some(diff) = t
        .meta
        .and_then(|x| x.get("diff"))
        .and_then(Value::as_str)
        .filter(|d| !d.trim().is_empty())
    {
        let (added, removed) = diff_counts(t.meta, diff);
        let mut hdr = Vec::new();
        if compact {
            let path = t
                .meta
                .and_then(|x| x.get("path"))
                .and_then(Value::as_str)
                .or_else(|| t.input.get("path").and_then(Value::as_str));
            if let Some(p) = path.filter(|p| !p.is_empty()) {
                let max_p = iw.saturating_sub(14);
                hdr.push(Span::styled(
                    format!("{}  ", text::truncate(&text::one_line(p), max_p)),
                    theme::muted(),
                ));
            }
        }
        hdr.push(Span::styled(
            format!("+{added}"),
            theme::fg(theme::DIFF_ADDED),
        ));
        hdr.push(Span::raw(" "));
        hdr.push(Span::styled(
            format!("-{removed}"),
            theme::fg(theme::DIFF_REMOVED),
        ));
        rows.push(
            Row::new(Line::from(hdr))
                .decor()
                .hit(hit.clone())
                .indent(vec![Span::raw("  ")]),
        );
        let (styled, hidden) = styled_diff_lines(diff, iw, Some(DIFF_PREVIEW_LINES));
        for (spans, soft) in styled {
            rows.push(
                Row::new(Line::from(spans))
                    .soft(soft)
                    .hit(hit.clone())
                    .indent(vec![Span::raw("  ")]),
            );
        }
        if hidden > 0 {
            let marker = format!("{} {hidden} more", text::ELLIPSIS);
            rows.push(
                Row::new(Line::from(Span::styled(marker, theme::fg(theme::WARNING))))
                    .decor()
                    .hit(hit.clone())
                    .indent(vec![Span::raw("  ")]),
            );
        }
    }
    if let Some(warnings) = t
        .meta
        .and_then(|x| x.get("warnings"))
        .and_then(Value::as_array)
    {
        for w_text in warnings
            .iter()
            .filter_map(Value::as_str)
            .map(text::sanitize)
            .filter(|s| !s.is_empty())
        {
            for (i, wl) in text::wrap_spans(&[Span::styled(w_text, theme::fg(theme::WARNING))], iw)
                .into_iter()
                .enumerate()
            {
                rows.push(
                    Row::new(wl)
                        .soft(i > 0)
                        .hit(hit.clone())
                        .indent(vec![Span::raw("  ")]),
                );
            }
        }
    }
    rows
}

fn diff_counts(meta: Option<&Value>, diff: &str) -> (u64, u64) {
    if let (Some(a), Some(r)) = (
        meta.and_then(|x| x.get("added")).and_then(Value::as_u64),
        meta.and_then(|x| x.get("removed")).and_then(Value::as_u64),
    ) {
        return (a, r);
    }
    let mut added = 0u64;
    let mut removed = 0u64;
    for l in diff.lines() {
        if l.starts_with('+') && !l.starts_with("+++") {
            added += 1;
        } else if l.starts_with('-') && !l.starts_with("---") {
            removed += 1;
        }
    }
    (added, removed)
}

/// Layout of the expanded block of a tool call. Every row is exactly `bw` columns wide so the
/// right borders line up.
struct ToolBlock<'a> {
    msg: &'a str,
    idx: usize,
    /// The full output is shown instead of the first `OUTPUT_PREVIEW_LINES` lines.
    full: bool,
    /// Box total width.
    bw: usize,
    /// Inner text width.
    iw: usize,
}

impl<'a> ToolBlock<'a> {
    fn new(msg: &'a str, idx: usize, full: bool, w: usize) -> Self {
        let bw = w.saturating_sub(2).max(MIN_BLOCK_WIDTH);
        let iw = bw.saturating_sub(4).max(MIN_BLOCK_INNER_WIDTH);
        ToolBlock {
            msg,
            idx,
            full,
            bw,
            iw,
        }
    }

    fn section(&self, label: &str, first: bool) -> Row {
        box_section(label, first, self.bw)
    }

    fn body(&self, spans: Vec<Span<'static>>, soft: bool) -> Row {
        box_body(spans, self.iw, soft)
    }

    /// Lines shown before "show all": none are cut when the full output is shown.
    fn preview_limit(&self) -> Option<usize> {
        (!self.full).then_some(OUTPUT_PREVIEW_LINES)
    }

    /// `… N more lines (click to show all)`.
    fn show_all_row(&self, hidden: usize) -> Row {
        let note = format!("{} {hidden} more lines (click to show all)", text::ELLIPSIS);
        self.body(vec![Span::styled(note, theme::fg(theme::WARNING))], false)
            .hit(Hit::ShowAll {
                msg: self.msg.to_string(),
                part: self.idx,
            })
            .decor()
    }

    /// Pushes `t` as wrapped rows, at most `limit` logical lines; returns how many were cut.
    fn push_text(&self, rows: &mut Vec<Row>, t: &str, style: Style, limit: Option<usize>) -> usize {
        let lines: Vec<&str> = t.split('\n').collect();
        let n = lines.len();
        let shown = limit.map(|l| l.min(n)).unwrap_or(n);
        for l in &lines[..shown] {
            for (i, wl) in text::wrap_hard(&[Span::styled(l.to_string(), style)], self.iw)
                .into_iter()
                .enumerate()
            {
                rows.push(self.body(wl.spans, i > 0));
            }
        }
        n - shown
    }

    fn input_rows(&self, t: &ToolCall<'_>, cx: &Ctx<'_>) -> Vec<Row> {
        let raw_input_only = is_raw_input_only(t.input, t.raw_input);
        if !raw_input_only && is_cross_session_tool(t.name) {
            return self.cross_session_input_rows(t, cx);
        }
        let input_text = if raw_input_only {
            t.raw_input.to_string()
        } else {
            serde_json::to_string_pretty(t.input).expect("a JSON value always serialises")
        };
        let input_text = text::sanitize(&input_text);
        let mut rows = Vec::new();
        let hidden = self.push_text(
            &mut rows,
            input_text.trim_end(),
            theme::fg(theme::INFO),
            self.preview_limit(),
        );
        if hidden > 0 {
            rows.push(self.show_all_row(hidden));
        }
        rows
    }

    fn cross_session_input_rows(&self, t: &ToolCall<'_>, cx: &Ctx<'_>) -> Vec<Row> {
        let resolved = resolve_cross_session_target(t, cx);
        let prefix = "→ ";
        let prefix_w = cells_width(&[Span::raw(prefix)]);
        let who_raw = if resolved.who.is_empty() {
            "(unknown)".to_string()
        } else {
            text::one_line(&resolved.who)
        };
        let avail_who = self.iw.saturating_sub(prefix_w);
        let who_fit = text::truncate(&who_raw, avail_who);
        let who_w = cells_width(&[Span::raw(who_fit.as_str())]);
        let clickable_sid = resolved.session_id.filter(|_| who_w > 0);
        let who_style = if clickable_sid.is_some() {
            theme::bold(theme::INFO).add_modifier(Modifier::UNDERLINED)
        } else {
            theme::fg(theme::INFO)
        };
        let mut spans = vec![
            Span::styled(prefix, theme::fg(theme::INFO)),
            Span::styled(who_fit, who_style),
        ];
        if let Some(det) = &resolved.detail {
            let used = prefix_w + who_w;
            let rem = self.iw.saturating_sub(used);
            if rem > 2 {
                let det_text = format!("  {}", text::one_line(det));
                let det_fit = text::truncate(&det_text, rem);
                if cells_width(&[Span::raw(det_fit.as_str())]) <= rem && !det_fit.trim().is_empty()
                {
                    spans.push(Span::styled(det_fit, theme::muted()));
                }
            }
        }
        let mut header_row = self.body(spans, false);
        if let Some(session_id) = clickable_sid {
            // `box_body` prepends `│ ` (2 cols); `Row::indent` shifts for outer indents.
            let x0 = (2 + prefix_w) as u16;
            let x1 = x0 + who_w as u16;
            header_row = header_row.zone(
                x0,
                x1,
                Hit::OpenSession {
                    session_id,
                    target: resolved.jump_target,
                },
            );
        }
        let mut rows = vec![header_row];
        if matches!(t.name, "create_session" | "resume_session") {
            let push_tag =
                |rows: &mut Vec<Row>, label: &'static str, raw_val: &str, val_style: Style| {
                    let label_w = cells_width(&[Span::raw(label)]);
                    let avail = self.iw.saturating_sub(label_w);
                    let val = text::truncate(&text::one_line(raw_val), avail);
                    rows.push(self.body(
                        vec![
                            Span::styled(label, theme::muted()),
                            Span::styled(val, val_style),
                        ],
                        false,
                    ));
                };
            if let Some(goal_text) = input_trimmed_str(t.input, "goal_text") {
                push_tag(&mut rows, "goal: ", &goal_text, theme::text());
            }
            if let Some(files) = input_str_list(t.input, "goal_files") {
                push_tag(
                    &mut rows,
                    "files: ",
                    &files.join(", "),
                    theme::fg(theme::INFO),
                );
            }
        }
        if let Some(body) = resolved.body {
            let rich_w = self.iw.saturating_sub(2).max(1);
            let mut rich_rows = render_rich_text(&body, rich_w, theme::text());
            let hidden = if let Some(limit) = self.preview_limit()
                && rich_rows.len() > limit
            {
                let h = rich_rows.len() - limit;
                rich_rows.truncate(limit);
                h
            } else {
                0
            };
            for r in rich_rows {
                let line_spans = if cells_width(&r.line.spans) > rich_w {
                    truncate_spans_cells(r.line.spans, rich_w)
                } else {
                    r.line.spans
                };
                let mut spans = vec![Span::styled("┃ ", theme::fg(theme::INFO))];
                spans.extend(line_spans);
                let mut row = self.body(spans, r.soft);
                row.soft_space = r.soft_space;
                row.decor = r.decor;
                row.skip = 4 + r.skip;
                if let Some(e) = r.end {
                    row.end = Some((4 + e).min((2 + self.iw) as u16));
                }
                rows.push(row);
            }
            if hidden > 0 {
                rows.push(self.show_all_row(hidden));
            }
        }
        rows
    }

    fn diff_rows(&self, diff: &str) -> Vec<Row> {
        let (styled, hidden) = styled_diff_lines(diff, self.iw, self.preview_limit());
        let mut rows: Vec<Row> = styled
            .into_iter()
            .map(|(spans, soft)| self.body(spans, soft))
            .collect();
        if hidden > 0 {
            rows.push(self.show_all_row(hidden));
        }
        rows
    }

    /// The output section (or live output while running); empty when there is nothing to show.
    fn output_rows(&self, t: &ToolCall<'_>, out_text: &str) -> Vec<Row> {
        let live_out = t
            .meta
            .and_then(|x| x.get("live_output"))
            .and_then(Value::as_str)
            .map(text::sanitize);
        let (label, out) = match (t.state, &live_out) {
            (ToolState::Running, Some(lo)) => ("output (live)", lo.clone()),
            _ => ("output", out_text.to_string()),
        };
        if out.is_empty() && !t.state.is_final() {
            return Vec::new();
        }
        let mut rows = vec![self.section(label, false)];
        let st = if t.state == ToolState::Error {
            theme::fg(theme::ERROR)
        } else {
            theme::text()
        };
        if out.trim().is_empty() {
            rows.push(
                self.body(vec![Span::styled("(no output)", theme::muted())], false)
                    .decor(),
            );
        } else if t.state == ToolState::Running {
            // Live tail.
            let lines: Vec<&str> = out.trim_end().split('\n').collect();
            let start = lines.len().saturating_sub(LIVE_TAIL_LINES);
            if start > 0 {
                let note = format!("{} {start} earlier lines", text::ELLIPSIS);
                rows.push(
                    self.body(vec![Span::styled(note, theme::muted())], false)
                        .decor(),
                );
            }
            self.push_text(&mut rows, &lines[start..].join("\n"), st, None);
        } else {
            let hidden = self.push_text(&mut rows, out.trim_end(), st, self.preview_limit());
            if hidden > 0 {
                rows.push(self.show_all_row(hidden));
            }
        }
        rows
    }

    /// Extra meta (exit code etc.), excluding big fields.
    fn meta_rows(&self, meta: Option<&Value>) -> Vec<Row> {
        let Some(obj) = meta.and_then(Value::as_object) else {
            return Vec::new();
        };
        let mut bits = Vec::new();
        for (k, v) in obj {
            if matches!(k.as_str(), "diff" | "live_output" | "warnings") {
                continue;
            }
            let vs = match v {
                Value::Null => continue,
                Value::String(s) => text::truncate(&text::one_line(s), META_VALUE_MAX),
                Value::Bool(_) | Value::Number(_) => v.to_string(),
                _ => continue,
            };
            bits.push(format!("{k}: {vs}"));
        }
        if bits.is_empty() {
            return Vec::new();
        }
        let mut rows = vec![self.section("meta", false)];
        let joined = bits.join("  ·  ");
        for (i, wl) in text::wrap_spans(&[Span::styled(joined, theme::muted())], self.iw)
            .into_iter()
            .enumerate()
        {
            rows.push(self.body(wl.spans, i > 0));
        }
        rows
    }

    /// Effective `timeout` and `cwd` for `bash` calls, visible before and after completion.
    fn bash_config_rows(&self, t: &ToolCall<'_>) -> Vec<Row> {
        if t.name != "bash" {
            return Vec::new();
        }
        let mut bits = Vec::new();
        let timeout_label = match t.input.get("timeout").and_then(parse_bash_timeout) {
            Some(0) => Some("no timeout".to_string()),
            Some(n) => Some(format!("timeout {n}s")),
            None if matches!(
                t.state,
                ToolState::AwaitingPermission | ToolState::Delayed | ToolState::Running
            ) =>
            {
                Some(format!("timeout {BASH_DEFAULT_TIMEOUT_SECS}s"))
            }
            None => None,
        };
        if let Some(tl) = timeout_label {
            bits.push(tl);
        }
        if let Some(cwd) = t
            .input
            .get("cwd")
            .and_then(Value::as_str)
            .map(text::sanitize)
            .map(|s| text::one_line(&s))
            .filter(|s| !s.trim().is_empty())
        {
            bits.push(format!("cwd {cwd}"));
        }
        if bits.is_empty() {
            return Vec::new();
        }
        let joined = bits.join("  ·  ");
        text::wrap_spans(&[Span::styled(joined, theme::muted())], self.iw)
            .into_iter()
            .enumerate()
            .map(|(i, wl)| self.body(wl.spans, i > 0))
            .collect()
    }
}

const BASH_DEFAULT_TIMEOUT_SECS: u64 = 120;
const BASH_MAX_TIMEOUT_SECS: u64 = 3600;

fn parse_bash_timeout(v: &Value) -> Option<u64> {
    let n = match v {
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                u
            } else {
                let f = n.as_f64()?;
                if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= u64::MAX as f64 {
                    f as u64
                } else {
                    return None;
                }
            }
        }
        Value::String(s) => s.trim().parse::<u64>().ok()?,
        _ => return None,
    };
    Some(n.min(BASH_MAX_TIMEOUT_SECS))
}

/// Styles and wraps a unified diff into `(spans, is_wrapped_continuation)` rows, optionally
/// capped to `limit` logical lines. Returns `(rows, hidden_line_count)`.
pub(crate) fn styled_diff_lines(
    diff: &str,
    iw: usize,
    limit: Option<usize>,
) -> (Vec<(Vec<Span<'static>>, bool)>, usize) {
    let diff = text::sanitize(diff);
    let lines: Vec<&str> = diff.trim_end().split('\n').collect();
    let shown = limit.map_or(lines.len(), |l| lines.len().min(l));
    let mut rows = Vec::new();
    for l in &lines[..shown] {
        let st = if l.starts_with("+++") || l.starts_with("---") {
            theme::bold(theme::MUTED)
        } else if l.starts_with('+') {
            Style::new().fg(theme::DIFF_ADDED).bg(theme::DIFF_ADDED_BG)
        } else if l.starts_with('-') {
            Style::new()
                .fg(theme::DIFF_REMOVED)
                .bg(theme::DIFF_REMOVED_BG)
        } else if l.starts_with("@@") {
            theme::fg(theme::INFO)
        } else {
            theme::fg(theme::DIFF_CONTEXT)
        };
        for (i, wl) in text::wrap_hard(&[Span::styled(l.to_string(), st)], iw)
            .into_iter()
            .enumerate()
        {
            let lw = text::line_width(&wl);
            let mut spans = wl.spans;
            if st.bg.is_some() {
                spans.push(Span::styled(" ".repeat(iw.saturating_sub(lw)), st));
            }
            rows.push((spans, i > 0));
        }
    }
    (rows, lines.len() - shown)
}

fn session_exists(cx: &Ctx<'_>, sid: &str) -> bool {
    if sid.is_empty() {
        return false;
    }
    if cx.live.iter().any(|s| s.live && s.id == sid) {
        return true;
    }
    if cx.readonly {
        return false;
    }
    cx.history.iter().any(|s| s.id == sid)
        || cx
            .resolved_sessions
            .get(sid)
            .and_then(|v| v.as_deref())
            .is_some_and(|found| !found.is_empty() && found == sid)
        || cx
            .resolved_sessions
            .values()
            .any(|v| v.as_deref() == Some(sid))
}

fn lookup_unique_session_id(cx: &Ctx<'_>, q: &str) -> Option<String> {
    let q = q.trim();
    if q.is_empty() {
        return None;
    }
    if let Some(s) = cx.live.iter().filter(|s| s.live).find(|s| s.id == q) {
        return Some(s.id.clone());
    }
    if !cx.readonly
        && let Some(s) = cx.history.iter().find(|s| s.id == q)
    {
        return Some(s.id.clone());
    }
    let mut live_match: Option<&str> = None;
    for s in cx.live.iter().filter(|s| s.live) {
        if s.name == q {
            match live_match {
                None => live_match = Some(s.id.as_str()),
                Some(prev) if prev == s.id => {}
                Some(_) => return None,
            }
        }
    }
    if let Some(id) = live_match {
        return Some(id.to_string());
    }
    if cx.readonly {
        return None;
    }
    let mut hist_match: Option<&str> = None;
    for s in cx.history {
        if s.name == q {
            match hist_match {
                None => hist_match = Some(s.id.as_str()),
                Some(prev) if prev == s.id => {}
                Some(_) => return None,
            }
        }
    }
    if let Some(id) = hist_match {
        return Some(id.to_string());
    }
    cx.resolved_sessions
        .get(q)
        .and_then(|v| v.as_deref())
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

pub(crate) fn session_label_in(
    live: &[SessionInfo],
    history: &[SessionInfo],
    readonly: bool,
    sid: &str,
) -> Option<String> {
    let history: &[SessionInfo] = if readonly { &[] } else { history };
    live.iter()
        .filter(|s| s.live)
        .chain(history.iter())
        .find(|s| s.id == sid)
        .map(crate::util::session_label)
}

fn session_label_by_id(cx: &Ctx<'_>, sid: &str) -> Option<String> {
    session_label_in(cx.live, cx.history, cx.readonly, sid)
}

fn session_label_by_query(cx: &Ctx<'_>, q: &str) -> Option<String> {
    let sid = lookup_unique_session_id(cx, q)?;
    session_label_by_id(cx, &sid)
}

fn cross_session_summary_label(t: &ToolCall<'_>, cx: &Ctx<'_>) -> Option<String> {
    let extracted = extract_cross_session_tool(t.name, t.input, t.output, t.meta);
    let sid = extracted.meta_sid.or(extracted.out_sid);
    sid.as_deref()
        .and_then(|id| session_label_by_id(cx, id))
        .or_else(|| {
            (t.name != "create_session")
                .then_some(extracted.input_who.as_deref())
                .flatten()
                .and_then(|q| session_label_by_query(cx, q))
        })
        .or_else(|| {
            (t.name != "create_session")
                .then_some(extracted.out_name.as_deref())
                .flatten()
                .and_then(|q| session_label_by_query(cx, q))
        })
        .or(extracted.input_who)
        .or(extracted.out_name)
        .or(sid)
}

pub(crate) fn is_cross_session_tool(name: &str) -> bool {
    matches!(
        name,
        "send_message"
            | "create_session"
            | "resume_session"
            | "read_session"
            | "close_session"
            | "message_status"
    )
}

struct CrossSessionTarget {
    who: String,
    detail: Option<String>,
    session_id: Option<String>,
    jump_target: Option<JumpTarget>,
    body: Option<String>,
}

fn input_trimmed_str(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn input_non_empty_raw(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

fn input_str_list(input: &Value, key: &str) -> Option<Vec<String>> {
    let items: Vec<String> = input
        .get(key)?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    (!items.is_empty()).then_some(items)
}

fn meta_trimmed_str(meta: Option<&Value>, key: &str) -> Option<String> {
    meta.and_then(|m| m.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_after_quoted_name(
    out: &str,
    prefix: &str,
    id_prefix: &str,
) -> Option<(Option<String>, Option<String>)> {
    let idx = out.find(prefix)?;
    let after_prefix = &out[idx + prefix.len()..];
    let marker = format!("\" ({id_prefix}");
    let close_idx = after_prefix.find(&marker)?;
    let name = after_prefix[..close_idx].trim();
    let after_marker = &after_prefix[close_idx + marker.len()..];
    let end_paren = after_marker.find(')')?;
    let sid = after_marker[..end_paren].trim();
    let sid = (!sid.is_empty() && !sid.chars().any(char::is_whitespace)).then(|| sid.to_string());
    let name = (!name.is_empty()).then(|| name.to_string());
    Some((name, sid))
}

fn extract_quoted_session_name(out: &str, prefix: &str) -> Option<String> {
    let idx = out.find(prefix)?;
    let after_prefix = &out[idx + prefix.len()..];
    let end_quote = after_prefix.find('"')?;
    let name = after_prefix[..end_quote].trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn extract_message_status_output(out: &str) -> Option<(Option<String>, Option<String>)> {
    let rest = out.trim_start().strip_prefix("Message ")?;
    let to_idx = rest.find(" to \"")?;
    let msg_id = rest[..to_idx].trim();
    let after_to = &rest[to_idx + " to \"".len()..];
    let end_quote = after_to.find("\":")?;
    let name = after_to[..end_quote].trim();
    Some((
        (!name.is_empty()).then(|| name.to_string()),
        (!msg_id.is_empty() && !msg_id.chars().any(char::is_whitespace))
            .then(|| msg_id.to_string()),
    ))
}

fn extract_output_message_id(out: &str) -> Option<String> {
    for needle in ["Message id ", "message id "] {
        if let Some(idx) = out.find(needle) {
            let rest = out[idx + needle.len()..].trim_start();
            let id: String = rest
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '.' | ')' | ',' | ';'))
                .collect();
            if !id.is_empty() {
                return Some(id);
            }
        }
    }
    None
}

fn extract_output_session(tool_name: &str, out: &str) -> (Option<String>, Option<String>) {
    match tool_name {
        "send_message" => extract_after_quoted_name(out, "Delivered to \"", "").unwrap_or_default(),
        "create_session" => {
            extract_after_quoted_name(out, "Created session \"", "id ").unwrap_or_default()
        }
        "resume_session" => extract_after_quoted_name(out, "Resumed session \"", "id ")
            .or_else(|| extract_after_quoted_name(out, "Session \"", "id "))
            .unwrap_or_default(),
        "close_session" => {
            extract_after_quoted_name(out, "Closed session \"", "").unwrap_or_default()
        }
        "read_session" => (extract_quoted_session_name(out, "Session \""), None),
        "message_status" => (
            extract_message_status_output(out).and_then(|(name, _)| name),
            None,
        ),
        _ => (None, None),
    }
}

fn is_raw_input_only(input: &Value, raw_input: &str) -> bool {
    input.is_null()
        || (input.as_object().is_some_and(|o| o.is_empty())
            && !raw_input.trim().is_empty()
            && raw_input.trim() != "{}")
}

struct CrossSessionToolExtracted {
    meta_sid: Option<String>,
    out_sid: Option<String>,
    input_who: Option<String>,
    out_name: Option<String>,
    detail: Option<String>,
    body: Option<String>,
    jump_target: Option<JumpTarget>,
}

fn extract_cross_session_tool(
    name: &str,
    input: &Value,
    output: Option<&str>,
    meta: Option<&Value>,
) -> CrossSessionToolExtracted {
    let (out_name, out_sid) = output
        .map(|o| extract_output_session(name, o))
        .unwrap_or((None, None));
    let meta_sid = meta_trimmed_str(meta, "session_id");
    let meta_msg_id = meta_trimmed_str(meta, "message_id");
    let out_msg_id = output.and_then(extract_output_message_id);

    let (input_who, detail, body, jump_target) = match name {
        "send_message" => {
            let who = input_trimmed_str(input, "to");
            let body = input_non_empty_raw(input, "message");
            let msg_id = meta_msg_id.or(out_msg_id);
            (who, None, body, msg_id.map(JumpTarget::MessageId))
        }
        "create_session" => {
            let who = input_trimmed_str(input, "name");
            let agent = input_trimmed_str(input, "agent").map(|a| format!("({a})"));
            let body = input_non_empty_raw(input, "prompt");
            let msg_id = meta_msg_id.or(out_msg_id);
            let jump = Some(msg_id.map_or(JumpTarget::Seq(0), JumpTarget::MessageId));
            (who, agent, body, jump)
        }
        "resume_session" => {
            let who = input_trimmed_str(input, "session");
            let body = input_non_empty_raw(input, "prompt");
            let msg_id = meta_msg_id.or(out_msg_id);
            (who, None, body, msg_id.map(JumpTarget::MessageId))
        }
        "read_session" => {
            let who = input_trimmed_str(input, "session");
            let page = input
                .get("page")
                .and_then(Value::as_u64)
                .map(|p| format!("page {p}"));
            (who, page, None, None)
        }
        "close_session" => {
            let who = input_trimmed_str(input, "session");
            (who, None, None, None)
        }
        "message_status" => {
            let input_msg_id = input_trimmed_str(input, "message_id");
            let out_status_msg_id = output
                .and_then(extract_message_status_output)
                .and_then(|(_, mid)| mid);
            let msg_id = meta_msg_id.or(input_msg_id).or(out_status_msg_id);
            (
                None,
                msg_id.clone(),
                None,
                msg_id.map(JumpTarget::MessageId),
            )
        }
        _ => (None, None, None, None),
    };

    CrossSessionToolExtracted {
        meta_sid,
        out_sid,
        input_who,
        out_name,
        detail,
        body,
        jump_target,
    }
}

pub(crate) fn message_session_queries(m: &Message) -> Vec<String> {
    let mut queries = Vec::new();
    let mut push_unique = |q: String| {
        let trimmed = q.trim();
        if !trimmed.is_empty() && !queries.iter().any(|x| x == trimmed) {
            queries.push(trimmed.to_string());
        }
    };
    match m.role {
        Role::User => match &m.source {
            MessageSource::Peer { from_id, .. } | MessageSource::Spawn { from_id, .. } => {
                push_unique(from_id.clone());
            }
            _ => {}
        },
        Role::Assistant => {
            for p in &m.parts {
                let Part::Tool {
                    name,
                    input,
                    raw_input,
                    output,
                    meta,
                    ..
                } = p
                else {
                    continue;
                };
                if is_raw_input_only(input, raw_input) || !is_cross_session_tool(name) {
                    continue;
                }
                let extracted =
                    extract_cross_session_tool(name, input, output.as_deref(), meta.as_ref());
                if let Some(sid) = extracted.meta_sid.or(extracted.out_sid) {
                    push_unique(sid);
                } else if name != "create_session" {
                    if let Some(who) = extracted.input_who {
                        push_unique(who);
                    }
                    if let Some(out_name) = extracted.out_name {
                        push_unique(out_name);
                    }
                }
            }
        }
    }
    queries
}

fn resolve_cross_session_target(t: &ToolCall<'_>, cx: &Ctx<'_>) -> CrossSessionTarget {
    let CrossSessionToolExtracted {
        meta_sid,
        out_sid,
        input_who,
        out_name,
        detail,
        body,
        jump_target,
    } = extract_cross_session_tool(t.name, t.input, t.output, t.meta);
    let session_id = meta_sid.or(out_sid).or_else(|| {
        if t.name == "create_session" {
            return None;
        }
        input_who
            .as_deref()
            .and_then(|q| lookup_unique_session_id(cx, q))
            .or_else(|| {
                out_name
                    .as_deref()
                    .and_then(|q| lookup_unique_session_id(cx, q))
            })
    });

    let clickable = session_id
        .as_deref()
        .is_some_and(|sid| session_exists(cx, sid));

    let (who, detail) = if t.name == "message_status" {
        let resolved_who = session_id
            .as_deref()
            .and_then(|sid| session_label_by_id(cx, sid))
            .or_else(|| {
                out_name
                    .as_deref()
                    .and_then(|q| session_label_by_query(cx, q))
            })
            .or(out_name)
            .or_else(|| session_id.clone());
        match resolved_who {
            Some(w) => (w, detail),
            None => (detail.unwrap_or_default(), None),
        }
    } else {
        let w = session_id
            .as_deref()
            .and_then(|sid| session_label_by_id(cx, sid))
            .or(input_who)
            .or(out_name)
            .or_else(|| session_id.clone())
            .unwrap_or_default();
        (w, detail)
    };

    CrossSessionTarget {
        who,
        detail,
        session_id: clickable.then_some(session_id).flatten(),
        jump_target: clickable.then_some(jump_target).flatten(),
        body,
    }
}

fn truncate_spans_cells(spans: Vec<Span<'static>>, max: usize) -> Vec<Span<'static>> {
    use unicode_segmentation::UnicodeSegmentation;
    if cells_width(&spans) <= max {
        return spans;
    }
    let mut out = Vec::new();
    let mut used = 0usize;
    for s in spans {
        let sw = cells_width(std::slice::from_ref(&s));
        if used + sw <= max {
            used += sw;
            out.push(s);
        } else {
            let avail = max.saturating_sub(used);
            let mut buf = String::new();
            let mut w = 0usize;
            for g in s.content.graphemes(true) {
                let gw = text::gwidth(g);
                if w + gw > avail {
                    break;
                }
                w += gw;
                buf.push_str(g);
            }
            if !buf.is_empty() {
                out.push(Span::styled(buf, s.style));
            }
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_proto::ModelRef;

    fn info(provider: &str, id: &str, name: &str) -> ModelInfo {
        ModelInfo {
            provider: provider.into(),
            provider_name: provider.into(),
            id: id.into(),
            name: name.into(),
            context: 128_000,
            output: 0,
            images: true,
            reasoning: true,
            variants: vec![],
        }
    }

    #[test]
    fn model_name_formats_provider_prefix() {
        let models = vec![
            info("dgn", "claude-opus-5.5", "Claude Opus 5.5"),
            info("", "local-m", "Local Model"),
        ];
        assert_eq!(
            model_name(
                &models,
                &ModelRef {
                    provider: "dgn".into(),
                    model: "claude-opus-5.5".into(),
                    variant: None,
                }
            ),
            "dgn/Claude Opus 5.5"
        );
        assert_eq!(
            model_name(
                &models,
                &ModelRef {
                    provider: "openrouter".into(),
                    model: "anthropic/claude-sonnet-4".into(),
                    variant: None,
                }
            ),
            "openrouter/anthropic/claude-sonnet-4"
        );
        assert_eq!(
            model_name(
                &models,
                &ModelRef {
                    provider: String::new(),
                    model: "local-m".into(),
                    variant: None,
                }
            ),
            "Local Model"
        );
        assert_eq!(
            model_name(
                &models,
                &ModelRef {
                    provider: String::new(),
                    model: "raw-local".into(),
                    variant: None,
                }
            ),
            "raw-local"
        );
        assert_eq!(
            model_name(
                &models,
                &ModelRef {
                    provider: "dgn".into(),
                    model: String::new(),
                    variant: None,
                }
            ),
            ""
        );
    }

    #[test]
    fn parse_goal_injection_reads_text_files_and_metadata() {
        let raw = concat!(
            "<session_goal>\n<text>\nKeep **parser** pure and test `edge & cases`.\n</text>\n",
            "<file path=\"/repo/docs/a &amp; &quot;b&quot;.md\">\n# Heading\n\n- item 1\n- item 2\n</file>\n",
            "<file path=\"/repo/big.log\" omitted=\"too_large\" bytes=\"131072\">\nFile is too large to inline.\n</file>\n",
            "<file path=\"/repo/pic.png\" type=\"image\" mime=\"image/png\" bytes=\"4096\">\nAttached as image #1 below.\n</file>\n",
            "</session_goal>",
        );
        let parsed = parse_goal_injection(raw);
        assert_eq!(parsed.text, "Keep **parser** pure and test `edge & cases`.");
        assert_eq!(parsed.files.len(), 3);

        let md = &parsed.files[0];
        assert_eq!(md.path, "/repo/docs/a & \"b\".md");
        assert_eq!(md.omitted.as_deref(), None);
        assert_eq!(md.bytes, None);
        assert_eq!(md.body, "# Heading\n\n- item 1\n- item 2");

        let log = &parsed.files[1];
        assert_eq!(log.path, "/repo/big.log");
        assert_eq!(log.omitted.as_deref(), Some("too_large"));
        assert_eq!(log.bytes, Some(131072));
        assert_eq!(log.body, "File is too large to inline.");

        let png = &parsed.files[2];
        assert_eq!(png.path, "/repo/pic.png");
        assert_eq!(png.omitted.as_deref(), None);
        assert_eq!(png.bytes, Some(4096));
        assert_eq!(png.body, "Attached as image #1 below.");
    }

    #[test]
    fn parse_goal_injection_does_not_double_unescape() {
        let raw = "<session_goal>\n<file path=\"/tmp/&amp;lt;tag&amp;gt;.md\">\nbody\n</file>\n</session_goal>";
        let parsed = parse_goal_injection(raw);
        assert_eq!(parsed.text, "");
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].path, "/tmp/&lt;tag&gt;.md");
    }

    #[test]
    fn parse_goal_injection_shorthand_and_plain_fallback() {
        let shorthand = parse_goal_injection("<session_goal>next</session_goal>");
        assert_eq!(shorthand.text, "next");
        assert!(shorthand.files.is_empty());

        let plain = parse_goal_injection("Plain **goal** text");
        assert_eq!(plain.text, "Plain **goal** text");
        assert!(plain.files.is_empty());
    }

    #[test]
    fn parse_goal_injection_rejects_non_numeric_bytes() {
        let section = |attrs: &str| {
            let raw = format!("<session_goal>\n<file {attrs}>\nbody\n</file>\n</session_goal>");
            let mut files = parse_goal_injection(&raw).files;
            assert_eq!(files.len(), 1, "{attrs}");
            files.remove(0)
        };
        assert_eq!(section("path=\"a\" bytes=\"+12\"").bytes, None);
        assert_eq!(section("path=\"a\" bytes=\"12kb\"").bytes, None);
        assert_eq!(section("path=\"a\" bytes=\"70000\"").bytes, Some(70000));
        assert_eq!(section("path=\"a\" omitted=\"\"").omitted, None);
    }

    #[test]
    fn parse_goal_injection_skips_non_file_tags() {
        let raw = concat!(
            "<session_goal>\n",
            "<filex path=\"x\">skip</filex>\n",
            "<file path=\"a.md\">\nbody\n</file>\n",
            "</session_goal>",
        );
        let parsed = parse_goal_injection(raw);
        assert_eq!(parsed.text, "");
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].path, "a.md");
        assert_eq!(parsed.files[0].body, "body");
    }

    #[test]
    fn goal_file_part_is_distinct_from_card_and_zero() {
        let first = goal_file_part(0);
        assert_eq!(first, usize::MAX - 1);
        assert_ne!(first, GOAL_CARD_PART);
        assert_ne!(first, 0);
        assert_eq!(goal_file_part(1), usize::MAX - 2);
    }

    #[test]
    fn fmt_bytes_matches_web_format() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(70000), "68.4 KB");
        assert_eq!(fmt_bytes(131072), "128.0 KB");
        assert_eq!(fmt_bytes(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn goal_omitted_label_maps_known_reasons() {
        assert_eq!(goal_omitted_label("too_large"), "too large");
        assert_eq!(goal_omitted_label("budget_exceeded"), "budget exceeded");
        assert_eq!(goal_omitted_label("unreadable"), "unreadable");
        assert_eq!(goal_omitted_label("something_else"), "omitted");
    }

    #[test]
    fn bubble_wrap_filled_fills_missing_backgrounds() {
        let bubble = Bubble {
            bar: Span::raw("┃"),
            bg: theme::PANEL,
            w: 20,
        };
        let row = Row::new(Line::from(vec![
            Span::raw("plain"),
            Span::styled("badge", Style::new().bg(theme::ACCENT)),
        ]));
        let wrapped = bubble.wrap_filled(row);
        let backgrounds: Vec<Option<Color>> =
            wrapped.line.spans.iter().map(|s| s.style.bg).collect();
        assert_eq!(
            backgrounds,
            vec![
                None,
                Some(theme::PANEL),
                Some(theme::PANEL),
                Some(theme::ACCENT),
                Some(theme::PANEL),
            ]
        );
    }
}
