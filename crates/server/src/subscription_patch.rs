//! Pure subscription edits. Neither the loader (which expands placeholders) nor
//! a re-serialized serde_json::Value is a source of truth for this module.

use crate::subscription_store::Snapshot;
use ref_proto::{ChangeKind, ConfigChange, ConfigResetPreview, ResetTarget};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;

// The download has a separate, smaller limit. Keep room for quoting in WS
// frames and for several documents during stateless preview verification.
const BYTES: usize = 4 << 20;
const NODES: usize = 65_536;
const DEPTH: usize = 64;
const OPS: usize = 4096;

type Result<T> = std::result::Result<T, PatchError>;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PatchError {
    Invalid,
    Limit,
    Conflict(Vec<String>), // opaque IDs only
    TrustRequired,
    InvalidReset,
    Stale,
    Unavailable,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Op {
    pub(crate) id: Option<String>,
    pub(crate) path: Vec<String>,
    pub(crate) action: Action,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Action {
    Put(String),
    Remove,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Patch(pub(crate) Vec<Op>);

pub(crate) struct Document {
    pub(crate) raw: String,
    root: Node,
}

macro_rules! opaque_debug {
    ($($ty:ident),*) => {$(
        impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($ty), "(..)"))
            }
        }
    )*};
}
opaque_debug!(Document, Patch, Op, Action);

struct Node {
    span: Range<usize>,
    kind: Kind,
}

enum Kind {
    Object(BTreeMap<String, Member>),
    Array(Vec<Node>),
    Text(String),
    Atom(String), // true, false, null, or normalized decimal
}

struct Member {
    start: usize,
    value: Node,
    comma: Option<usize>,
}

type Object = BTreeMap<String, Member>;

fn in_order(map: &Object) -> Vec<(&String, &Member)> {
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_unstable_by_key(|(_, m)| m.start);
    entries
}

impl Node {
    fn object(&self) -> Option<&Object> {
        match &self.kind {
            Kind::Object(map) => Some(map),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&Node> {
        Some(&self.object()?.get(key)?.value)
    }

    fn at(&self, path: &[String]) -> Option<&Node> {
        path.iter().try_fold(self, |node, key| node.get(key))
    }

    // Structural payloads never contain comments or surrounding whitespace.
    // In particular a line comment cannot consume a later insertion.
    fn compact(&self, raw: &str, out: &mut String) {
        match &self.kind {
            Kind::Object(map) => {
                out.push('{');
                for (i, (key, m)) in in_order(map).into_iter().enumerate() {
                    if i != 0 {
                        out.push(',');
                    }
                    out.push_str(&quote(key));
                    out.push(':');
                    m.value.compact(raw, out);
                }
                out.push('}');
            }
            Kind::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i != 0 {
                        out.push(',');
                    }
                    item.compact(raw, out);
                }
                out.push(']');
            }
            _ => out.push_str(&raw[self.span.clone()]),
        }
    }
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).expect("serializing a string cannot fail")
}

// Scope matters: a provider named "permission" is not a rule block.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Root,
    Agents,
    Agent,
    Rules,
    Plain,
}

impl Scope {
    fn child(self, key: &str) -> Self {
        match (self, key) {
            (Self::Root, "agent" | "mode") => Self::Agents,
            (Self::Agents, _) => Self::Agent,
            (Self::Root | Self::Agent, "tools" | "permission" | "delay") => Self::Rules,
            (Self::Rules, _) => Self::Rules,
            _ => Self::Plain,
        }
    }
}

fn same(a: Option<&Node>, b: Option<&Node>, scope: Scope) -> bool {
    let (a, b) = match (a, b) {
        (None, None) => return true,
        (Some(a), Some(b)) => (a, b),
        _ => return false,
    };
    match (&a.kind, &b.kind) {
        (Kind::Text(x), Kind::Text(y)) | (Kind::Atom(x), Kind::Atom(y)) => x == y,
        (Kind::Array(x), Kind::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(Some(x), Some(y), scope))
        }
        (Kind::Object(x), Kind::Object(y)) if x.len() == y.len() => {
            if scope == Scope::Rules {
                in_order(x).into_iter().zip(in_order(y)).all(|((k, v), (l, w))| {
                    k == l && same(Some(&v.value), Some(&w.value), scope)
                })
            } else {
                x.iter().all(|(k, m)| same(Some(&m.value), b.get(k), scope.child(k)))
            }
        }
        _ => false,
    }
}

// Grammar is checked independently by parse_jsonc. Compare coefficient and
// exponent, never f64, and never allocate zeros proportional to the exponent.
fn decimal(token: &str) -> Result<String> {
    let unsigned = token.strip_prefix('-').unwrap_or(token);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let exponent: i64 = exponent.parse().map_err(|_| PatchError::Limit)?;
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let significant = digits.trim_start_matches('0');
    let coeff = significant.trim_end_matches('0');
    if coeff.is_empty() {
        return Ok("0".into());
    }
    let power = exponent
        .checked_add((significant.len() - coeff.len()) as i64 - fraction.len() as i64)
        .ok_or(PatchError::Limit)?;
    let sign = if token.starts_with('-') { "-" } else { "" };
    Ok(format!("{sign}{coeff}e{power}"))
}

