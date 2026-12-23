//! Zero-dependency LaTeX math parser and 1D/2D Unicode terminal renderer.

use crate::text::{gwidth, width};
use unicode_segmentation::UnicodeSegmentation;

const MAX_PARSE_DEPTH: usize = 64;

/// Renders a LaTeX math expression into a single-line Unicode string.
pub fn render_inline(tex: &str) -> String {
    let nodes = parse(tex);
    render_seq_inline(&nodes)
}

/// Renders a LaTeX math expression as 2D box-drawing lines fitting within `max_width`.
///
/// Falls back to wrapped `render_inline(tex)` if `max_width < 4` or if the 2D layout
/// exceeds `max_width`. Every returned line satisfies `crate::text::width(&line) <= max_width`.
pub fn render_display(tex: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return Vec::new();
    }
    let nodes = parse(tex);
    if nodes.is_empty() {
        return Vec::new();
    }

    if max_width >= 4 {
        let box2d = render_seq_box(&nodes);
        let lines: Vec<String> = box2d
            .lines
            .into_iter()
            .map(|l| l.trim_end().to_string())
            .collect();
        let actual_max = lines.iter().map(|l| width(l)).max().unwrap_or(0);
        if actual_max <= max_width {
            if lines.iter().all(|l| l.is_empty()) {
                return Vec::new();
            }
            return lines;
        }
    }

    let inline = render_seq_inline(&nodes);
    if inline.is_empty() {
        return Vec::new();
    }
    wrap_to_width(&inline, max_width)
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Command(String),
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Caret,
    Underscore,
    Ampersand,
    Newline,
    Space,
    Char(char),
}

fn tokenize(input: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.peek().copied() {
                Some('\\') => {
                    chars.next();
                    tokens.push(Token::Newline);
                }
                Some(next) if next.is_ascii_alphabetic() => {
                    let mut cmd = String::new();
                    while let Some(&ch) = chars.peek() {
                        if ch.is_ascii_alphabetic() {
                            cmd.push(ch);
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    tokens.push(Token::Command(cmd));
                }
                Some(next) => {
                    chars.next();
                    tokens.push(Token::Command(next.to_string()));
                }
                None => tokens.push(Token::Char('\\')),
            },
            '{' => tokens.push(Token::LBrace),
            '}' => tokens.push(Token::RBrace),
            '[' => tokens.push(Token::LBracket),
            ']' => tokens.push(Token::RBracket),
            '^' => tokens.push(Token::Caret),
            '_' => tokens.push(Token::Underscore),
            '&' => tokens.push(Token::Ampersand),
            ch if ch.is_whitespace() => {
                while chars.peek().is_some_and(|n| n.is_whitespace()) {
                    chars.next();
                }
                if !matches!(tokens.last(), Some(Token::Space)) {
                    tokens.push(Token::Space);
                }
            }
            ch => tokens.push(Token::Char(ch)),
        }
    }
    tokens
}

// ---------------------------------------------------------------------------
// AST & Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccentKind {
    Bar,
    Overline,
    Hat,
    Tilde,
    Vec,
    Dot,
    Ddot,
    Underline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MatrixKind {
    Plain,
    Paren,
    Bracket,
    Brace,
    Pipe,
    DoublePipe,
    Cases,
    Align,
    Gather,
}

#[derive(Debug, Clone)]
enum Node {
    Text(String),
    Space(usize),
    TextMode(String),
    BigOp {
        op: String,
    },
    Frac {
        num: Box<Node>,
        den: Box<Node>,
    },
    Binom {
        n: Box<Node>,
        k: Box<Node>,
    },
    Sqrt {
        index: Option<Box<Node>>,
        body: Box<Node>,
    },
    Script {
        base: Box<Node>,
        sub: Option<Box<Node>>,
        sup: Option<Box<Node>>,
    },
    Accent {
        kind: AccentKind,
        body: Box<Node>,
    },
    Delimited {
        left: String,
        body: Box<Node>,
        right: String,
    },
    Matrix {
        kind: MatrixKind,
        rows: Vec<Vec<Node>>,
    },
    Stack {
        top: Option<Box<Node>>,
        base: Box<Node>,
        bottom: Option<Box<Node>>,
    },
    Group(Vec<Node>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Eof,
    RBrace,
    RightDelim,
    Cell,
}

fn parse(input: &str) -> Vec<Node> {
    let tokens = tokenize(input);
    let mut p = Parser {
        tokens: &tokens,
        pos: 0,
    };
    p.parse_seq(Stop::Eof, 0)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn peek_non_space(&self) -> Option<&'a Token> {
        let mut i = self.pos;
        while let Some(t) = self.tokens.get(i) {
            if matches!(t, Token::Space) {
                i += 1;
            } else {
                return Some(t);
            }
        }
        None
    }

