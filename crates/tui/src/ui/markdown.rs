//! Markdown → styled, wrapped rows (pulldown-cmark + syntect for code blocks).

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use std::borrow::Cow;

use super::cjk_emphasis::{
    find_closing_backticks, is_atx_heading_or_thematic_break, is_closing_fence_with_indent,
    is_indented_code_line, parse_opening_fence, strip_container_prefixes, strip_n_quotes,
};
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
/// pulldown-cmark reports a `~x~` pair as subscript; it is shown as the text it came from, so
/// only `~~x~~` strikes through (as in the GUI and the web UI).
const SUBSCRIPT_DELIMITER: &str = "~";

/// Attribute-free inline tags: <b> <strong> <i> <em> <u> <ins> <s> <del> <sup> <sub> <code> <kbd>
/// <mark> (exactly "<name>" / "</name>", any letter case) format their content when they open and
/// close in the same container (block and Markdown span); <br>, <br/>, <br /> break the line.
/// Anything else stays text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InlineTag {
    Bold,
    Italic,
    Underline,
    Strike,
    Superscript,
    Subscript,
    Code,
    Kbd,
    Mark,
}

const INLINE_TAG_NAMES: [(&str, InlineTag); 13] = [
    ("b", InlineTag::Bold),
    ("strong", InlineTag::Bold),
    ("i", InlineTag::Italic),
    ("em", InlineTag::Italic),
    ("u", InlineTag::Underline),
    ("ins", InlineTag::Underline),
    ("s", InlineTag::Strike),
    ("del", InlineTag::Strike),
    ("sup", InlineTag::Superscript),
    ("sub", InlineTag::Subscript),
    ("code", InlineTag::Code),
    ("kbd", InlineTag::Kbd),
    ("mark", InlineTag::Mark),
];

/// How an `Event::InlineHtml` is rendered, decided by `plan_inline_html` before rendering.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HtmlRole {
    Literal,
    LineBreak,
    Open(InlineTag),
    Close(InlineTag),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Script {
    Super,
    Sub,
}

/// A table cell's logical lines; a hard break (`<br>`) starts a new one.
type Cell = Vec<Vec<Span<'static>>>;

#[derive(Clone)]
enum Container {
    Quote,
    Item { marker: String, used: bool },
}

struct Table {
    aligns: Vec<pulldown_cmark::Alignment>,
    rows: Vec<Vec<Cell>>,
    head_rows: usize,
    cur_row: Vec<Cell>,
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
    cjk_sentinel: Option<char>,
    html_roles: std::vec::IntoIter<HtmlRole>,
    scripts: Vec<Script>,
}

/// Renders markdown into rows of at most `width` columns using `base` as the text style.
pub fn render(src: &str, width: usize, base: Style) -> Vec<Row> {
    let width = width.max(MIN_WIDTH);
    let src = text::sanitize(src);
    let src = preprocess_math_delimiters(&src);
    let (src, cjk_sentinel) = super::cjk_emphasis::preprocess(&src);
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_SUBSCRIPT);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_MATH);
    let events: Vec<Event<'_>> = Parser::new_ext(&src, opts).collect();
    let html_roles = plan_inline_html(&events).into_iter();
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
        cjk_sentinel,
        html_roles,
        scripts: Vec::new(),
    };
    for ev in events {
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

fn strip_sentinel_char(sentinel: Option<char>, t: &str) -> Cow<'_, str> {
    match sentinel {
        Some(s) if t.contains(s) => Cow::Owned(t.chars().filter(|&c| c != s).collect()),
        _ => Cow::Borrowed(t),
    }
}

fn is_bare_break_tag(html: &str) -> bool {
    let Some(head) = html.get(..3) else {
        return false;
    };
    if !head.eq_ignore_ascii_case("<br") {
        return false;
    }
    let rest = html[3..].trim_start_matches([' ', '\t']);
    matches!(rest, ">" | "/>")
}

fn parse_inline_tag(html: &str) -> Option<(usize, bool)> {
    let inner = html.strip_prefix('<')?.strip_suffix('>')?;
    let (name, closing) = match inner.strip_prefix('/') {
        Some(rest) => (rest, true),
        None => (inner, false),
    };
    let idx = INLINE_TAG_NAMES
        .iter()
        .position(|(tag, _)| tag.eq_ignore_ascii_case(name))?;
    Some((idx, closing))
}

struct PendingOpen {
    role_index: usize,
    name_index: usize,
}

