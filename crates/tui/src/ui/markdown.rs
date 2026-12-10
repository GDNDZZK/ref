//! Markdown → styled, wrapped rows (pulldown-cmark + syntect for code blocks).

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use std::borrow::Cow;

use super::{Row, highlight, math, theme};
use crate::text::{self, width};

/// Narrowest width anything is rendered at.
const MIN_WIDTH: usize = 4;
/// Prefix of a quoted line and its width in columns.
const QUOTE_PREFIX: &str = "│ ";
const QUOTE_PREFIX_WIDTH: usize = 2;
/// Table columns are not shrunk below this width.
const MIN_COLUMN_WIDTH: usize = 2;
/// List bullets by nesting depth; deeper levels reuse the last one.
const BULLETS: [&str; 3] = ["• ", "◦ ", "▪ "];

#[derive(Clone)]
enum Container {
    Quote,
    Item { marker: String, used: bool },
}

struct Table {
    aligns: Vec<pulldown_cmark::Alignment>,
    rows: Vec<Vec<Vec<Span<'static>>>>,
    head_rows: usize,
    cur_row: Vec<Vec<Span<'static>>>,
}

struct MarkdownRenderer {
    width: usize,
    base: Style,
    rows: Vec<Row>,
    /// Logical lines of the current inline run.
    inline: Vec<Vec<Span<'static>>>,
    styles: Vec<Style>,
    containers: Vec<Container>,
    lists: Vec<Option<u64>>,
    suppress_blank: bool,
    code: Option<(String, String)>,
    heading: Option<HeadingLevel>,
    link: Vec<String>,
    table: Option<Table>,
}

/// Renders markdown into rows of at most `width` columns using `base` as the text style.
pub fn render(src: &str, width: usize, base: Style) -> Vec<Row> {
    let width = width.max(MIN_WIDTH);
    let src = text::sanitize(src);
    let src = preprocess_math_delimiters(&src);
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_MATH);
    let mut r = MarkdownRenderer {
        width,
        base,
        rows: Vec::new(),
        inline: Vec::new(),
        styles: vec![base],
        containers: Vec::new(),
        lists: Vec::new(),
        suppress_blank: false,
        code: None,
        heading: None,
        link: Vec::new(),
        table: None,
    };
    for ev in Parser::new_ext(&src, opts) {
        r.event(ev);
    }
    r.flush();
    if let Some((lang, code)) = r.code.take() {
        r.code_block(&lang, &code);
    }
    let is_trailing_blank = |rows: &[Row]| {
        rows.last()
            .is_some_and(|x| text::line_width(&x.line) == 0 && x.hits.is_empty())
    };
    while is_trailing_blank(&r.rows) && r.rows.len() > 1 {
        r.rows.pop();
    }
    r.rows
}

impl MarkdownRenderer {
    fn style(&self) -> Style {
        *self.styles.last().unwrap_or(&self.base)
    }

    fn push_style(&mut self, f: impl FnOnce(Style) -> Style) {
        let s = f(self.style());
        self.styles.push(s);
    }

    fn pop_style(&mut self) {
        if self.styles.len() > 1 {
            self.styles.pop();
        }
    }

    fn push_text(&mut self, t: &str, style: Style) {
        if let Some(tb) = self.table.as_mut() {
            if tb.cur_row.is_empty() {
                tb.cur_row.push(Vec::new());
            }
            if let Some(cell) = tb.cur_row.last_mut() {
                cell.push(Span::styled(t.replace('\n', " "), style));
            }
            return;
        }
        if self.inline.is_empty() {
            self.inline.push(Vec::new());
        }
        let mut first = true;
        for piece in t.split('\n') {
            if !first {
                self.inline.push(Vec::new());
            }
            first = false;
            if !piece.is_empty()
                && let Some(l) = self.inline.last_mut()
            {
                l.push(Span::styled(piece.to_string(), style));
            }
        }
    }