    fn next(&mut self) -> Option<&'a Token> {
        let t = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(t)
    }

    fn skip_spaces(&mut self) {
        while matches!(self.peek(), Some(Token::Space)) {
            self.pos += 1;
        }
    }

    fn at_stop(&self, stop: Stop) -> bool {
        match self.peek() {
            None => true,
            Some(Token::RBrace) => matches!(stop, Stop::RBrace | Stop::Cell),
            Some(Token::Ampersand | Token::Newline) => matches!(stop, Stop::Cell),
            Some(Token::Command(c)) if c == "right" => matches!(stop, Stop::RightDelim),
            Some(Token::Command(c)) if c == "end" => matches!(stop, Stop::Cell),
            _ => false,
        }
    }

    fn parse_seq(&mut self, stop: Stop, depth: usize) -> Vec<Node> {
        if depth > MAX_PARSE_DEPTH {
            return Vec::new();
        }
        let mut out = Vec::new();
        while !self.at_stop(stop) {
            match self.peek() {
                Some(Token::Space) => {
                    self.next();
                    out.push(Node::Space(1));
                }
                Some(Token::RBrace) => {
                    // Stray closing brace at top-level: skip safely.
                    self.next();
                }
                Some(Token::Caret) | Some(Token::Underscore) => {
                    let before = self.pos;
                    let base = Node::Text(String::new());
                    let node = self.parse_scripts(base, depth + 1);
                    if self.pos == before {
                        self.next();
                    }
                    out.push(node);
                }
                _ => {
                    let before = self.pos;
                    if let Some(atom) = self.parse_atom(depth + 1) {
                        let node = self.parse_scripts(atom, depth + 1);
                        out.push(node);
                    }
                    if self.pos == before {
                        self.next();
                    }
                }
            }
        }
        out
    }

    fn parse_scripts(&mut self, mut base: Node, depth: usize) -> Node {
        if depth > MAX_PARSE_DEPTH {
            return base;
        }
        let mut sub: Option<Box<Node>> = None;
        let mut sup: Option<Box<Node>> = None;
        while matches!(
            self.peek_non_space(),
            Some(Token::Caret | Token::Underscore)
        ) {
            self.skip_spaces();
            match self.next() {
                Some(Token::Underscore) => {
                    self.skip_spaces();
                    let arg = self.parse_single_arg(depth + 1);
                    sub = Some(Box::new(arg));
                }
                Some(Token::Caret) => {
                    self.skip_spaces();
                    let arg = self.parse_single_arg(depth + 1);
                    sup = Some(Box::new(arg));
                }
                _ => break,
            }
        }
        if sub.is_none() && sup.is_none() {
            return base;
        }
        if let Node::Script {
            base: inner_base,
            sub: prev_sub,
            sup: prev_sup,
        } = base
        {
            base = *inner_base;
            if sub.is_none() {
                sub = prev_sub;
            }
            if sup.is_none() {
                sup = prev_sup;
            }
        }
        Node::Script {
            base: Box::new(base),
            sub,
            sup,
        }
    }

    fn parse_single_arg(&mut self, depth: usize) -> Node {
        if depth > MAX_PARSE_DEPTH {
            return Node::Text(String::new());
        }
        self.skip_spaces();
        match self.peek() {
            Some(Token::LBrace) => {
                self.next();
                let nodes = self.parse_seq(Stop::RBrace, depth + 1);
                if matches!(self.peek(), Some(Token::RBrace)) {
                    self.next();
                }
                Node::Group(nodes)
            }
            Some(_) => self
                .parse_atom(depth + 1)
                .unwrap_or_else(|| Node::Text(String::new())),
            None => Node::Text(String::new()),
        }
    }

    fn parse_raw_group_text(&mut self) -> String {
        self.skip_spaces();
        if !matches!(self.peek(), Some(Token::LBrace)) {
            return match self.next() {
                Some(Token::Char(c)) => c.to_string(),
                Some(Token::Command(cmd)) => lookup_symbol(cmd)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("\\{cmd}")),
                _ => String::new(),
            };
        }
        self.next();
        let mut s = String::new();
        let mut brace_depth = 1usize;
        while let Some(t) = self.next() {
            match t {
                Token::LBrace => {
                    brace_depth += 1;
                    s.push('{');
                }
                Token::RBrace => {
                    brace_depth -= 1;
                    if brace_depth == 0 {
                        break;
                    }
                    s.push('}');
                }
                Token::Space => s.push(' '),
                Token::Char(c) => s.push(*c),
                Token::Caret => s.push('^'),
                Token::Underscore => s.push('_'),
                Token::LBracket => s.push('['),
                Token::RBracket => s.push(']'),
                Token::Ampersand => s.push('&'),
                Token::Newline => s.push(' '),
                Token::Command(cmd) => {
                    if let Some(sp) = spacing_cmd(cmd) {
                        s.push_str(sp);
                    } else if let Some(sym) = lookup_symbol(cmd) {
                        s.push_str(sym);
                    } else {
                        s.push('\\');
                        s.push_str(cmd);
                    }
                }
            }
        }
        s
    }

    fn parse_bracket_opt(&mut self, depth: usize) -> Option<Node> {
        self.skip_spaces();
        if !matches!(self.peek(), Some(Token::LBracket)) {
            return None;
        }
        self.next();
        let mut inner = Vec::new();
        while let Some(t) = self.peek() {
            if matches!(t, Token::RBracket | Token::RBrace) {
                break;
            }
            if matches!(t, Token::Space) {
                self.next();
                inner.push(Node::Space(1));
            } else if let Some(a) = self.parse_atom(depth + 1) {
                inner.push(self.parse_scripts(a, depth + 1));
            } else {
                break;
            }
        }
        if matches!(self.peek(), Some(Token::RBracket)) {
            self.next();
        }
        Some(Node::Group(inner))
    }

    fn parse_delimiter(&mut self) -> String {
        self.skip_spaces();
        match self.next() {
            Some(Token::Char('.')) => String::new(),
            Some(Token::Char(c)) => c.to_string(),
            Some(Token::LBracket) => "[".to_string(),
            Some(Token::RBracket) => "]".to_string(),
            Some(Token::Command(cmd)) => match cmd.as_str() {
                "." => String::new(),
                "{" => "{".to_string(),
                "}" => "}".to_string(),
                "|" => "‖".to_string(),
                _ => lookup_symbol(cmd)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("\\{cmd}")),
            },
            _ => String::new(),
        }
    }

    fn parse_atom(&mut self, depth: usize) -> Option<Node> {
        if depth > MAX_PARSE_DEPTH {
            return None;
        }
        let tok = self.next()?;
        match tok {
            Token::LBrace => {
                let inner = self.parse_seq(Stop::RBrace, depth + 1);
                if matches!(self.peek(), Some(Token::RBrace)) {
                    self.next();
                }
                Some(Node::Group(inner))
            }
            Token::RBrace => None,
            Token::LBracket => Some(Node::Text("[".to_string())),
            Token::RBracket => Some(Node::Text("]".to_string())),
            Token::Ampersand => Some(Node::Text("&".to_string())),
            Token::Newline => Some(Node::Space(1)),
            Token::Space => Some(Node::Space(1)),
            Token::Caret | Token::Underscore => None,
            Token::Char('\'') => Some(Node::Text("′".to_string())),
            Token::Char(c) => Some(Node::Text(c.to_string())),
            Token::Command(cmd) => Some(self.parse_command(cmd, depth)),
        }
    }

    fn parse_command(&mut self, cmd: &str, depth: usize) -> Node {
        if let Some(sp) = spacing_cmd(cmd) {
            return if sp.is_empty() {
                Node::Text(String::new())
            } else {
                Node::Space(sp.len())
            };
        }

        match cmd {
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let num = self.parse_single_arg(depth + 1);
                let den = self.parse_single_arg(depth + 1);
                Node::Frac {
                    num: Box::new(num),
                    den: Box::new(den),
                }
            }
            "binom" | "dbinom" | "tbinom" => {
                let n = self.parse_single_arg(depth + 1);
                let k = self.parse_single_arg(depth + 1);
                Node::Binom {
                    n: Box::new(n),
                    k: Box::new(k),
                }
            }
            "sqrt" => {
                let index = self.parse_bracket_opt(depth + 1).map(Box::new);
                let body = self.parse_single_arg(depth + 1);
                Node::Sqrt {
                    index,
                    body: Box::new(body),
                }
            }
            "overset" | "stackrel" => {
                let top = self.parse_single_arg(depth + 1);
                let base = self.parse_single_arg(depth + 1);
                Node::Stack {
                    top: Some(Box::new(top)),
                    base: Box::new(base),
                    bottom: None,
                }
            }
            "underset" => {
                let bottom = self.parse_single_arg(depth + 1);
                let base = self.parse_single_arg(depth + 1);
                Node::Stack {
                    top: None,
                    base: Box::new(base),
                    bottom: Some(Box::new(bottom)),
                }
            }
            "bar" => Node::Accent {
                kind: AccentKind::Bar,
                body: Box::new(self.parse_single_arg(depth + 1)),
            },
            "overline" => Node::Accent {
                kind: AccentKind::Overline,
                body: Box::new(self.parse_single_arg(depth + 1)),
            },
            "underline" => Node::Accent {
                kind: AccentKind::Underline,
                body: Box::new(self.parse_single_arg(depth + 1)),
            },
            "hat" | "widehat" => Node::Accent {
                kind: AccentKind::Hat,
                body: Box::new(self.parse_single_arg(depth + 1)),
            },
            "tilde" | "widetilde" => Node::Accent {
                kind: AccentKind::Tilde,
                body: Box::new(self.parse_single_arg(depth + 1)),
            },
            "vec" => Node::Accent {
                kind: AccentKind::Vec,
                body: Box::new(self.parse_single_arg(depth + 1)),
            },
            "dot" => Node::Accent {
                kind: AccentKind::Dot,
                body: Box::new(self.parse_single_arg(depth + 1)),
            },
            "ddot" => Node::Accent {
                kind: AccentKind::Ddot,
                body: Box::new(self.parse_single_arg(depth + 1)),
            },
            "left" => {
                let left = self.parse_delimiter();
                let inner = self.parse_seq(Stop::RightDelim, depth + 1);
                let right = if matches!(self.peek(), Some(Token::Command(c)) if c == "right") {
                    self.next();
                    self.parse_delimiter()
                } else {
                    String::new()
                };
                Node::Delimited {
                    left,
                    body: Box::new(Node::Group(inner)),
                    right,
                }
            }
            "right" | "big" | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "Bigl" | "Bigr"
            | "biggl" | "biggr" | "Biggl" | "Biggr" | "middle" => {
                Node::Text(self.parse_delimiter())
            }
            "text" | "textrm" | "textbf" | "textit" | "mbox" | "hbox" => {
                Node::TextMode(self.parse_raw_group_text())
            }
            "operatorname" => {
                let star = if matches!(self.peek(), Some(Token::Char('*'))) {
                    self.next();
                    true
                } else {
                    false
                };
                let name = self.parse_raw_group_text();
                if star {
                    Node::BigOp { op: name }
                } else {
                    Node::Text(name)
                }
            }
            "mathrm" | "mathbf" | "mathit" | "mathsf" | "mathtt" | "boldsymbol" | "bm"
            | "cancel" | "boxed" => self.parse_single_arg(depth + 1),
            "color" | "textcolor" => {
                let _color = self.parse_raw_group_text();
                self.parse_single_arg(depth + 1)
            }
            "mathbb" => {
                let raw = self.parse_raw_group_text();
                Node::Text(raw.chars().map(map_blackboard).collect())
            }
            "mathcal" | "mathscr" => {
                let raw = self.parse_raw_group_text();
                Node::Text(raw.chars().map(map_calligraphic).collect())
            }
            "pmod" => {
                let inner = render_node_inline(&self.parse_single_arg(depth + 1));
                Node::Text(format!(" (mod {inner})"))
            }
            "not" => self.parse_not(),
            "begin" => self.parse_env(depth + 1),
            "end" => {
                let _ = self.parse_raw_group_text();
                Node::Text(String::new())
            }
            "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle" | "limits"
            | "nolimits" | "relax" | "nonumber" | "notag" => Node::Text(String::new()),
            "label" | "hspace" | "vspace" | "phantom" | "hphantom" => {
                let _ = self.parse_raw_group_text();
                Node::Text(String::new())
            }
            "tag" => {
                let t = self.parse_raw_group_text();
                Node::Text(format!(" ({t})"))
            }
            _ => {
                if let Some(op) = big_op_symbol(cmd) {
                    Node::BigOp { op: op.to_string() }
                } else if let Some(sym) = lookup_symbol(cmd) {
                    Node::Text(sym.to_string())
                } else if is_function_name(cmd) {
                    Node::Text(cmd.to_string())
                } else {
                    Node::Text(format!("\\{cmd}"))
                }
            }
        }
    }

    fn parse_not(&mut self) -> Node {
        self.skip_spaces();
        match self.peek() {
            Some(Token::Char('=')) => {
                self.next();
                Node::Text("≠".to_string())
            }
            Some(Token::Char('<')) => {
                self.next();
                Node::Text("≮".to_string())
            }
            Some(Token::Char('>')) => {
                self.next();
                Node::Text("≯".to_string())
            }
            Some(Token::Command(c)) => {
                let rep = match c.as_str() {
                    "equiv" => Some("≢"),
                    "in" => Some("∉"),
                    "ni" => Some("∌"),
                    "subset" => Some("⊄"),
                    "subseteq" => Some("⊈"),
                    "supset" => Some("⊅"),
                    "supseteq" => Some("⊉"),
                    "leq" | "le" => Some("≰"),
                    "geq" | "ge" => Some("≱"),
                    "approx" => Some("≉"),
                    "sim" => Some("≁"),
                    "cong" => Some("≇"),
                    "mid" => Some("∤"),
                    "exists" => Some("∄"),
                    _ => None,
                };
                if let Some(s) = rep {
                    self.next();
                    Node::Text(s.to_string())
                } else {
                    Node::Text("¬".to_string())
                }
            }
            _ => Node::Text("¬".to_string()),
        }
    }

    fn parse_env(&mut self, depth: usize) -> Node {
        let env = self.parse_raw_group_text();
        if env == "array" {
            let _col_spec = self.parse_raw_group_text();
        }
        let kind = match env.as_str() {
            "pmatrix" => MatrixKind::Paren,
            "bmatrix" => MatrixKind::Bracket,
            "Bmatrix" => MatrixKind::Brace,
            "vmatrix" => MatrixKind::Pipe,
            "Vmatrix" => MatrixKind::DoublePipe,
            "cases" => MatrixKind::Cases,
            "aligned" | "align" | "align*" | "aligned*" | "split" | "eqnarray" | "eqnarray*" => {
                MatrixKind::Align
            }
            "gather" | "gather*" => MatrixKind::Gather,
            _ => MatrixKind::Plain,
        };

        let mut rows: Vec<Vec<Node>> = Vec::new();
        let mut cur_row: Vec<Node> = Vec::new();
        loop {
            let cell_nodes = self.parse_seq(Stop::Cell, depth + 1);
            cur_row.push(Node::Group(cell_nodes));
            match self.peek() {
                Some(Token::Ampersand) => {
                    self.next();
                }
                Some(Token::Newline) => {
                    self.next();
                    self.skip_newline_length_opt();
                    rows.push(std::mem::take(&mut cur_row));
                }
                Some(Token::Command(c)) if c == "end" => {
                    self.next();
                    let _end_name = self.parse_raw_group_text();
                    rows.push(cur_row);
                    break;
                }
                _ => {
                    rows.push(cur_row);
                    break;
                }
            }
        }
        // Drop trailing completely empty row caused by trailing `\\`.
        if rows.len() > 1
            && rows
                .last()
                .is_some_and(|r| r.len() == 1 && is_empty_node(&r[0]))
        {
            rows.pop();
        }
        Node::Matrix { kind, rows }
    }

    /// Consumes optional `[2pt]` spacing after `\\` when it looks like a TeX dimension.
    fn skip_newline_length_opt(&mut self) {
        if matches!(self.peek(), Some(Token::Char('*'))) {
            self.next();
        }
        let mut look = self.pos;
        while matches!(self.tokens.get(look), Some(Token::Space)) {
            look += 1;
        }
        if !matches!(self.tokens.get(look), Some(Token::LBracket)) {
            return;
        }
        let mut j = look + 1;
        let mut buf = String::new();
        while let Some(tok) = self.tokens.get(j) {
            match tok {
                Token::RBracket => {
                    let t = buf.trim();
                    let is_dim = t.ends_with("pt")
                        || t.ends_with("em")
                        || t.ends_with("ex")
                        || t.ends_with("mm")
                        || t.ends_with("cm")
                        || t.ends_with("in");
                    if is_dim && !t.contains(',') {
                        self.pos = j + 1;
                    }
                    return;
                }
                Token::Char(c) => buf.push(*c),
                Token::Space => buf.push(' '),
                _ => return,
            }
            j += 1;
        }
    }
}