struct Scanner<'a> {
    raw: &'a str,
    pos: usize,
    count: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.raw.as_bytes().get(self.pos).copied()
    }

    fn take(&mut self, byte: u8) -> bool {
        if self.peek() != Some(byte) {
            return false;
        }
        self.pos += 1;
        true
    }

    fn trivia(&mut self) -> Result<()> {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\n' | b'\r') => self.pos += 1,
                Some(b'/') => {
                    self.pos += 1;
                    if self.take(b'/') {
                        while !matches!(self.peek(), Some(b'\n') | None) {
                            self.pos += 1;
                        }
                    } else if self.take(b'*') {
                        let end = self.raw[self.pos..].find("*/").ok_or(PatchError::Invalid)?;
                        self.pos += end + 2;
                    } else {
                        return Err(PatchError::Invalid);
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn string(&mut self) -> Result<String> {
        let start = self.pos;
        if !self.take(b'"') {
            return Err(PatchError::Invalid);
        }
        loop {
            match self.peek().ok_or(PatchError::Invalid)? {
                b'"' => {
                    self.pos += 1;
                    return serde_json::from_str(&self.raw[start..self.pos])
                        .map_err(|_| PatchError::Invalid);
                }
                b'\\' => self.pos += 2,
                _ => self.pos += 1,
            }
        }
    }

    fn node(&mut self, depth: usize) -> Result<Node> {
        self.count += 1;
        if depth > DEPTH || self.count > NODES {
            return Err(PatchError::Limit);
        }
        self.trivia()?;
        let start = self.pos;
        let kind = match self.peek().ok_or(PatchError::Invalid)? {
            b'{' => {
                self.pos += 1;
                let mut map = Object::new();
                self.trivia()?;
                while !self.take(b'}') {
                    let start = self.pos;
                    let key = self.string()?;
                    self.trivia()?;
                    if !self.take(b':') {
                        return Err(PatchError::Invalid);
                    }
                    let value = self.node(depth + 1)?;
                    self.trivia()?;
                    let comma = self.take(b',').then_some(self.pos - 1);
                    let member = Member { start, value, comma };
                    if map.insert(key, member).is_some() {
                        return Err(PatchError::Invalid);
                    }
                    self.trivia()?;
                    if comma.is_none() && self.peek() != Some(b'}') {
                        return Err(PatchError::Invalid);
                    }
                }
                Kind::Object(map)
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                self.trivia()?;
                while !self.take(b']') {
                    items.push(self.node(depth + 1)?);
                    self.trivia()?;
                    if !self.take(b',') && self.peek() != Some(b']') {
                        return Err(PatchError::Invalid);
                    }
                    self.trivia()?;
                }
                Kind::Array(items)
            }
            b'"' => Kind::Text(self.string()?),
            _ => {
                while self.peek().is_some_and(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')
                }) {
                    self.pos += 1;
                }
                let token = &self.raw[start..self.pos];
                Kind::Atom(match token {
                    "true" | "false" | "null" => token.into(),
                    "" => return Err(PatchError::Invalid),
                    _ => decimal(token)?,
                })
            }
        };
        Ok(Node { span: start..self.pos, kind })
    }
}

fn scan(raw: &str) -> Result<Node> {
    if raw.len() > BYTES {
        return Err(PatchError::Limit);
    }
    let mut scanner = Scanner {
        raw,
        pos: raw.len() - raw.strip_prefix('\u{feff}').unwrap_or(raw).len(),
        count: 0,
    };
    let node = scanner.node(0)?;
    scanner.trivia()?;
    if scanner.pos != raw.len() {
        return Err(PatchError::Invalid);
    }
    ref_config::parse_jsonc(raw).map_err(|_| PatchError::Invalid)?;
    Ok(node)
}

pub(crate) fn parse(raw: &str) -> Result<Document> {
    let root = scan(raw)?;
    if root.object().is_none() {
        return Err(PatchError::Invalid);
    }
    Ok(Document { raw: raw.into(), root })
}

// Prefix-free index. Path segments are decoded JSON keys, including "" and
// "0". No segment ever addresses an array element.
#[derive(Default)]
struct Branch<'a> {
    op: Option<&'a Op>,
    children: BTreeMap<&'a str, Branch<'a>>,
}

impl<'a> Branch<'a> {
    fn index(patch: &'a Patch) -> Result<Self> {
        if patch.0.len() > OPS {
            return Err(PatchError::Limit);
        }
        // Store::renew replaces each `null` with a quoted 32-digit ID.
        let reserved = 30 * patch.0.iter().filter(|op| op.id.is_none()).count();
        let encoded = serde_json::to_vec(patch).map_err(|_| PatchError::Invalid)?;
        if encoded.len() > BYTES - reserved {
            return Err(PatchError::Limit);
        }
        let mut root = Self::default();
        let mut ids = BTreeSet::new();
        let mut branches = 1;
        for op in &patch.0 {
            if op.path.is_empty() || op.path.len() > DEPTH {
                return Err(PatchError::Invalid);
            }
            if let Some(id) = &op.id
                && (id.is_empty() || id.len() > 128 || !ids.insert(id))
            {
                return Err(PatchError::Invalid);
            }
            let mut branch = &mut root;
            let mut scope = Scope::Root;
            for key in &op.path {
                if branch.op.is_some() || scope == Scope::Rules {
                    return Err(PatchError::Invalid);
                }
                scope = scope.child(key);
                branch = branch.children.entry(key).or_insert_with(|| {
                    branches += 1;
                    Self::default()
                });
                if branches > NODES {
                    return Err(PatchError::Limit);
                }
            }
            if branch.op.is_some() || !branch.children.is_empty() {
                return Err(PatchError::Invalid);
            }
            branch.op = Some(op);
        }
        Ok(root)
    }

    fn collect(&self, out: &mut Vec<&'a Op>) {
        if let Some(op) = self.op {
            out.push(op);
        }
        for child in self.children.values() {
            child.collect(out);
        }
    }

    fn conflicts(&self, node: &Node, out: &mut Vec<&'a Op>) {
        if self.op.is_some() {
            return;
        }
        if node.object().is_none() {
            self.collect(out);
            return;
        }
        for (key, child) in &self.children {
            if let Some(value) = node.get(key) {
                child.conflicts(value, out);
            }
        }
    }

    // Render only nonempty insertion branches: a missing ancestor of a
    // tombstone is not itself an insertion.
    fn insert(&self, out: &mut String) -> bool {
        if let Some(op) = self.op {
            return match &op.action {
                Action::Remove => false,
                Action::Put(value) => {
                    out.push_str(value);
                    true
                }
            };
        }
        let start = out.len();
        out.push('{');
        for (key, child) in &self.children {
            let comma = out.len() > start + 1;
            child.append(key, out, comma);
        }
        if out.len() == start + 1 {
            out.truncate(start);
            return false;
        }
        out.push('}');
        true
    }

    fn append(&self, key: &str, out: &mut String, comma: bool) {
        let start = out.len();
        if comma {
            out.push(',');
        }
        out.push_str(&quote(key));
        out.push(':');
        if !self.insert(out) {
            out.truncate(start);
        }
    }

    fn replacements(&self, node: &Node, edits: &mut Vec<(Range<usize>, String)>) -> Result<()> {
        let map = node.object().ok_or(PatchError::Invalid)?;
        let mut previous_comma = None;
        let mut comma = false;
        let mut removed_last = false;
        for (key, m) in in_order(map) {
            if let Some(child) = self.children.get(key.as_str()) {
                match child.op.map(|op| &op.action) {
                    Some(Action::Remove) => {
                        edits.push((m.start..m.value.span.end, String::new()));
                        if let Some(pos) = m.comma {
                            edits.push((pos..pos + 1, String::new()));
                        } else {
                            removed_last = true;
                        }
                        continue;
                    }
                    Some(Action::Put(value)) => edits.push((m.value.span.clone(), value.clone())),
                    None => child.replacements(&m.value, edits)?,
                }
            }
            comma = m.comma.is_none();
            previous_comma = m.comma;
        }
        let mut tail = String::new();
        for (key, child) in &self.children {
            if !map.contains_key(*key) {
                let needs_comma = comma || !tail.is_empty();
                child.append(key, &mut tail, needs_comma);
            }
        }
        if !tail.is_empty() {
            let pos = node.span.end - 1;
            edits.push((pos..pos, tail));
        } else if removed_last && let Some(pos) = previous_comma {
            // Removing the last item from strict JSON must not turn it into
            // a document that only a trailing-comma parser accepts.
            edits.push((pos..pos + 1, String::new()));
        }
        Ok(())
    }

