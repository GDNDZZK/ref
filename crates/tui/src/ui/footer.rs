//! Status line under the prompt and the prompt metadata row.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::message::compose;
use super::theme;
use crate::state::SessionView;
use crate::text;

/// From this share of the context window used, the usage text switches from muted to normal.
const CONTEXT_WARM_PCT: u64 = 60;

pub struct StatusCtx<'a> {
    pub view: Option<&'a SessionView>,
    pub cwd: &'a str,
    pub tick: u64,
    /// Transient hint replacing the middle section (e.g. "esc again to interrupt").
    pub hint: Option<(String, Color)>,
    pub leader: bool,
    pub shell_mode: bool,
    pub connected: bool,
    pub refused: bool,
    pub watch_mode: bool,
    pub watch_count: usize,
    /// Split view: a tile is focused.
    pub watch_focused: bool,
    pub page: Option<(usize, usize)>,
    /// Split view direct-parent filter pill: `(label, active)`.
    pub watch_filter_pill: Option<(String, bool)>,
    /// Bottom-most visible message 1-based index and total messages: `(cur, total)`.
    pub message_pos: Option<(u64, u64)>,
    /// Subtle compact update indicator (e.g. `↑ v0.2.7` or `↓ updating`).
    pub update_hint: Option<String>,
    pub readonly: bool,
    pub zoomed: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusRects {
    pub filter_pill_rect: Option<Rect>,
    pub jump_rect: Option<Rect>,
    pub update_rect: Option<Rect>,
}
fn status_label(v: &SessionView, tick: u64, now: i64) -> (String, Color) {
    use ref_proto::SessionStatus::*;
    let el = v.busy_ms(now).map(text::fmt_elapsed).unwrap_or_default();
    match &v.info.status {
        Idle => (String::new(), theme::MUTED),
        Busy => (
            format!("{} working {el}", theme::spinner(tick)),
            theme::PRIMARY,
        ),
        Running => (
            format!("{} running tools {el}", theme::spinner(tick)),
            theme::PRIMARY,
        ),
        WaitingPermission => ("△ waiting for permission".into(), theme::WARNING),
        WaitingQuestion => ("? waiting for your answer".into(), theme::WARNING),
        Retrying {
            next_at, attempt, ..
        } => {
            let s = text::ceil_secs(next_at - now);
            (
                format!("{} retrying in {s}s (#{attempt})", theme::spinner(tick)),
                theme::WARNING,
            )
        }
        Compacting => (
            format!("{} compacting", theme::spinner(tick)),
            theme::ACCENT,
        ),
    }
}

pub fn context_spans(v: &SessionView) -> Vec<Span<'static>> {
    let c = v.info.context;
    if c.max == 0 && c.used == 0 {
        return Vec::new();
    }
    let pct = (c.used * 100).checked_div(c.max).unwrap_or(0);
    let color = if c.auto > 0 && c.used >= c.auto {
        theme::ERROR
    } else if c.recommend > 0 && c.used >= c.recommend {
        theme::WARNING
    } else if pct >= CONTEXT_WARM_PCT {
        theme::TEXT
    } else {
        theme::MUTED
    };
    let max = if c.max > 0 {
        format!("/{}", text::fmt_tokens(c.max))
    } else {
        String::new()
    };
    vec![Span::styled(
        format!("{}{max} ({pct}%)", text::fmt_tokens(c.used)),
        theme::fg(color),
    )]
}