fn is_empty_node(node: &Node) -> bool {
    match node {
        Node::Text(s) | Node::TextMode(s) => s.trim().is_empty(),
        Node::Space(_) => true,
        Node::Group(ns) => ns.iter().all(is_empty_node),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// 1D Inline Renderer
// ---------------------------------------------------------------------------

fn render_seq_inline(nodes: &[Node]) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    let mut prev_big_op = false;
    for node in nodes {
        if let Node::Space(_) = node {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if let Node::TextMode(s) = node {
            if pending_space && !out.ends_with(' ') && !s.starts_with(' ') {
                out.push(' ');
            }
            pending_space = false;
            prev_big_op = false;
            out.push_str(s);
            continue;
        }
        let part = render_node_inline(node);
        if part.is_empty() {
            continue;
        }
        let need_gap = pending_space || (prev_big_op && !starts_with_tight_punct(&part));
        if need_gap
            && !out.is_empty()
            && !out.ends_with(' ')
            && !out.ends_with('(')
            && !out.ends_with('[')
            && !starts_with_tight_punct(&part)
        {
            out.push(' ');
        }
        pending_space = false;
        prev_big_op = is_big_op_node(node);
        out.push_str(&part);
    }
    out.trim_matches(' ').to_string()
}

fn is_big_op_node(node: &Node) -> bool {
    match node {
        Node::BigOp { .. } => true,
        Node::Script { base, .. } => matches!(base.as_ref(), Node::BigOp { .. }),
        _ => false,
    }
}

fn starts_with_tight_punct(s: &str) -> bool {
    matches!(
        s.chars().next(),
        Some(')' | ']' | ',' | '.' | ';' | ':' | '!' | '?' | '′')
    )
}

fn render_node_inline(node: &Node) -> String {
    match node {
        Node::Text(s) | Node::TextMode(s) => s.clone(),
        Node::Space(n) => " ".repeat(*n),
        Node::BigOp { op } => op.clone(),
        Node::Group(ns) => render_seq_inline(ns),
        Node::Frac { num, den } => {
            let n = render_node_inline(num);
            let d = render_node_inline(den);
            let n_fmt = maybe_wrap_inline(&n, false);
            let d_fmt = maybe_wrap_inline(&d, true);
            format!("{n_fmt}/{d_fmt}")
        }
        Node::Binom { n, k } => {
            let ns = render_node_inline(n);
            let ks = render_node_inline(k);
            format!("binom({ns}, {ks})")
        }
        Node::Sqrt { index, body } => {
            let b = render_node_inline(body);
            let b_fmt = if needs_sqrt_parens(&b) {
                format!("({b})")
            } else {
                b
            };
            match index {
                Some(idx) => {
                    let is = render_node_inline(idx);
                    if let Some(sup) = to_unicode_sup(&is) {
                        format!("{sup}√{b_fmt}")
                    } else {
                        format!("root({is}, {b_fmt})")
                    }
                }
                None => format!("√{b_fmt}"),
            }
        }
        Node::Script { base, sub, sup } => {
            let mut out = render_node_inline(base);
            if let Some(s) = sub {
                let raw = render_node_inline(s);
                if !raw.is_empty() {
                    out.push_str(&format_sub_inline(&raw));
                }
            }
            if let Some(s) = sup {
                let raw = render_node_inline(s);
                if !raw.is_empty() {
                    out.push_str(&format_sup_inline(&raw));
                }
            }
            out
        }
        Node::Accent { kind, body } => {
            let inner = render_node_inline(body);
            apply_accent_inline(*kind, &inner)
        }
        Node::Delimited { left, body, right } => {
            let inner = render_node_inline(body);
            format!("{left}{inner}{right}")
        }
        Node::Stack { top, base, bottom } => {
            let b = render_node_inline(base);
            match (top, bottom) {
                (Some(t), None) => format!("{b}({})", render_node_inline(t)),
                (None, Some(bot)) => format!("{b}({})", render_node_inline(bot)),
                _ => b,
            }
        }
        Node::Matrix { kind, rows } => render_matrix_inline(*kind, rows),
    }
}

fn render_matrix_inline(kind: MatrixKind, rows: &[Vec<Node>]) -> String {
    let row_strs: Vec<String> = rows
        .iter()
        .map(|row| {
            let cells: Vec<String> = row.iter().map(render_node_inline).collect();
            match kind {
                MatrixKind::Align => join_align_cells_inline(&cells),
                _ => cells.join(", "),
            }
        })
        .collect();
    let joined = row_strs.join("; ");
    match kind {
        MatrixKind::Paren => format!("({joined})"),
        MatrixKind::Bracket | MatrixKind::Plain => format!("[{joined}]"),
        MatrixKind::Brace | MatrixKind::Cases => format!("{{{joined}}}"),
        MatrixKind::Pipe => format!("|{joined}|"),
        MatrixKind::DoublePipe => format!("‖{joined}‖"),
        MatrixKind::Align | MatrixKind::Gather => joined,
    }
}

fn join_align_cells_inline(cells: &[String]) -> String {
    let mut out = String::new();
    for c in cells {
        let t = c.trim();
        if t.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(t);
    }
    out
}

fn apply_accent_inline(kind: AccentKind, inner: &str) -> String {
    let mut graphemes = inner.graphemes(true);
    let is_single = graphemes.next().is_some() && graphemes.next().is_none();
    if is_single {
        let mark = match kind {
            AccentKind::Bar | AccentKind::Overline => "\u{0304}",
            AccentKind::Hat => "\u{0302}",
            AccentKind::Tilde => "\u{0303}",
            AccentKind::Vec => "\u{20D7}",
            AccentKind::Dot => "\u{0307}",
            AccentKind::Ddot => "\u{0308}",
            AccentKind::Underline => "\u{0332}",
        };
        return format!("{inner}{mark}");
    }
    match kind {
        AccentKind::Bar | AccentKind::Overline => format!("bar({inner})"),
        AccentKind::Hat => format!("hat({inner})"),
        AccentKind::Tilde => format!("tilde({inner})"),
        AccentKind::Vec => format!("vec({inner})"),
        AccentKind::Dot => format!("dot({inner})"),
        AccentKind::Ddot => format!("ddot({inner})"),
        AccentKind::Underline => inner.to_string(),
    }
}

fn is_already_grouped(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let close = match first {
        '(' => ')',
        '[' => ']',
        _ => return false,
    };
    let mut depth = 1usize;
    let mut it = chars.peekable();
    while let Some(c) = it.next() {
        if c == first {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return it.peek().is_none();
            }
        }
    }
    false
}

fn has_top_level_op(s: &str, treat_leading_minus_as_op: bool) -> bool {
    let mut depth = 0usize;
    for (idx, c) in s.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            ' ' | '+' | '×' | '·' | '÷' | '/' | '=' | '≠' | '<' | '>' | '≤' | '≥' | '≈' | '±'
            | '∓' | ',' | ';' | '⊕' | '⊗' | '∧' | '∨' | '∪' | '∩' | '→' | '∈' => {
                return true;
            }
            '-' | '−' if idx > 0 || treat_leading_minus_as_op => return true,
            _ => {}
        }
    }
    false
}