    // Verify *all* keys after splicing, not just the changed leaves. In
    // particular the parser must see every insertion after a line comment.
    fn verify(&self, before: Option<&Node>, after: Option<&Node>) -> Result<()> {
        if let Some(op) = self.op {
            let ok = match &op.action {
                Action::Remove => after.is_none(),
                Action::Put(raw) => {
                    let expected = scan(raw)?;
                    let mut compact = String::new();
                    expected.compact(raw, &mut compact);
                    compact == *raw && same(Some(&expected), after, Scope::Rules)
                }
            };
            return ok.then_some(()).ok_or(PatchError::Invalid);
        }
        let mut count = 0;
        if let Some(map) = before.and_then(Node::object) {
            for (key, m) in map {
                if !self.children.contains_key(key.as_str()) {
                    if !same(Some(&m.value), after.and_then(|n| n.get(key)), Scope::Rules) {
                        return Err(PatchError::Invalid);
                    }
                    count += 1;
                }
            }
        }
        for (key, child) in &self.children {
            let new = after.and_then(|n| n.get(key));
            child.verify(before.and_then(|n| n.get(key)), new)?;
            count += usize::from(new.is_some());
        }
        let valid = if before.is_none() && count == 0 {
            after.is_none()
        } else {
            after.and_then(Node::object).is_some_and(|m| m.len() == count)
        };
        valid.then_some(()).ok_or(PatchError::Invalid)
    }
}

fn aliases(path: &[String]) -> Option<(usize, &'static [&'static str])> {
    let (i, groups): (usize, &[&'static [&'static str]]) = match path {
        [p, _, o, _, ..] if p == "provider" && o == "options" => {
            (3, &[&["baseURL", "baseUrl", "base_url"], &["apiKey", "api_key"]])
        }
        [p, _, m, _, _, ..] if p == "provider" && m == "models" => {
            (4, &[&["reasoning", "thinking"]])
        }
        [p, _, _, ..] if p == "agent" || p == "mode" => {
            (2, &[&["disable", "disabled"], &["can_spawn", "spawn"]])
        }
        [p, _, _, ..] if p == "mcp" => (2, &[&["environment", "env"]]),
        _ => return None,
    };
    groups.iter().copied().find(|g| g.contains(&path[i].as_str())).map(|g| (i, g))
}

fn check_aliases(root: &Node, patch: &Patch) -> Result<()> {
    let mut written = BTreeSet::new();
    for op in &patch.0 {
        if let Some((i, _)) = aliases(&op.path) && matches!(op.action, Action::Put(_)) {
            written.insert(&op.path[..=i]);
        }
    }
    let mut blocked = Vec::new();
    for op in &patch.0 {
        let Some((i, names)) = aliases(&op.path) else {
            continue;
        };
        let Some(parent) = root.at(&op.path[..i]) else {
            continue;
        };
        let mut active = names.iter().copied().filter(|name| parent.get(name).is_some());
        let Some(name) = active.next() else {
            continue;
        };
        // A tombstone cannot silently become ineffective just because the
        // source switched spellings. An explicit local rename is different.
        let mut path = op.path[..=i].to_vec();
        path[i] = name.into();
        if active.next().is_some() || (op.path[i] != name && !written.contains(path.as_slice())) {
            blocked.push(op);
        }
    }
    require_clear(blocked)
}

fn require_clear(blocked: Vec<&Op>) -> Result<()> {
    if !blocked.is_empty() {
        return Err(PatchError::Conflict(
            blocked.into_iter().filter_map(|op| op.id.clone()).collect(),
        ));
    }
    Ok(())
}

pub(crate) fn apply(base: &Document, patch: &Patch) -> Result<Document> {
    let index = Branch::index(patch)?;
    let mut blocked = Vec::new();
    index.conflicts(&base.root, &mut blocked);
    require_clear(blocked)?;
    let mut edits = Vec::new();
    index.replacements(&base.root, &mut edits)?;
    edits.sort_unstable_by_key(|(span, _)| span.start);
    let mut raw = String::new();
    let mut cursor = 0;
    for (span, text) in edits {
        raw.push_str(base.raw.get(cursor..span.start).ok_or(PatchError::Invalid)?);
        raw.push_str(&text);
        cursor = span.end;
        if raw.len() > BYTES {
            return Err(PatchError::Limit);
        }
    }
    raw.push_str(&base.raw[cursor..]);
    let root = scan(&raw)?;
    index.verify(Some(&base.root), Some(&root))?;
    check_aliases(&root, patch)?;
    Ok(Document { raw, root })
}

struct Diff<'a> {
    raw: &'a str,
    path: Vec<String>,
    result: Patch,
    remaining: usize,
}

impl Diff<'_> {
    fn walk(
        &mut self,
        base: Option<&Node>,
        anchor: Option<&Node>,
        draft: Option<&Node>,
        prior: Option<&Branch<'_>>,
        scope: Scope,
    ) -> Result<()> {
        if same(anchor, draft, scope) {
            // This includes a Put now equal to the remote value, or a
            // tombstone with a missing ancestor. Never normalize these away.
            if let Some(branch) = prior {
                let mut ops = Vec::new();
                branch.collect(&mut ops);
                self.result.0.extend(ops.into_iter().cloned());
            }
            return Ok(());
        }

        if scope != Scope::Rules
            && let Some(map) = draft.and_then(Node::object)
            && base.is_none_or(|b| b.object().is_some())
            && !(base.is_none() && map.is_empty())
        {
            // Expanding a formerly atomic operation or resurrecting a removed
            // object requires a fresh comparison of that subtree to base.
            let (anchor, prior) = if prior.is_some_and(|p| p.op.is_some()) {
                (base, None)
            } else {
                (anchor, prior)
            };
            let mut keys: BTreeSet<&str> = map.keys().map(String::as_str).collect();
            for obj in [base, anchor].into_iter().flatten().filter_map(Node::object) {
                keys.extend(obj.keys().map(String::as_str));
            }
            if let Some(branch) = prior {
                keys.extend(branch.children.keys().copied());
            }
            for key in keys {
                self.path.push(key.into());
                self.walk(
                    base.and_then(|n| n.get(key)),
                    anchor.and_then(|n| n.get(key)),
                    draft.and_then(|n| n.get(key)),
                    prior.and_then(|branch| branch.children.get(key)),
                    scope.child(key),
                )?;
                self.path.pop();
            }
        } else if !same(base, draft, scope) {
            // Charge shared long prefixes *before* cloning a path per leaf.
            let bytes: usize = self.path.iter().map(|key| key.len() + 3).sum();
            self.remaining = self.remaining.checked_sub(bytes).ok_or(PatchError::Limit)?;
            if self.result.0.len() >= OPS {
                return Err(PatchError::Limit);
            }
            let action = if let Some(node) = draft {
                let mut value = String::new();
                node.compact(self.raw, &mut value);
                Action::Put(value)
            } else {
                Action::Remove
            };
            self.result.0.push(Op {
                id: prior.and_then(|p| p.op).and_then(|op| op.id.clone()),
                path: self.path.clone(),
                action,
            });
        }
        Ok(())
    }
}