pub fn draw_status(buf: &mut Buffer, area: Rect, cx: &StatusCtx<'_>) -> StatusRects {
    if area.height == 0 || area.width == 0 {
        return StatusRects::default();
    }
    let mut left: Vec<Span<'static>> = vec![Span::raw(" ")];
    let mut pill_candidate: Option<(u16, u16)> = None;
    let mut label_span_idx: Option<usize> = None;
    if !cx.connected {
        let label = if cx.refused {
            "● disconnected"
        } else {
            "● disconnected — reconnecting…"
        };
        left.push(Span::styled(label, theme::fg(theme::ERROR)));
    } else if cx.readonly {
        left.push(Span::styled(
            " [Observer] ",
            Style::new()
                .fg(theme::PANEL)
                .bg(theme::INFO)
                .add_modifier(Modifier::BOLD),
        ));
        if cx.zoomed {
            left.push(Span::styled(" Read-only", theme::muted()));
            if !cx.cwd.is_empty() {
                left.push(Span::styled(
                    format!(" · {}", text::tilde(cx.cwd)),
                    theme::muted(),
                ));
            }
            if let Some(v) = cx.view {
                left.push(Span::styled("  ", theme::muted()));
                label_span_idx = Some(left.len());
                left.push(Span::styled(
                    crate::util::session_label(&v.info),
                    theme::text(),
                ));
                let now = ref_proto::now_ms();
                let (s, c) = status_label(v, cx.tick, now);
                if !s.is_empty() {
                    left.push(Span::styled(format!("  {s}"), theme::fg(c)));
                }
            }
        } else {
            left.push(Span::styled(
                format!(" · Read-only · {}", cx.watch_count),
                theme::muted(),
            ));
            if let Some((p, n)) = cx.page
                && n > 1
            {
                left.push(Span::styled(
                    format!(" · page {}/{n}", p + 1),
                    theme::muted(),
                ));
            }
            if let Some((label, active)) = &cx.watch_filter_pill {
                left.push(Span::raw("  "));
                let x = area.x + text::spans_width(&left) as u16;
                let w = text::width(label) as u16;
                let st = if *active {
                    Style::new()
                        .fg(theme::PANEL)
                        .bg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(theme::MUTED).bg(theme::ELEMENT)
                };
                left.push(Span::styled(label.clone(), st));
                if w > 0 {
                    pill_candidate = Some((x, w));
                }
            }
        }
    } else if cx.watch_mode {
        left.push(Span::styled(
            "◫ background sessions",
            theme::bold(theme::PRIMARY),
        ));
        left.push(Span::styled(
            format!(" · {}", cx.watch_count),
            theme::muted(),
        ));
        if let Some((p, n)) = cx.page
            && n > 1
        {
            left.push(Span::styled(
                format!(" · page {}/{n}", p + 1),
                theme::muted(),
            ));
        }
        if let Some((label, active)) = &cx.watch_filter_pill {
            left.push(Span::raw("  "));
            let x = area.x + text::spans_width(&left) as u16;
            let w = text::width(label) as u16;
            let st = if *active {
                Style::new()
                    .fg(theme::PANEL)
                    .bg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(theme::MUTED).bg(theme::ELEMENT)
            };
            left.push(Span::styled(label.clone(), st));
            if w > 0 {
                pill_candidate = Some((x, w));
            }
        }
    } else {
        left.push(Span::styled(text::tilde(cx.cwd), theme::muted()));
        if let Some(v) = cx.view {
            left.push(Span::styled("  ", theme::muted()));
            label_span_idx = Some(left.len());
            left.push(Span::styled(
                crate::util::session_label(&v.info),
                theme::text(),
            ));
            let now = ref_proto::now_ms();
            let (s, c) = status_label(v, cx.tick, now);
            if !s.is_empty() {
                left.push(Span::styled(format!("  {s}"), theme::fg(c)));
            }
        }
    }
    // Hint section.
    if cx.leader {
        left.push(Span::styled("   ctrl+x ", theme::bold(theme::PRIMARY)));
        left.push(Span::styled(
            if cx.readonly {
                "t thinking · d details · q quit"
            } else {
                "n new · l sessions · k close · m models · a agents · w watch · h help"
            },
            theme::muted(),
        ));
    } else if let Some((h, c)) = &cx.hint {
        left.push(Span::styled(
            format!("   {h}"),
            theme::fg(*c).add_modifier(Modifier::BOLD),
        ));
    } else if cx.readonly {
        let hint_text = if cx.zoomed {
            "   ↑↓/pgup/pgdn scroll · esc grid · q quit"
        } else if cx.watch_count > 0 && !cx.watch_focused {
            "   arrows/tab focus · f filter · wheel/pgup scroll · q quit"
        } else if cx.watch_count > 0 {
            "   enter/z zoom · pgup/pgdn scroll · esc unfocus · q quit"
        } else {
            "   q quit"
        };
        left.push(Span::styled(hint_text, theme::fg(theme::DIM)));
    } else if cx.shell_mode {
        left.push(Span::styled("   esc exit shell mode", theme::muted()));
    } else if cx.watch_mode && cx.watch_count > 0 && !cx.watch_focused {
        left.push(Span::styled(
            "   click or tab to focus · f filter · wheel scrolls",
            theme::fg(theme::DIM),
        ));
    } else if cx.watch_mode && cx.watch_count > 0 {
        left.push(Span::styled(
            "   enter send · pgup/pgdn scroll · esc unfocus · esc esc abort · ctrl+o zoom",
            theme::fg(theme::DIM),
        ));
    } else if cx.view.is_some_and(|v| v.is_busy()) {
        left.push(Span::styled("   esc ", theme::text()));
        left.push(Span::styled("interrupt", theme::muted()));
    }
    let mut right: Vec<Span<'static>> = Vec::new();
    let mut jump_width: Option<u16> = None;
    if !cx.watch_mode || cx.zoomed {
        if let Some((cur, total)) = cx.message_pos
            && total > 0
        {
            let label = format!("{cur}/{total}");
            let w = text::width(&label) as u16;
            if w > 0 {
                if !cx.readonly {
                    jump_width = Some(w);
                }
                right.push(Span::styled(label, theme::muted()));
                right.push(Span::raw("  "));
            }
        }
        if let Some(v) = cx.view {
            let ctx = context_spans(v);
            if !ctx.is_empty() {
                right.extend(ctx);
                right.push(Span::raw("  "));
            }
        }
    }
    let mut update_offset: Option<(usize, u16)> = None;
    if !cx.readonly {
        if let Some(hint) = &cx.update_hint {
            let off = text::spans_width(&right);
            let w = text::width(hint) as u16;
            if w > 0 {
                update_offset = Some((off, w));
            }
            right.push(Span::styled(hint.clone(), theme::fg(theme::PRIMARY)));
            right.push(Span::raw("  "));
        }
        right.push(Span::styled("ctrl+p ", theme::text()));
        right.push(Span::styled("commands ", theme::muted()));
    } else {
        right.push(Span::styled("q ", theme::text()));
        right.push(Span::styled("quit ", theme::muted()));
    }
    let rw_usize = text::spans_width(&right);
    if let Some(idx) = label_span_idx {
        const FOOTER_MIN_GAP: usize = 2;
        const MIN_FOOTER_LABEL_COLS: usize = 6;
        let avail_left = (area.width as usize).saturating_sub(rw_usize + FOOTER_MIN_GAP);
        let left_w = text::spans_width(&left);
        if left_w > avail_left {
            let overflow = left_w - avail_left;
            let label_w = text::width(&left[idx].content);
            let min_keep = MIN_FOOTER_LABEL_COLS.min(label_w);
            let max_label = label_w.saturating_sub(overflow).max(min_keep);
            if max_label < label_w {
                left[idx] =
                    Span::styled(text::truncate(&left[idx].content, max_label), theme::text());
            }
        }
    }
    let rw = rw_usize as u16;
    let (line, rx) = compose(left, right, area.width as usize);
    buf.set_line(area.x, area.y, &line, area.width);
    let filter_pill_rect = pill_candidate.and_then(|(x, w)| {
        let right_edge = area.x + area.width.saturating_sub(rw.saturating_add(1));
        (x.saturating_add(w) <= right_edge).then_some(Rect::new(x, area.y, w, 1))
    });
    let jump_rect = jump_width.and_then(|w| {
        (rw > 0 && rw <= area.width).then_some(Rect::new(area.x + rx as u16, area.y, w, 1))
    });
    let update_rect = update_offset.and_then(|(off, w)| {
        if w == 0 || rw == 0 || rw > area.width {
            return None;
        }
        let x = area.x.checked_add(u16::try_from(rx + off).ok()?)?;
        let end = x.checked_add(w)?;
        (end <= area.x.saturating_add(area.width)).then_some(Rect::new(x, area.y, w, 1))
    });
    StatusRects {
        filter_pill_rect,
        jump_rect,
        update_rect,
    }
}