fn maybe_wrap_inline(s: &str, is_denom: bool) -> String {
    if s.is_empty() || is_already_grouped(s) {
        return s.to_string();
    }
    if has_top_level_op(s, is_denom) {
        format!("({s})")
    } else {
        s.to_string()
    }
}

fn needs_sqrt_parens(s: &str) -> bool {
    if s.is_empty() || is_already_grouped(s) {
        return false;
    }
    has_top_level_op(s, true)
}

pub(super) fn format_sup_inline(s: &str) -> String {
    if let Some(u) = to_unicode_sup(s) {
        return u;
    }
    format_fallback_script('^', s)
}

pub(super) fn format_sub_inline(s: &str) -> String {
    if let Some(u) = to_unicode_sub(s) {
        return u;
    }
    format_fallback_script('_', s)
}

fn format_fallback_script(marker: char, s: &str) -> String {
    let mut g = s.graphemes(true);
    let is_single = g.next().is_some() && g.next().is_none();
    if is_single || is_already_grouped(s) {
        format!("{marker}{s}")
    } else {
        format!("{marker}({s})")
    }
}

// ---------------------------------------------------------------------------
// 2D Box-Drawing Renderer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Box2d {
    lines: Vec<String>,
    width: usize,
    baseline: usize,
}

impl Box2d {
    fn from_line(s: String) -> Self {
        let w = width(&s);
        Self {
            lines: vec![s],
            width: w,
            baseline: 0,
        }
    }

    fn empty() -> Self {
        Self {
            lines: vec![String::new()],
            width: 0,
            baseline: 0,
        }
    }

    fn pad_to(&self, target_w: usize, center: bool) -> Vec<String> {
        self.lines
            .iter()
            .map(|l| {
                let lw = width(l);
                let pad = target_w.saturating_sub(lw);
                if pad == 0 {
                    l.clone()
                } else if center {
                    let lp = pad / 2;
                    let rp = pad - lp;
                    format!("{}{l}{}", " ".repeat(lp), " ".repeat(rp))
                } else {
                    format!("{l}{}", " ".repeat(pad))
                }
            })
            .collect()
    }

    fn align_right(&self, target_w: usize) -> Vec<String> {
        self.lines
            .iter()
            .map(|l| {
                let lw = width(l);
                let pad = target_w.saturating_sub(lw);
                format!("{}{l}", " ".repeat(pad))
            })
            .collect()
    }
}

fn hcat(boxes: Vec<Box2d>) -> Box2d {
    if boxes.is_empty() {
        return Box2d::empty();
    }
    let above = boxes.iter().map(|b| b.baseline).max().unwrap_or(0);
    let below = boxes
        .iter()
        .map(|b| b.lines.len().saturating_sub(1 + b.baseline))
        .max()
        .unwrap_or(0);
    let height = above + 1 + below;
    let total_width: usize = boxes.iter().map(|b| b.width).sum();
    let mut lines = vec![String::new(); height];

    for b in &boxes {
        let top_pad = above - b.baseline;
        let padded = b.pad_to(b.width, false);
        let blank = " ".repeat(b.width);
        for (r, row) in lines.iter_mut().enumerate() {
            if r >= top_pad && r - top_pad < padded.len() {
                row.push_str(&padded[r - top_pad]);
            } else {
                row.push_str(&blank);
            }
        }
    }

    Box2d {
        lines,
        width: total_width,
        baseline: above,
    }
}

fn vcat_centered(top: Option<Box2d>, mid: Box2d, bottom: Option<Box2d>) -> Box2d {
    let w = top
        .as_ref()
        .map_or(0, |b| b.width)
        .max(mid.width)
        .max(bottom.as_ref().map_or(0, |b| b.width));
    let mut lines = Vec::new();
    let mut baseline = mid.baseline;
    if let Some(t) = top {
        baseline += t.lines.len();
        lines.extend(t.pad_to(w, true));
    }
    lines.extend(mid.pad_to(w, true));
    if let Some(b) = bottom {
        lines.extend(b.pad_to(w, true));
    }
    Box2d {
        lines,
        width: w,
        baseline,
    }
}