pub(crate) fn edit(
    base: &Document,
    anchor: &Document,
    draft: &Document,
    prior: &Patch,
) -> Result<Patch> {
    let tree = Branch::index(prior)?;
    let mut diff = Diff {
        raw: &draft.raw,
        path: Vec::new(),
        result: Patch::default(),
        remaining: BYTES,
    };
    diff.walk(
        Some(&base.root),
        Some(&anchor.root),
        Some(&draft.root),
        Some(&tree),
        Scope::Root,
    )?;
    Branch::index(&diff.result)?;
    Ok(diff.result)
}

// A removed dynamic key may itself contain a secret and is no longer in E.
// Keep the stable ID for targeting it, but never send its name back.
fn public_removal(path: &[String]) -> bool {
    match path {
        [k] => matches!(
            k.as_str(),
            "$name" | "$schema" | "model" | "small_model" | "default_agent" | "permission"
                | "delay" | "tools" | "provider" | "enabled_providers" | "disabled_providers"
                | "agent" | "mode" | "mcp" | "command" | "proxy" | "update" | "retry"
                | "instructions" | "images" | "compaction" | "skills" | "tui"
        ),
        [k, field] => matches!(
            (k.as_str(), field.as_str()),
            ("retry", "max_delay" | "respect_headers" | "respect_body_fields" | "parse_error_text")
                | ("images", "auto_resize")
                | ("update", "check" | "prerelease" | "auto_download")
                | ("compaction", "auto" | "recommend" | "threshold")
        ),
        _ => false,
    }
}

pub(crate) fn changes(latest: &Document, patch: &Patch, blocked: &[String]) -> Vec<ConfigChange> {
    let blocked: BTreeSet<_> = blocked.iter().collect();
    patch.0.iter().map(|op| {
        let removed = matches!(op.action, Action::Remove);
        ConfigChange {
            id: op.id.clone(),
            path: if removed && op.id.is_some() && !public_removal(&op.path) {
                Vec::new()
            } else {
                op.path.clone()
            },
            kind: if removed {
                ChangeKind::Removed
            } else if latest.root.at(&op.path).is_some() {
                ChangeKind::Set
            } else {
                ChangeKind::Added
            },
            blocked: op.id.as_ref().is_some_and(|id| blocked.contains(id)),
        }
    }).collect()
}

// Compare *inputs* to config::parse, including shadowed spellings and missing
// fields (builtin fallback). Do not resolve a key, read a file or probe a URL.
fn field<'a>(node: Option<&'a Node>, key: &str) -> Option<&'a Node> {
    node?.get(key)
}

fn stable(a: Option<&Node>, b: Option<&Node>, keys: &[&str]) -> bool {
    keys.iter().all(|key| same(field(a, key), field(b, key), Scope::Plain))
}

fn dynamic(node: &Node) -> bool {
    match &node.kind {
        Kind::Text(s) => s.contains("{env:") || s.contains("{file:"),
        Kind::Array(items) => items.iter().any(dynamic),
        Kind::Object(map) => map.values().any(|m| dynamic(&m.value)),
        Kind::Atom(_) => false,
    }
}

fn introduced_reference(a: Option<&Node>, b: &Node) -> bool {
    match &b.kind {
        Kind::Object(map) => map.iter().any(|(key, m)| {
            introduced_reference(field(a, key), &m.value)
        }),
        _ => dynamic(b) && !same(a, Some(b), Scope::Plain),
    }
}

fn safe_headers(a: Option<&Node>, b: Option<&Node>) -> bool {
    // Custom headers may affect virtual-host selection, routing or auth;
    // do not guess semantics based only on the spelling of Host.
    same(field(a, "headers"), field(b, "headers"), Scope::Plain)
}

fn safe_models(a: Option<&Node>, b: Option<&Node>) -> bool {
    let old = a.and_then(Node::object);
    let new = b.and_then(Node::object);
    old.into_iter().chain(new).flat_map(Object::keys).all(|id| {
        let x = field(a, id);
        let y = field(b, id);
        safe_headers(x, y)
            && stable(x, y, &["id"])
            && !field(y, "headers").is_some_and(dynamic)
    })
}

fn safe_provider(a: &Node, b: &Node) -> bool {
    let x = a.get("options");
    let y = b.get("options");
    let route = ["baseURL", "baseUrl", "base_url", "proxy"];
    let protocol = ["api", "npm", "env", "proxy", "whitelist", "blacklist"];
    // An explicit key can be edited at the same destination. Never permit
    // a competing spelling to change which credential is actually selected.
    let key = |opts: Option<&Node>| {
        (field(opts, "apiKey").is_some(), field(opts, "api_key").is_some())
    };
    let ambiguous = key(y) == (true, true) || key(x) == (true, true);
    let swapped = matches!((key(x), key(y)),
        ((true, false), (false, true)) | ((false, true), (true, false))
    );
    !swapped && !ambiguous
        && stable(Some(a), Some(b), &protocol)
        && stable(x, y, &route)
        && safe_headers(x, y)
        && safe_headers(Some(a), Some(b))
        && !field(y, "headers").is_some_and(dynamic)
        && safe_models(a.get("models"), b.get("models"))
        && !route.iter().any(|k| field(y, k).is_some_and(dynamic))
        && !protocol.iter().any(|k| b.get(k).is_some_and(dynamic))
}

fn safe_service_map(a: Option<&Node>, b: Option<&Node>, mcp: bool) -> bool {
    if same(a, b, Scope::Plain) {
        return true;
    }
    let (Some(old), Some(new)) = (a.and_then(Node::object), b.and_then(Node::object)) else {
        return false;
    };
    // Removing an explicit ID can itself re-enable a built-in provider or
    // a command inherited from a different layer. New IDs need fresh trust.
    old.len() == new.len() && old.iter().all(|(id, member)| {
        let Some(next) = new.get(id) else { return false };
        let a = &member.value;
        let b = &next.value;
        if same(Some(a), Some(b), Scope::Plain) {
            return true;
        }
        if a.object().is_none() || b.object().is_none() {
            return false;
        }
        if mcp {
            // PATH, dynamic-library settings etc. are part of execution
            // identity too. A local command also inherits implicit secrets.
            let context = [
                "type", "url", "command", "args", "cwd", "environment", "env", "headers", "enabled",
            ];
            stable(Some(a), Some(b), &context)
                && !context.iter().any(|k| b.get(k).is_some_and(dynamic))
        } else {
            safe_provider(a, b)
        }
    })
}