    /// Prefix spans for the next row; `first` = first row of a block (list marker shown).
    fn prefix(&mut self, first: bool) -> Vec<Span<'static>> {
        let mut out = Vec::new();
        for container in &mut self.containers {
            match container {
                Container::Quote => {
                    out.push(Span::styled(QUOTE_PREFIX, theme::fg(theme::MD_QUOTE)))
                }
                Container::Item { marker, used } => {
                    let w = width(marker);
                    if first && !*used {
                        *used = true;
                        let st = if marker.trim_end().ends_with('.') {
                            theme::fg(theme::MD_ENUM)
                        } else {
                            theme::fg(theme::MD_LIST)
                        };
                        out.push(Span::styled(marker.clone(), st));
                    } else {
                        out.push(Span::raw(" ".repeat(w)));
                    }
                }
            }
        }
        out
    }

    fn prefix_width(&self) -> usize {
        self.containers
            .iter()
            .map(|c| match c {
                Container::Quote => QUOTE_PREFIX_WIDTH,
                Container::Item { marker, .. } => width(marker),
            })
            .sum()
    }

    fn quote_only_prefix(&self) -> Vec<Span<'static>> {
        self.containers
            .iter()
            .map(|c| match c {
                Container::Quote => Span::styled(QUOTE_PREFIX, theme::fg(theme::MD_QUOTE)),
                Container::Item { marker, .. } => Span::raw(" ".repeat(width(marker))),
            })
            .collect()
    }

    fn block_start(&mut self) {
        self.flush();
        if self.suppress_blank {
            self.suppress_blank = false;
            return;
        }
        if !self.rows.is_empty() {
            let p = self.quote_only_prefix();
            let mut row = Row::new(Line::from(p));
            if self
                .containers
                .iter()
                .any(|c| matches!(c, Container::Quote))
            {
                row = row.skip(self.prefix_width() as u16);
            }
            self.rows.push(row);
        }
    }

    fn emit_wrapped(&mut self, lines: Vec<Vec<Span<'static>>>, hard: bool) {
        let avail = self.width.saturating_sub(self.prefix_width()).max(1);
        for logical in lines {
            let wrapped: Vec<(Line<'static>, bool)> = if hard {
                text::wrap_hard(&logical, avail)
                    .into_iter()
                    .map(|l| (l, false))
                    .collect()
            } else {
                text::wrap_spans_flags(&logical, avail)
            };
            for (i, (l, sp)) in wrapped.into_iter().enumerate() {
                let first = i == 0;
                let p = self.prefix(true);
                let pw: usize = text::spans_width(&p);
                let mut spans = p;
                spans.extend(l.spans);
                let mut row = Row::new(Line::from(spans)).soft_sp(!first, sp);
                if !first {
                    row = row.skip(pw as u16);
                }
                self.rows.push(row);
            }
        }
    }

    fn flush(&mut self) {
        if self.inline.is_empty() {
            return;
        }
        let mut lines = std::mem::take(&mut self.inline);
        // Drop a trailing empty logical line produced by a final newline.
        while lines.len() > 1 && lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        self.emit_wrapped(lines, false);
    }

    fn event(&mut self, ev: Event<'_>) {
        if let Some((_, code)) = self.code.as_mut() {
            match ev {
                Event::Text(t) => {
                    code.push_str(&t);
                    return;
                }
                Event::End(TagEnd::CodeBlock) => {
                    if let Some((lang, code)) = self.code.take() {
                        self.code_block(&lang, &code);
                    }
                    return;
                }
                _ => return,
            }
        }
        match ev {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => {
                let st = self.style();
                self.push_text(&t, st);
            }
            Event::Code(t) => {
                let st = Style::new().fg(theme::MD_CODE);
                self.push_text(&t, st);
            }
            Event::InlineMath(t) => {
                let rendered = math::render_inline(&t);
                let st = self.style().fg(theme::INFO);
                self.push_text(&rendered, st);
            }
            Event::DisplayMath(t) => {
                self.display_math(&t);
            }
            Event::Html(t) | Event::InlineHtml(t) => {
                let st = theme::muted();
                self.push_text(t.trim_end_matches('\n'), st);
                let ends_block = t.ends_with('\n');
                if ends_block {
                    self.flush();
                }
            }
            Event::SoftBreak => {
                if !self.inline.is_empty() {
                    let st = self.style();
                    self.push_text(" ", st);
                }
            }
            Event::HardBreak => {
                let st = self.style();
                self.push_text("\n", st);
            }
            Event::Rule => {
                self.block_start();
                let w = self.width.saturating_sub(self.prefix_width());
                let mut spans = self.prefix(true);
                spans.push(Span::styled("─".repeat(w), theme::fg(theme::BORDER)));
                self.rows.push(Row::new(Line::from(spans)));
            }
            Event::TaskListMarker(done) => {
                let (s, st) = if done {
                    ("[✓] ", theme::fg(theme::SUCCESS))
                } else {
                    ("[ ] ", theme::muted())
                };
                self.push_text(s, st);
            }
            Event::FootnoteReference(n) => {
                let st = theme::muted();
                self.push_text(&format!("[^{n}]"), st);
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.block_start(),
            Tag::Heading { level, .. } => {
                self.block_start();
                self.heading = Some(level);
                let st = match level {
                    HeadingLevel::H1 => {
                        theme::bold(theme::MD_HEADING).add_modifier(Modifier::UNDERLINED)
                    }
                    HeadingLevel::H2 | HeadingLevel::H3 => theme::bold(theme::MD_HEADING),
                    _ => theme::bold(theme::MD_HEADING)
                        .remove_modifier(Modifier::BOLD)
                        .add_modifier(Modifier::ITALIC),
                };
                self.styles.push(st);
            }
            Tag::BlockQuote(_) => {
                self.block_start();
                self.containers.push(Container::Quote);
                self.suppress_blank = true;
                self.push_style(|s| s.fg(theme::MD_QUOTE).add_modifier(Modifier::ITALIC));
            }
            Tag::CodeBlock(kind) => {
                self.block_start();
                let lang = match kind {
                    CodeBlockKind::Fenced(l) => l.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::HtmlBlock => self.block_start(),
            Tag::List(start) => {
                if self.lists.is_empty() {
                    self.block_start();
                } else {
                    self.flush();
                }
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let depth = self.lists.len();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = format!("{n}. ");
                        *n += 1;
                        m
                    }
                    _ => BULLETS[depth.saturating_sub(1).min(BULLETS.len() - 1)].to_string(),
                };
                self.containers.push(Container::Item {
                    marker,
                    used: false,
                });
                self.suppress_blank = true;
            }
            Tag::Emphasis => {
                self.push_style(|s| s.fg(theme::MD_EMPH).add_modifier(Modifier::ITALIC))
            }
            Tag::Strong => self.push_style(|s| s.fg(theme::MD_STRONG).add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(|s| s.add_modifier(Modifier::CROSSED_OUT)),
            Tag::Superscript | Tag::Subscript => self.push_style(|s| s),
            Tag::Link { dest_url, .. } => {
                self.link.push(dest_url.to_string());
                self.push_style(|s| s.fg(theme::MD_LINK_TEXT).add_modifier(Modifier::UNDERLINED));
            }
            Tag::Image { dest_url, .. } => {
                self.link.push(dest_url.to_string());
                let st = theme::muted();
                self.push_text("[image: ", st);
                self.push_style(|_| theme::muted());
            }
            Tag::Table(aligns) => {
                self.block_start();
                self.table = Some(Table {
                    aligns,
                    rows: Vec::new(),
                    head_rows: 0,
                    cur_row: Vec::new(),
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = self.table.as_mut() {
                    t.cur_row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(t) = self.table.as_mut() {
                    t.cur_row.push(Vec::new());
                }
            }
            Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition => self.block_start(),
            Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.heading = None;
                self.pop_style();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.pop_style();
                if let Some(i) = self
                    .containers
                    .iter()
                    .rposition(|c| matches!(c, Container::Quote))
                {
                    self.containers.truncate(i);
                }
                self.suppress_blank = false;
            }
            TagEnd::CodeBlock => {}
            TagEnd::HtmlBlock => self.flush(),
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                self.suppress_blank = false;
            }
            TagEnd::Item => {
                self.flush();
                if let Some(i) = self
                    .containers
                    .iter()
                    .rposition(|c| matches!(c, Container::Item { .. }))
                {
                    // Item with no content still shows its marker.
                    if let Container::Item { used: false, .. } = &self.containers[i] {
                        let p = self.prefix(true);
                        self.rows.push(Row::new(Line::from(p)));
                    }
                    self.containers.truncate(i);
                }
                self.suppress_blank = false;
            }
            TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Superscript
            | TagEnd::Subscript => self.pop_style(),
            TagEnd::Link => {
                self.pop_style();
                let url = self.link.pop().expect("a link start pushed its url");
                let shown: String = self
                    .inline
                    .last()
                    .map(|l| l.iter().map(|s| s.content.as_ref()).collect())
                    .unwrap_or_default();
                if !url.is_empty() && !shown.ends_with(&url) && !url.starts_with('#') {
                    let st = theme::fg(theme::MD_LINK).add_modifier(Modifier::DIM);
                    self.push_text(&format!(" ({url})"), st);
                }
            }
            TagEnd::Image => {
                self.pop_style();
                self.link.pop();
                let st = theme::muted();
                self.push_text("]", st);
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.render_table(t);
                }
            }
            TagEnd::TableHead => {
                if let Some(t) = self.table.as_mut() {
                    let r = std::mem::take(&mut t.cur_row);
                    t.rows.push(r);
                    t.head_rows = t.rows.len();
                }
            }
            TagEnd::TableRow => {
                if let Some(t) = self.table.as_mut() {
                    let r = std::mem::take(&mut t.cur_row);
                    t.rows.push(r);
                }
            }
            TagEnd::TableCell => {}
            TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition => self.flush(),
            TagEnd::MetadataBlock(_) => {}
        }
    }

    fn code_block(&mut self, lang: &str, code: &str) {
        let code = code.strip_suffix('\n').unwrap_or(code);
        let lines: Vec<&str> = code.split('\n').collect();
        let hl = highlight::highlight(lang, &lines);
        let pw = self.prefix_width();
        let inner = self.width.saturating_sub(pw + 2).max(1);
        let bg = theme::ELEMENT;
        let base = Style::new().fg(theme::TEXT).bg(bg);
        let lang_label = lang.split_whitespace().next().unwrap_or("").to_string();
        for (i, line) in lines.iter().enumerate() {
            let spans: Vec<Span<'static>> = match hl.as_ref().and_then(|h| h.get(i)) {
                Some(segs) => segs
                    .iter()
                    .map(|(st, s)| Span::styled(s.clone(), st.bg(bg)))
                    .collect(),
                None => vec![Span::styled(line.to_string(), base)],
            };
            let wrapped = text::wrap_hard(&spans, inner);
            for (j, l) in wrapped.into_iter().enumerate() {
                let mut out = self.prefix(true);
                out.push(Span::styled("  ", base));
                let lw = text::line_width(&l);
                out.extend(l.spans);
                let mut fill = inner.saturating_sub(lw);
                // Language label on the first row, right aligned, if there's room.
                let mut label = None;
                let is_first_row = i == 0 && j == 0;
                let label_fits = fill > width(&lang_label) + 2;
                if is_first_row && !lang_label.is_empty() && label_fits {
                    fill -= width(&lang_label);
                    label = Some(Span::styled(
                        lang_label.clone(),
                        Style::new().fg(theme::DIM).bg(bg),
                    ));
                }
                out.push(Span::styled(" ".repeat(fill), base));
                let mut row = Row::new(Line::from(out)).soft(j > 0).skip((pw + 2) as u16);
                if let Some(lb) = label {
                    row = row.end((pw + 2 + lw + fill) as u16);
                    row.line.spans.push(lb);
                }
                self.rows.push(row);
            }
        }
    }

    fn render_table(&mut self, t: Table) {
        let ncols = t.rows.iter().map(|r| r.len()).max().unwrap_or(0);
        if ncols == 0 {
            return;
        }
        let mut widths = vec![1usize; ncols];
        for r in &t.rows {
            for (i, c) in r.iter().enumerate() {
                widths[i] = widths[i].max(text::spans_width(c).max(1));
            }
        }
        let pw = self.prefix_width();
        let chrome = grid_chrome_width(ncols);
        let avail = self.width.saturating_sub(pw + chrome).max(ncols);
        let widths = fit_column_widths(widths, avail);
        let too_narrow_for_grid =
            widths.iter().sum::<usize>() > avail || self.width < pw + chrome + ncols;
        if too_narrow_for_grid {
            self.render_compact_table(&t);
        } else {
            self.render_grid_table(&t, &widths);
        }
    }

    /// Too narrow for a grid: one line per row, cells separated by " │ ".
    fn render_compact_table(&mut self, t: &Table) {
        for r in &t.rows {
            let mut spans: Vec<Span<'static>> = Vec::new();
            for (i, c) in r.iter().enumerate() {
                if i > 0 {
                    spans.push(Span::styled(" │ ", theme::fg(theme::BORDER)));
                }
                spans.extend(c.iter().cloned());
            }
            self.emit_wrapped(vec![spans], false);
        }
    }

    fn render_grid_table(&mut self, t: &Table, widths: &[usize]) {
        let ncols = widths.len();
        let bst = theme::fg(theme::BORDER);
        let border = |l: &str, m: &str, r: &str| -> Vec<Span<'static>> {
            let mut s = String::from(l);
            for (i, w) in widths.iter().enumerate() {
                s.push_str(&"─".repeat(w + 2));
                s.push_str(if i + 1 == widths.len() { r } else { m });
            }
            vec![Span::styled(s, bst)]
        };
        let mut p = self.prefix(true);
        p.extend(border("┌", "┬", "┐"));
        self.rows.push(Row::new(Line::from(p)).decor());
        for (ri, r) in t.rows.iter().enumerate() {
            let head = ri < t.head_rows;
            let cells: Vec<Vec<Line<'static>>> = (0..ncols)
                .map(|i| {
                    let mut spans = r.get(i).cloned().unwrap_or_default();
                    if head {
                        for s in &mut spans {
                            s.style = s.style.add_modifier(Modifier::BOLD);
                        }
                    }
                    text::wrap_spans(&spans, widths[i])
                })
                .collect();
            let h = cells
                .iter()
                .map(|c| c.len())
                .max()
                .expect("a table has at least one column");
            for li in 0..h {
                let mut spans = self.prefix(false);
                for (ci, c) in cells.iter().enumerate() {
                    spans.push(Span::styled(if ci == 0 { "│ " } else { " │ " }, bst));
                    let line = c.get(li).cloned().unwrap_or_default();
                    let pad = widths[ci].saturating_sub(text::line_width(&line));
                    let (lp, rp) = align_padding(t.aligns.get(ci), pad);
                    spans.push(Span::raw(" ".repeat(lp)));
                    spans.extend(line.spans);
                    spans.push(Span::raw(" ".repeat(rp)));
                }
                spans.push(Span::styled(" │", bst));
                self.rows
                    .push(Row::new(Line::from(spans)).soft_sp(li > 0, true));
            }
            if head && ri + 1 == t.head_rows {
                let mut p = self.prefix(false);
                p.extend(border("├", "┼", "┤"));
                self.rows.push(Row::new(Line::from(p)).decor());
            }
        }
        let mut p = self.prefix(false);
        p.extend(border("└", "┴", "┘"));
        self.rows.push(Row::new(Line::from(p)).decor());
    }

    fn display_math(&mut self, tex: &str) {
        if self.table.is_some() {
            let rendered = math::render_inline(tex);
            let st = self.style().fg(theme::INFO);
            self.push_text(&rendered, st);
            return;
        }
        while let Some(line) = self.inline.last_mut() {
            while let Some(last_sp) = line.last_mut() {
                let trimmed = last_sp.content.trim_end_matches(' ');
                if trimmed.is_empty() {
                    line.pop();
                } else {
                    last_sp.content = trimmed.to_string().into();
                    break;
                }
            }
            if line.is_empty() {
                self.inline.pop();
            } else {
                break;
            }
        }
        self.flush();

        let pw = self.prefix_width();
        let avail_total = self.width.saturating_sub(pw);
        if avail_total == 0 {
            return;
        }
        let use_bar = avail_total >= 4;
        let indent_w = if use_bar { 2 } else { 0 };
        let math_avail = avail_total.saturating_sub(indent_w);
        let lines = math::render_display(tex, math_avail);
        if lines.is_empty() {
            return;
        }
        let bar_st = theme::fg(theme::BORDER);
        let math_st = self.style().fg(theme::INFO);
        for line in lines {
            let mut spans = self.prefix(true);
            if use_bar {
                spans.push(Span::styled("│ ", bar_st));
            }
            spans.push(Span::styled(line, math_st));
            let row = Row::new(Line::from(spans)).skip((pw + indent_w) as u16);
            self.rows.push(row);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MathBlockKind {
    Dollar,
    Bracket,
}

struct MathBlock<'a> {
    kind: MathBlockKind,
    open_prefix: String,
    quote_depth: usize,
    parts: Vec<&'a str>,
    raw_lines: Vec<&'a str>,
}

/// Converts `\(...\)` and block-level `\[...\]` into `$...$` / `$$...$$`, normalizes
/// multi-line `$$...$$` blocks onto a single paragraph line, and skips fenced/indented
/// code blocks (including inside quotes/lists) and inline code spans.
fn preprocess_math_delimiters(src: &str) -> Cow<'_, str> {
    if !src.contains("\\(")
        && !src.contains("\\[")
        && !src.contains("$$")
        && !src.contains("-$")
        && !src.contains("/$")
        && !src.contains(":$")
    {
        return Cow::Borrowed(src);
    }
    let mut out = String::with_capacity(src.len());
    // (fence_char, fence_len, quote_depth, max_indent)
    let mut fence: Option<(u8, usize, usize, usize)> = None;
    let mut math_block: Option<MathBlock<'_>> = None;
    let mut normal_start: Option<usize> = None;
    let mut prev_allows_indented_code = true;
    let mut i = 0usize;

    let flush_normal = |end: usize, normal_start: &mut Option<usize>, out: &mut String| {
        if let Some(start) = normal_start.take() {
            preprocess_inline_run(&src[start..end], out);
        }
    };

    let flush_unclosed_math = |block: MathBlock<'_>, out: &mut String| {
        for raw in block.raw_lines {
            preprocess_inline_run(raw, out);
            out.push('\n');
        }
    };

    while i < src.len() {
        let line_end = src[i..].find('\n').map_or(src.len(), |p| i + p);
        let has_nl = line_end < src.len();
        let next_i = if has_nl { line_end + 1 } else { line_end };
        let line = &src[i..line_end];

        // 1. Inside a fenced code block.
        if let Some((fc, flen, f_qdepth, f_max_indent)) = fence {
            if let Some((_, rest_in_quote)) = strip_n_quotes(line, f_qdepth) {
                if is_closing_fence_with_indent(rest_in_quote, fc, flen, f_max_indent) {
                    fence = None;
                    prev_allows_indented_code = true;
                }
                out.push_str(line);
                if has_nl {
                    out.push('\n');
                }
                i = next_i;
                continue;
            }
            // Quote ended before fence closed: exit fence and reprocess this line.
            fence = None;
            prev_allows_indented_code = true;
        }

        // 2. Inside a multi-line `$$...$$` or `\[...\]` math block.
        if let Some(mut block) = math_block.take() {
            if let Some((_, content)) = strip_n_quotes(line, block.quote_depth) {
                let is_blank = content.trim().is_empty();
                let is_fence = !is_blank && parse_opening_fence(content).is_some();
                if !is_blank && !is_fence {
                    match block.kind {
                        MathBlockKind::Dollar => {
                            if let Some(close_idx) = find_unescaped_double_dollar_in_math(content) {
                                let before = content[..close_idx].trim();
                                if !before.is_empty() {
                                    block.parts.push(before);
                                }
                                let after = &content[close_idx + 2..];
                                preprocess_inline_run(&block.open_prefix, &mut out);
                                out.push_str("$$ ");
                                out.push_str(&block.parts.join(" "));
                                out.push_str(" $$");
                                preprocess_inline_run(after, &mut out);
                                if has_nl {
                                    out.push('\n');
                                }
                                prev_allows_indented_code = false;
                                i = next_i;
                                continue;
                            }
                            let trimmed = content.trim();
                            if !trimmed.is_empty() {
                                block.parts.push(trimmed);
                            }
                            block.raw_lines.push(line);
                            math_block = Some(block);
                            i = next_i;
                            continue;
                        }
                        MathBlockKind::Bracket => {
                            if let Some(close_idx) = find_unescaped_close_bracket(content)
                                && content[close_idx + 2..].trim().is_empty()
                            {
                                let before = content[..close_idx].trim();
                                if !before.is_empty() {
                                    block.parts.push(before);
                                }
                                out.push_str(&block.open_prefix);
                                out.push_str("$$ ");
                                out.push_str(&block.parts.join(" "));
                                out.push_str(" $$");
                                out.push_str(&content[close_idx + 2..]);
                                if has_nl {
                                    out.push('\n');
                                }
                                prev_allows_indented_code = false;
                                i = next_i;
                                continue;
                            }
                            let trimmed = content.trim();
                            if !trimmed.is_empty() {
                                block.parts.push(trimmed);
                            }
                            block.raw_lines.push(line);
                            math_block = Some(block);
                            i = next_i;
                            continue;
                        }
                    }
                }
            }
            // Quote ended, blank line, or fence encountered before closing delimiter:
            // flush buffered raw lines without joining and reprocess current line.
            flush_unclosed_math(block, &mut out);
            prev_allows_indented_code = true;
        }

        let (prefix, rest, quote_depth, had_list_marker) = strip_container_prefixes(line);

        // 3. Blank line (outside fence / math block).
        if rest.trim().is_empty() {
            flush_normal(i, &mut normal_start, &mut out);
            out.push_str(line);
            if has_nl {
                out.push('\n');
            }
            prev_allows_indented_code = true;
            i = next_i;
            continue;
        }

        // 4. Indented code block line (4+ leading spaces or leading tab).
        if is_indented_code_line(rest, had_list_marker, prev_allows_indented_code) {
            flush_normal(i, &mut normal_start, &mut out);
            out.push_str(line);
            if has_nl {
                out.push('\n');
            }
            prev_allows_indented_code = true;
            i = next_i;
            continue;
        }

        // 5. Opening code fence (including inside blockquote / list item).
        if let Some((fc, flen)) = parse_opening_fence(rest) {
            flush_normal(i, &mut normal_start, &mut out);
            let max_indent = if had_list_marker { 4 } else { 3 };
            fence = Some((fc, flen, quote_depth, max_indent));
            out.push_str(line);
            if has_nl {
                out.push('\n');
            }
            prev_allows_indented_code = true;
            i = next_i;
            continue;
        }

        // 6. Single-line block `\[ ... \]`.
        if let Some((lead, inner, trail)) = parse_single_line_bracket_math(rest) {
            flush_normal(i, &mut normal_start, &mut out);
            out.push_str(prefix);
            out.push_str(lead);
            out.push_str("$$ ");
            out.push_str(inner);
            out.push_str(" $$");
            out.push_str(trail);
            if has_nl {
                out.push('\n');
            }
            prev_allows_indented_code = false;
            i = next_i;
            continue;
        }

        // 7. `\[` (standalone or with opening content) opening a multi-line block.
        let trimmed = rest.trim();
        if let Some(after_open) = trimmed.strip_prefix("\\[")
            && find_unescaped_close_bracket(after_open).is_none()
        {
            flush_normal(i, &mut normal_start, &mut out);
            let lead_len = rest.len() - rest.trim_start().len();
            let first_part = after_open.trim();
            let mut parts = Vec::new();
            if !first_part.is_empty() {
                parts.push(first_part);
            }
            math_block = Some(MathBlock {
                kind: MathBlockKind::Bracket,
                open_prefix: line[..prefix.len() + lead_len].to_string(),
                quote_depth,
                parts,
                raw_lines: vec![line],
            });
            prev_allows_indented_code = false;
            i = next_i;
            continue;
        }

        // 8. Unclosed `$$` on this line opening a multi-line `$$...$$` block.
        if let Some(rel_dd) = find_unclosed_double_dollar_outside_code(rest) {
            flush_normal(i, &mut normal_start, &mut out);
            let abs_dd = prefix.len() + rel_dd;
            let first_part = line[abs_dd + 2..].trim();
            let mut parts = Vec::new();
            if !first_part.is_empty() {
                parts.push(first_part);
            }
            math_block = Some(MathBlock {
                kind: MathBlockKind::Dollar,
                open_prefix: line[..abs_dd].to_string(),
                quote_depth,
                parts,
                raw_lines: vec![line],
            });
            prev_allows_indented_code = false;
            i = next_i;
            continue;
        }

        // 9. Normal paragraph / heading / list line: accumulate contiguous run.
        if normal_start.is_none() {
            normal_start = Some(i);
        }
        prev_allows_indented_code = is_atx_heading_or_thematic_break(rest);
        i = next_i;
    }

    flush_normal(src.len(), &mut normal_start, &mut out);
    if let Some(block) = math_block {
        let len = block.raw_lines.len();
        for (idx, raw) in block.raw_lines.into_iter().enumerate() {
            preprocess_inline_run(raw, &mut out);
            if idx + 1 < len || src.ends_with('\n') {
                out.push('\n');
            }
        }
    }

    Cow::Owned(out)
}