fn render_seq_box(nodes: &[Node]) -> Box2d {
    let mut items: Vec<Box2d> = Vec::new();
    let mut text_buf = String::new();
    let mut pending_space = false;
    let mut prev_big_op = false;

    let flush_text = |items: &mut Vec<Box2d>, buf: &mut String| {
        if !buf.is_empty() {
            items.push(Box2d::from_line(std::mem::take(buf)));
        }
    };

    for node in nodes {
        if let Node::Space(_) = node {
            if !items.is_empty() || !text_buf.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if let Node::TextMode(s) = node {
            if pending_space && !text_buf.ends_with(' ') && !s.starts_with(' ') {
                text_buf.push(' ');
            }
            pending_space = false;
            prev_big_op = false;
            text_buf.push_str(s);
            continue;
        }
        if is_inline_only_box_node(node) {
            let part = render_node_inline(node);
            if part.is_empty() {
                continue;
            }
            let need_gap = pending_space || (prev_big_op && !starts_with_tight_punct(&part));
            if need_gap
                && (!items.is_empty() || !text_buf.is_empty())
                && !text_buf.ends_with(' ')
                && !text_buf.ends_with('(')
                && !text_buf.ends_with('[')
                && !starts_with_tight_punct(&part)
            {
                text_buf.push(' ');
            }
            pending_space = false;
            prev_big_op = is_big_op_node(node);
            text_buf.push_str(&part);
            continue;
        }

        let b = render_node_box(node);
        if b.width == 0 && b.lines.iter().all(|l| l.is_empty()) {
            continue;
        }
        let need_gap = pending_space || prev_big_op;
        if need_gap
            && (!items.is_empty() || !text_buf.is_empty())
            && !text_buf.ends_with(' ')
            && !text_buf.ends_with('(')
            && !text_buf.ends_with('[')
        {
            text_buf.push(' ');
        }
        pending_space = false;
        prev_big_op = is_big_op_node(node);
        flush_text(&mut items, &mut text_buf);
        items.push(b);
    }
    flush_text(&mut items, &mut text_buf);
    if items.is_empty() {
        Box2d::empty()
    } else if items.len() == 1 {
        items.into_iter().next().unwrap_or_else(Box2d::empty)
    } else {
        hcat(items)
    }
}

fn is_inline_only_box_node(node: &Node) -> bool {
    match node {
        Node::Text(_) | Node::TextMode(_) | Node::Space(_) => true,
        Node::Script { base, sub, sup } => {
            !matches!(base.as_ref(), Node::BigOp { .. })
                && is_inline_only_box_node(base)
                && sub.as_deref().is_none_or(is_inline_only_box_node)
                && sup.as_deref().is_none_or(is_inline_only_box_node)
        }
        Node::Group(ns) => ns.iter().all(is_inline_only_box_node),
        _ => false,
    }
}

fn render_node_box(node: &Node) -> Box2d {
    match node {
        Node::Text(s) | Node::TextMode(s) => Box2d::from_line(s.clone()),
        Node::Space(n) => Box2d::from_line(" ".repeat(*n)),
        Node::BigOp { op } => Box2d::from_line(op.clone()),
        Node::Group(ns) => render_seq_box(ns),
        Node::Frac { num, den } => {
            let n = render_node_box(num);
            let d = render_node_box(den);
            let w = n.width.max(d.width).max(1);
            let bar = Box2d::from_line("─".repeat(w));
            vcat_centered(Some(n), bar, Some(d))
        }
        Node::Binom { n, k } => {
            let nb = render_node_box(n);
            let kb = render_node_box(k);
            let w = nb.width.max(kb.width).max(1);
            let mut lines = nb.pad_to(w, true);
            lines.extend(kb.pad_to(w, true));
            let body = Box2d {
                baseline: nb.lines.len().saturating_sub(1),
                lines,
                width: w,
            };
            wrap_delimiters("(", body, ")")
        }
        Node::Sqrt { index, body } => {
            let b = render_node_box(body);
            if b.lines.len() <= 1 {
                let inline_b = b.lines.into_iter().next().unwrap_or_default();
                let b_fmt = if needs_sqrt_parens(&inline_b) {
                    format!("({inline_b})")
                } else {
                    inline_b
                };
                let s = match index {
                    Some(idx) => {
                        let is = render_node_inline(idx);
                        if let Some(sup) = to_unicode_sup(&is) {
                            format!("{sup}√{b_fmt}")
                        } else {
                            format!("root({is}, {b_fmt})")
                        }
                    }
                    None => format!("√{b_fmt}"),
                };
                return Box2d::from_line(s);
            }
            render_multiline_sqrt(index.as_deref(), b)
        }
        Node::Script { base, sub, sup } => {
            if let Node::BigOp { op } = base.as_ref() {
                let op_box = Box2d::from_line(op.clone());
                let sup_box = sup.as_deref().map(render_node_box);
                let sub_box = sub.as_deref().map(render_node_box);
                return vcat_centered(sup_box, op_box, sub_box);
            }
            let base_box = render_node_box(base);
            if base_box.lines.len() <= 1 {
                let mut line = base_box.lines.into_iter().next().unwrap_or_default();
                if let Some(s) = sub {
                    let raw = render_node_inline(s);
                    if !raw.is_empty() {
                        line.push_str(&format_sub_inline(&raw));
                    }
                }
                if let Some(s) = sup {
                    let raw = render_node_inline(s);
                    if !raw.is_empty() {
                        line.push_str(&format_sup_inline(&raw));
                    }
                }
                return Box2d::from_line(line);
            }
            attach_scripts_multiline(base_box, sub.as_deref(), sup.as_deref())
        }
        Node::Accent { kind, body } => {
            let b = render_node_box(body);
            if b.lines.len() <= 1 {
                let inner = b.lines.into_iter().next().unwrap_or_default();
                return Box2d::from_line(apply_accent_inline(*kind, &inner));
            }
            match kind {
                AccentKind::Overline | AccentKind::Bar => {
                    let bar = Box2d::from_line("─".repeat(b.width.max(1)));
                    vcat_centered(Some(bar), b, None)
                }
                AccentKind::Underline => {
                    let bar = Box2d::from_line("─".repeat(b.width.max(1)));
                    vcat_centered(None, b, Some(bar))
                }
                _ => b,
            }
        }
        Node::Delimited { left, body, right } => {
            let b = render_node_box(body);
            wrap_delimiters(left, b, right)
        }
        Node::Stack { top, base, bottom } => {
            let b = render_node_box(base);
            let t = top.as_deref().map(render_node_box);
            let bot = bottom.as_deref().map(render_node_box);
            vcat_centered(t, b, bot)
        }
        Node::Matrix { kind, rows } => render_matrix_box(*kind, rows),
    }
}

fn attach_scripts_multiline(mut base: Box2d, sub: Option<&Node>, sup: Option<&Node>) -> Box2d {
    let sub_str = sub
        .map(render_node_inline)
        .filter(|s| !s.is_empty())
        .map(|s| format_sub_inline(&s))
        .unwrap_or_default();
    let sup_str = sup
        .map(render_node_inline)
        .filter(|s| !s.is_empty())
        .map(|s| format_sup_inline(&s))
        .unwrap_or_default();
    let extra_w = width(&sub_str).max(width(&sup_str));
    if extra_w == 0 {
        return base;
    }
    let last = base.lines.len() - 1;
    let mut new_lines = base.pad_to(base.width, false);
    if !sup_str.is_empty() {
        new_lines[0].push_str(&sup_str);
    }
    if !sub_str.is_empty() {
        new_lines[last].push_str(&sub_str);
    }
    base.lines = new_lines;
    base.width += extra_w;
    base
}

fn render_multiline_sqrt(index: Option<&Node>, body: Box2d) -> Box2d {
    let idx_str = index
        .map(render_node_inline)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let idx_w = width(&idx_str);
    let left_pad = idx_w.max(1);
    let w = body.width.max(1);

    let mut lines = Vec::with_capacity(body.lines.len() + 1);
    let top_prefix = if idx_str.is_empty() {
        " ".repeat(left_pad)
    } else {
        idx_str
    };
    lines.push(format!("{top_prefix}┌{}", "─".repeat(w)));

    let padded = body.pad_to(w, false);
    let last = padded.len() - 1;
    for (i, row) in padded.into_iter().enumerate() {
        if i == last {
            let lead = " ".repeat(left_pad.saturating_sub(1));
            lines.push(format!("{lead}╲│{row}"));
        } else {
            lines.push(format!("{}│{row}", " ".repeat(left_pad)));
        }
    }

    Box2d {
        lines,
        width: left_pad + 1 + w,
        baseline: body.baseline + 1,
    }
}

fn wrap_delimiters(left: &str, body: Box2d, right: &str) -> Box2d {
    let h = body.lines.len();
    if h <= 1 {
        let mut items = Vec::new();
        if !left.is_empty() {
            items.push(Box2d::from_line(left.to_string()));
        }
        items.push(body);
        if !right.is_empty() {
            items.push(Box2d::from_line(right.to_string()));
        }
        return hcat(items);
    }

    let left_col = scale_delimiter(left, h, true);
    let right_col = scale_delimiter(right, h, false);
    let lw = left_col.as_ref().map_or(0, |c| width(c[0]));
    let rw = right_col.as_ref().map_or(0, |c| width(c[0]));
    let space_l = usize::from(lw > 0 && !matches!(left, "|" | "‖"));
    let space_r = usize::from(rw > 0 && !matches!(right, "|" | "‖"));

    let mut lines = Vec::with_capacity(h);
    let padded = body.pad_to(body.width, false);
    for (i, row) in padded.into_iter().enumerate() {
        let mut s = String::new();
        if let Some(lc) = &left_col {
            s.push_str(lc[i]);
            if space_l > 0 {
                s.push(' ');
            }
        }
        s.push_str(&row);
        if let Some(rc) = &right_col {
            if space_r > 0 {
                s.push(' ');
            }
            s.push_str(rc[i]);
        }
        lines.push(s);
    }

    Box2d {
        lines,
        width: lw + space_l + body.width + space_r + rw,
        baseline: body.baseline,
    }
}

fn scale_delimiter(delim: &str, h: usize, is_left: bool) -> Option<Vec<&'static str>> {
    if delim.is_empty() {
        return None;
    }
    let col = match (delim, is_left) {
        ("(", true) => {
            if h == 2 {
                vec!["⎛", "⎝"]
            } else {
                let mut v = vec!["⎛"];
                v.extend(std::iter::repeat_n("⎜", h - 2));
                v.push("⎝");
                v
            }
        }
        (")", false) => {
            if h == 2 {
                vec!["⎞", "⎠"]
            } else {
                let mut v = vec!["⎞"];
                v.extend(std::iter::repeat_n("⎟", h - 2));
                v.push("⎠");
                v
            }
        }
        ("[", true) => {
            if h == 2 {
                vec!["⎡", "⎣"]
            } else {
                let mut v = vec!["⎡"];
                v.extend(std::iter::repeat_n("⎢", h - 2));
                v.push("⎣");
                v
            }
        }
        ("]", _) if !is_left => {
            if h == 2 {
                vec!["⎤", "⎦"]
            } else {
                let mut v = vec!["⎤"];
                v.extend(std::iter::repeat_n("⎥", h - 2));
                v.push("⎦");
                v
            }
        }
        ("{", _) if is_left => {
            if h == 2 {
                vec!["⎧", "⎩"]
            } else {
                let mid = h / 2;
                (0..h)
                    .map(|i| {
                        if i == 0 {
                            "⎧"
                        } else if i + 1 == h {
                            "⎩"
                        } else if i == mid {
                            "⎨"
                        } else {
                            "⎪"
                        }
                    })
                    .collect()
            }
        }
        ("}", _) if !is_left => {
            if h == 2 {
                vec!["⎫", "⎭"]
            } else {
                let mid = h / 2;
                (0..h)
                    .map(|i| {
                        if i == 0 {
                            "⎫"
                        } else if i + 1 == h {
                            "⎭"
                        } else if i == mid {
                            "⎬"
                        } else {
                            "⎪"
                        }
                    })
                    .collect()
            }
        }
        ("|", _) => vec!["│"; h],
        ("‖", _) => vec!["║"; h],
        _ => {
            let sym = match delim {
                "(" => "(",
                ")" => ")",
                "[" => "[",
                "]" => "]",
                "{" => "{",
                "}" => "}",
                "⟨" => "⟨",
                "⟩" => "⟩",
                "⌊" => "⌊",
                "⌋" => "⌋",
                "⌈" => "⌈",
                "⌉" => "⌉",
                _ => "│",
            };
            let mid = h / 2;
            (0..h).map(|i| if i == mid { sym } else { " " }).collect()
        }
    };
    Some(col)
}