pub(crate) fn check_destinations(old: &Document, next: &Document, patch: &Patch) -> Result<()> {
    let a = &old.root;
    let b = &next.root;
    let proxy = b.get("proxy");
    let safe = same(a.get("proxy"), proxy, Scope::Plain)
        && stable(Some(a), Some(b), &["enabled_providers", "disabled_providers"])
        && safe_service_map(a.get("provider"), b.get("provider"), false)
        && safe_service_map(a.get("mcp"), b.get("mcp"), true);
    // Even if an endpoint expression itself did not change, its expansion
    // is unknown. Do not combine it with a different credential context.
    let changed_context = !stable(Some(a), Some(b), &["provider", "mcp"]);
    if !safe || (proxy.is_some_and(dynamic) && (changed_context || !patch.0.is_empty())) {
        return Err(PatchError::TrustRequired);
    }
    Ok(())
}

// Removing the last explicit key (including replacing it with an empty
// string) can activate an SDK or builtin environment credential. The source
// is not authorized to request that transition automatically.
fn has_key(provider: &Node) -> bool {
    let options = provider.get("options");
    ["apiKey", "api_key"].iter().any(|k| {
        matches!(field(options, k).map(|n| &n.kind), Some(Kind::Text(s)) if !s.trim().is_empty())
    })
}

fn check_source(old: &Document, next: &Document, patch: &Patch) -> Result<()> {
    check_destinations(old, next, patch)?;
    if let Some(old) = old.root.get("provider").and_then(Node::object) {
        let new = next.root.get("provider");
        if old.iter().any(|(id, entry)| {
            has_key(&entry.value) && !field(new, id).is_some_and(has_key)
        }) {
            return Err(PatchError::TrustRequired);
        }
    }
    if introduced_reference(Some(&old.root), &next.root) {
        return Err(PatchError::TrustRequired);
    }
    Ok(())
}

pub(crate) fn rebase(old: &Document, next: &Document, patch: &Patch) -> Result<Document> {
    // The local overlay must not hide an unsafe change of *either* side.
    check_source(old, next, patch)?;
    let effective = apply(next, patch)?;
    check_destinations(next, &effective, patch)?;
    let previous = apply(old, patch)?;
    check_destinations(&previous, &effective, patch)?;
    Ok(effective)
}

// No client-provided baseline, anchor, patch, or proof of a previous
// preview. The store has already checked selection, revision and disk CAS.
struct Basis<'a> {
    file: &'a str,
    revision: &'a str,
    base: Document,
    candidate: Option<Document>,
    saved: &'a Patch,
}

impl<'a> Basis<'a> {
    fn read(snap: &'a Snapshot) -> Result<Self> {
        let record = snap.record().ok_or(PatchError::Unavailable)?;
        // snap.revision also binds disk identity; it is not record.revision.
        if record.trust_required {
            return Err(PatchError::TrustRequired);
        }
        Ok(Self {
            file: &snap.file,
            revision: &snap.revision,
            base: parse(&record.base)?,
            candidate: record.candidate.as_ref().map(|c| parse(&c.raw)).transpose()?,
            saved: &record.patch,
        })
    }

    fn latest(&self) -> &Document {
        self.candidate.as_ref().unwrap_or(&self.base)
    }

    fn retained(&self, release: &[String]) -> Result<Patch> {
        Branch::index(self.saved)?;
        if release.len() > self.saved.0.len() {
            return Err(PatchError::InvalidReset);
        }
        let mut ids: BTreeSet<_> = release.iter().collect();
        if ids.len() != release.len() {
            return Err(PatchError::InvalidReset);
        }
        let mut out = Patch::default();
        let mut released = BTreeSet::new();
        for op in &self.saved.0 {
            let id = op.id.as_ref().ok_or(PatchError::Unavailable)?;
            if ids.remove(id) {
                released.insert(group(&op.path));
            } else {
                out.0.push(op.clone());
            }
        }
        if !ids.is_empty() || out.0.iter().any(|op| hits(&released, &op.path)) {
            return Err(PatchError::InvalidReset);
        }
        Ok(out)
    }

    fn anchor(&self, retained: &Patch) -> Result<Document> {
        let latest = self.latest();
        if self.candidate.is_some() {
            check_source(&self.base, latest, retained)?;
        }
        let anchor = apply(latest, retained)?;
        check_destinations(latest, &anchor, retained)?;
        Ok(anchor)
    }

    fn propose(&self, draft: &Document, release: &[String]) -> Result<(Patch, Document)> {
        let retained = self.retained(release)?;
        let anchor = self.anchor(&retained)?;
        if self.candidate.is_some() && release.is_empty() {
            // An empty set is not evidence of resolving a candidate.
            return Err(PatchError::Conflict(Vec::new()));
        }
        let latest = self.latest();
        let patch = edit(latest, &anchor, draft, &retained)?;
        drop(anchor);
        let effective = apply(latest, &patch)?;
        if !same(Some(&effective.root), Some(&draft.root), Scope::Root) {
            return Err(PatchError::Invalid);
        }
        check_destinations(latest, &effective, &patch)?;
        let previous = apply(&self.base, self.saved)?;
        check_destinations(&previous, &effective, &patch)?;
        Ok((patch, effective))
    }

    fn preview(
        &self,
        draft: &Document,
        release: &[String],
        target: &ResetTarget,
    ) -> Result<ConfigResetPreview> {
        let prior = self.retained(release)?;
        let latest = self.latest();
        let mut release_ids = release.to_vec();
        let (result, expected) = match target {
            ResetTarget::All => {
                for op in prior.0 {
                    release_ids.push(op.id.ok_or(PatchError::Unavailable)?);
                }
                (parse(&latest.raw)?, Patch::default())
            }
            ResetTarget::Items { ids, draft_paths } => {
                // The first conflict preview interprets D against E, not C.
                let first = self.candidate.is_some() && release.is_empty();
                let base = if first { &self.base } else { latest };
                let anchor = if first {
                    apply(base, &prior)?
                } else {
                    self.anchor(&prior)?
                };
                let mut pending = edit(base, &anchor, draft, &prior)?;
                drop(anchor);
                let targets = select(&prior, &pending, ids, draft_paths)?;
                for op in &prior.0 {
                    if hits(&targets, &op.path) {
                        release_ids.push(op.id.clone().ok_or(PatchError::Unavailable)?);
                    }
                }
                // Check the retained, *saved* operations independently. An
                // incidental draft edit cannot clear a structural blocker.
                self.anchor(&self.retained(&release_ids)?)?;
                pending.0.retain(|op| !hits(&targets, &op.path));
                let result = apply(latest, &pending)?;
                if first {
                    (result, pending)
                } else {
                    // Same basis: splice only the reset delta into the user's
                    // draft. Unrelated comments are not persistent patch data.
                    let delta = edit(draft, draft, &result, &Patch::default())?;
                    let spliced = apply(draft, &delta)?;
                    if !same(Some(&spliced.root), Some(&result.root), Scope::Root) {
                        return Err(PatchError::Invalid);
                    }
                    (spliced, pending)
                }
            }
        };
        let (verified, _) = self.propose(&result, &release_ids)?;
        // The same stateless save must reconstruct every intended operation,
        // including a pin which the candidate happens to make redundant.
        if verified != expected {
            return Err(PatchError::Conflict(Vec::new()));
        }
        Ok(ConfigResetPreview {
            file: self.file.into(),
            revision: self.revision.into(),
            raw_text: result.raw,
            release_ids,
            changes: changes(latest, &verified, &[]),
        })
    }
}