fn preprocess_inline_run(run: &str, out: &mut String) {
    if !run.contains("\\(") && !run.contains("-$") && !run.contains("/$") && !run.contains(":$") {
        out.push_str(run);
        return;
    }
    let bytes = run.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'`' => {
                let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                if let Some(close_start) = find_closing_backticks(bytes, i + ticks, ticks) {
                    let end = close_start + ticks;
                    out.push_str(&run[i..end]);
                    i = end;
                } else {
                    out.push_str(&run[i..i + ticks]);
                    i += ticks;
                }
            }
            b'\\' => match bytes.get(i + 1).copied() {
                Some(b'\\') => {
                    out.push_str("\\\\");
                    i += 2;
                }
                Some(b'`') => {
                    out.push_str("\\`");
                    i += 2;
                }
                Some(b'$') => {
                    out.push_str("\\$");
                    i += 2;
                }
                Some(b'(') => {
                    if let Some(close) = find_closing_latex_paren(run, i + 2) {
                        let inner =
                            run[i + 2..close].trim_matches(|c: char| c.is_ascii_whitespace());
                        if !inner.is_empty() {
                            out.push('$');
                            out.push_str(inner);
                            out.push('$');
                            i = close + 2;
                            continue;
                        }
                    }
                    out.push_str("\\(");
                    i += 2;
                }
                _ => {
                    out.push('\\');
                    i += 1;
                }
            },
            b'$' => {
                if bytes.get(i + 1) == Some(&b'$') {
                    if let Some(rel_close) = find_unescaped_double_dollar_in_math(&run[i + 2..]) {
                        let end = i + 2 + rel_close + 2;
                        out.push_str(&run[i..end]);
                        i = end;
                    } else {
                        out.push_str("$$");
                        i += 2;
                    }
                } else if let Some(close_dollar) = match_m2_currency_or_env(run, i) {
                    out.push_str("\\$");
                    out.push_str(&run[i + 1..close_dollar]);
                    out.push_str("\\$");
                    i = close_dollar + 1;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            _ => {
                let ch = run[i..].chars().next().expect("valid utf8 boundary");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
}

/// Escapes `$...$` false positives such as `$5-$10`, `$HOME/$USER`, `$PATH:$HOME` where a single `$`
/// immediately precedes `-`, `/` or `:` followed by `$<alnum>` with no spaces, braces or backslashes.
fn match_m2_currency_or_env(run: &str, open_dollar: usize) -> Option<usize> {
    let bytes = run.as_bytes();
    let start = open_dollar + 1;
    if start >= bytes.len() || bytes[start].is_ascii_whitespace() {
        return None;
    }
    let mut j = start;
    while j < bytes.len() {
        let b = bytes[j];
        if matches!(b, b'\n' | b'\\' | b'{' | b'}' | b'`') || b.is_ascii_whitespace() {
            return None;
        }
        if b == b'$' {
            if bytes.get(j + 1) == Some(&b'$') {
                return None;
            }
            if j > start + 1
                && matches!(bytes[j - 1], b'-' | b'/' | b':')
                && bytes
                    .get(j + 1)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
            {
                return Some(j);
            }
            return None;
        }
        j += 1;
    }
    None
}

/// Strips leading blockquote (`>`) and list-item (`- `, `+ `, `* `, `1. `, `1) `) container prefixes.
fn strip_container_prefixes(line: &str) -> (&str, &str, usize, bool) {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    let mut quote_depth = 0usize;
    let mut had_list_marker = false;
    loop {
        if bytes.get(pos) == Some(&b'\t') {
            break;
        }
        let indent = bytes[pos..].iter().take_while(|&&b| b == b' ').count();
        if indent > 3 {
            break;
        }
        let after = pos + indent;
        if bytes.get(after) == Some(&b'>') {
            quote_depth += 1;
            pos = after + 1;
            if bytes.get(pos) == Some(&b' ') {
                pos += 1;
            }
            continue;
        }
        if matches!(bytes.get(after), Some(b'-' | b'+' | b'*'))
            && matches!(bytes.get(after + 1), Some(b' ' | b'\t'))
        {
            pos = after + 2;
            had_list_marker = true;
            continue;
        }
        let digits = bytes[after..]
            .iter()
            .take(10)
            .take_while(|b| b.is_ascii_digit())
            .count();
        if (1..=9).contains(&digits)
            && matches!(bytes.get(after + digits), Some(b'.' | b')'))
            && matches!(bytes.get(after + digits + 1), Some(b' ' | b'\t'))
        {
            pos = after + digits + 2;
            had_list_marker = true;
            continue;
        }
        break;
    }
    (&line[..pos], &line[pos..], quote_depth, had_list_marker)
}

fn strip_n_quotes(line: &str, n: usize) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    for _ in 0..n {
        let indent = bytes[pos..].iter().take_while(|&&b| b == b' ').count();
        if indent > 3 || bytes.get(pos + indent) != Some(&b'>') {
            return None;
        }
        pos += indent + 1;
        if bytes.get(pos) == Some(&b' ') {
            pos += 1;
        }
    }
    Some((&line[..pos], &line[pos..]))
}

fn strip_up_to_n_spaces(line: &str, max_spaces: usize) -> &str {
    let spaces = line
        .bytes()
        .take(max_spaces)
        .take_while(|&b| b == b' ')
        .count();
    &line[spaces..]
}

fn strip_up_to_3_spaces(line: &str) -> &str {
    strip_up_to_n_spaces(line, 3)
}

fn is_indented_code_line(rest: &str, had_list_marker: bool, prev_allows: bool) -> bool {
    let leading_sp = rest.bytes().take_while(|&b| b == b' ').count();
    let starts_indented = leading_sp >= 4 || rest.starts_with('\t');
    starts_indented && (prev_allows || had_list_marker)
}

fn is_atx_heading_or_thematic_break(rest: &str) -> bool {
    let trimmed = strip_up_to_3_spaces(rest);
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes)
        && matches!(trimmed.as_bytes().get(hashes), None | Some(b' ' | b'\t'))
    {
        return true;
    }
    let mut marker: Option<u8> = None;
    let mut count = 0usize;
    for &b in trimmed.as_bytes() {
        if b == b' ' || b == b'\t' {
            continue;
        }
        if matches!(b, b'-' | b'*' | b'_') {
            match marker {
                None => {
                    marker = Some(b);
                    count = 1;
                }
                Some(m) if m == b => count += 1,
                _ => return false,
            }
        } else {
            return false;
        }
    }
    count >= 3
}

fn parse_opening_fence(line: &str) -> Option<(u8, usize)> {
    let rest = strip_up_to_3_spaces(line);
    let fc = rest.bytes().next()?;
    if fc != b'`' && fc != b'~' {
        return None;
    }
    let flen = rest.bytes().take_while(|&b| b == fc).count();
    if flen < 3 {
        return None;
    }
    if fc == b'`' && rest[flen..].contains('`') {
        return None;
    }
    Some((fc, flen))
}

fn is_closing_fence_with_indent(line: &str, fc: u8, flen: usize, max_indent: usize) -> bool {
    let rest = strip_up_to_n_spaces(line, max_indent);
    let n = rest.bytes().take_while(|&b| b == fc).count();
    n >= flen && rest[n..].trim_matches(' ').is_empty()
}

fn find_unescaped_close_bracket(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut j = 0usize;
    while j + 1 < bytes.len() {
        if bytes[j] == b'\\' {
            if bytes[j + 1] == b'\\' {
                j += 2;
                continue;
            }
            if bytes[j + 1] == b']' {
                return Some(j);
            }
        }
        j += 1;
    }
    None
}

fn parse_single_line_bracket_math(rest: &str) -> Option<(&str, &str, &str)> {
    let trimmed_start_len = rest.len() - rest.trim_start().len();
    let lead = &rest[..trimmed_start_len];
    let trimmed = rest.trim();
    if !trimmed.starts_with("\\[") || trimmed.len() < 4 {
        return None;
    }
    let close = find_unescaped_close_bracket(&trimmed[2..])?;
    if 2 + close + 2 != trimmed.len() {
        return None;
    }
    let inner = trimmed[2..2 + close].trim();
    let trail = &rest[trimmed_start_len + trimmed.len()..];
    Some((lead, inner, trail))
}

fn find_unescaped_double_dollar_in_math(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut j = 0usize;
    while j + 1 < bytes.len() {
        if bytes[j] == b'\\' {
            j += 2;
            continue;
        }
        if bytes[j] == b'$' && bytes[j + 1] == b'$' {
            return Some(j);
        }
        j += 1;
    }
    None
}

fn find_unclosed_double_dollar_outside_code(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += if i + 1 < bytes.len() { 2 } else { 1 };
            }
            b'`' => {
                let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                if let Some(close) = find_closing_backticks(bytes, i + ticks, ticks) {
                    i = close + ticks;
                } else {
                    i += ticks;
                }
            }
            b'$' if bytes.get(i + 1) == Some(&b'$') => {
                if let Some(rel_close) = find_unescaped_double_dollar_in_math(&s[i + 2..]) {
                    i = i + 2 + rel_close + 2;
                } else {
                    return Some(i);
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn find_closing_backticks(bytes: &[u8], start: usize, ticks: usize) -> Option<usize> {
    let mut j = start;
    while j < bytes.len() {
        if bytes[j] == b'\n' {
            let next = &bytes[j + 1..];
            let line_end = next.iter().position(|&b| b == b'\n').unwrap_or(next.len());
            if next[..line_end].iter().all(|&b| b == b' ') {
                return None;
            }
            j += 1;
            continue;
        }
        if bytes[j] == b'`' {
            let n = bytes[j..].iter().take_while(|&&b| b == b'`').count();
            if n == ticks {
                return Some(j);
            }
            j += n;
            continue;
        }
        j += 1;
    }
    None
}

fn find_closing_latex_paren(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut j = start;
    while j < bytes.len() {
        if bytes[j] == b'\n' {
            let next_start = j + 1;
            let line_end = src[next_start..]
                .find('\n')
                .map_or(src.len(), |p| next_start + p);
            let next_line = &src[next_start..line_end];
            if next_line.trim().is_empty() || parse_opening_fence(next_line).is_some() {
                return None;
            }
            j += 1;
            continue;
        }
        if bytes[j] == b'\\' {
            match bytes.get(j + 1).copied() {
                Some(b'\\') => {
                    j += 2;
                    continue;
                }
                Some(b')') => return Some(j),
                _ => {}
            }
        }
        j += 1;
    }
    None
}

/// Columns taken by the borders of a grid table: "│ a │ b │" = 3 per column + 1.
fn grid_chrome_width(ncols: usize) -> usize {
    3 * ncols + 1
}

/// Shrinks the widest columns first until the widths sum to at most `avail`
/// (or every column is down to `MIN_COLUMN_WIDTH`).
fn fit_column_widths(mut widths: Vec<usize>, avail: usize) -> Vec<usize> {
    while widths.iter().sum::<usize>() > avail {
        let (widest, _) = widths
            .iter()
            .enumerate()
            .max_by_key(|(_, v)| **v)
            .expect("a table has at least one column");
        if widths[widest] <= MIN_COLUMN_WIDTH {
            break;
        }
        widths[widest] -= 1;
    }
    widths
}

/// Left and right padding that aligns a cell of `pad` spare columns.
fn align_padding(align: Option<&pulldown_cmark::Alignment>, pad: usize) -> (usize, usize) {
    match align {
        Some(pulldown_cmark::Alignment::Right) => (pad, 0),
        Some(pulldown_cmark::Alignment::Center) => (pad / 2, pad - pad / 2),
        _ => (0, pad),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(src: &str, w: usize) -> Vec<String> {
        render(src, w, theme::text())
            .iter()
            .map(|r| text::line_text(&r.line).trim_end().to_string())
            .collect()
    }

    #[test]
    fn headings_and_paragraphs() {
        let out = plain("# Title\n\nHello **world**, `code`.\n\nSecond para", 40);
        assert_eq!(
            out,
            vec!["Title", "", "Hello world, code.", "", "Second para"]
        );
    }

    #[test]
    fn lists() {
        let out = plain("- one\n- two\n  - nested\n1. first\n2. second", 40);
        assert_eq!(out[0], "• one");
        assert_eq!(out[1], "• two");
        assert_eq!(out[2], "  ◦ nested");
        assert!(out.iter().any(|l| l == "1. first"));
        assert!(out.iter().any(|l| l == "2. second"));
    }

    #[test]
    fn list_wrap_indents() {
        let rows = render("- aaaa bbbb cccc", 8, theme::text());
        let t: Vec<String> = rows.iter().map(|r| text::line_text(&r.line)).collect();
        assert_eq!(t[0], "• aaaa");
        assert_eq!(t[1], "  bbbb");
        assert!(rows[1].soft);
        assert_eq!(rows[1].skip, 2);
    }

    #[test]
    fn code_block() {
        let out = plain("```rust\nfn main() {}\n```", 30);
        assert_eq!(out.len(), 1);
        assert!(out[0].starts_with("  fn main() {}"));
        assert!(out[0].ends_with("rust"));
        // Unclosed (streaming) fence still renders.
        let out = plain("text\n```py\nprint(1)", 30);
        assert!(out.iter().any(|l| l.contains("print(1)")));
    }

    #[test]
    fn table() {
        let out = plain("| a | bb |\n|---|---:|\n| 1 | 2 |", 40);
        assert_eq!(out[0], "┌───┬────┐");
        assert_eq!(out[1], "│ a │ bb │");
        assert_eq!(out[2], "├───┼────┤");
        assert_eq!(out[3], "│ 1 │  2 │");
        assert_eq!(out[4], "└───┴────┘");
    }

    #[test]
    fn quote_and_link() {
        let out = plain("> quoted text\n\n[site](https://x.y)", 40);
        assert_eq!(out[0], "│ quoted text");
        assert_eq!(out[2], "site (https://x.y)");
    }

    #[test]
    fn never_exceeds_width() {
        let src = "# 标题很长很长很长很长很长\n\n中文段落，包含很多很多字符以测试换行是否正确处理宽字符。\n\n| 列一 | 列二 |\n|---|---|\n| 很长的单元格内容很长 | x |\n\n```\nlong code line that goes on and on and on\n```";
        for w in [10usize, 17, 25] {
            for r in render(src, w, theme::text()) {
                assert!(
                    text::line_width(&r.line) <= w,
                    "w={w} {:?}",
                    text::line_text(&r.line)
                );
            }
        }
    }

    #[test]
    fn inline_and_display_math() {
        let out = plain("Euler: $e^{i\\pi} + 1 = 0$ and \\(2^{64}\\).", 60);
        assert_eq!(out, vec!["Euler: e^(iπ) + 1 = 0 and 2⁶⁴."]);
        let disp = plain(
            "$$\\frac{10^{303}}{1.8\\times10^{19}} \\approx 5.4\\times10^{283}$$",
            60,
        );
        assert!(disp.iter().any(|l| l.contains("──────── ≈ 5.4×10²⁸³")));

        let multi = plain("$$\n\\sum_{k=0}^{63} 2^k = 2^{64} - 1\n$$", 60);
        assert!(multi.iter().any(|l| l.contains("63")));
        assert!(multi.iter().any(|l| l.contains("∑")));
        assert!(multi.iter().any(|l| l.contains("k=0")));

        let bracket = plain(
            "\\[\n\\begin{pmatrix} 1 & 2 \\\\ 3 & 4 \\end{pmatrix}\n\\]",
            40,
        );
        assert!(bracket.iter().any(|l| l.contains("⎛")));
        assert!(bracket.iter().any(|l| l.contains("⎝")));
    }

    #[test]
    fn math_ignores_currency_and_code() {
        let currency = plain("Total is $5 and $10 today.", 40);
        assert_eq!(currency, vec!["Total is $5 and $10 today."]);

        let inline_code = plain("Use `$$x^2$$` and `\\(a+b\\)` literally.", 60);
        assert_eq!(inline_code, vec!["Use $$x^2$$ and \\(a+b\\) literally."]);

        let fenced = plain("```tex\n$$\\frac{1}{2}$$\n\\[\nx^2\n\\]\n```", 40);
        assert!(fenced.iter().any(|l| l.contains(r"$$\frac{1}{2}$$")));
        assert!(fenced.iter().any(|l| l.contains(r"\[")));
    }

    #[test]
    fn math_never_exceeds_narrow_width() {
        let src = "Formula: $\\frac{10^{303}}{1.8\\times10^{19}}$\n\n$$\n\\sum_{k=0}^{63} 2^k = 2^{64} - 1 = 18{,}446{,}744{,}073{,}709{,}551{,}615 \\approx 1.8\\times10^{19}\n$$\n\n> $$\\begin{pmatrix} 100 & 200 \\\\ 300 & 400 \\end{pmatrix}$$";
        for w in [4usize, 6, 10, 17, 25, 40] {
            for r in render(src, w, theme::text()) {
                assert!(
                    text::line_width(&r.line) <= w,
                    "w={w} {:?}",
                    text::line_text(&r.line)
                );
            }
        }
    }

    #[test]
    fn container_fenced_and_indented_code_do_not_rewrite_math() {
        let quoted_fence = plain("> ```tex\n> \\(a + b\\)\n> \\[\n> x^2\n> \\]\n> ```", 50);
        assert!(quoted_fence.iter().any(|l| l.contains(r"\(a + b\)")));
        assert!(quoted_fence.iter().any(|l| l.contains(r"\[")));

        let list_fence = plain("- item\n  ```tex\n  \\(a + b\\)\n  \\[x^2\\]\n  ```", 50);
        assert!(list_fence.iter().any(|l| l.contains(r"\(a + b\)")));
        assert!(list_fence.iter().any(|l| l.contains(r"\[x^2\]")));

        let indented = plain(
            "Text.\n\n    let x = \\(a + b\\);\n    let y = \\[1\\];",
            60,
        );
        assert!(indented.iter().any(|l| l.contains(r"\(a + b\)")));
        assert!(indented.iter().any(|l| l.contains(r"\[1\]")));
    }

    #[test]
    fn inline_brackets_preserved_and_block_brackets_rendered() {
        let prose = plain("See \\[1\\], arr\\[0\\], and \\[ERROR\\] here.", 60);
        assert_eq!(prose, vec!["See [1], arr[0], and [ERROR] here."]);
        assert!(!prose.iter().any(|l| l.contains("│")));

        let multi_prose = plain("\\[1\\] and \\[2\\]", 40);
        assert_eq!(multi_prose, vec!["[1] and [2]"]);

        let single_block = plain("  \\[ \\frac{1}{2} \\]  ", 40);
        assert!(single_block.iter().any(|l| l.contains("─")));
    }

    #[test]
    fn multiline_display_math_aligned_with_list_like_continuations() {
        let src = "$$\n\\begin{aligned}\na &= 1 \\\\\n- b &= 2 \\\\\n+ c &= 3 \\\\\n> d &= 4\n\\end{aligned}\n$$";
        let out = plain(src, 60);
        assert!(!out.iter().any(|l| l.contains("•")));
        assert!(out.iter().any(|l| l.contains("- b = 2")));
        assert!(out.iter().any(|l| l.contains("+ c = 3")));
        assert!(out.iter().any(|l| l.contains("> d = 4")));
        assert!(out.iter().all(|l| l.starts_with("│ ")));
    }

    #[test]
    fn currency_and_env_vars_not_misread_as_math() {
        assert_eq!(plain("Range is $5-$10.", 40), vec!["Range is $5-$10."]);
        assert_eq!(plain("Path: $HOME/$USER", 40), vec!["Path: $HOME/$USER"]);
        assert_eq!(plain("Cost $5 and $10", 40), vec!["Cost $5 and $10"]);
        assert_eq!(plain("Escaped \\$x\\$ here", 40), vec!["Escaped $x$ here"]);
        assert_eq!(plain("当$x > 0$时, $x$,", 40), vec!["当x > 0时, x,"]);
    }

    #[test]
    fn display_math_avail_total_zero_does_not_panic() {
        let out = render("> > $$\\frac{1}{2}$$", 4, theme::text());
        for r in out {
            assert!(text::line_width(&r.line) <= 4);
        }
    }

    #[test]
    fn multiline_bracket_math_with_opening_content() {
        let src = "\\[\\begin{aligned}\na &= 1 \\\\\nb &= 2\n\\end{aligned}\\]";
        assert_eq!(
            preprocess_math_delimiters(src),
            "$$ \\begin{aligned} a &= 1 \\\\ b &= 2 \\end{aligned} $$"
        );
        let out = plain(src, 60);
        assert!(out.iter().any(|l| l.contains("a = 1")));
        assert!(out.iter().any(|l| l.contains("b = 2")));
        assert!(out.iter().all(|l| l.starts_with("│ ")));
    }

    #[test]
    fn multiline_bracket_math_in_numbered_list() {
        let src = "1. First step:\n\n   \\[\\begin{aligned}\n   a &= 1 \\\\\n   b &= 2\n   \\end{aligned}\\]";
        assert_eq!(
            preprocess_math_delimiters(src),
            "1. First step:\n\n   $$ \\begin{aligned} a &= 1 \\\\ b &= 2 \\end{aligned} $$"
        );
        let out = plain(src, 60);
        assert!(out.iter().any(|l| l == "1. First step:"));
        assert!(
            out.iter()
                .any(|l| l.starts_with("   │ ") && l.contains("a = 1"))
        );
        assert!(
            out.iter()
                .any(|l| l.starts_with("   │ ") && l.contains("b = 2"))
        );
    }

    #[test]
    fn unclosed_bracket_math_with_content_degrades_safely() {
        let at_eof = "\\[ foo\nbar";
        assert_eq!(preprocess_math_delimiters(at_eof), at_eof);
        assert_eq!(plain(at_eof, 40), vec!["[ foo bar"]);

        let at_blank = "\\[ foo\n\nnext";
        assert_eq!(preprocess_math_delimiters(at_blank), at_blank);
        assert_eq!(plain(at_blank, 40), vec!["[ foo", "", "next"]);

        let at_fence = "\\[ foo\n```rs\nlet x = 1;\n```";
        assert_eq!(preprocess_math_delimiters(at_fence), at_fence);
        let fenced_out = plain(at_fence, 40);
        assert_eq!(fenced_out[0], "[ foo");
        assert!(fenced_out.iter().any(|l| l.contains("let x = 1;")));

        let prose = "\\[1\\] and \\[2\\]\nbar";
        assert_eq!(preprocess_math_delimiters(prose), prose);
        assert_eq!(plain(prose, 40), vec!["[1] and [2] bar"]);
    }
}