fn render_matrix_box(kind: MatrixKind, rows: &[Vec<Node>]) -> Box2d {
    if rows.is_empty() {
        return Box2d::empty();
    }
    let ncols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if ncols == 0 {
        return Box2d::empty();
    }

    let cell_boxes: Vec<Vec<Box2d>> = rows
        .iter()
        .map(|r| {
            (0..ncols)
                .map(|c| r.get(c).map_or_else(Box2d::empty, render_node_box))
                .collect()
        })
        .collect();
    let mut col_widths = vec![0usize; ncols];
    for r in &cell_boxes {
        for (c, b) in r.iter().enumerate() {
            col_widths[c] = col_widths[c].max(b.width);
        }
    }

    let gap = match kind {
        MatrixKind::Align => 1,
        _ => 2,
    };

    let mut row_boxes = Vec::with_capacity(cell_boxes.len());
    for r in cell_boxes {
        let mut aligned_cells = Vec::with_capacity(ncols);
        for (c, b) in r.into_iter().enumerate() {
            let w = col_widths[c];
            let lines = match kind {
                MatrixKind::Cases | MatrixKind::Gather => b.pad_to(w, false),
                MatrixKind::Align => {
                    if ncols > 1 && c % 2 == 0 {
                        b.align_right(w)
                    } else {
                        b.pad_to(w, false)
                    }
                }
                _ => b.pad_to(w, true),
            };
            aligned_cells.push(Box2d {
                lines,
                width: w,
                baseline: b.baseline,
            });
        }
        let mut with_gaps = Vec::with_capacity(ncols * 2);
        for (c, cell) in aligned_cells.into_iter().enumerate() {
            if c > 0 {
                with_gaps.push(Box2d::from_line(" ".repeat(gap)));
            }
            with_gaps.push(cell);
        }
        row_boxes.push(hcat(with_gaps));
    }

    let total_w = row_boxes.iter().map(|r| r.width).max().unwrap_or(0);
    let mut all_lines = Vec::new();
    for rb in row_boxes {
        all_lines.extend(rb.pad_to(total_w, false));
    }
    let body = Box2d {
        baseline: all_lines.len() / 2,
        lines: all_lines,
        width: total_w,
    };

    match kind {
        MatrixKind::Plain | MatrixKind::Align | MatrixKind::Gather => body,
        MatrixKind::Paren => wrap_delimiters("(", body, ")"),
        MatrixKind::Bracket => wrap_delimiters("[", body, "]"),
        MatrixKind::Brace => wrap_delimiters("{", body, "}"),
        MatrixKind::Pipe => wrap_delimiters("|", body, "|"),
        MatrixKind::DoublePipe => wrap_delimiters("‖", body, "‖"),
        MatrixKind::Cases => wrap_delimiters("{", body, ""),
    }
}

// ---------------------------------------------------------------------------
// Width-safe Wrapping Fallback
// ---------------------------------------------------------------------------

fn wrap_to_width(s: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;
    let mut last_space_byte: Option<usize> = None;

    for g in s.graphemes(true) {
        let gw = gwidth(g);
        if gw > max_width {
            // Single grapheme wider than max_width: flush current and skip to preserve invariant.
            if !cur.is_empty() {
                out.push(cur.trim_end().to_string());
                cur.clear();
                cur_w = 0;
                last_space_byte = None;
            }
            continue;
        }
        if cur_w + gw > max_width {
            if g == " " {
                out.push(cur.trim_end().to_string());
                cur.clear();
                cur_w = 0;
                last_space_byte = None;
                continue;
            }
            if let Some(sp_idx) = last_space_byte.filter(|&idx| idx > 0) {
                let head = cur[..sp_idx].trim_end().to_string();
                let tail = cur[sp_idx..].trim_start().to_string();
                out.push(head);
                cur = tail;
                cur_w = width(&cur);
                last_space_byte = cur.rfind(' ');
                if cur_w + gw <= max_width {
                    cur.push_str(g);
                    cur_w += gw;
                    continue;
                }
            }
            if !cur.is_empty() {
                out.push(cur.trim_end().to_string());
                cur.clear();
                cur_w = 0;
                last_space_byte = None;
            }
        }
        if g == " " {
            if cur.is_empty() {
                continue;
            }
            last_space_byte = Some(cur.len());
        }
        cur.push_str(g);
        cur_w += gw;
    }
    let tail = cur.trim_end().to_string();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

// ---------------------------------------------------------------------------
// Unicode Superscript / Subscript & Symbol Tables
// ---------------------------------------------------------------------------

fn sup_char(c: char) -> Option<char> {
    Some(match c {
        '0' => '⁰',
        '1' => '¹',
        '2' => '²',
        '3' => '³',
        '4' => '⁴',
        '5' => '⁵',
        '6' => '⁶',
        '7' => '⁷',
        '8' => '⁸',
        '9' => '⁹',
        '+' => '⁺',
        '-' | '−' => '⁻',
        '=' => '⁼',
        '(' => '⁽',
        ')' => '⁾',
        'a' => 'ᵃ',
        'b' => 'ᵇ',
        'c' => 'ᶜ',
        'd' => 'ᵈ',
        'e' => 'ᵉ',
        'f' => 'ᶠ',
        'g' => 'ᵍ',
        'h' => 'ʰ',
        'i' => 'ⁱ',
        'j' => 'ʲ',
        'k' => 'ᵏ',
        'l' => 'ˡ',
        'm' => 'ᵐ',
        'n' => 'ⁿ',
        'o' => 'ᵒ',
        'p' => 'ᵖ',
        'r' => 'ʳ',
        's' => 'ˢ',
        't' => 'ᵗ',
        'u' => 'ᵘ',
        'v' => 'ᵛ',
        'w' => 'ʷ',
        'x' => 'ˣ',
        'y' => 'ʸ',
        'z' => 'ᶻ',
        'T' => 'ᵀ',
        'H' => 'ᴴ',
        '′' => '′',
        _ => return None,
    })
}

fn sub_char(c: char) -> Option<char> {
    Some(match c {
        '0' => '₀',
        '1' => '₁',
        '2' => '₂',
        '3' => '₃',
        '4' => '₄',
        '5' => '₅',
        '6' => '₆',
        '7' => '₇',
        '8' => '₈',
        '9' => '₉',
        '+' => '₊',
        '-' | '−' => '₋',
        '=' => '₌',
        '(' => '₍',
        ')' => '₎',
        'a' => 'ₐ',
        'e' => 'ₑ',
        'h' => 'ₕ',
        'i' => 'ᵢ',
        'j' => 'ⱼ',
        'k' => 'ₖ',
        'l' => 'ₗ',
        'm' => 'ₘ',
        'n' => 'ₙ',
        'o' => 'ₒ',
        'p' => 'ₚ',
        'r' => 'ᵣ',
        's' => 'ₛ',
        't' => 'ₜ',
        'u' => 'ᵤ',
        'v' => 'ᵥ',
        'x' => 'ₓ',
        _ => return None,
    })
}

fn to_unicode_sup(s: &str) -> Option<String> {
    map_script(s, sup_char)
}

fn to_unicode_sub(s: &str) -> Option<String> {
    map_script(s, sub_char)
}

fn map_script(s: &str, mapper: fn(char) -> Option<char>) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(trimmed.len() * 2);
    let mut prev_alnum = false;
    let mut saw_space = false;
    for c in trimmed.chars() {
        if c == ' ' {
            saw_space = true;
            continue;
        }
        let is_alnum = c.is_alphanumeric();
        if saw_space && prev_alnum && is_alnum {
            return None;
        }
        saw_space = false;
        prev_alnum = is_alnum;
        out.push(mapper(c)?);
    }
    Some(out)
}