/// Prompt metadata row: `Agent · Model provider · variant`.
pub fn meta_line(
    agent: &str,
    agent_color: Color,
    model: &str,
    provider: &str,
    variant: Option<&str>,
    shell: bool,
    w: usize,
) -> Line<'static> {
    let bg = theme::PANEL;
    if shell {
        return Line::from(vec![Span::styled(
            "Shell",
            Style::new()
                .fg(theme::WARNING)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        )]);
    }
    let mut spans = vec![Span::styled(
        titlecase(agent),
        Style::new()
            .fg(agent_color)
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    )];
    if !model.is_empty() {
        spans.push(Span::styled(
            text::SEPARATOR,
            Style::new().fg(theme::MUTED).bg(bg),
        ));
        spans.push(Span::styled(
            model.to_string(),
            Style::new().fg(theme::TEXT).bg(bg),
        ));
        if !provider.is_empty() {
            spans.push(Span::styled(
                format!(" {provider}"),
                Style::new().fg(theme::MUTED).bg(bg),
            ));
        }
    }
    if let Some(v) = variant {
        spans.push(Span::styled(
            text::SEPARATOR,
            Style::new().fg(theme::MUTED).bg(bg),
        ));
        spans.push(Span::styled(
            v.to_string(),
            Style::new()
                .fg(theme::WARNING)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    Line::from(super::message::truncate_spans(spans, w))
}

fn titlecase(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}