fn plan_inline_html(events: &[Event<'_>]) -> Vec<HtmlRole> {
    let mut roles = Vec::new();
    let mut frames: Vec<Vec<PendingOpen>> = vec![Vec::new()];
    for ev in events {
        match ev {
            Event::Start(_) => frames.push(Vec::new()),
            Event::End(_) => {
                frames.pop();
            }
            Event::InlineHtml(t) => {
                let role_index = roles.len();
                roles.push(HtmlRole::Literal);
                if is_bare_break_tag(t) {
                    roles[role_index] = HtmlRole::LineBreak;
                    continue;
                }
                let Some((name_index, closing)) = parse_inline_tag(t) else {
                    continue;
                };
                let frame = frames.last_mut().expect("at least one frame");
                if !closing {
                    frame.push(PendingOpen {
                        role_index,
                        name_index,
                    });
                    continue;
                }
                if let Some(pos) = frame.iter().rposition(|p| p.name_index == name_index) {
                    let open_index = frame[pos].role_index;
                    let tag = INLINE_TAG_NAMES[name_index].1;
                    roles[open_index] = HtmlRole::Open(tag);
                    roles[role_index] = HtmlRole::Close(tag);
                    frame.truncate(pos);
                }
            }
            _ => {}
        }
    }
    roles
}

fn inline_tag_style(tag: InlineTag, s: Style) -> Style {
    match tag {
        InlineTag::Bold => s.fg(theme::MD_STRONG).add_modifier(Modifier::BOLD),
        InlineTag::Italic => s.fg(theme::MD_EMPH).add_modifier(Modifier::ITALIC),
        InlineTag::Underline => s.add_modifier(Modifier::UNDERLINED),
        InlineTag::Strike => s.add_modifier(Modifier::CROSSED_OUT),
        InlineTag::Superscript | InlineTag::Subscript => s,
        InlineTag::Code => Style::new().fg(theme::MD_CODE),
        InlineTag::Kbd => Style::new().fg(theme::MD_CODE).bg(theme::ELEMENT),
        InlineTag::Mark => s.fg(theme::ELEMENT).bg(theme::MD_MARK),
    }
}

fn cell_width(cell: &[Vec<Span<'static>>]) -> usize {
    cell.iter()
        .map(|l| text::spans_width(l))
        .max()
        .unwrap_or(0)
        .max(1)
}

impl MarkdownRenderer {
    fn strip_sentinel<'a>(&self, t: &'a str) -> Cow<'a, str> {
        strip_sentinel_char(self.cjk_sentinel, t)
    }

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
        let target = if let Some(tb) = self.table.as_mut() {
            if tb.cur_row.is_empty() {
                tb.cur_row.push(vec![Vec::new()]);
            }
            tb.cur_row.last_mut().expect("cur_row is non-empty")
        } else {
            &mut self.inline
        };
        if target.is_empty() {
            target.push(Vec::new());
        }
        let mut first = true;
        for piece in t.split('\n') {
            if !first {
                target.push(Vec::new());
            }
            first = false;
            if !piece.is_empty()
                && let Some(l) = target.last_mut()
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
        while lines.len() > 1 && lines.last().is_some_and(Vec::is_empty) {
            lines.pop();
        }
        self.emit_wrapped(lines, false);
    }

    fn event(&mut self, ev: Event<'_>) {
        let sentinel = self.cjk_sentinel;
        if let Some((_, code)) = self.code.as_mut() {
            match ev {
                Event::Text(t) => {
                    code.push_str(&strip_sentinel_char(sentinel, &t));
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
                let t = self.strip_sentinel(&t);
                match self.scripts.last() {
                    Some(Script::Super) => self.push_text(&math::format_sup_inline(&t), st),
                    Some(Script::Sub) => self.push_text(&math::format_sub_inline(&t), st),
                    None => self.push_text(&t, st),
                }
            }
            Event::Code(t) => {
                let st = Style::new().fg(theme::MD_CODE);
                let t = self.strip_sentinel(&t);
                self.push_text(&t, st);
            }
            Event::InlineMath(t) => {
                let t = self.strip_sentinel(&t);
                let rendered = math::render_inline(&t);
                let st = self.style().fg(theme::INFO);
                self.push_text(&rendered, st);
            }
            Event::DisplayMath(t) => {
                let t = self.strip_sentinel(&t);
                self.display_math(&t);
            }
            Event::InlineHtml(t) => {
                let role = self
                    .html_roles
                    .next()
                    .expect("plan_inline_html covers every inline HTML event");
                match role {
                    HtmlRole::LineBreak => {
                        let st = self.style();
                        self.push_text("\n", st);
                    }
                    HtmlRole::Open(tag) => {
                        self.push_style(|s| inline_tag_style(tag, s));
                        match tag {
                            InlineTag::Superscript => self.scripts.push(Script::Super),
                            InlineTag::Subscript => self.scripts.push(Script::Sub),
                            _ => {}
                        }
                    }
                    HtmlRole::Close(tag) => {
                        self.pop_style();
                        if matches!(tag, InlineTag::Superscript | InlineTag::Subscript) {
                            self.scripts.pop();
                        }
                    }
                    HtmlRole::Literal => {
                        let t = self.strip_sentinel(&t);
                        self.push_text(&t, theme::muted());
                    }
                }
            }
            Event::Html(t) => {
                let t = self.strip_sentinel(&t);
                let body = t.trim_end_matches('\n');
                if is_bare_break_tag(body) {
                    let st = self.style();
                    self.push_text("\n", st);
                } else {
                    self.push_text(body, theme::muted());
                }
                if t.ends_with('\n') {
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
                let n = self.strip_sentinel(&n);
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
                    CodeBlockKind::Fenced(l) => self.strip_sentinel(&l).into_owned(),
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
            Tag::Superscript => self.push_style(|s| s),
            Tag::Subscript => {
                let st = self.style();
                self.push_text(SUBSCRIPT_DELIMITER, st);
            }
            Tag::Link { dest_url, .. } => {
                self.link.push(self.strip_sentinel(&dest_url).into_owned());
                self.push_style(|s| s.fg(theme::MD_LINK_TEXT).add_modifier(Modifier::UNDERLINED));
            }
            Tag::Image { dest_url, .. } => {
                self.link.push(self.strip_sentinel(&dest_url).into_owned());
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
                    t.cur_row.push(vec![Vec::new()]);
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
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Superscript => {
                self.pop_style()
            }
            TagEnd::Subscript => {
                let st = self.style();
                self.push_text(SUBSCRIPT_DELIMITER, st);
            }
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
        let ncols = t.rows.iter().map(Vec::len).max().unwrap_or(0);
        if ncols == 0 {
            return;
        }
        let mut widths = vec![1usize; ncols];
        for r in &t.rows {
            for (i, c) in r.iter().enumerate() {
                widths[i] = widths[i].max(cell_width(c));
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
                for (li, line) in c.iter().enumerate() {
                    if li > 0 {
                        spans.push(Span::raw(" "));
                    }
                    spans.extend(line.iter().cloned());
                }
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
                    let logical_lines = r.get(i).cloned().unwrap_or_else(|| vec![Vec::new()]);
                    logical_lines
                        .into_iter()
                        .flat_map(|mut spans| {
                            if head {
                                for s in &mut spans {
                                    s.style = s.style.add_modifier(Modifier::BOLD);
                                }
                            }
                            text::wrap_spans(&spans, widths[i])
                        })
                        .collect()
                })
                .collect();
            let h = cells
                .iter()
                .map(Vec::len)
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
    fn bare_break_tag_breaks_lines_everywhere() {
        assert_eq!(
            plain("快速 / 深度思考<br>deepseek-flash", 60),
            vec!["快速 / 深度思考", "deepseek-flash"]
        );
        for br in ["<br>", "<br/>", "<br />", "<BR>", "<Br >", "<br\t/>"] {
            assert_eq!(plain(&format!("a{br}b"), 40), vec!["a", "b"], "{br}");
        }
        assert_eq!(plain("a<br><br>b", 40), vec!["a", "", "b"]);
        for bad in ["<br class=\"x\">", "</br>", "<brx>"] {
            let src = format!("a{bad}b");
            assert_eq!(plain(&src, 40), vec![src.clone()], "{bad}");
            assert_eq!(span_with(&src, bad).map(|s| s.style), Some(theme::muted()));
        }
        assert_eq!(plain("a<br/ >b", 40), vec!["a<br/ >b"]);
        let nl_br = plain("a<br\n/>b", 40);
        assert!(!is_bare_break_tag("<br\n/>"));
        assert!(nl_br.iter().any(|l| l.contains("<br")));
        assert!(nl_br.iter().any(|l| l.contains("/>b")));
        assert_eq!(
            span_with("a<br\n/>b", "<br").map(|s| s.style),
            Some(theme::muted())
        );
        assert_eq!(plain("<br>", 40), vec![""]);
        assert_eq!(plain("<br/>", 40), vec![""]);
        assert_eq!(plain("<br />", 40), vec![""]);
        assert_eq!(plain("<br>\n\nb", 40), vec!["", "", "b"]);

        let tbl = "| 模式 | 说明 |\n|---|---|\n| 快速 / 深度思考<br>deepseek-flash | 高峰：2.4<br>空闲：1.2 |";
        let out = plain(tbl, 60);
        assert!(!out.iter().any(|l| l.contains("<br")));
        for r in render(tbl, 60, theme::text()) {
            assert!(text::line_width(&r.line) <= 60);
        }
        assert!(
            out.windows(2).any(|w| {
                w[0].contains("快速 / 深度思考")
                    && w[0].contains("高峰：2.4")
                    && w[1].contains("deepseek-flash")
                    && w[1].contains("空闲：1.2")
            }),
            "{out:?}"
        );
        let narrow = plain(tbl, 12);
        assert!(!narrow.iter().any(|l| l.contains("<br")));
        for r in render(tbl, 12, theme::text()) {
            assert!(text::line_width(&r.line) <= 12);
        }
        assert_eq!(
            plain("| a | b |\n|---|---|\n| x<br>y | z |", 8),
            vec!["a │ b", "x y │ z"]
        );

        let gap = plain("| col |\n|---|\n| a<br><br>b |", 20);
        assert!(
            gap.windows(3)
                .any(|w| w[0] == "│ a   │" && w[1] == "│     │" && w[2] == "│ b   │"),
            "{gap:?}"
        );
    }

    #[test]
    fn quote_and_link() {
        let out = plain("> quoted text\n\n[site](https://x.y)", 40);
        assert_eq!(out[0], "│ quoted text");
        assert_eq!(out[2], "site (https://x.y)");
    }

    #[test]
    fn never_exceeds_width() {
        let src = "# 标题很长很长很长很长很长\n\n中文段落，包含很多很多字符以测试换行是否正确处理宽字符。\n\n| 列一 | 列二 |\n|---|---|\n| 很长的单元格内容很长 | x |\n\n| <b>列</b> | x<sup>2</sup> |\n|---|---|\n| 很长<br>的单元格<mark>内容</mark> | <kbd>Ctrl</kbd> |\n\n```\nlong code line that goes on and on and on\n```";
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

    fn all_spans(src: &str, w: usize) -> Vec<Span<'static>> {
        render(src, w, theme::text())
            .into_iter()
            .flat_map(|r| r.line.spans)
            .collect()
    }

    fn has_mod(spans: &[Span<'_>], needle: &str, m: Modifier) -> bool {
        spans
            .iter()
            .any(|s| s.content.as_ref() == needle && s.style.add_modifier.contains(m))
    }

    fn has_no_mod(spans: &[Span<'_>], needle: &str, m: Modifier) -> bool {
        spans
            .iter()
            .any(|s| s.content.as_ref() == needle && !s.style.add_modifier.contains(m))
    }

    fn no_mod(src: &str, m: Modifier) -> bool {
        !all_spans(src, 120)
            .iter()
            .any(|s| s.style.add_modifier.contains(m))
    }

    fn span_with(src: &str, needle: &str) -> Option<Span<'static>> {
        all_spans(src, 120)
            .into_iter()
            .find(|s| s.content.as_ref() == needle)
    }

    #[test]
    fn cjk_emphasis_user_repro_and_adjacent_quotes() {
        let repro = "想要**“除浏览器外一切照常自动打开”**且不想被更新覆盖";
        assert_eq!(
            plain(repro, 120),
            vec!["想要“除浏览器外一切照常自动打开”且不想被更新覆盖"]
        );
        let spans = all_spans(repro, 120);
        assert!(has_no_mod(&spans, "想要", Modifier::BOLD));
        assert!(has_mod(
            &spans,
            "“除浏览器外一切照常自动打开”",
            Modifier::BOLD
        ));
        assert!(has_no_mod(&spans, "且不想被更新覆盖", Modifier::BOLD));

        let multi = "想要**“一”**和**“二”**吗";
        assert_eq!(plain(multi, 120), vec!["想要“一”和“二”吗"]);
        let spans = all_spans(multi, 120);
        assert!(has_mod(&spans, "“一”", Modifier::BOLD));
        assert!(has_no_mod(&spans, "和", Modifier::BOLD));
        assert!(has_mod(&spans, "“二”", Modifier::BOLD));

        let alt = "**一，**二**三**";
        assert_eq!(plain(alt, 120), vec!["一，二三"]);
        let spans = all_spans(alt, 120);
        assert!(has_mod(&spans, "一，", Modifier::BOLD));
        assert!(has_no_mod(&spans, "二", Modifier::BOLD));
        assert!(has_mod(&spans, "三", Modifier::BOLD));
    }

    #[test]
    fn cjk_emphasis_one_sided_punctuation_across_cjk_scripts() {
        for (src, bold_part, plain_part) in [
            ("**注意，**这里要改", "注意，", "这里要改"),
            ("**这句话。**这句话", "这句话。", "这句话"),
            ("**(이 문장)**이 문장", "(이 문장)", "이 문장"),
            ("**この文。**この文", "この文。", "この文"),
        ] {
            assert_eq!(plain(src, 120), vec![format!("{bold_part}{plain_part}")]);
            let spans = all_spans(src, 120);
            assert!(has_mod(&spans, bold_part, Modifier::BOLD), "{src}");
            assert!(has_no_mod(&spans, plain_part, Modifier::BOLD), "{src}");
        }

        let wrapped = "a**「b」**c";
        assert_eq!(plain(wrapped, 120), vec!["a「b」c"]);
        let spans = all_spans(wrapped, 120);
        assert!(has_no_mod(&spans, "a", Modifier::BOLD));
        assert!(has_mod(&spans, "「b」", Modifier::BOLD));
        assert!(has_no_mod(&spans, "c", Modifier::BOLD));
    }

    #[test]
    fn cjk_emphasis_italic_triple_strikethrough_and_single_tilde() {
        let italic = "想要*“一”*吗";
        assert_eq!(plain(italic, 120), vec!["想要“一”吗"]);
        let spans = all_spans(italic, 120);
        assert!(has_mod(&spans, "“一”", Modifier::ITALIC));
        assert!(has_no_mod(&spans, "“一”", Modifier::BOLD));

        let triple = "想要***“一”***吗";
        assert_eq!(plain(triple, 120), vec!["想要“一”吗"]);
        let spans = all_spans(triple, 120);
        assert!(has_mod(&spans, "“一”", Modifier::BOLD | Modifier::ITALIC));

        let strike = "想要~~“旧方案”~~且保留";
        assert_eq!(plain(strike, 120), vec!["想要“旧方案”且保留"]);
        let spans = all_spans(strike, 120);
        assert!(has_mod(&spans, "“旧方案”", Modifier::CROSSED_OUT));
        assert!(has_no_mod(&spans, "想要", Modifier::CROSSED_OUT));
        assert!(has_no_mod(&spans, "且保留", Modifier::CROSSED_OUT));

        for raw in ["大约10~20个", "（约~5分钟）"] {
            assert_eq!(plain(raw, 120), vec![raw]);
            let spans = all_spans(raw, 120);
            assert!(
                !spans
                    .iter()
                    .any(|s| s.style.add_modifier.contains(Modifier::CROSSED_OUT))
            );
        }
    }

    #[test]
    fn single_tilde_is_literal_and_only_double_tilde_strikes() {
        for raw in [
            "R1~R14 清单 ... SQL-1~5 只读核查",
            "范围：~5 到 10~。",
            "“甲”~“乙”与“丙”~“丁”",
            "a ~~~foo~~~ b",
            "见 https://x.example/~v/c~d 与 ~/.config",
            "\\~a\\~",
            "\\~\\~a\\~\\~",
        ] {
            let expected = raw.replace("\\~", "~");
            assert_eq!(plain(raw, 120), vec![expected], "{raw}");
            assert!(no_mod(raw, Modifier::CROSSED_OUT), "{raw}");
        }
        let code_tilde = "`R1`~`R14` 与 `SQL-1`~`5`";
        assert_eq!(plain(code_tilde, 120), vec!["R1~R14 与 SQL-1~5"]);
        assert!(no_mod(code_tilde, Modifier::CROSSED_OUT));
        assert_eq!(
            plain("- R1~R14 与 SQL-1~5", 120),
            vec!["• R1~R14 与 SQL-1~5"]
        );
        assert!(no_mod("- R1~R14 与 SQL-1~5", Modifier::CROSSED_OUT));
        assert_eq!(plain("R1~R14\nSQL-1~5", 120), vec!["R1~R14 SQL-1~5"]);
        assert!(no_mod("R1~R14\nSQL-1~5", Modifier::CROSSED_OUT));
        assert_eq!(
            plain("## R1~R14 与 SQL-1~5", 120),
            vec!["R1~R14 与 SQL-1~5"]
        );
        assert!(no_mod("## R1~R14 与 SQL-1~5", Modifier::CROSSED_OUT));

        let strike = "~~strike~~";
        assert_eq!(plain(strike, 120), vec!["strike"]);
        assert!(has_mod(
            &all_spans(strike, 120),
            "strike",
            Modifier::CROSSED_OUT
        ));

        let inner = "~~旧~值~~";
        assert_eq!(plain(inner, 120), vec!["旧~值"]);
        assert!(has_mod(
            &all_spans(inner, 120),
            "旧~值",
            Modifier::CROSSED_OUT
        ));

        let crossed_bold = "**a ~b** c~";
        assert_eq!(plain(crossed_bold, 120), vec!["a ~b c~"]);
        let spans = all_spans(crossed_bold, 120);
        assert!(has_mod(&spans, "a ~b", Modifier::BOLD));
        assert!(has_no_mod(&spans, " c~", Modifier::BOLD));
        assert!(no_mod(crossed_bold, Modifier::CROSSED_OUT));

        assert_eq!(plain("~~~\na~b~c\n~~~", 40), vec!["  a~b~c"]);
        assert_eq!(plain("`a~b` 和 `c~d`", 40), vec!["a~b 和 c~d"]);
        assert!(no_mod("`a~b` 和 `c~d`", Modifier::CROSSED_OUT));
        assert_eq!(
            plain("[a~b](https://x.example/~u/a~b)", 120),
            vec!["a~b (https://x.example/~u/a~b)"]
        );
        assert!(no_mod(
            "[a~b](https://x.example/~u/a~b)",
            Modifier::CROSSED_OUT
        ));
        assert!(no_mod("$a~b$ 与 $c~d$", Modifier::CROSSED_OUT));
        let tbl = "| col |\n|---|\n| 范围：~5 到 10~。 |";
        assert!(
            plain(tbl, 40)
                .iter()
                .any(|l| l.contains("│ 范围：~5 到 10~。 │"))
        );
        assert!(no_mod(tbl, Modifier::CROSSED_OUT));
    }

    #[test]
    fn whitelisted_inline_tags_map_to_terminal_styles() {
        let bold = "<b>粗</b><strong>体</strong>";
        assert_eq!(plain(bold, 120), vec!["粗体"]);
        assert!(has_mod(&all_spans(bold, 120), "粗体", Modifier::BOLD));
        assert_eq!(
            span_with(bold, "粗体").and_then(|s| s.style.fg),
            Some(theme::MD_STRONG)
        );

        let italic = "<i>a</i><em>b</em>";
        assert_eq!(plain(italic, 120), vec!["ab"]);
        assert!(has_mod(&all_spans(italic, 120), "ab", Modifier::ITALIC));
        assert_eq!(
            span_with(italic, "ab").and_then(|s| s.style.fg),
            Some(theme::MD_EMPH)
        );

        let under = "<u>c</u><ins>d</ins>";
        assert_eq!(plain(under, 120), vec!["cd"]);
        assert!(has_mod(&all_spans(under, 120), "cd", Modifier::UNDERLINED));

        let strike = "<s>e</s><del>f</del>";
        assert_eq!(plain(strike, 120), vec!["ef"]);
        assert!(has_mod(
            &all_spans(strike, 120),
            "ef",
            Modifier::CROSSED_OUT
        ));

        assert_eq!(plain("x<sup>2</sup> H<sub>2</sub>O", 120), vec!["x² H₂O"]);
        assert_eq!(plain("<sup>注</sup>", 120), vec!["^注"]);
        assert_eq!(plain("<sup>注释</sup>", 120), vec!["^(注释)"]);
        assert_eq!(plain("<sub>注</sub>", 120), vec!["_注"]);
        assert_eq!(plain("<sub>注释</sub>", 120), vec!["_(注释)"]);

        let code = "<code>a*b*</code>";
        assert_eq!(plain(code, 120), vec!["ab"]);
        assert_eq!(
            span_with(code, "a").and_then(|s| s.style.fg),
            Some(theme::MD_CODE)
        );
        assert!(has_mod(&all_spans(code, 120), "b", Modifier::ITALIC));

        let kbd = "<kbd>Ctrl</kbd>+<kbd>C</kbd>";
        assert_eq!(plain(kbd, 120), vec!["Ctrl+C"]);
        assert_eq!(
            span_with(kbd, "Ctrl").and_then(|s| s.style.bg),
            Some(theme::ELEMENT)
        );
        assert_eq!(
            span_with(kbd, "Ctrl").and_then(|s| s.style.fg),
            Some(theme::MD_CODE)
        );
        assert_eq!(
            span_with(kbd, "C").and_then(|s| s.style.bg),
            Some(theme::ELEMENT)
        );
        assert_ne!(
            span_with(kbd, "+").and_then(|s| s.style.bg),
            Some(theme::ELEMENT)
        );

        let mark = "<mark>hi</mark>";
        assert_eq!(plain(mark, 120), vec!["hi"]);
        assert_eq!(
            span_with(mark, "hi").and_then(|s| s.style.fg),
            Some(theme::ELEMENT)
        );
        assert_eq!(
            span_with(mark, "hi").and_then(|s| s.style.bg),
            Some(theme::MD_MARK)
        );

        for case_src in ["<B>x</b>", "<STRONG>x</strong>"] {
            assert_eq!(plain(case_src, 120), vec!["x"], "{case_src}");
            assert!(
                has_mod(&all_spans(case_src, 120), "x", Modifier::BOLD),
                "{case_src}"
            );
        }
        assert_eq!(plain("<b><i>x</i></b>", 120), vec!["x"]);
        assert!(has_mod(
            &all_spans("<b><i>x</i></b>", 120),
            "x",
            Modifier::BOLD | Modifier::ITALIC
        ));
        assert_eq!(plain("<b>a\nb</b>", 120), vec!["a b"]);
        assert!(has_mod(
            &all_spans("<b>a\nb</b>", 120),
            "a b",
            Modifier::BOLD
        ));
        assert_eq!(
            plain("[<b>a</b>](https://x.example)", 120),
            vec!["a (https://x.example)"]
        );
        assert!(has_mod(
            &all_spans("[<b>a</b>](https://x.example)", 120),
            "a",
            Modifier::BOLD | Modifier::UNDERLINED
        ));
        assert_eq!(plain("- <b>a</b>", 120), vec!["• a"]);
        assert!(has_mod(&all_spans("- <b>a</b>", 120), "a", Modifier::BOLD));
        assert_eq!(plain("## <u>t</u>", 120), vec!["t"]);
        assert!(has_mod(
            &all_spans("## <u>t</u>", 120),
            "t",
            Modifier::UNDERLINED
        ));
        assert_eq!(plain("<b>$x^2$</b>", 120), vec!["x²"]);
        assert!(has_mod(
            &all_spans("<b>$x^2$</b>", 120),
            "x²",
            Modifier::BOLD
        ));
    }

    #[test]
    fn unmatched_and_foreign_inline_html_stays_literal() {
        let mismatch = "<b>x</strong>";
        assert_eq!(plain(mismatch, 120), vec![mismatch]);
        assert_eq!(
            span_with(mismatch, "<b>").map(|s| s.style),
            Some(theme::muted())
        );
        assert_eq!(
            span_with(mismatch, "</strong>").map(|s| s.style),
            Some(theme::muted())
        );
        assert!(no_mod(mismatch, Modifier::BOLD));

        let unclosed = "hello <u>world";
        assert_eq!(plain(unclosed, 120), vec![unclosed]);
        assert_eq!(
            span_with(unclosed, "<u>").map(|s| s.style),
            Some(theme::muted())
        );
        assert!(has_no_mod(
            &all_spans(unclosed, 120),
            "world",
            Modifier::UNDERLINED
        ));

        let stray = "</b> 把 <b> 改成 <strong>";
        assert_eq!(plain(stray, 120), vec![stray]);
        assert!(no_mod(stray, Modifier::BOLD));
        assert_eq!(
            span_with(stray, "</b>").map(|s| s.style),
            Some(theme::muted())
        );

        let paired_prose = "用 <b> 和 </b> 包住";
        assert_eq!(plain(paired_prose, 120), vec!["用  和  包住"]);
        assert!(has_mod(
            &all_spans(paired_prose, 120),
            " 和 ",
            Modifier::BOLD
        ));

        let crossed = "<b><i>x</b></i>";
        assert_eq!(plain(crossed, 120), vec!["<i>x</i>"]);
        assert_eq!(
            span_with(crossed, "<i>").map(|s| s.style),
            Some(theme::muted())
        );
        assert_eq!(
            span_with(crossed, "</i>").map(|s| s.style),
            Some(theme::muted())
        );
        assert!(has_mod(&all_spans(crossed, 120), "x", Modifier::BOLD));
        assert!(no_mod(crossed, Modifier::ITALIC));

        let cross_md = "**<b>x**</b>";
        assert_eq!(plain(cross_md, 120), vec!["<b>x</b>"]);
        assert_eq!(
            span_with(cross_md, "<b>").map(|s| s.style),
            Some(theme::muted())
        );
        assert_eq!(
            span_with(cross_md, "</b>").map(|s| s.style),
            Some(theme::muted())
        );
        assert!(has_mod(&all_spans(cross_md, 120), "x", Modifier::BOLD));

        let cross_para = "<b>a\n\nb</b>";
        assert_eq!(plain(cross_para, 120), vec!["<b>a", "", "b</b>"]);
        assert!(no_mod(cross_para, Modifier::BOLD));
        assert_eq!(
            span_with(cross_para, "<b>").map(|s| s.style),
            Some(theme::muted())
        );
        assert_eq!(
            span_with(cross_para, "</b>").map(|s| s.style),
            Some(theme::muted())
        );

        for raw in [
            "<b class=\"x\">y</b>",
            "<b onclick=alert(1)>y</b>",
            "<mark style=\"color:red\">y</mark>",
            "<b >y</b>",
            "<script>x</script><span>y</span><a>z</a><div>w</div><img src=x>",
            "<constructor>x</constructor>",
        ] {
            assert_eq!(plain(raw, 120), vec![raw], "{raw}");
            assert!(no_mod(raw, Modifier::BOLD), "{raw}");
            assert!(
                all_spans(raw, 120)
                    .iter()
                    .all(|s| s.style.bg != Some(theme::MD_MARK)),
                "{raw}"
            );
        }

        let comment = "a <!-- <b>x</b> <br> --> b";
        assert_eq!(plain(comment, 120), vec![comment]);
        assert!(no_mod(comment, Modifier::BOLD));
        assert_eq!(
            span_with(comment, "<!-- <b>x</b> <br> -->").map(|s| s.style),
            Some(theme::muted())
        );

        assert_eq!(plain("`<b>x</b>`", 120), vec!["<b>x</b>"]);
        assert!(no_mod("`<b>x</b>`", Modifier::BOLD));
        assert_eq!(plain("```\n<b>x</b>\n```", 120), vec!["  <b>x</b>"]);
        assert!(no_mod("```\n<b>x</b>\n```", Modifier::BOLD));
        assert_eq!(plain(r"\<b>x\</b>", 120), vec!["<b>x</b>"]);
        assert!(no_mod(r"\<b>x\</b>", Modifier::BOLD));
        assert_eq!(plain("&lt;b&gt;x&lt;/b&gt;", 120), vec!["<b>x</b>"]);
        assert!(no_mod("&lt;b&gt;x&lt;/b&gt;", Modifier::BOLD));
        assert!(no_mod("$<b>x</b>$", Modifier::BOLD));
    }

    #[test]
    fn inline_tags_in_table_cells() {
        let tbl = "| a | b | c |\n|---|---|---|\n| <b>x</b> | <u>y | 快速<br>flash |";
        let out = plain(tbl, 60);
        assert!(
            out.windows(2).any(|w| {
                w[0].contains("x")
                    && w[0].contains("<u>y")
                    && w[0].contains("快速")
                    && w[1].contains("flash")
            }),
            "{out:?}"
        );
        let spans = all_spans(tbl, 60);
        assert!(has_mod(&spans, "x", Modifier::BOLD));
        assert_eq!(span_with(tbl, "<u>").map(|s| s.style), Some(theme::muted()));
        assert!(has_no_mod(&spans, "y", Modifier::UNDERLINED));
    }

    #[test]
    fn cjk_emphasis_ivs_ambiguous_vs_and_pseudo_emoji() {
        let ivs = "葛\u{E0101}**(a)**";
        assert_eq!(plain(ivs, 120), vec!["葛\u{E0101}(a)"]);
        assert!(has_mod(&all_spans(ivs, 120), "(a)", Modifier::BOLD));

        let vs1_open = "”\u{FE01}**(a)**";
        assert_eq!(plain(vs1_open, 120), vec!["”\u{FE01}(a)"]);
        assert!(has_mod(&all_spans(vs1_open, 120), "(a)", Modifier::BOLD));

        let vs1_close = "**a”\u{FE01}**b";
        assert_eq!(plain(vs1_close, 120), vec!["a”\u{FE01}b"]);
        let spans = all_spans(vs1_close, 120);
        assert!(has_mod(&spans, "a”\u{FE01}", Modifier::BOLD));
        assert!(has_no_mod(&spans, "b", Modifier::BOLD));

        for ch in ['〰', '㊗', '㊙', '🈂', '🈷'] {
            let src = format!("{ch}**(a)**");
            assert_eq!(plain(&src, 120), vec![format!("{ch}(a)")]);
            assert!(has_mod(&all_spans(&src, 120), "(a)", Modifier::BOLD));
        }
    }

    #[test]
    fn cjk_emphasis_preserves_non_cjk_commonmark_and_rule_of_3() {
        let ascii_quotes = r#"a**"b"**c"#;
        assert_eq!(plain(ascii_quotes, 120), vec![ascii_quotes]);
        assert!(
            !all_spans(ascii_quotes, 120)
                .iter()
                .any(|s| s.style.add_modifier.contains(Modifier::BOLD))
        );

        let snake = "foo_bar_baz";
        assert_eq!(plain(snake, 120), vec![snake]);
        assert!(
            !all_spans(snake, 120)
                .iter()
                .any(|s| s.style.add_modifier.contains(Modifier::ITALIC))
        );

        let emoji = "a**🚀**b";
        assert_eq!(plain(emoji, 120), vec![emoji]);
        assert!(
            !all_spans(emoji, 120)
                .iter()
                .any(|s| s.style.add_modifier.contains(Modifier::BOLD))
        );

        let pseudo_emoji = "a**㊗**b";
        assert_eq!(plain(pseudo_emoji, 120), vec!["a㊗b"]);
        let spans = all_spans(pseudo_emoji, 120);
        assert!(has_no_mod(&spans, "a", Modifier::BOLD));
        assert!(has_mod(&spans, "㊗", Modifier::BOLD));
        assert!(has_no_mod(&spans, "b", Modifier::BOLD));

        let rule3 = "*a**「b」*";
        assert_eq!(plain(rule3, 120), vec!["a**「b」"]);
        let spans = all_spans(rule3, 120);
        assert!(
            spans
                .iter()
                .any(|s| s.style.add_modifier.contains(Modifier::ITALIC))
        );
        assert!(
            !spans
                .iter()
                .any(|s| s.style.add_modifier.contains(Modifier::BOLD))
        );
    }

    #[test]
    fn cjk_emphasis_skips_code_and_escapes() {
        let inline_code = "想要`想要**“代码”**吗`吗";
        assert_eq!(plain(inline_code, 120), vec!["想要想要**“代码”**吗吗"]);
        assert!(has_no_mod(
            &all_spans(inline_code, 120),
            "想要**“代码”**吗",
            Modifier::BOLD
        ));

        let fenced = "```\n想要**“代码块”**吗\n```";
        assert_eq!(plain(fenced, 120), vec!["  想要**“代码块”**吗"]);

        let indented = "正文\n\n    想要**“缩进”**吗";
        let out = plain(indented, 120);
        assert!(out.iter().any(|l| l.contains("想要**“缩进”**吗")));

        let escaped_both = r"想要\*\*“转义”\*\*吗";
        assert_eq!(plain(escaped_both, 120), vec!["想要**“转义”**吗"]);
        assert!(!all_spans(escaped_both, 120).iter().any(|s| {
            s.style.add_modifier.contains(Modifier::BOLD)
                || s.style.add_modifier.contains(Modifier::ITALIC)
        }));

        let escaped_single = r"想要\*“转义”\*吗";
        assert_eq!(plain(escaped_single, 120), vec!["想要*“转义”*吗"]);
        assert!(!all_spans(escaped_single, 120).iter().any(|s| {
            s.style.add_modifier.contains(Modifier::BOLD)
                || s.style.add_modifier.contains(Modifier::ITALIC)
        }));

        let escaped_one = r"想要\**“转义”**吗";
        assert_eq!(plain(escaped_one, 120), vec!["想要**“转义”**吗"]);
        assert!(!all_spans(escaped_one, 120).iter().any(|s| {
            s.style.add_modifier.contains(Modifier::BOLD)
                || s.style.add_modifier.contains(Modifier::ITALIC)
        }));
    }

    #[test]
    fn cjk_emphasis_links_tables_math_and_sentinel_collision() {
        let link = "[想要**“链接”**吗](https://example.com/a**“b”**c)";
        assert_eq!(
            plain(link, 120),
            vec!["想要“链接”吗 (https://example.com/a**“b”**c)"]
        );
        let spans = all_spans(link, 120);
        assert!(has_mod(&spans, "“链接”", Modifier::BOLD));

        let table = "| col |\n|---|\n| **“甲”**乙 |";
        let out = plain(table, 120);
        assert!(out.iter().any(|l| l.contains("│ “甲”乙 │")));
        let spans = all_spans(table, 120);
        assert!(has_mod(&spans, "“甲”", Modifier::BOLD));
        assert!(has_no_mod(&spans, "乙", Modifier::BOLD));
        let math = "想要**“$x^2$”**吗";
        assert_eq!(plain(math, 120), vec!["想要“x²”吗"]);
        let spans = all_spans(math, 120);
        assert!(has_mod(&spans, "“", Modifier::BOLD));
        assert!(has_mod(&spans, "x²", Modifier::BOLD));
        assert!(has_mod(&spans, "”", Modifier::BOLD));

        let collision = "\u{2CF9}想要**“一”**吗";
        assert_eq!(plain(collision, 120), vec!["\u{2CF9}想要“一”吗"]);
        let spans = all_spans(collision, 120);
        assert!(has_mod(&spans, "“一”", Modifier::BOLD));
        assert!(!spans.iter().any(|s| s.content.contains('\u{2E30}')));
    }

    #[test]
    fn cjk_emphasis_never_leaks_sentinel_on_block_divergence() {
        let src = "- 步骤\n    ```\n    echo \"**成功**\"\n    ```";
        let out = plain(src, 80);
        assert!(out.iter().any(|l| l.contains("echo \"**成功**\"")));
        let spans = all_spans(src, 80);
        for s in &spans {
            assert!(
                !crate::ui::cjk_emphasis::SENTINEL_CANDIDATES
                    .iter()
                    .any(|&cand| s.content.contains(cand)),
                "sentinel leaked into span: {:?}",
                s.content
            );
        }
    }
}