fn spacing_cmd(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "," | ";" | ":" | " " | "thinspace" | "medspace" | "thickspace" => " ",
        "quad" => "  ",
        "qquad" => "    ",
        "!" | "negthinspace" => "",
        _ => return None,
    })
}

fn big_op_symbol(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "sum" => "∑",
        "prod" => "∏",
        "coprod" => "∐",
        "int" => "∫",
        "iint" => "∬",
        "iiint" => "∭",
        "oint" => "∮",
        "bigcup" => "⋃",
        "bigcap" => "⋂",
        "bigoplus" => "⨁",
        "bigotimes" => "⨂",
        "bigvee" => "⋁",
        "bigwedge" => "⋀",
        "lim" => "lim",
        "limsup" => "lim sup",
        "liminf" => "lim inf",
        "sup" => "sup",
        "inf" => "inf",
        "max" => "max",
        "min" => "min",
        "argmax" => "argmax",
        "argmin" => "argmin",
        _ => return None,
    })
}

fn is_function_name(cmd: &str) -> bool {
    matches!(
        cmd,
        "sin"
            | "cos"
            | "tan"
            | "cot"
            | "sec"
            | "csc"
            | "arcsin"
            | "arccos"
            | "arctan"
            | "sinh"
            | "cosh"
            | "tanh"
            | "coth"
            | "ln"
            | "log"
            | "exp"
            | "lg"
            | "det"
            | "dim"
            | "ker"
            | "deg"
            | "gcd"
            | "lcm"
            | "hom"
            | "arg"
            | "Pr"
            | "mod"
            | "bmod"
    )
}

fn map_blackboard(c: char) -> char {
    match c {
        'A' => '𝔸',
        'B' => '𝔹',
        'C' => 'ℂ',
        'D' => '𝔻',
        'E' => '𝔼',
        'F' => '𝔽',
        'G' => '𝔾',
        'H' => 'ℍ',
        'I' => '𝕀',
        'J' => '𝕁',
        'K' => '𝕂',
        'L' => '𝕃',
        'M' => '𝕄',
        'N' => 'ℕ',
        'O' => '𝕆',
        'P' => 'ℙ',
        'Q' => 'ℚ',
        'R' => 'ℝ',
        'S' => '𝕊',
        'T' => '𝕋',
        'U' => '𝕌',
        'V' => '𝕍',
        'W' => '𝕎',
        'X' => '𝕏',
        'Y' => '𝕐',
        'Z' => 'ℤ',
        'k' => '𝕜',
        '0' => '𝟘',
        '1' => '𝟙',
        _ => c,
    }
}

fn map_calligraphic(c: char) -> char {
    match c {
        'A' => '𝒜',
        'B' => 'ℬ',
        'C' => '𝒞',
        'D' => '𝒟',
        'E' => 'ℰ',
        'F' => 'ℱ',
        'G' => '𝒢',
        'H' => 'ℋ',
        'I' => 'ℐ',
        'J' => '𝒥',
        'K' => '𝒦',
        'L' => 'ℒ',
        'M' => 'ℳ',
        'N' => '𝒩',
        'O' => '𝒪',
        'P' => '𝒫',
        'Q' => '𝒬',
        'R' => 'ℛ',
        'S' => '𝒮',
        'T' => '𝒯',
        'U' => '𝒰',
        'V' => '𝒱',
        'W' => '𝒲',
        'X' => '𝒳',
        'Y' => '𝒴',
        'Z' => '𝒵',
        _ => c,
    }
}