fn group(path: &[String]) -> Vec<String> {
    let mut path = path.to_vec();
    if let Some((index, names)) = aliases(&path) {
        path[index] = names[0].into();
    }
    path
}

fn hits(targets: &BTreeSet<Vec<String>>, path: &[String]) -> bool {
    let path = group(path);
    (1..=path.len()).any(|n| targets.contains(&path[..n]))
}

fn select(
    prior: &Patch,
    pending: &Patch,
    ids: &[String],
    paths: &[Vec<String>],
) -> Result<BTreeSet<Vec<String>>> {
    if (ids.is_empty() && paths.is_empty()) || ids.len() > OPS || paths.len() > OPS {
        return Err(PatchError::InvalidReset);
    }
    let saved: BTreeMap<_, _> = prior.0.iter()
        .filter_map(|op| Some((op.id.as_ref()?, &op.path)))
        .collect();
    let draft: BTreeSet<_> = pending.0.iter()
        .filter(|op| op.id.is_none())
        .map(|op| &op.path)
        .collect();
    let mut exact = BTreeSet::new();
    let mut targets = BTreeSet::new();
    for id in ids {
        let path = *saved.get(id).ok_or(PatchError::InvalidReset)?;
        if !exact.insert(path) {
            return Err(PatchError::InvalidReset);
        }
        targets.insert(group(path));
    }
    for path in paths {
        if path.is_empty() || !draft.contains(path) || !exact.insert(path) {
            return Err(PatchError::InvalidReset);
        }
        targets.insert(group(path));
    }
    // If D replaced an entire parent, selecting a child must not restore
    // anything outside that child. Require the user to select the parent.
    for op in prior.0.iter().chain(&pending.0) {
        let path = group(&op.path);
        if !hits(&targets, &path)
            && targets.range(path.clone()..).next().is_some_and(|p| p.starts_with(&path))
        {
            return Err(PatchError::InvalidReset);
        }
    }
    Ok(targets)
}

pub(crate) fn preview(
    snap: &Snapshot,
    draft: &Document,
    release: &[String],
    target: &ResetTarget,
) -> Result<ConfigResetPreview> {
    Basis::read(snap)?.preview(draft, release, target)
}