fn lookup_symbol(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        // Greek lowercase
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" | "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" => "θ",
        "vartheta" => "ϑ",
        "iota" => "ι",
        "kappa" => "κ",
        "varkappa" => "ϰ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "omicron" => "ο",
        "pi" => "π",
        "varpi" => "ϖ",
        "rho" => "ρ",
        "varrho" => "ϱ",
        "sigma" => "σ",
        "varsigma" => "ς",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" => "φ",
        "varphi" => "ϕ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        // Greek uppercase
        "Alpha" => "Α",
        "Beta" => "Β",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Epsilon" => "Ε",
        "Zeta" => "Ζ",
        "Eta" => "Η",
        "Theta" => "Θ",
        "Iota" => "Ι",
        "Kappa" => "Κ",
        "Lambda" => "Λ",
        "Mu" => "Μ",
        "Nu" => "Ν",
        "Xi" => "Ξ",
        "Omicron" => "Ο",
        "Pi" => "Π",
        "Rho" => "Ρ",
        "Sigma" => "Σ",
        "Tau" => "Τ",
        "Upsilon" => "Υ",
        "Phi" => "Φ",
        "Chi" => "Χ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        // Escaped punctuation
        "{" => "{",
        "}" => "}",
        "|" | "lVert" | "rVert" => "‖",
        "$" => "$",
        "%" => "%",
        "&" => "&",
        "#" => "#",
        "_" => "_",
        "~" => "~",
        "^" => "^",
        "." => "",
        "backslash" => "\\",
        "lvert" | "rvert" => "|",
        "langle" => "⟨",
        "rangle" => "⟩",
        "lfloor" => "⌊",
        "rfloor" => "⌋",
        "lceil" => "⌈",
        "rceil" => "⌉",
        // Relations & comparisons
        "infty" => "∞",
        "approx" => "≈",
        "sim" => "∼",
        "simeq" => "≃",
        "cong" => "≅",
        "equiv" => "≡",
        "neq" | "ne" => "≠",
        "leq" | "le" => "≤",
        "geq" | "ge" => "≥",
        "ll" => "≪",
        "gg" => "≫",
        "propto" => "∝",
        "perp" => "⊥",
        "parallel" => "∥",
        "mid" => "∣",
        "nmid" => "∤",
        "doteq" => "≐",
        "asymp" => "≍",
        "models" => "⊨",
        "vdash" => "⊢",
        "dashv" => "⊣",
        "prec" => "≺",
        "succ" => "≻",
        "preceq" => "≼",
        "succeq" => "≽",
        "colon" => ":",
        // Binary & arithmetic
        "pm" => "±",
        "mp" => "∓",
        "times" => "×",
        "cdot" => "·",
        "div" => "÷",
        "ast" => "∗",
        "star" => "⋆",
        "circ" => "∘",
        "bullet" => "•",
        "oplus" => "⊕",
        "ominus" => "⊖",
        "otimes" => "⊗",
        "oslash" => "⊘",
        "odot" => "⊙",
        "dagger" => "†",
        "ddagger" => "‡",
        // Arrows
        "to" | "rightarrow" => "→",
        "leftarrow" | "gets" => "←",
        "leftrightarrow" => "↔",
        "Rightarrow" | "implies" => "⇒",
        "Leftarrow" => "⇐",
        "Leftrightarrow" | "iff" => "⇔",
        "mapsto" => "↦",
        "longmapsto" => "⟼",
        "longrightarrow" => "⟶",
        "longleftarrow" => "⟵",
        "longleftrightarrow" => "⟷",
        "Longrightarrow" => "⟹",
        "Longleftarrow" => "⟸",
        "Longleftrightarrow" => "⟺",
        "uparrow" => "↑",
        "downarrow" => "↓",
        "updownarrow" => "↕",
        "Uparrow" => "⇑",
        "Downarrow" => "⇓",
        "Updownarrow" => "⇕",
        "nearrow" => "↗",
        "searrow" => "↘",
        "swarrow" => "↙",
        "nwarrow" => "↖",
        "hookrightarrow" => "↪",
        "hookleftarrow" => "↩",
        // Sets & logic
        "in" => "∈",
        "notin" => "∉",
        "ni" | "owns" => "∋",
        "subset" => "⊂",
        "subseteq" => "⊆",
        "supset" => "⊃",
        "supseteq" => "⊇",
        "subsetneq" => "⊊",
        "supsetneq" => "⊋",
        "nsubseteq" => "⊈",
        "nsupseteq" => "⊉",
        "cup" => "∪",
        "cap" => "∩",
        "setminus" => "∖",
        "emptyset" | "varnothing" => "∅",
        "forall" => "∀",
        "exists" => "∃",
        "nexists" => "∄",
        "neg" | "lnot" => "¬",
        "land" | "wedge" => "∧",
        "lor" | "vee" => "∨",
        "top" => "⊤",
        "bot" => "⊥",
        "therefore" => "∴",
        "because" => "∵",
        // Calculus & miscellaneous
        "partial" => "∂",
        "nabla" => "∇",
        "angle" => "∠",
        "measuredangle" => "∡",
        "triangle" => "△",
        "square" | "Box" => "□",
        "degree" => "°",
        "prime" => "′",
        "dots" | "ldots" => "…",
        "cdots" => "⋯",
        "vdots" => "⋮",
        "ddots" => "⋱",
        "hbar" => "ℏ",
        "ell" => "ℓ",
        "Re" => "ℜ",
        "Im" => "ℑ",
        "aleph" => "ℵ",
        "wp" => "℘",
        "imath" => "ı",
        "jmath" => "ȷ",
        "surd" => "√",
        "checkmark" => "✓",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_formula_1_inline_and_display() {
        let tex = r"\sum_{k=0}^{63} 2^k = 2^{64} - 1 = 18{,}446{,}744{,}073{,}709{,}551{,}615 \approx 1.8\times10^{19}";
        let inline = render_inline(tex);
        assert!(inline.contains("∑"));
        assert!(inline.contains("2ᵏ"));
        assert!(inline.contains("2⁶⁴"));
        assert!(inline.contains("18,446,744,073,709,551,615"));
        assert!(inline.contains("≈ 1.8×10¹⁹"));

        let wide = render_display(tex, 80);
        assert_eq!(wide.len(), 3);
        assert_eq!(wide[0].trim(), "63");
        assert!(wide[1].contains("∑"));
        assert!(wide[1].contains("18,446,744,073,709,551,615 ≈ 1.8×10¹⁹"));
        assert_eq!(wide[2].trim(), "k=0");
        for line in &wide {
            assert!(width(line) <= 80);
        }
    }

    #[test]
    fn screenshot_formula_2_inline_and_display() {
        let tex = r"\frac{10^{303}}{1.8\times10^{19}} \approx 5.4\times10^{283}";
        let inline = render_inline(tex);
        assert_eq!(inline, "10³⁰³/(1.8×10¹⁹) ≈ 5.4×10²⁸³");

        let disp = render_display(tex, 40);
        assert_eq!(disp.len(), 3);
        assert!(disp[0].contains("10³⁰³"));
        assert!(disp[1].contains("──────── ≈ 5.4×10²⁸³"));
        assert!(disp[2].contains("1.8×10¹⁹"));
        for line in &disp {
            assert!(width(line) <= 40);
        }
    }

    #[test]
    fn inline_scripts_greek_and_blackboard() {
        assert_eq!(
            render_inline(r"\forall x \in \mathbb{R}, \exists y \in \mathbb{N}: x_k + y^2 \geq 0"),
            "∀ x ∈ ℝ, ∃ y ∈ ℕ: xₖ + y² ≥ 0"
        );
        assert_eq!(render_inline(r"\alpha + \beta = \gamma"), "α + β = γ");
        assert_eq!(render_inline(r"x_{i+1}^{2n}"), "xᵢ₊₁²ⁿ");
        assert_eq!(render_inline(r"e^{i\pi} + 1 = 0"), "e^(iπ) + 1 = 0");
        assert_eq!(render_inline(r"a_q + b^q"), "a_q + b^q");
        assert_eq!(render_inline(r"\frac{a+b}{c}"), "(a+b)/c");
        assert_eq!(render_inline(r"\frac{1}{2}"), "1/2");
    }

    #[test]
    fn roots_accents_and_delimiters() {
        assert_eq!(render_inline(r"\sqrt{2}"), "√2");
        assert_eq!(render_inline(r"\sqrt{x + 1}"), "√(x + 1)");
        assert_eq!(render_inline(r"\sqrt[3]{8} = 2"), "³√8 = 2");
        assert_eq!(
            render_inline(r"\left\{ x \mid x > 0 \right\}"),
            "{x ∣ x > 0}"
        );
        assert_eq!(render_inline(r"\bar{x} + \hat{y}"), "x\u{0304} + y\u{0302}");
        let nested = render_display(r"\sqrt{\frac{a}{b}}", 30);
        assert_eq!(nested.len(), 4);
        assert!(nested[0].contains("┌"));
        assert!(nested[3].contains("╲│"));
    }

    #[test]
    fn matrix_cases_and_aligned_display() {
        let pmat = render_display(r"\begin{pmatrix} 1 & 2 \\ 3 & 4 \end{pmatrix}", 40);
        assert_eq!(pmat.len(), 2);
        assert!(pmat[0].starts_with("⎛"));
        assert!(pmat[0].ends_with("⎞"));
        assert!(pmat[1].starts_with("⎝"));
        assert!(pmat[1].ends_with("⎠"));

        let cases = render_display(
            r"f(x) = \begin{cases} x^2 & \text{if } x \ge 0 \\ -x & \text{if } x < 0 \end{cases}",
            60,
        );
        assert_eq!(cases.len(), 2);
        assert!(cases[0].contains("⎧"));
        assert!(cases[0].contains("if x ≥ 0"));
        assert!(cases[1].contains("⎩"));
        assert!(cases[1].contains("if x < 0"));

        let aligned = render_display(
            r"\begin{aligned} a + b &= c \\ x &= y + z \end{aligned}",
            40,
        );
        assert_eq!(aligned.len(), 2);
        assert_eq!(aligned[0].find('='), aligned[1].find('='));
    }

    #[test]
    fn narrow_width_fallback_never_exceeds_max_width() {
        let formulas = [
            r"\sum_{k=0}^{63} 2^k = 2^{64} - 1 = 18{,}446{,}744{,}073{,}709{,}551{,}615 \approx 1.8\times10^{19}",
            r"\frac{10^{303}}{1.8\times10^{19}} \approx 5.4\times10^{283}",
            r"\begin{pmatrix} 100 & 200 & 300 \\ 400 & 500 & 600 \end{pmatrix}",
            r"\text{中文测试} + \alpha",
        ];
        for tex in formulas {
            for w in [0usize, 1, 2, 3, 4, 8, 12, 20, 40] {
                let lines = render_display(tex, w);
                for line in &lines {
                    let lw = width(line);
                    assert!(lw <= w, "width({line}) = {lw} > {w} for {tex}");
                }
            }
        }
    }

    #[test]
    fn malformed_latex_never_panics() {
        let cases = [
            "",
            "   ",
            "{",
            "}",
            "{{{{",
            r"\frac{1}",
            r"\frac",
            r"\sqrt",
            r"\sqrt[",
            r"x^",
            r"x_",
            r"\left(",
            r"\right)",
            r"\begin{pmatrix} 1 & 2",
            r"\unknowncommand{a}{b}",
            r"\\",
            r"\",
        ];
        for c in cases {
            let _ = render_inline(c);
            let _ = render_display(c, 40);
            let _ = render_display(c, 2);
        }
    }

    #[test]
    fn deep_nesting_does_not_hang_or_panic() {
        let deep_braces = format!("{}x{}", "{".repeat(100), "}".repeat(100));
        let _ = render_inline(&deep_braces);
        let _ = render_display(&deep_braces, 40);

        let deep_frac = format!("{}{}{}", r"\frac{".repeat(80), "1}{2", "}".repeat(80));
        let _ = render_inline(&deep_frac);
        let _ = render_display(&deep_frac, 40);

        let deep_frac_chain = format!("{}x{}", r"\frac{1}{".repeat(80), "}".repeat(80));
        let _ = render_inline(&deep_frac_chain);
        let _ = render_display(&deep_frac_chain, 40);

        let deep_scripts = format!("x{}a{}", "^{".repeat(80), "}".repeat(80));
        let _ = render_inline(&deep_scripts);
        let _ = render_display(&deep_scripts, 40);
    }

    #[test]
    fn text_mode_newline_becomes_space() {
        let inline = render_inline(r"\text{a \\ b}");
        assert!(!inline.contains('\n'), "inline={inline:?}");
        assert!(inline.contains('a') && inline.contains('b'));
        let disp = render_display(r"\text{a \\ b}", 40);
        assert!(!disp.is_empty());
        assert!(disp.iter().all(|l| !l.contains('\n')));
    }
}