pub(crate) fn propose(
    snap: &Snapshot,
    draft: &Document,
    release: &[String],
) -> Result<(Patch, Document)> {
    Basis::read(snap)?.propose(draft, release)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(raw: &str) -> Document {
        parse(raw).unwrap()
    }

    fn equivalent(actual: &Document, expected: &str) {
        assert!(same(Some(&actual.root), Some(&doc(expected).root), Scope::Root));
    }

    fn pins(base: &Document, draft: &Document) -> Patch {
        let mut p = edit(base, base, draft, &Patch::default()).unwrap();
        for (i, op) in p.0.iter_mut().enumerate() {
            op.id = Some(format!("op{i}"));
        }
        p
    }

    fn basis(base: Document, saved: &Patch, candidate: Option<Document>) -> Basis<'_> {
        Basis { file: "test.json", revision: "v1", base, candidate, saved }
    }

    fn items(ids: &[&str], paths: &[&[&str]]) -> ResetTarget {
        ResetTarget::Items {
            ids: ids.iter().map(|id| (*id).into()).collect(),
            draft_paths: paths.iter().map(|p| p.iter().map(|s| (*s).into()).collect()).collect(),
        }
    }

    #[test]
    fn edit_roundtrip() {
        let base = doc(concat!(
            "\u{feff}{\r\n  // keep\r\n  \"\\u0061\" : 9007199254740993,",
            "\r\n  \"b\": 1.00e+3, /* keep */ \"old\": [1,2,3],",
            "\r\n  \"str\": \"\\uD83D\\uDE80//\" // tail\r\n}\r\n"
        ));
        let draft = doc(r#"{
            "a":9007199254740992,"b":1000,"str":"🚀//",
            "":{"a.b/~":{"0":null}},"__proto__":false,
            "list":[1,/* omit */2,1,],"nested":{"x":{},"y":""}
        }"#);
        let patch = pins(&base, &draft);
        let result = apply(&base, &patch).unwrap();
        equivalent(&result, &draft.raw);
        assert!(result.raw.starts_with("\u{feff}{\r\n  // keep\r\n  \"\\u0061\" : 9007199254740992,"));
        assert!(result.raw.contains("1.00e+3, /* keep */"));
        assert!(result.raw.contains("\\uD83D\\uDE80//\" // tail\r\n,"));
        assert!(result.raw.ends_with("}\r\n"));
        assert!(!result.raw.contains("omit"));
        assert!(patch.0.iter().any(|op| op.path == ["", "a.b/~", "0"]));
        assert!(patch.0.iter().any(|op| op.path == ["nested", "x"]));
        assert!(patch.0.iter().any(|op| op.path == ["nested", "y"]));
        assert!(apply(&base, &Patch::default()).unwrap().raw == base.raw);
        let n = doc(r#"{"a":1e-300,"b":0.12345678901234567891,"c":-0.0}"#);
        let m = doc(r#"{"c":0,"b":0.12345678901234567892,"a":10e-301}"#);
        assert_eq!(pins(&n, &m).0.len(), 1);
    }

    #[test]
    fn containers_and_order() {
        let b = doc(r#"{
            "permission":{"*":0,"shell":1},"agent":{"z":{"delay":{"x":1,"*":2}}},
            "list":[1,2,2],"x":false,"y":{"child":0},"z":{"old":1}
        }"#);
        let d = doc(r#"{
            "permission":{"shell":1,"*":0},"agent":{"z":{"delay":{"*":2,"x":1}}},
            "list":[2,1,2],"x":{"new":true},"y":{}
        }"#);
        let p = pins(&b, &d);
        assert_eq!(p.0.len(), 6);
        assert!(p.0.iter().any(|op| op.path == ["agent", "z", "delay"]));
        assert!(p.0.iter().any(|op| op.path == ["permission"]));
        assert!(p.0.iter().any(|op| op.path == ["x"]));
        assert!(p.0.iter().any(|op| op.path == ["z"]));
        equivalent(&apply(&b, &p).unwrap(), &d.raw);
        let upstream = doc(r#"{"x":{"other":0},"z":{"again":2}}"#);
        let replay = apply(&upstream, &p).unwrap();
        assert!(replay.root.get("y").is_none() && replay.root.get("z").is_none());
        assert!(replay.root.get("x").unwrap().get("other").is_none());
        let ordinary = doc(r#"{"provider":{"permission":{"a":1,"b":2}}}"#);
        let shuffled = doc(r#"{/* hi */"provider":{"permission":{"b":2,"a":1}}}"#);
        assert!(pins(&ordinary, &shuffled).0.is_empty());
    }

    #[test]
    fn sticky_changes() {
        let b = doc(r#"{"a":0,"k":null}"#);
        let d = doc(r#"{"a":9}"#);
        let p = pins(&b, &d);
        let equal = rebase(&b, &d, &p).unwrap();
        let extra = doc(r#"{"a":9,"other":false}"#);
        let updated = edit(&d, &equal, &extra, &p).unwrap();
        assert_eq!(updated.0.len(), 3);
        equivalent(&apply(&doc(r#"{"a":10,"k":0}"#), &updated).unwrap(), &extra.raw);
        let basis = basis(d, &p, None);
        let first = basis.preview(&equal, &[], &items(&["op0"], &[])).unwrap();
        assert!(first.raw_text == equal.raw);
        assert_eq!(first.release_ids.len(), 1);
        let (after, _) = basis.propose(&equal, &first.release_ids).unwrap();
        assert_eq!(after.0.len(), 1);
        let second = basis.preview(&equal, &first.release_ids, &items(&["op1"], &[])).unwrap();
        assert!(second.raw_text == equal.raw);
        assert!(basis.propose(&equal, &second.release_ids).unwrap().0.0.is_empty());
        let changed = doc(r#"{"a":7}"#);
        let (re_pinned, _) = basis.propose(&changed, &second.release_ids).unwrap();
        assert_eq!(re_pinned.0.len(), 1);
        assert!(re_pinned.0[0].id.is_none());
        equivalent(&apply(&b, &re_pinned).unwrap(), r#"{"a":7,"k":null}"#);
    }

    #[test]
    fn reset_latest() {
        let b1 = doc(r#"{"retry":{"max_delay":1},"model":"p/a","x":null}"#);
        let local = doc(r#"{"retry":{"max_delay":9},"local":false,"x":null}"#);
        let p = pins(&b1, &local);
        assert_eq!(p.0.len(), 3);
        let b2 = doc(r#"{"retry":{"max_delay":2,"respect_headers":true},"model":"p/b","more":3}"#);
        let effective = rebase(&b1, &b2, &p).unwrap();
        equivalent(&effective, r#"{"retry":{"max_delay":9,"respect_headers":true},"local":false,"more":3}"#);
        let marks = changes(&b2, &p, &[]);
        assert_eq!(marks[0].kind, ChangeKind::Added);
        assert_eq!(marks[1].kind, ChangeKind::Removed);
        assert_eq!(marks[2].kind, ChangeKind::Set);
        let basis = basis(b2, &p, None);
        let draft = doc(r#"{
            "retry":{"max_delay":9,"respect_headers":true},"local":false,
            "more":3, // draft
            "unsaved":"text"
        }"#);
        let first = basis.preview(&draft, &[], &items(&["op1"], &[])).unwrap();
        assert!(first.raw_text.contains("// draft"));
        let second = basis.preview(&doc(&first.raw_text), &first.release_ids, &items(&["op0"], &[])).unwrap();
        let after = doc(&second.raw_text);
        equivalent(&after, r#"{"retry":{"max_delay":9,"respect_headers":true},"model":"p/b","more":3,"unsaved":"text"}"#);
        let redel = doc(r#"{"retry":{"max_delay":9,"respect_headers":true},"more":3,"unsaved":"text"}"#);
        let (saved, _) = basis.propose(&redel, &second.release_ids).unwrap();
        assert!(saved.0.iter().any(|op| op.path == ["model"] && op.id.is_none()));
        let all = basis.preview(&after, &second.release_ids, &ResetTarget::All).unwrap();
        assert!(all.raw_text == basis.base.raw);
        let final_draft = doc(&all.raw_text.replace("\"max_delay\":2", "\"max_delay\":7"));
        let (saved, next) = basis.propose(&final_draft, &all.release_ids).unwrap();
        assert_eq!(saved.0.len(), 1);
        equivalent(&next, &final_draft.raw);
    }

    #[test]
    fn conflict_requires_all_blockers_not_remote_deletions() {
        let b = doc(r#"{"a":{"n":1},"b":{"n":1},"old":false}"#);
        let d = doc(r#"{"a":{"n":9},"b":{"n":8},"old":false}"#);
        let p = pins(&b, &d);
        let c = doc(r#"{"a":null,"b":"changed","new":true}"#);
        let blocked = rebase(&b, &c, &p).unwrap_err();
        assert_eq!(blocked, PatchError::Conflict(vec!["op0".into(), "op1".into()]));
        let basis = basis(b, &p, Some(c));
        let draft = doc(r#"{"a":{"n":9},"b":{"n":8},"old":false,"mine":42}"#);
        assert!(matches!(basis.propose(&draft, &[]), Err(PatchError::Conflict(_))));
        let incomplete = basis.preview(&draft, &[], &items(&["op0"], &[]));
        assert!(matches!(incomplete, Err(PatchError::Conflict(ids)) if ids.len() == 1));
        let both = basis.preview(&draft, &[], &items(&["op0", "op1"], &[])).unwrap();
        let result = doc(&both.raw_text);
        equivalent(&result, r#"{"a":null,"b":"changed","new":true,"mine":42}"#);
        let second = basis.preview(&result, &both.release_ids, &items(&[], &[&["mine"]])).unwrap();
        assert!(second.changes.is_empty());
        let (saved, effective) = basis.propose(&doc(&second.raw_text), &second.release_ids).unwrap();
        assert!(saved.0.is_empty());
        assert!(effective.raw == basis.latest().raw);
    }

    #[test]
    fn reset_even_when_reverted_and_preserve_empty_parent() {
        let b = doc(r#"{"empty":{},"s":null}"#);
        let d = doc(r#"{"empty":{"a":1},"created":{"a":2},"s":false}"#);
        let p = pins(&b, &d);
        let basis = basis(b, &p, None);
        let reverted = doc(r#"{"empty":{"a":1},"created":{"a":2},"s":null}"#);
        let preview = basis.preview(&reverted, &[], &items(&["op2"], &[])).unwrap();
        assert_eq!(preview.release_ids.len(), 1);
        let targets = items(&["op0", "op1"], &[]);
        let reset = basis.preview(&reverted, &preview.release_ids, &targets).unwrap();
        equivalent(&doc(&reset.raw_text), r#"{"empty":{},"s":null}"#);
        assert!(reset.changes.is_empty());
    }

    #[test]
    fn upstream_alias_cannot_shadow_a_pin() {
        let b = doc(r#"{"agent":{"a":{"spawn":true}}}"#);
        let d = doc(r#"{"agent":{"a":{"spawn":false}}}"#);
        let p = pins(&b, &d);
        let c = doc(r#"{"agent":{"a":{"can_spawn":true}}}"#);
        assert!(matches!(rebase(&b, &c, &p), Err(PatchError::Conflict(_))));
        let deleted = pins(&b, &doc(r#"{"agent":{"a":{}}}"#));
        assert!(matches!(rebase(&b, &c, &deleted), Err(PatchError::Conflict(_))));
        let basis = basis(b, &p, Some(c));
        let reset = basis.preview(&d, &[], &items(&["op0"], &[])).unwrap();
        equivalent(&doc(&reset.raw_text), &basis.latest().raw);
    }

    #[test]
    fn aliases_and_invalid_targets() {
        let b = doc(r#"{"agent":{"a":{"spawn":true}},"list":[1]}"#);
        let d = doc(r#"{"agent":{"a":{"can_spawn":false}},"list":[1]}"#);
        let p = pins(&b, &d);
        let markers = changes(&b, &p, &["op1".into()]);
        assert!(markers[1].path.is_empty() && markers[1].blocked);
        let basis = basis(b, &p, None);
        let reset = basis.preview(&d, &[], &items(&["op0"], &[])).unwrap();
        assert_eq!(reset.release_ids.len(), 2);
        equivalent(&doc(&reset.raw_text), &basis.base.raw);
        let draft = doc(r#"{"agent":{"a":{"can_spawn":false}},"list":[2],"extra":{"n":1}}"#);
        for target in [
            items(&[], &[]),
            items(&["unknown"], &[]),
            items(&["op0", "op0"], &[]),
            items(&[], &[&[]]),
            items(&[], &[&["list", "0"]]),
            items(&[], &[&["list"], &["list"]]),
            items(&[], &[&["extra"]]),
            items(&[], &[&["agent", "a", "spawn"]]),
            items(&[], &[&["absent"]]),
        ] {
            assert!(matches!(basis.preview(&draft, &[], &target), Err(PatchError::InvalidReset)));
        }
        let combined = items(&["op0"], &[&["extra", "n"]]);
        let restored = basis.preview(&draft, &[], &combined).unwrap();
        equivalent(&doc(&restored.raw_text), r#"{"agent":{"a":{"spawn":true}},"list":[2]}"#);
        for ids in [vec!["op1".into()], vec!["stale".into()], vec!["op0".into(), "op0".into()]] {
            assert!(basis.propose(&draft, &ids).is_err());
        }
    }

    #[test]
    fn unsafe_destination() {
        let b = doc(r#"{"provider":{"p":{"api":"https://example.invalid/v1","options":{}}}}"#);
        let d = doc(r#"{"provider":{"p":{"api":"https://example.invalid/v1","options":{"apiKey":"{env:SYNTHETIC}","custom":false}}}}"#);
        let p = pins(&b, &d);
        check_destinations(&b, &d, &p).unwrap();
        for raw in [
            r#"{"provider":{"p":{"api":"https://example.invalid/v2"}}}"#,
            r#"{"provider":{"p":{"options":{"baseUrl":"https://example.invalid/v1"}}}}"#,
            r#"{"provider":{"p":{"api":"https://example.invalid/v1","npm":"changed"}}}"#,
            r#"{"provider":{"p":{"api":"https://example.invalid/v1","env":["OTHER"]}}}"#,
            r#"{"provider":{"p":{"api":"https://example.invalid/v1","options":{"proxy":"direct"}}}}"#,
            r#"{"provider":{"p":{"api":"https://example.invalid/v1","models":{"m":{"headers":{"Host":"other"}}}}}}"#,
            r#"{"provider":{"p":{"api":"https://example.invalid/v1"}},"proxy":false}"#,
            r#"{"provider":{"p":{"api":"https://example.invalid/v1"}},"k":"{file:never-read}"}"#,
            r#"{}"#,
        ] {
            assert!(matches!(rebase(&b, &doc(raw), &p), Err(PatchError::TrustRequired)));
        }
        let unsafe_latest = doc(r#"{"provider":{"p":{"api":"other"}}}"#);
        let conflict = basis(b, &p, Some(unsafe_latest));
        assert!(matches!(conflict.preview(&d, &[], &ResetTarget::All), Err(PatchError::TrustRequired)));
        let mcp = doc(r#"{"mcp":{"x":{"type":"local","command":["tool"],"cwd":"a","env":{}}}}"#);
        for raw in [
            r#"{"mcp":{"x":{"type":"local","command":["tool","arg"],"cwd":"a","env":{}}}}"#,
            r#"{"mcp":{"x":{"type":"local","command":["tool"],"cwd":"b","env":{}}}}"#,
            r#"{"mcp":{"x":{"type":"remote","url":"https://example.invalid"}}}"#,
        ] {
            assert!(matches!(rebase(&mcp, &doc(raw), &Patch::default()), Err(PatchError::TrustRequired)));
        }
        assert!(!format!("{p:?}").contains("SYNTHETIC"));
        let keyed = doc(r#"{"provider":{"p":{"options":{"apiKey":"configured"}}}}"#);
        let implicit = doc(r#"{"provider":{"p":{"options":{}}}}"#);
        assert!(matches!(
            rebase(&keyed, &implicit, &Patch::default()),
            Err(PatchError::TrustRequired)
        ));
        let redirected = doc(r#"{"provider":{"p":{"options":{"baseURL":"other"}}}}"#);
        let redirect = pins(&implicit, &redirected);
        assert!(matches!(
            rebase(&implicit, &keyed, &redirect),
            Err(PatchError::TrustRequired)
        ));
    }

    #[test]
    fn reject_ambiguous_and_over_budget() {
        for raw in [r#"{"a":1,"\u0061":2}"#, r#"{"a":1}/*"#, "[]", "{,}", "{}{}"] {
            assert!(parse(raw).is_err());
        }
        let too_deep = format!("{{\"k\":{}0{}}}", "[".repeat(DEPTH), "]".repeat(DEPTH));
        assert!(matches!(parse(&too_deep), Err(PatchError::Limit)));
        assert!(matches!(parse(&" ".repeat(BYTES + 1)), Err(PatchError::Limit)));
        let b = doc("{}");
        let many = (0..=OPS).map(|i| format!("\"k{i}\":1")).collect::<Vec<_>>().join(",");
        let d = doc(&format!("{{{many}}}"));
        assert!(matches!(edit(&b, &b, &d, &Patch::default()), Err(PatchError::Limit)));
        // The raw document fits but serialized Put quotes do not.
        let text = "\\\"".repeat(BYTES / 3);
        let escaped = doc(&format!("{{\"k\":\"{text}\"}}"));
        assert!(matches!(
            edit(&b, &b, &escaped, &Patch::default()),
            Err(PatchError::Limit)
        ));
        let mut p = pins(&b, &doc(r#"{"a":null,"b":false}"#));
        p.0[1].path = vec!["a".into(), "b".into()];
        assert!(apply(&b, &p).is_err());
        p.0[1].path = vec!["a".into()];
        assert!(apply(&b, &p).is_err());
        p.0[1].path = vec!["permission".into(), "shell".into()];
        assert!(apply(&b, &p).is_err());
    }
}
