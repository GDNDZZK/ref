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
    Atom(String), // true, false, null
    Number { decimal: String, token: String },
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

    fn text(&self) -> Option<&str> {
        match &self.kind {
            Kind::Text(s) => Some(s),
            _ => None,
        }
    }

    fn atom(&self, value: &str) -> bool {
        matches!(&self.kind, Kind::Atom(s) if s == value)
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
    Providers,
    Provider,
    ProviderOptions,
    Models,
    Model,
    Limit,
    Mcps,
    Mcp,
    Integer,
    Payload,
    Exact, // transport and splice verification, including order and number tokens
    Rules,
    Plain,
}

impl Scope {
    fn child(self, key: &str) -> Self {
        match (self, key) {
            (Self::Root, "agent" | "mode") => Self::Agents,
            (Self::Agents, _) => Self::Agent,
            (Self::Root | Self::Agent, "tools" | "permission" | "delay") => Self::Rules,
            (Self::Root, "provider") => Self::Providers,
            (Self::Providers, _) => Self::Provider,
            (Self::Provider, "options") => Self::ProviderOptions,
            (Self::ProviderOptions, "chunkTimeout") => Self::Integer,
            (Self::Provider, "models") => Self::Models,
            (Self::Models, _) => Self::Model,
            (Self::Model, "limit") => Self::Limit,
            (Self::Limit, "input" | "output" | "context" | "compact") => Self::Integer,
            (Self::Root, "mcp") => Self::Mcps,
            (Self::Mcps, _) => Self::Mcp,
            (Self::Mcp, "timeout") => Self::Integer,
            (Self::Mcp, "env" | "environment" | "headers")
            | (Self::Provider | Self::ProviderOptions, "headers")
            | (Self::Model, "options" | "variants" | "headers")
            | (Self::Agent, "options")
            | (Self::Payload, _) => Self::Payload,
            (Self::Agent, _) if !agent_field(key) => Self::Payload,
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
        (Kind::Number { decimal: x, token: u }, Kind::Number { decimal: y, token: v }) => {
            x == y && match scope {
                Scope::Payload | Scope::Exact => u == v,
                Scope::Integer => u.parse::<u64>().is_ok() == v.parse::<u64>().is_ok(),
                _ => true,
            }
        }
        (Kind::Array(x), Kind::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(Some(x), Some(y), scope))
        }
        (Kind::Object(x), Kind::Object(y)) if x.len() == y.len() => {
            if matches!(scope, Scope::Rules | Scope::Exact) {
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
                match token {
                    "true" | "false" | "null" => Kind::Atom(token.into()),
                    "" => return Err(PatchError::Invalid),
                    _ => Kind::Number { decimal: decimal(token)?, token: token.into() },
                }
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
    // Wire order is significant for insertions. Earlier patches were emitted
    // in sorted order, so they still reconstruct exactly the same E.
    order: Vec<&'a str>,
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
                if !branch.children.contains_key(key.as_str()) {
                    branch.order.push(key);
                }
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
        for &key in &self.order {
            self.children[key].collect(out);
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
        for &key in &self.order {
            let child = &self.children[key];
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
        for &key in &self.order {
            if !map.contains_key(key) {
                let child = &self.children[key];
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
                    compact == *raw && same(Some(&expected), after, Scope::Exact)
                }
            };
            return ok.then_some(()).ok_or(PatchError::Invalid);
        }
        let mut count = 0;
        if let Some(map) = before.and_then(Node::object) {
            for (key, m) in map {
                if !self.children.contains_key(key.as_str()) {
                    if !same(Some(&m.value), after.and_then(|n| n.get(key)), Scope::Exact) {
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

fn alias_groups(scope: Scope) -> &'static [&'static [&'static str]] {
    match scope {
        Scope::ProviderOptions => &[&["baseURL", "baseUrl", "base_url"], &["apiKey", "api_key"]],
        Scope::Model => &[&["reasoning", "thinking"]],
        Scope::Agent => &[&["disable", "disabled"], &["can_spawn", "spawn"]],
        Scope::Mcp => &[&["environment", "env"]],
        _ => &[],
    }
}

fn aliases(path: &[String]) -> Option<(usize, &'static [&'static str])> {
    let mut scope = Scope::Root;
    for (i, key) in path.iter().enumerate() {
        for &names in alias_groups(scope) {
            if names.contains(&key.as_str()) {
                return Some((i, names));
            }
        }
        scope = scope.child(key);
    }
    None
}

fn ambiguous(node: &Node, scope: Scope) -> bool {
    let Some(map) = node.object() else { return false };
    alias_groups(scope).iter().any(|names| {
        names.iter().filter(|&&k| map.contains_key(k)).nth(1).is_some()
    }) || map.iter().any(|(k, m)| ambiguous(&m.value, scope.child(k)))
}

// Project each touched group independently. A scalar blocking another branch
// must not hide a second, independently knowable blocker in this response.
fn check_aliases(root: &Node, patch: &Patch) -> Result<()> {
    let mut written = BTreeSet::new();
    let mut removed = BTreeSet::new();
    for op in &patch.0 {
        if let Some((i, _)) = aliases(&op.path) {
            if matches!(op.action, Action::Put(_)) {
                written.insert(&op.path[..=i]);
            } else if op.path.len() == i + 1 {
                removed.insert(&op.path[..=i]);
            }
        }
    }
    let mut blocked = Vec::new();
    for op in &patch.0 {
        if let Some((i, names)) = aliases(&op.path) {
            let parent = root.at(&op.path[..i]);
            let mut path = op.path[..=i].to_vec();
            for &name in names {
                if name == op.path[i] {
                    continue;
                }
                path[i] = name.into();
                let other = written.contains(path.as_slice());
                let existing = field(parent, name).is_some() && !removed.contains(path.as_slice());
                // Permit a local rename, never a server spelling change that
                // defeats a tombstone, or a pair of competing writes.
                if (other && !removed.contains(&op.path[..=i])) || (existing && !other) {
                    blocked.push(op);
                    break;
                }
            }
        } else if let Action::Put(raw) = &op.action {
            let scope = op.path.iter().fold(Scope::Root, |s, k| s.child(k));
            if matches!(scope, Scope::Providers | Scope::Provider | Scope::ProviderOptions
                | Scope::Models | Scope::Model | Scope::Agents | Scope::Agent | Scope::Mcps | Scope::Mcp)
                && ambiguous(&scan(raw)?, scope)
            {
                blocked.push(op);
            }
        }
    }
    require_clear(blocked)
}

fn require_clear(blocked: Vec<&Op>) -> Result<()> {
    if blocked.is_empty() {
        return Ok(());
    }
    let ids = blocked.into_iter().map(|op| op.id.clone()).collect::<Option<Vec<_>>>();
    Err(PatchError::Conflict(ids.ok_or(PatchError::Invalid)?))
}

fn members(node: Option<&Node>) -> impl Iterator<Item = (&str, &Node)> {
    node.and_then(Node::object).into_iter().flatten().map(|(k, m)| (k.as_str(), &m.value))
}

fn agent_names(root: &Node) -> impl Iterator<Item = &str> {
    ["mode", "agent"].into_iter().flat_map(move |k| members(root.get(k)).map(|(id, _)| id))
}

fn agent_node<'a>(root: &'a Node, layer: &str, name: &str) -> Option<&'a Node> {
    root.get(layer)?.get(name)
}

// Permission::aliases expands a tool, not a subject. For globs or a
// tombstone assume overlap unless we can exclude it. Delay uses raw names.
fn tools(block: Option<&Node>, delay: bool) -> BTreeSet<&str> {
    let mut out = BTreeSet::new();
    if block.and_then(Node::object).is_none() {
        out.insert("*");
    }
    for (key, _) in members(block) {
        if key.contains(['*', '?']) {
            out.insert("*");
        } else if delay {
            out.insert(key);
        } else {
            match key {
                "edit" => out.extend(["write", "edit", "delete"]),
                "write" | "patch" | "multiedit" | "apply_patch" => out.extend(["write", "edit"]),
                "glob" | "list" | "ls" => out.extend(["find"]),
                "shell" => out.extend(["bash"]),
                "fetch" | "web_fetch" => out.extend(["webfetch"]),
                _ => out.extend([key]),
            }
        }
    }
    out
}

impl<'a> Branch<'a> {
    fn covering(&self, path: &[&str]) -> Option<&'a Op> {
        let mut branch = self;
        for &k in path {
            if branch.op.is_some() {
                break;
            }
            branch = branch.children.get(k)?;
        }
        branch.op
    }

    fn writes(&self) -> bool {
        self.op.is_some_and(|op| matches!(op.action, Action::Put(_)))
            || self.children.values().any(Self::writes)
    }
}

struct RulePin<'a> {
    id: &'a str,
    delay: bool,
    keys: BTreeSet<&'a str>,
}

fn block_overlaps(pins: &[RulePin<'_>], block: &Node, delay: bool, ids: &mut BTreeSet<String>) {
    let higher = tools(Some(block), delay);
    for pin in pins {
        if pin.delay == delay && (higher.contains("*") || pin.keys.contains("*")
            || higher.iter().any(|k| pin.keys.contains(k)))
        {
            ids.insert(pin.id.to_owned());
        }
    }
}

fn rule_layer<'a>(
    index: &Branch<'a>,
    prefix: &[&str],
    before: Option<&'a Node>,
    after: Option<&Node>,
    pins: &mut Vec<RulePin<'a>>,
    ids: &mut BTreeSet<String>,
) {
    let mut path = prefix.to_vec();
    for key in ["tools", "permission", "delay"] {
        let delay = key == "delay";
        let a = field(before, key);
        let b = field(after, key);
        path.push(key);
        if let Some(pin) = index.covering(&path) {
            if (a.is_some() || pin.path.len() == path.len()) && let Some(id) = &pin.id {
                pins.push(RulePin { id, delay, keys: tools(a, delay) });
            }
        } else if !pins.is_empty() && !same(a, b, Scope::Rules) {
            for block in [a, b].into_iter().flatten() {
                block_overlaps(pins, block, delay, ids);
            }
        }
        path.pop();
    }
}

const DISABLE: &[&str] = &["disable", "disabled"];
const SPAWN: &[&str] = &["can_spawn", "spawn"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gate {
    Absent,
    Drop,
    Apply,
}

// On means disabled=true; Off includes null and other non-true values.
// AliasOff also covers a lower object with neither spelling.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LowerGate {
    Missing,
    PrimaryOn,
    PrimaryOff,
    AliasOn,
    AliasOff,
}

const LOWER_GATES: [LowerGate; 5] = [
    LowerGate::Missing, LowerGate::PrimaryOn, LowerGate::PrimaryOff,
    LowerGate::AliasOn, LowerGate::AliasOff,
];

#[derive(Clone, Copy)]
struct Gates {
    mode: Gate,
    agent: Gate,
}

impl Gates {
    fn present(self, builtin: bool) -> bool {
        match self.agent {
            Gate::Apply => true,
            Gate::Drop => false,
            Gate::Absent => self.mode == Gate::Apply || (self.mode == Gate::Absent && builtin),
        }
    }

    fn dropped(self) -> bool {
        self.mode == Gate::Drop || self.agent == Gate::Drop
    }

    fn contributes(self) -> [bool; 2] {
        [self.mode == Gate::Apply && self.agent != Gate::Drop, self.agent == Gate::Apply]
    }
}

// Project just the control inputs. A structural blocker elsewhere must
// not prevent collecting IDs here. Whole pins read from the old effective
// tree; child writes can create an object, child removals alone cannot.
struct AgentLayer<'a> {
    old: Option<&'a Node>,
    source: Option<&'a Node>,
    branch: Option<&'a Branch<'a>>,
    object: bool,
    masked: bool,
}

impl<'a> AgentLayer<'a> {
    fn project(
        index: Option<&'a Branch<'a>>,
        old: &'a Node,
        next: &'a Node,
        layer: &str,
        name: &str,
    ) -> Self {
        let parent = index.and_then(|i| i.children.get(layer));
        let branch = parent.and_then(|i| i.children.get(name));
        let whole = parent.and_then(|i| i.op).or_else(|| branch.and_then(|i| i.op));
        let map = if whole.is_some() { old } else { next }.get(layer);
        let source = field(map, name);
        let object = source.and_then(Node::object).is_some()
            || (whole.is_none() && branch.is_some_and(Branch::writes));
        let masked = map.is_some_and(|m| m.object().is_none()) || (source.is_some() && !object);
        Self { old: agent_node(old, layer, name), source, branch, object, masked }
    }

    fn projected_field(&self, key: &str) -> Option<&'a Node> {
        let pin = self.branch.and_then(|b| b.children.get(key));
        // A descendant Put forces a non-boolean object in both projections.
        if pin.is_some_and(|p| p.op.is_some() || p.writes()) {
            field(self.old, key)
        } else {
            field(self.source, key)
        }
    }

    fn boolean(&self, keys: &[&str]) -> Option<bool> {
        // Presence, even of null, wins over the second spelling.
        let value = keys.iter().find_map(|k| self.projected_field(k))?;
        (value.atom("true") || value.atom("false")).then_some(value.atom("true"))
    }

    fn disabled(&self) -> bool {
        self.boolean(DISABLE) == Some(true)
    }

    fn gate(&self, lower: LowerGate) -> Gate {
        if self.masked || (!self.object && lower == LowerGate::Missing) {
            return Gate::Absent;
        }
        // Merge by spelling before selecting the first key, not vice versa.
        let disabled = if let Some(primary) = self.projected_field("disable") {
            primary.atom("true")
        } else {
            match lower {
                LowerGate::PrimaryOn => true,
                LowerGate::PrimaryOff => false,
                _ => self.projected_field("disabled")
                    .map_or(lower == LowerGate::AliasOn, |n| n.atom("true")),
            }
        };
        if disabled { Gate::Drop } else { Gate::Apply }
    }

    fn may_skip(&self, next: &Self) -> bool {
        LOWER_GATES.into_iter().any(|lower| {
            self.gate(lower) != Gate::Drop && next.gate(lower) == Gate::Drop
        })
    }

    fn definite_assignment(&self, keys: &[&str]) -> bool {
        // A lower can_spawn (even null) can mask an explicit spawn.
        !self.disabled() && self.boolean(&keys[..1]).is_some()
    }

    fn changed(&self, other: &Self, keys: &[&str]) -> bool {
        if self.masked != other.masked {
            return true;
        }
        for key in keys {
            let value = self.projected_field(key);
            if !same(value, other.projected_field(key), Scope::Rules) {
                return true;
            }
            if value.is_some() {
                break;
            }
        }
        false
    }
}

// Compare executions over one fixed lower document. In particular an agent
// already applied on both sides hasn't resumed just because mode resumed.
fn executions(
    m: &AgentLayer<'_>, n: &AgentLayer<'_>, x: &AgentLayer<'_>, y: &AgentLayer<'_>,
) -> impl Iterator<Item = (Gates, Gates, [LowerGate; 2])> {
    let modes = LOWER_GATES.map(|l| (l, m.gate(l), n.gate(l)));
    let agents = LOWER_GATES.map(|l| (l, x.gate(l), y.gate(l)));
    modes.into_iter().flat_map(move |(lm, old, new)| {
        agents.into_iter().map(move |(la, before, after)| {
            (Gates { mode: old, agent: before }, Gates { mode: new, agent: after }, [lm, la])
        })
    })
}

fn agent_blockers(
    index: &Branch<'_>,
    old: &Node,
    next: &Node,
    name: &str,
    global: &[RulePin<'_>],
    ids: &mut BTreeSet<String>,
) {
    let before = |layer| AgentLayer::project(None, old, old, layer, name);
    let after = |layer| AgentLayer::project(Some(index), old, next, layer, name);
    let (m, n) = (before("mode"), after("mode"));
    let (x, y) = (before("agent"), after("agent"));
    let mode_gate = m.may_skip(&n) || n.may_skip(&m);
    let mut agent_gate = x.may_skip(&y) || y.may_skip(&x);
    let mut builtin_changed = false;
    let mut recreated = false;
    let mut lost = [false; 2];
    let mut resumed = [false; 2];
    let delays = [n.projected_field("delay"), y.projected_field("delay")];
    for (before, after, lower) in executions(&m, &n, &x, &y) {
        let removed_changed = before.present(true) != after.present(true);
        agent_gate |= removed_changed;
        builtin_changed |= removed_changed || before.dropped() != after.dropped();
        recreated |= before.mode == Gate::Drop && before.agent == Gate::Absent
            && after.agent == Gate::Apply;
        let (left, right) = (before.contributes(), after.contributes());
        for i in 0..2 {
            lost[i] |= left[i] && !right[i];
            resumed[i] |= !left[i] && right[i]
                && (delays[i].is_some() || lower[i] != LowerGate::Missing);
        }
    }

    // The builtin rules survive only if no layer removed the builtin.
    // A later object recreates a plain agent. Explicit permissions, unlike
    // delay, accumulate per document and are appended after this process.
    if matches!(name, "plan" | "explore") && builtin_changed {
        for pin in global {
            if !pin.delay && (pin.keys.contains("*")
                || ["edit", "write", "delete"].iter().any(|k| pin.keys.contains(*k))
                || (name == "plan" && pin.keys.contains("bash")))
            {
                ids.insert(pin.id.to_owned());
            }
        }
    }

    // Conversely, an unchanged but newly active delay can now shadow a
    // global delay. Its keys are raw tool names, not permission aliases.
    for (active, delay) in resumed.into_iter().zip(delays) {
        if !active {
            continue;
        }
        match delay {
            Some(d) if matches!(d.kind, Kind::Object(_) | Kind::Number { .. }) => {
                block_overlaps(global, d, true, ids);
            }
            // An executing lower object can supply any missing delay.
            None => ids.extend(global.iter().filter(|p| p.delay).map(|p| p.id.to_owned())),
            Some(_) => {} // null and invalid non-objects mask the lower delay
        }
    }

    let mut block = |layer: &str, keys: &[&str]| {
        for &key in keys {
            if let Some(pin) = index.covering(&[layer, name, key]) {
                if (pin.path.len() == 3 || matches!(pin.action, Action::Remove)
                    || field(agent_node(old, layer, name), key).is_some())
                    && let Some(id) = &pin.id
                {
                    ids.insert(id.clone());
                }
            } else if let Some(branch) = index.children.get(layer)
                .and_then(|b| b.children.get(name)).and_then(|b| b.children.get(key))
            {
                let mut ops = Vec::new();
                branch.collect(&mut ops);
                ids.extend(ops.into_iter().filter_map(|op| op.id.clone()));
            }
        }
    };
    if x.changed(&y, DISABLE) || recreated {
        block("mode", DISABLE);
    }
    if mode_gate && x.boolean(DISABLE).is_none() && y.boolean(DISABLE).is_none() {
        block("agent", DISABLE);
    }
    // A mode delay is lost both when mode is skipped and when the later
    // layer discards the accumulated agent. Do not apply tool aliases here.
    if lost[0] {
        block("mode", &["delay"]);
    }
    if lost[1] {
        block("agent", &["delay"]);
    }
    for group in [SPAWN, &["creatable"]] {
        let changed = x.changed(&y, group);
        let assigned = !changed && x.definite_assignment(group) && y.definite_assignment(group);
        if changed || (!assigned && (mode_gate || agent_gate)) {
            block("mode", group);
        }
        // An agent tombstone (or a non-boolean value) leaves mode in
        // charge. A local rename with a definite assignment does not.
        if agent_gate || (!assigned && (mode_gate || m.changed(&n, group))) {
            block("agent", group);
        }
    }
}

// `old` is the last effective tree for these pins. A higher pinned block
// itself cannot be changed by the source. Only global pins cross agents.
fn shadowed(old: &Document, next: &Document, patch: &Patch) -> Result<Vec<String>> {
    if patch.0.is_empty() {
        return Ok(Vec::new());
    }
    let index = Branch::index(patch)?;
    let a = &old.root;
    let b = &next.root;
    let mut ids = BTreeSet::new();
    let mut pins = Vec::new();
    rule_layer(&index, &[], Some(a), Some(b), &mut pins, &mut ids);
    let global = pins.len();
    let mut names: BTreeSet<_> = agent_names(a).chain(agent_names(b)).collect();
    for layer in ["mode", "agent"] {
        if let Some(branch) = index.children.get(layer) {
            names.extend(branch.children.keys().copied());
        }
    }
    if global != 0 {
        names.extend(["plan", "explore"]);
    }
    if names.len() > NODES {
        return Err(PatchError::Limit);
    }
    for name in names {
        let m = agent_node(a, "mode", name);
        let n = agent_node(b, "mode", name);
        let x = agent_node(a, "agent", name);
        let y = agent_node(b, "agent", name);
        pins.truncate(global);
        rule_layer(&index, &["mode", name], m, n, &mut pins, &mut ids);
        rule_layer(&index, &["agent", name], x, y, &mut pins, &mut ids);
        agent_blockers(&index, a, b, name, &pins[..global], &mut ids);
    }
    Ok(ids.into_iter().collect())
}

pub(crate) fn apply(base: &Document, patch: &Patch) -> Result<Document> {
    apply_checked(base, patch, Vec::new())
}

fn apply_checked(base: &Document, patch: &Patch, extra: Vec<String>) -> Result<Document> {
    let index = Branch::index(patch)?;
    let mut blocked = Vec::new();
    index.conflicts(&base.root, &mut blocked);
    let mut ids: BTreeSet<_> = extra.into_iter().collect();
    for result in [require_clear(blocked), check_aliases(&base.root, patch)] {
        match result {
            Err(PatchError::Conflict(more)) => ids.extend(more),
            other => other?,
        }
    }
    if !ids.is_empty() {
        let ordered = patch.0.iter().filter_map(|op| op.id.as_ref())
            .filter(|id| ids.contains(*id)).cloned().collect();
        return Err(PatchError::Conflict(ordered));
    }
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
            && !matches!(prior.and_then(|p| p.op).map(|op| &op.action), Some(Action::Put(_)))
            && let Some(map) = draft.and_then(Node::object)
            && base.is_none_or(|b| b.object().is_some())
            && !(base.is_none() && map.is_empty())
        {
            // Resurrection after Remove is a fresh diff. A saved whole Put,
            // in contrast, must keep pinning even temporarily equal leaves.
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
            let mut keys: Vec<_> = keys.into_iter().collect();
            if matches!(scope, Scope::Agent | Scope::Payload) {
                keys.sort_by_key(|key| map.get(*key).map_or(usize::MAX, |m| m.start));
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
    keys.iter().all(|key| same(field(a, key), field(b, key), Scope::Exact))
}

// Objects extend lower objects, whereas null/scalars mask them. Inserting
// an options object containing only an explicit key need not change a route.
fn same_container(a: Option<&Node>, b: Option<&Node>) -> bool {
    (a.is_none_or(|n| n.object().is_some()) && b.is_none_or(|n| n.object().is_some()))
        || same(a, b, Scope::Exact)
}

fn dynamic(node: &Node) -> bool {
    match &node.kind {
        Kind::Text(s) => s.contains("{env:") || s.contains("{file:"),
        Kind::Array(items) => items.iter().any(dynamic),
        Kind::Object(map) => map.values().any(|m| dynamic(&m.value)),
        Kind::Atom(_) | Kind::Number { .. } => false,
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

// Pass the instructions value or the normalized skills.paths value, never
// their union. Moving a skill directory into instructions is a new read.
fn implicit_inputs(root: &Node) -> Result<BTreeSet<&str>> {
    match &root.kind {
        Kind::Text(s) => Ok(BTreeSet::from([s.as_str()])),
        Kind::Array(items) => items.iter().map(|n| n.text().ok_or(PatchError::TrustRequired)).collect(),
        _ if root.atom("null") => Ok(BTreeSet::new()),
        _ => Err(PatchError::TrustRequired),
    }
}

fn check_inputs(a: &Node, b: &Node) -> Result<()> {
    fn paths<'a>(root: &'a Node, key: &str) -> Option<&'a Node> {
        let input = root.get(key)?;
        if key == "skills" && input.object().is_some() {
            input.get("paths")
        } else {
            Some(input)
        }
    }
    for key in ["instructions", "skills"] {
        let (old, new) = (paths(a, key), paths(b, key));
        if !same(old, new, Scope::Plain) && let Some(n) = new {
            let added = implicit_inputs(n)?;
            if !added.is_empty()
                && !added.is_subset(&old.map(implicit_inputs).transpose()?.unwrap_or_default())
            {
                return Err(PatchError::TrustRequired);
            }
        }
    }
    // The sets above already checked the complete path expressions. Do not
    // treat an array permutation as an additional placeholder read; still
    // inspect all other fields, including unrecognized skills metadata.
    for (key, value) in members(Some(b)) {
        let introduced = match key {
            "instructions" => false,
            "skills" => members(Some(value)).any(|(k, n)| {
                k != "paths" && introduced_reference(field(a.get(key), k), n)
            }),
            _ => introduced_reference(a.get(key), value),
        };
        if introduced {
            return Err(PatchError::TrustRequired);
        }
    }
    Ok(())
}

// Only these fields are consumed by config::apply_agent instead of being
// forwarded as additional request options.
fn agent_field(key: &str) -> bool {
    matches!(key, "name" | "description" | "display_description" | "prompt" | "model"
        | "variant" | "temperature" | "top_p" | "options" | "permission" | "tools"
        | "disable" | "disabled" | "mode" | "hidden" | "color" | "creatable"
        | "can_spawn" | "spawn" | "delay" | "steps" | "maxSteps" | "$schema")
}

fn snake(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for (i, ch) in key.chars().enumerate() {
        if i != 0 && ch.is_ascii_uppercase() {
            out.push('_');
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

// A request key may be written by the same spelling in several layers
// (the normal deep merge). Different spellings, including body/extraBody
// and Chat/Responses aliases, must not depend on insertion order. Keep an
// index of potential writers, not a model × agent product.
#[derive(Default)]
struct Writes<'a> {
    origins: BTreeSet<&'a str>,
    children: BTreeMap<String, Self>,
}

impl<'a> Writes<'a> {
    fn record(&mut self, key: String, origin: &'a str) -> Result<&mut Self> {
        let entry = self.children.entry(key).or_default();
        entry.origins.insert(origin);
        if entry.origins.len() > 1 {
            return Err(PatchError::TrustRequired);
        }
        Ok(entry)
    }

    fn nested(&mut self, value: &'a Node) -> Result<()> {
        if let Kind::Array(items) = &value.kind {
            // Arrays replace one another rather than merging by index.
            for item in items {
                Self::default().nested(item)?;
            }
        }
        for (key, inner) in members(Some(value)) {
            self.record(snake(key), key)?.nested(inner)?;
        }
        Ok(())
    }

    fn add(&mut self, options: Option<&'a Node>, direct: bool) -> Result<()> {
        for (key, value) in members(options) {
            if direct && agent_field(key) {
                continue;
            }
            if matches!(key, "body" | "extraBody") {
                for (target, _) in members(Some(value)) {
                    self.record(target.into(), key)?;
                }
                continue;
            }
            let target = match key {
                "textVerbosity" => {
                    self.record("text".into(), key)?;
                    "verbosity".into()
                }
                _ => snake(key),
            };
            self.record(target, key)?.nested(value)?;
        }
        Ok(())
    }

    fn compatible(&self, other: &Self) -> Result<()> {
        for (key, entry) in &self.children {
            if let Some(existing) = other.children.get(key) {
                if existing.origins != entry.origins {
                    return Err(PatchError::TrustRequired);
                }
                entry.compatible(existing)?;
            }
        }
        Ok(())
    }

    fn include(&mut self, other: Self) {
        self.origins.extend(other.origins);
        for (key, entry) in other.children {
            self.children.entry(key).or_default().include(entry);
        }
    }
}

fn check_overlays(root: &Node, patch: &Patch) -> Result<()> {
    if patch.0.len() > OPS {
        return Err(PatchError::Limit);
    }
    let mut all = Writes::default();
    for (_, p) in members(root.get("provider")) {
        for (_, m) in members(p.get("models")) {
            let mut model = Writes::default();
            model.add(m.get("options"), false)?;
            for (_, v) in members(m.get("variants")) {
                let mut variant = Writes::default();
                variant.add(Some(v), false)?;
                variant.compatible(&model)?;
                all.include(variant);
            }
            all.include(model);
        }
    }
    for name in agent_names(root).collect::<BTreeSet<_>>() {
        let mut writes = Writes::default();
        for layer in ["mode", "agent"] {
            let agent = agent_node(root, layer, name);
            writes.add(field(agent, "options"), false)?;
            writes.add(agent, true)?;
        }
        writes.compatible(&all)?;
    }
    Ok(())
}

fn safe_overlay(a: Option<&Node>, b: Option<&Node>, direct: bool) -> bool {
    // Model (capital M) is also `model` on Responses. In the direct
    // agent fields lower-case `model` is a selector, not a body write.
    same_container(a, b) && stable(a, b, &["Model"])
        && (direct || stable(a, b, &["model"]))
        && ["body", "extraBody"].iter().all(|k| {
            let (x, y) = (field(a, k), field(b, k));
            // apply_agent deep-merges options but inserts a direct field
            // wholesale. Even {} can erase an earlier body.model.
            (!direct || x.is_some() == y.is_some())
                && same_container(x, y) && stable(x, y, &["model", "Model"])
        })
}

fn safe_agent_routes(a: &Node, b: &Node) -> bool {
    ["mode", "agent"].iter().all(|layer| {
        let (old, new) = (a.get(layer), b.get(layer));
        same_container(old, new) && members(old).chain(members(new)).all(|(id, _)| {
            let (x, y) = (field(old, id), field(new, id));
            safe_overlay(x, y, true) && safe_overlay(field(x, "options"), field(y, "options"), false)
        })
    })
}

fn safe_headers(a: Option<&Node>, b: Option<&Node>) -> bool {
    // Custom headers may affect virtual-host selection, routing or auth;
    // do not guess semantics based only on the spelling of Host.
    same(field(a, "headers"), field(b, "headers"), Scope::Exact)
}

fn safe_models(a: Option<&Node>, b: Option<&Node>) -> bool {
    if !same_container(a, b) {
        return false;
    }
    let old = a.and_then(Node::object);
    let new = b.and_then(Node::object);
    old.into_iter().chain(new).flat_map(Object::keys).all(|id| {
        let x = field(a, id);
        let y = field(b, id);
        same_container(x, y) && safe_headers(x, y)
            && safe_overlay(field(x, "options"), field(y, "options"), false)
            && same_container(field(x, "variants"), field(y, "variants"))
            && members(field(x, "variants")).chain(members(field(y, "variants"))).all(|(k, _)| {
                safe_overlay(field(field(x, "variants"), k), field(field(y, "variants"), k), false)
            })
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
        && same_container(x, y)
        && stable(Some(a), Some(b), &protocol)
        && stable(x, y, &route)
        && safe_headers(x, y)
        && safe_headers(Some(a), Some(b))
        && !field(y, "headers").is_some_and(dynamic)
        && safe_models(a.get("models"), b.get("models"))
        && !route.iter().any(|k| field(y, k).is_some_and(dynamic))
        && !protocol.iter().any(|k| b.get(k).is_some_and(dynamic))
}

type Recipient<'a> = (&'a str, &'a str, Option<&'a str>);

fn model_ref(node: &Node) -> Result<Recipient<'_>> {
    let s = node.text().ok_or(PatchError::TrustRequired)?.trim();
    if dynamic(node) {
        return Err(PatchError::TrustRequired);
    }
    let (base, variant) = s.rsplit_once('#').map_or((s, None), |(s, v)| (s, Some(v)));
    let (p, m) = base.split_once('/').ok_or(PatchError::TrustRequired)?;
    if p.is_empty() || m.is_empty() {
        return Err(PatchError::TrustRequired);
    }
    Ok((p, m, variant))
}

// mode is applied first. Disabling removes the entire accumulated agent;
// a later object recreates it, not just its model field. An implicit first
// model is handled separately by the catalog, never guessed here.
fn agent_choice<'a>(root: &'a Node, agent: &str) -> (Option<&'a Node>, Option<&'a Node>, bool) {
    let mut model = None;
    let mut variant = None;
    let mut disabled = false;
    for layer in ["mode", "agent"] {
        let Some(n) = agent_node(root, layer, agent).filter(|n| n.object().is_some()) else {
            continue;
        };
        disabled = agent_disabled(Some(n));
        if disabled {
            model = None;
            variant = None;
            continue;
        }
        if let Some(v) = n.get("model") {
            model = Some(v).filter(|n| {
                !n.atom("null") && !n.text().is_some_and(|s| s.trim().is_empty())
            });
        }
        if let Some(v) = n.get("variant").filter(|n| n.text().is_some()) {
            variant = Some(v).filter(|n| n.text() != Some(""));
        }
    }
    (model, variant, disabled)
}

// peers passes the creator's actual selection when neither the target nor
// the document supplies a model. A catalog's first model is not a bound.
fn may_inherit(root: &Node, name: &str, has_top: bool) -> bool {
    if has_top {
        return false;
    }
    // A model supplied only by mode can still be cleared by agent.model
    // from a compatibility file if the subscription extends that object.
    let later = root.get("agent");
    if later.is_none_or(|n| n.object().is_some())
        && field(later, name).is_none_or(|n| n.object().is_some() && n.get("model").is_none())
    {
        return true;
    }
    agent_choice(root, name).0.is_none_or(|m| model_ref(m).is_err())
}

fn recipient<'a>(root: &'a Node, agent: &str) -> Result<Option<Recipient<'a>>> {
    let (model, variant, disabled) = agent_choice(root, agent);
    if disabled {
        return Ok(None);
    }
    if let Some(n) = model {
        let (p, m, explicit) = model_ref(n)?;
        if explicit.is_none() && variant.is_some_and(dynamic) {
            return Err(PatchError::TrustRequired);
        }
        return Ok(Some((p, m, explicit.or_else(|| variant.and_then(Node::text)))));
    }
    root.get("model").filter(|v| !v.atom("null")).map(model_ref).transpose()
}

#[derive(PartialEq, Eq)]
enum VariantSource<'a> {
    Exact(&'a str),
    Clear,
    Open,
}

fn variant_source<'a>(root: &'a Node, name: &str) -> Result<VariantSource<'a>> {
    let Some(model) = agent_choice(root, name).0 else {
        // A top-level model never picks up the agent's variant.
        return Ok(VariantSource::Clear);
    };
    if let Some(v) = model_ref(model)?.2 {
        return Ok(VariantSource::Exact(v)); // including an explicit trailing #
    }
    // Walk backwards looking for the last writer. A missing key can be
    // filled by the lower object; null masks that key but doesn't assign
    // anything, so the variant already accumulated in mode survives.
    for layer in ["agent", "mode"] {
        let entry = AgentLayer::project(None, root, root, layer, name);
        if entry.masked || entry.projected_field("disable").is_some_and(|v| v.atom("true")) {
            continue;
        }
        let Some(value) = entry.projected_field("variant") else {
            return Ok(VariantSource::Open);
        };
        if let Some(text) = value.text() {
            if dynamic(value) {
                return Err(PatchError::TrustRequired);
            }
            if text.is_empty() {
                return Ok(VariantSource::Clear);
            }
            if layer == "mode" && entry.projected_field("disable").is_none() {
                // An inherited disable may remove mode before agent rebuilds it.
                return Ok(VariantSource::Open);
            }
            return Ok(VariantSource::Exact(text));
        }
    }
    Ok(VariantSource::Clear)
}

fn sends(key: &str) -> bool {
    matches!(key, "options" | "prompt" | "temperature" | "top_p") || !agent_field(key)
}

// Data flow belongs to the logical agent, not to whichever mode/agent map
// supplied a field. Ancestor puts and tombstones also cover their payloads.
#[derive(Default)]
struct Flows {
    shared: bool,
    agents: BTreeSet<String>,
    // Keep checking the selector of any whole-agent pin, but a Put of
    // e.g. {creatable:false} is not itself an inheritable prompt.
    whole_agents: BTreeSet<String>,
    patch_names: BTreeSet<String>,
    descriptions: BTreeSet<String>,
    model_data: bool,
}

impl Flows {
    fn description(&mut self, name: &str) {
        // prompt::build sends the list to the creator, not to this agent.
        self.shared = true;
        self.descriptions.insert(name.into());
    }

    fn agent(&mut self, name: &str, agent: &Node) {
        if agent.get("description").is_some() {
            self.description(name);
        }
        if members(Some(agent)).any(|(k, _)| sends(k)) {
            self.agents.insert(name.into());
        }
    }

    fn layer(&mut self, layer: Option<&Node>) {
        for (name, agent) in members(layer) {
            self.agent(name, agent);
        }
    }

    fn document(&mut self, root: &Node) {
        self.shared |= ["instructions", "skills"].iter().any(|k| root.get(k).is_some())
            || members(root.get("command")).any(|(_, n)| n.get("template").is_some());
        for key in ["agent", "mode"] {
            self.layer(root.get(key));
        }
        for (_, p) in members(root.get("provider")) {
            self.model_data |= has_key(p) || p.get("env").is_some()
                || field(p.get("options"), "headers").is_some()
                || members(p.get("models")).any(|(_, m)| {
                    ["headers", "options", "variants"].iter().any(|k| m.get(k).is_some())
                });
        }
    }

    fn patch(&mut self, patch: &Patch) -> Result<()> {
        for op in &patch.0 {
            match op.path.as_slice() {
                [layer, name, rest @ ..] if layer == "mode" || layer == "agent" => {
                    self.patch_names.insert(name.clone());
                    match rest.first() {
                        Some(key) if key == "description" => self.description(name),
                        Some(key) if sends(key) => {
                            self.agents.insert(name.clone());
                        }
                        None => {
                            self.whole_agents.insert(name.clone());
                            match &op.action {
                                Action::Put(raw) => self.agent(name, &scan(raw)?),
                                Action::Remove => self.description(name),
                            }
                        }
                        _ => {}
                    }
                }
                [layer] if layer == "agent" || layer == "mode" => {
                    if let Action::Put(raw) = &op.action {
                        let layer = scan(raw)?;
                        self.patch_names.extend(members(Some(&layer)).map(|(name, _)| name.to_owned()));
                        self.layer(Some(&layer));
                    } else {
                        // A tombstone can outlive the names in the old tree.
                        self.shared = true;
                    }
                }
                [key, ..] if matches!(key.as_str(), "instructions" | "skills" | "command") => {
                    self.shared = true;
                }
                [key, rest @ ..] if key == "provider" => {
                    self.model_data |= match rest {
                        [] | [_] => true,
                        [_, opt, key, ..] if opt == "options" => {
                            matches!(key.as_str(), "apiKey" | "api_key" | "headers")
                        }
                        [_, models, _, key, ..] if models == "models" => {
                            matches!(key.as_str(), "options" | "variants" | "headers")
                        }
                        [_, key, ..] => matches!(key.as_str(), "options" | "models" | "env"),
                    };
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn filter_list(node: Option<&Node>) -> BTreeSet<&str> {
    match node.map(|n| &n.kind) {
        Some(Kind::Text(s)) => BTreeSet::from([s.as_str()]),
        Some(Kind::Array(items)) => items.iter().filter_map(Node::text).collect(),
        _ => BTreeSet::new(),
    }
}

struct Catalog<'a> {
    models: BTreeMap<&'a str, BTreeMap<&'a str, &'a Node>>,
    uncertain: bool,
    dynamic_routes: BTreeSet<&'a str>,
}

impl<'a> Catalog<'a> {
    fn new(root: &'a Node) -> Self {
        let allowed = filter_list(root.get("enabled_providers"));
        let disabled = filter_list(root.get("disabled_providers"));
        let mut models = BTreeMap::new();
        let mut dynamic_routes = BTreeSet::new();
        let mut uncertain = ["enabled_providers", "disabled_providers", "proxy"].iter()
            .any(|k| root.get(k).is_some_and(dynamic));
        for (id, p) in members(root.get("provider")) {
            if disabled.contains(id) || (root.get("enabled_providers").is_some() && !allowed.contains(id)) {
                continue;
            }
            let white = filter_list(p.get("whitelist"));
            let black = filter_list(p.get("blacklist"));
            uncertain |= ["whitelist", "blacklist"].iter().any(|k| p.get(k).is_some_and(dynamic));
            if ["api", "npm", "proxy", "env", "headers"].iter().any(|k| p.get(k).is_some_and(dynamic))
                || ["baseURL", "baseUrl", "base_url", "headers", "proxy"].iter()
                    .any(|k| field(p.get("options"), k).is_some_and(dynamic))
            {
                dynamic_routes.insert(id);
            }
            let mut entries = BTreeMap::new();
            for (name, m) in members(p.get("models")) {
                if (white.is_empty() || white.contains(name)) && !black.contains(name)
                    && (m.object().is_some() || m.atom("null"))
                    && !m.get("disabled").is_some_and(|v| v.atom("true"))
                {
                    entries.insert(name, m);
                }
            }
            if !entries.is_empty() {
                models.insert(id, entries);
            }
        }
        Self { models, uncertain, dynamic_routes }
    }

    fn get(&self, p: &str, m: &str) -> Option<&'a Node> {
        self.models.get(p)?.get(m).copied()
    }

    fn first(&self) -> Option<(&'a str, &'a str)> {
        let (&p, models) = self.models.first_key_value()?;
        Some((p, *models.first_key_value()?.0))
    }
}

// Missing selector keys extend a lower layer; null, blank and invalid
// selectors mask it. Do not collapse these cases into the same top-level
// tuple. Only an explicit-to-explicit model change can be checked below.
fn preserves_masks(a: &Node, b: &Node, name: &str) -> bool {
    ["mode", "agent"].iter().all(|layer| {
        let (x, y) = (agent_node(a, layer, name), agent_node(b, layer, name));
        let (old, new) = (field(x, "model"), field(y, "model"));
        stable(x, y, &["variant", "disable", "disabled"])
            && same_container(x, y)
            && (same(old, new, Scope::Exact)
                || (old.is_some_and(|m| model_ref(m).is_ok())
                    && new.is_some_and(|m| model_ref(m).is_ok())))
            && (*layer != "agent" || x.is_some() == y.is_some()
                || !agent_disabled(agent_node(a, "mode", name)))
    })
}

fn agent_disabled(n: Option<&Node>) -> bool {
    field(n, "disable").or_else(|| field(n, "disabled")).is_some_and(|v| v.atom("true"))
}

fn stable_choice(a: &Node, b: &Node, name: &str) -> bool {
    let mode = agent_node(a, "mode", name);
    let later = agent_node(a, "agent", name);
    let next = agent_node(b, "agent", name);
    stable(mode, agent_node(b, "mode", name), &["model", "variant", "disable", "disabled"])
        && stable(later, next, &["model", "variant", "disable", "disabled"])
        // Creating even an empty agent after a disabled mode revives it.
        && (later.and_then(Node::object).is_some() == next.and_then(Node::object).is_some()
            || !agent_disabled(mode))
}

// Across names even two omissions can read *different* lower values.
// A masked layer does nothing; a definite disable clears all earlier
// assignments. The last object must bind both selector and direct routes.
fn bound_default<'a>(root: &'a Node, name: &str) -> Result<Option<&'a Node>> {
    let fixed = |n: &Node| n.object().is_none() && !dynamic(n);
    let mut last = None;
    let mut open_option = false;
    for layer in ["mode", "agent"] {
        let entry = AgentLayer::project(None, root, root, layer, name);
        if entry.masked {
            continue;
        }
        if entry.projected_field("disable").is_some_and(|v| v.atom("true")) {
            last = None;
            open_option = false;
            continue;
        }
        // Direct `model` selects a model; it never masks options.model.
        // A null options masks this layer's lower object but doesn't
        // erase an earlier mode assignment in apply_agent.
        match entry.projected_field("options") {
            None => open_option = true,
            Some(o) if o.object().is_some() => open_option = !o.get("model").is_some_and(fixed),
            Some(_) => {}
        }
        last = Some(entry);
    }
    let Some(entry) = last else { return Ok(None) };
    let node = entry.source.ok_or(PatchError::TrustRequired)?;
    if open_option || node.get("model").is_none() || variant_source(root, name)? == VariantSource::Open
        || !node.get("Model").is_some_and(fixed)
        || ["body", "extraBody"].iter().any(|k| {
            !node.get(k).is_some_and(|v| fixed(v) || v.get("model").is_some_and(fixed))
        })
    {
        return Err(PatchError::TrustRequired);
    }
    Ok(Some(node))
}

fn cross_default(a: &Node, left: &str, b: &Node, right: &str) -> Result<()> {
    if left != right && !safe_overlay(bound_default(a, left)?, bound_default(b, right)?, true) {
        return Err(PatchError::TrustRequired);
    }
    for layer in ["mode", "agent"] {
        let before = agent_node(a, layer, left);
        let after = agent_node(b, layer, right);
        if !safe_overlay(before, after, true)
            || !safe_overlay(field(before, "options"), field(after, "options"), false)
        {
            return Err(PatchError::TrustRequired);
        }
    }
    Ok(())
}

fn compare_variants(x: &Node, y: &Node, open: bool, budget: &mut usize) -> Result<()> {
    // Charge once per different-model comparison, before either the
    // inherited-variant scan or the explicit route checks below.
    *budget = budget.checked_sub(x.span.len() + y.span.len()).ok_or(PatchError::Limit)?;
    if !open {
        return Ok(());
    }
    let (a, b) = (x.get("variants"), y.get("variants"));
    if !same_container(a, b) {
        return Err(PatchError::TrustRequired);
    }
    for (name, _) in members(a).chain(members(b)) {
        let (Some(old), Some(new)) = (field(a, name), field(b, name)) else {
            return Err(PatchError::TrustRequired);
        };
        if !stable(Some(old), Some(new), &["disabled"])
            || dynamic(old) || dynamic(new) || !safe_overlay(Some(old), Some(new), false)
        {
            return Err(PatchError::TrustRequired);
        }
    }
    Ok(())
}

// The provider's endpoint, protocol, proxy and headers have already been
// checked by safe_service_map. A different plain model on that same service
// is fine; a new mapping, variant or body route isn't.
fn compare_choice(
    old: &Catalog<'_>,
    new: &Catalog<'_>,
    a: Option<Recipient<'_>>,
    b: Option<Recipient<'_>>,
    open: bool,
    budget: &mut usize,
) -> Result<()> {
    let (Some((p, m, v)), Some((q, n, w))) = (a, b) else {
        return Err(PatchError::TrustRequired);
    };
    if p != q || v != w || old.uncertain || new.uncertain
        || old.dynamic_routes.contains(p) || new.dynamic_routes.contains(q)
    {
        return Err(PatchError::TrustRequired);
    }
    let x = old.get(p, m).ok_or(PatchError::TrustRequired)?;
    let y = new.get(q, n).ok_or(PatchError::TrustRequired)?;
    if m == n {
        return Ok(());
    }
    compare_variants(x, y, open, budget)?;
    if !stable(Some(x), Some(y), &["id", "headers", "options"])
        || v.is_some_and(|k| !same(field(x.get("variants"), k), field(y.get("variants"), k), Scope::Exact))
        || [x, y].iter().any(|node| {
            ["headers", "options", "id"].iter().any(|k| node.get(k).is_some_and(dynamic))
        })
    {
        return Err(PatchError::TrustRequired);
    }
    Ok(())
}

const BUILTIN_AGENTS: [&str; 6] = [
    ref_config::DEFAULT_AGENT, "plan", "general", "explore", "ref", ref_config::COMPACTION_AGENT,
];

fn agent_present(root: &Node, name: &str) -> bool {
    let mut present = BUILTIN_AGENTS.contains(&name);
    for layer in ["mode", "agent"] {
        if let Some(n) = agent_node(root, layer, name).filter(|n| n.object().is_some()) {
            present = !agent_disabled(Some(n));
        }
    }
    present
}

fn default_agent(root: &Node) -> Result<&str> {
    let name = match root.get("default_agent") {
        Some(n) if dynamic(n) => return Err(PatchError::TrustRequired),
        Some(n) => n.text().ok_or(PatchError::TrustRequired)?,
        None => ref_config::DEFAULT_AGENT,
    };
    // A missing named agent might be inherited. A disabled build can fall
    // through to any visible primary. Neither is evidence for a route.
    (name != ref_config::COMPACTION_AGENT && agent_present(root, name))
        .then_some(name).ok_or(PatchError::TrustRequired)
}

// parse prefers a visible non-subagent; ops excludes compaction and takes
// the first visible non-internal name. With unknown lower layers, prove
// that neither ordered candidate set can change rather than guessing it.
fn fallback_changed(a: &Node, b: &Node) -> bool {
    !stable(Some(a), Some(b), &["default_agent"])
        || ["mode", "agent"].iter().any(|layer| {
            let (old, new) = (a.get(layer), b.get(layer));
            !same_container(old, new) || members(old).chain(members(new)).any(|(name, _)| {
                let (x, y) = (field(old, name), field(new, name));
                x.and_then(Node::object).is_some() != y.and_then(Node::object).is_some()
                    || !same_container(x, y)
                    || !stable(x, y, &["hidden", "mode", "disable", "disabled"])
            })
        })
}

// A missing default can inherit an internal or unavailable name. Restrict
// this extra fallback check to remote moves with shared recipients.
fn remote_fallback_risk(a: &Node, b: &Node, flows: &Flows) -> bool {
    (flows.shared || flows.model_data)
        && [a, b].iter().any(|root| root.get("default_agent").is_none() || default_agent(root).is_err())
        && fallback_changed(a, b)
}

// Losing a name switches an existing session to the fallback agent, but
// can retain its explicit (including creator-supplied) model and variant.
// The new agent's own model does not constrain that session.
fn reload_risk(a: &Node, b: &Node, flows: &Flows) -> Result<()> {
    let mut names: BTreeSet<_> = agent_names(a).chain(agent_names(b)).collect();
    names.extend(BUILTIN_AGENTS);
    names.extend(flows.patch_names.iter().map(String::as_str));
    if names.len() > NODES {
        return Err(PatchError::Limit);
    }
    let shared = flows.shared || flows.model_data;
    let target = b.get("default_agent").and_then(|_| default_agent(b).ok());
    if !shared && (flows.agents.is_empty() || target.is_some_and(|t| !flows.agents.contains(t))) {
        return Ok(());
    }
    for name in names {
        if !shared && (target == Some(name) || (flows.agents.len() == 1 && flows.agents.contains(name))) {
            continue;
        }
        let builtin = BUILTIN_AGENTS.contains(&name);
        let project = |root, layer| AgentLayer::project(None, root, root, layer, name);
        if executions(
            &project(a, "mode"), &project(b, "mode"),
            &project(a, "agent"), &project(b, "agent"),
        ).any(|(old, new, _)| old.present(builtin) && !new.present(builtin)) {
            return Err(PatchError::TrustRequired);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Transition {
    Remote,
    Overlay,
}

// Only the primary boolean at this exact leaf may change. Check siblings
// once along the path, including the alias and every other control.
fn narrows_only(mut a: &Node, mut b: &Node, name: &str) -> bool {
    for key in ["agent", name, "can_spawn"] {
        let (Some(x), Some(y)) = (a.object(), b.object()) else { return false };
        let (Some(left), Some(right)) = (a.get(key), b.get(key)) else { return false };
        if x.len() != y.len() || !in_order(x).into_iter().zip(in_order(y)).all(|((k, m), (l, n))| {
            k == l && (k == key || same(Some(&m.value), Some(&n.value), Scope::Exact))
        }) {
            return false;
        }
        (a, b) = (left, right);
    }
    a.atom("true") && b.atom("false")
}

fn check_recipients(
    old: &Document, next: &Document, patch: &Patch, phase: Transition,
) -> Result<()> {
    let a = &old.root;
    let b = &next.root;
    let mut flows = Flows::default();
    flows.document(a);
    flows.document(b);
    flows.patch(patch)?;
    if !flows.shared && flows.agents.is_empty() && flows.whole_agents.is_empty() && !flows.model_data {
        return Ok(());
    }
    let x = Catalog::new(a);
    let y = Catalog::new(b);
    // Reload can drop a formerly explicit selection, even if the document
    // still has exactly the same default. Do not assume a session roster.
    let mut added = x.models.len() != y.models.len();
    for (&p, models) in &x.models {
        let remaining = y.models.get(p).ok_or(PatchError::TrustRequired)?;
        added |= models.len() != remaining.len();
        for (&m, model) in models {
            let after = remaining.get(m).ok_or(PatchError::TrustRequired)?;
            for (name, before) in members(model.get("variants")) {
                let after = field(after.get("variants"), name);
                if !stable(Some(before), after, &["disabled"]) || after.is_none() {
                    return Err(PatchError::TrustRequired);
                }
            }
        }
    }
    if phase == Transition::Remote {
        reload_risk(a, b, &flows)?;
        if remote_fallback_risk(a, b, &flows) {
            return Err(PatchError::TrustRequired);
        }
    }
    let mut budget = BYTES * 4;
    let top_changed = !stable(Some(a), Some(b), &["model"]);
    let first_changed = x.first() != y.first();
    let mut names: BTreeSet<_> = flows.agents.iter().map(String::as_str).collect();
    // Parse the (potentially long) shared reference only once per side
    // for this pass. Expand to all possible creators once, not per child.
    let has_top = |root: &Node| root.get("model").is_some_and(|m| model_ref(m).is_ok());
    let (top_a, top_b) = (has_top(a), has_top(b));
    let mut inherited = false;
    for &name in &names {
        let left = may_inherit(a, name, top_a);
        let right = may_inherit(b, name, top_b);
        if left != right {
            return Err(PatchError::TrustRequired);
        }
        inherited |= left;
    }
    names.extend(flows.whole_agents.iter().map(String::as_str));
    if flows.shared || flows.model_data || inherited {
        names.extend(flows.descriptions.iter().map(String::as_str));
        names.extend(agent_names(a).chain(agent_names(b)));
        names.insert(ref_config::DEFAULT_AGENT);
        if top_changed {
            compare_choice(&x, &y, a.get("model").map(model_ref).transpose()?,
                b.get("model").map(model_ref).transpose()?, false, &mut budget)?;
        } else if first_changed && a.get("model").is_none_or(|n| n.atom("null")) {
            return Err(PatchError::TrustRequired);
        }
    }
    if names.len() > NODES {
        return Err(PatchError::Limit);
    }
    let mut narrowed = false;
    for name in names {
        // Hidden targets can still be created by name. Visibility matters
        // separately for the descriptions sent to every spawning agent.
        if inherited || !flows.descriptions.is_empty() {
            for layer in ["mode", "agent"] {
                let (before, after) = (agent_node(a, layer, name), agent_node(b, layer, name));
                if !stable(before, after, SPAWN) {
                    if phase != Transition::Overlay || narrowed || !narrows_only(a, b, name) {
                        return Err(PatchError::TrustRequired);
                    }
                    narrowed = true;
                }
                if (inherited && flows.agents.contains(name) && !stable(before, after, &["creatable"]))
                    || (flows.descriptions.contains(name) && !stable(before, after, &["creatable", "hidden"]))
                {
                    return Err(PatchError::TrustRequired);
                }
            }
        }
        let changed = !stable_choice(a, b, name);
        if changed && !preserves_masks(a, b, name) {
            return Err(PatchError::TrustRequired);
        }
        if !changed && !top_changed && !first_changed && !added {
            continue;
        }
        // The same arbitrarily long top-level reference may otherwise be
        // parsed once per agent. Bound even unsuccessful selection proofs.
        for root in [a, b] {
            if let Some(model) = root.get("model") {
                budget = budget.checked_sub(model.span.len()).ok_or(PatchError::Limit)?;
            }
        }
        let left = recipient(a, name)?;
        let right = recipient(b, name)?;
        if !changed && left == right {
            if let Some((p, m, _)) = left {
                if x.get(p, m).is_none() && y.get(p, m).is_some() {
                    return Err(PatchError::TrustRequired);
                }
                continue;
            }
            if !first_changed && !top_changed {
                continue;
            }
        }
        let before = variant_source(a, name)?;
        let after = variant_source(b, name)?;
        if before != after {
            return Err(PatchError::TrustRequired);
        }
        compare_choice(&x, &y, left, right, before == VariantSource::Open, &mut budget)?;
    }
    let defaults = (default_agent(a), default_agent(b));
    if defaults.0.is_err() || defaults.1.is_err() {
        if fallback_changed(a, b) {
            return Err(PatchError::TrustRequired);
        }
    } else if !stable(Some(a), Some(b), &["default_agent"]) {
        let (left, right) = (defaults.0?, defaults.1?);
        cross_default(a, left, b, right)?;
        let open = variant_source(a, left)? == VariantSource::Open
            || variant_source(b, right)? == VariantSource::Open;
        compare_choice(&x, &y, recipient(a, left)?, recipient(b, right)?, open, &mut budget)?;
    }
    if !stable(Some(a), Some(b), &["small_model"]) {
        compare_choice(&x, &y, a.get("small_model").map(model_ref).transpose()?,
            b.get("small_model").map(model_ref).transpose()?, false, &mut budget)?;
    }
    for (name, _) in members(a.get("command")).chain(members(b.get("command"))) {
        let before = field(a.get("command"), name);
        let after = field(b.get("command"), name);
        if !stable(before, after, &["agent"]) {
            return Err(PatchError::TrustRequired);
        }
        if !stable(before, after, &["model"]) {
            compare_choice(&x, &y, field(before, "model").map(model_ref).transpose()?,
                field(after, "model").map(model_ref).transpose()?, false, &mut budget)?;
        }
    }
    Ok(())
}

fn safe_service_map(a: Option<&Node>, b: Option<&Node>, mcp: bool) -> bool {
    if same(a, b, Scope::Exact) {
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
        if same(Some(a), Some(b), Scope::Exact) {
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
    check_transition(old, next, patch, Transition::Overlay)
}

fn check_transition(
    old: &Document, next: &Document, patch: &Patch, phase: Transition,
) -> Result<()> {
    let a = &old.root;
    let b = &next.root;
    let proxy = b.get("proxy");
    check_overlays(a, patch)?;
    check_overlays(b, patch)?;
    let safe = same(a.get("proxy"), proxy, Scope::Exact)
        && safe_agent_routes(a, b)
        && stable(Some(a), Some(b), &["enabled_providers", "disabled_providers"])
        && safe_service_map(a.get("provider"), b.get("provider"), false)
        && safe_service_map(a.get("mcp"), b.get("mcp"), true);
    // Even if an endpoint expression itself did not change, its expansion
    // is unknown. Do not combine it with a different credential context.
    let changed_context = !stable(Some(a), Some(b), &[
        "provider", "mcp", "model", "small_model", "agent", "mode", "instructions", "skills", "command",
    ]);
    if !safe || (proxy.is_some_and(dynamic) && changed_context) {
        return Err(PatchError::TrustRequired);
    }
    check_recipients(old, next, patch, phase)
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
    check_transition(old, next, patch, Transition::Remote)?;
    check_inputs(&old.root, &next.root)?;
    if let Some(old) = old.root.get("provider").and_then(Node::object) {
        let new = next.root.get("provider");
        if old.iter().any(|(id, entry)| {
            has_key(&entry.value) && !field(new, id).is_some_and(has_key)
        }) {
            return Err(PatchError::TrustRequired);
        }
    }
    Ok(())
}

pub(crate) fn rebase(old: &Document, next: &Document, patch: &Patch) -> Result<Document> {
    // The local overlay must not hide an unsafe change of *either* side.
    check_source(old, next, patch)?;
    let previous = apply(old, patch)?;
    let effective = apply_checked(next, patch, shadowed(&previous, next, patch)?)?;
    check_destinations(next, &effective, patch)?;
    check_transition(&previous, &effective, patch, Transition::Remote)?;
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

    fn transition(&self) -> Transition {
        if self.candidate.is_some() { Transition::Remote } else { Transition::Overlay }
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
        let previous = apply(&self.base, self.saved)?;
        let anchor = if self.candidate.is_some() {
            check_source(&self.base, latest, self.saved)?;
            let prior = apply(&self.base, retained)?;
            let mut blocked = shadowed(&prior, latest, retained)?;
            if !retained.0.is_empty() && retained.0.len() != self.saved.0.len() {
                // Releasing a control pin can change which layers ran in
                // `prior`. Never lose a still-pinned original blocker.
                let kept: BTreeSet<_> = retained.0.iter().filter_map(|op| op.id.as_ref()).collect();
                blocked.extend(shadowed(&previous, latest, self.saved)?.into_iter()
                    .filter(|id| kept.contains(id)));
            }
            apply_checked(latest, retained, blocked)?
        } else {
            apply(latest, retained)?
        };
        check_destinations(latest, &anchor, retained)?;
        check_transition(&previous, &anchor, self.saved, self.transition())?;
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
        check_destinations(latest, draft, &patch)?;
        let effective = apply(latest, &patch)?;
        if !same(Some(&effective.root), Some(&draft.root), Scope::Root) {
            return Err(PatchError::Invalid);
        }
        check_destinations(latest, &effective, &patch)?;
        let previous = apply(&self.base, self.saved)?;
        check_transition(&previous, &effective, self.saved, self.transition())?;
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
                check_overlays(&draft.root, &pending)?;
                drop(anchor);
                // Only E is known to have been visible. A draft deletion
                // derived from a hidden B/C key must not become an oracle in
                // select(), even when an attacker supplies its exact path.
                let visible = apply(&self.base, self.saved)?;
                let targets = select(&prior, &pending, ids, draft_paths, &visible)?;
                drop(visible);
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
        if verified.0.iter().any(|op| op.id.is_none() && matches!(op.action, Action::Remove)) {
            let visible = apply(&self.base, self.saved)?;
            if verified.0.iter().any(|op| !visible_removal(&visible, op)) {
                return Err(PatchError::InvalidReset);
            }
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

fn visible_removal(visible: &Document, op: &Op) -> bool {
    op.id.is_some() || !matches!(op.action, Action::Remove)
        || public_removal(&op.path) || visible.root.at(&op.path).is_some()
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
    visible: &Document,
) -> Result<BTreeSet<Vec<String>>> {
    if (ids.is_empty() && paths.is_empty()) || ids.len() > OPS || paths.len() > OPS {
        return Err(PatchError::InvalidReset);
    }
    let saved: BTreeMap<_, _> = prior.0.iter()
        .filter_map(|op| Some((op.id.as_ref()?, &op.path)))
        .collect();
    let draft: BTreeSet<_> = pending.0.iter()
        .filter(|op| op.id.is_none() && visible_removal(visible, op))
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
    use serde_json::{Value, json};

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

    // ConfigResetPreview's Debug includes raw_text. Never format an unexpected Ok.
    #[track_caller]
    fn expect_preview_error(result: Result<ConfigResetPreview>, expected: &PatchError) {
        let Err(actual) = result else { panic!("unexpected preview success") };
        assert!(&actual == expected, "unexpected preview error");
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
        assert!(first.raw_text.contains("// draft"), "missing draft comment");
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

    fn untrusted(base: Document, next: Document, patch: &Patch) {
        let error = rebase(&base, &next, patch).unwrap_err();
        assert_eq!(error, PatchError::TrustRequired);
        let old = apply(&base, patch).unwrap();
        let basis = basis(base, patch, Some(next));
        let release: Vec<_> = patch.0.iter().filter_map(|op| op.id.clone()).collect();
        assert!(matches!(
            basis.preview(&old, &[], &ResetTarget::All),
            Err(PatchError::TrustRequired)
        ));
        for draft in [&old, basis.latest()] {
            let error = basis.propose(draft, &release).unwrap_err();
            assert_eq!(error, PatchError::TrustRequired);
            assert!(!format!("{error:?}").contains("SYNTHETIC"), "unredacted rejection");
        }
    }

    // Prove that the first edit can actually be saved. The store only adds IDs.
    fn saved_pin(base: &Document, draft: &Document, path: &[&str]) -> Patch {
        let (patch, effective) = basis(doc(&base.raw), &Patch::default(), None)
            .propose(draft, &[]).unwrap();
        equivalent(&effective, &draft.raw);
        assert_eq!(patch.0.len(), 1);
        let op = &patch.0[0];
        assert!(op.path.as_slice() == path, "unexpected pin path");
        assert_eq!(matches!(op.action, Action::Remove), draft.root.at(&op.path).is_none());
        let saved = pins(base, draft);
        assert_eq!(op.action, saved.0[0].action);
        saved
    }

    fn routed(fields: &str) -> Document {
        let providers = r#""provider":{
            "p":{"api":"chat","options":{"baseURL":"https://p.invalid"},"models":{"m":{},"z":{}}},
            "q":{"api":"chat","options":{"baseURL":"https://q.invalid"},"models":{"m":{}}}
        }"#;
        doc(&format!("{{{providers},{fields}}}"))
    }

    fn moved(base: &str, local: &str, next: &str, path: &[&str]) {
        let (b, d, n) = (routed(base), routed(local), routed(next));
        let p = saved_pin(&b, &d, path);
        apply(&n, &p).unwrap(); // No structural or alias conflict.
        let c = basis(doc(&b.raw), &p, Some(doc(&n.raw)));
        untrusted(b, n, &p);
        let target = items(&["op0"], &[]);
        expect_preview_error(c.preview(&d, &[], &target), &PatchError::TrustRequired);
        assert_eq!(c.propose(&doc("{}"), &["op0".into()]).unwrap_err(), PatchError::TrustRequired);
    }

    #[test]
    fn inherited_and_shared_recipients() {
        let base = r#""agent":{"build":{"model":"p/m"},"a":{}}"#;
        let local = base.replace("\"a\":{}", r#""a":{"prompt":"SYNTHETIC"}"#);
        let prompt = &["agent", "a", "prompt"];
        for next in [base.replace("p/m", "q/m"), base.replace("p/m", "p/m#v")] {
            moved(base, &local, &next, prompt);
        }
        let creator = r#""agent":{"x":{"model":"p/m","spawn":true},"a":{"hidden":true}}"#;
        let child = creator.replace("\"hidden\"", r#""prompt":"SYNTHETIC","hidden""#);
        moved(creator, &child, &creator.replace("p/m", "q/m"), prompt);
        moved(&creator.replacen("true", "false", 1), &child.replacen("true", "false", 1), creator, prompt);
        let p = pins(&routed(base), &routed(&local));
        rebase(&routed(base), &routed(&base.replace("p/m", "p/z")), &p).unwrap();
        for fixed in [
            format!(r#""model":"p/m",{base}"#),
            base.replace("\"a\":{}", r#""a":{"model":"p/z"}"#),
        ] {
            let next = fixed.replace(r#""build":{"model":"p/m""#, r#""build":{"model":"q/m""#);
            rebase(&routed(&fixed), &routed(&next), &p).unwrap();
        }
        let both = pins(&routed(base), &routed(&format!(r#"{local},"retry":{{"max_delay":2}}"#)));
        let next = routed(&base.replace("p/m", "q/m"));
        let c = basis(routed(base), &both, Some(next));
        for id in ["op0", "op1"] {
            assert_eq!(c.propose(c.latest(), &[id.into()]).unwrap_err(), PatchError::TrustRequired);
        }

        let top = r#""model":"p/m""#;
        let other = r#""model":"q/m""#;
        for layer in ["agent", "mode"] {
            for text in ["SYNTHETIC", "{env:SYNTHETIC}"] {
                let d = format!(r#"{top},"{layer}":{{"a":{{"description":"{text}"}}}}"#);
                moved(top, &d, other, &[layer, "a", "description"]);
                let hidden = d.replace("\"description\"", r#""hidden":true,"description""#);
                untrusted(routed(&hidden), routed(&d), &Patch::default());
            }
        }
        let described = r#""model":"p/m","mode":{"a":{"description":"label"}}"#;
        for draft in [top, r#""model":"p/m","mode":{}"#, r#""model":"p/m","mode":{"a":{}}"#] {
            let p = pins(&routed(described), &routed(draft));
            untrusted(routed(described), routed(&described.replace("p/m", "q/m")), &p);
        }
        let display = routed(&format!(r#"{top},"agent":{{"a":{{"display_description":"label"}}}}"#));
        rebase(&routed(top), &routed(other), &pins(&routed(top), &display)).unwrap();
        // A whole saved Put may now cover an object (sticky atomic pin).
        for (path, raw) in [
            (vec!["mode".into()], r#"{"a":{"description":"SYNTHETIC"}}"#),
            (vec!["agent".into(), "a".into()], r#"{"description":"SYNTHETIC"}"#),
        ] {
            let p = Patch(vec![Op { id: Some("op0".into()), path, action: Action::Put(raw.into()) }]);
            assert_eq!(check_source(&routed(top), &routed(other), &p), Err(PatchError::TrustRequired));
        }

        let fallback = r#""model":"p/m","default_agent":"compaction","agent":{"a":{"model":"q/m","hidden":true}}"#;
        let note = format!(r#"{fallback},"instructions":["note"]"#);
        for next in [
            fallback.replace("true", "false"),
            fallback.replace("\"a\":", r#""aa":{},"a":"#),
            fallback.replace(r#""a":{"model":"q/m","hidden":true}"#, ""),
        ] {
            moved(fallback, &note, &next, &["instructions"]);
        }
        let p = pins(&routed(fallback), &routed(&note));
        let retry = routed(&format!(r#"{fallback},"retry":{{"max_delay":1}}"#));
        rebase(&routed(fallback), &retry, &p).unwrap();
        let prompt_edit = fallback.replace("\"hidden\"", r#""prompt":"SYNTHETIC","hidden""#);
        basis(routed(fallback), &Patch::default(), None).propose(&routed(&prompt_edit), &[]).unwrap();
        let normal = fallback.replace("compaction", "build");
        rebase(&routed(&normal), &routed(&normal.replace("true", "false")), &p).unwrap();
    }

    #[test]
    fn m4_cross_default_routes() {
        // Both selectors and variants are explicit, but a fixed lower
        // agent.plan.body.model can still redirect the shared note.
        let open = r#""proxy":"direct","default_agent":"build","agent":{
            "build":{"model":"p/m","variant":""},"plan":{"model":"p/m","variant":""}}"#;
        let note = |s: &str| format!(r#"{s},"instructions":["note"]"#);
        let switch = |s: &str| s.replace(r#""default_agent":"build""#, r#""default_agent":"plan""#);
        moved(open, &note(open), &switch(open), &["instructions"]);

        // Mask both lower maps. The two builtins now share the same top
        // model, with no lower agent request overlay on either side.
        let masked = r#""proxy":"direct","default_agent":"build","model":"p/m","mode":null,"agent":null"#;
        let base = routed(masked);
        let pin = saved_pin(&base, &routed(&note(masked)), &["instructions"]);
        let next = switch(masked);
        let effective = rebase(&base, &routed(&next), &pin).unwrap();
        equivalent(&effective, &routed(&note(&next)).raw);
    }

    #[test]
    fn masked_model_and_direct_body_routes() {
        let top = r#""model":"p/m""#;
        let prompt = &["agent", "build", "prompt"];
        let with_prompt = |s: &str| format!(r#"{s},"agent":{{"build":{{"prompt":"SYNTHETIC"}}}}"#);
        for key in ["model", "variant"] {
            for value in ["null", r#""  ""#, r#""""#] {
                let mask = format!(r#""{key}":{value}"#);
                let base = format!(r#"{top},"agent":{{"build":{{{mask}}}}}"#);
                let local = base.replace(&mask, &format!(r#"{mask},"prompt":"SYNTHETIC""#));
                let next = base.replace(&mask, "");
                moved(&base, &local, &next, prompt);
                moved(&next, &with_prompt(top), &base, prompt);
            }
        }
        let mode = r#""model":"p/m","mode":{"build":{"model":"p/m"}}"#;
        let upper = mode.replace("\"mode\"", "\"agent\"");
        moved(mode, &with_prompt(mode), &upper, prompt);
        for key in ["body", "extraBody"] {
            let options = format!(r#""options":{{"{key}":{{"model":"u"}}}}"#);
            let base = format!(r#"{top},"mode":{{"build":{{{options}}}}}"#);
            let direct = format!(r#""{key}":{{}}"#);
            let next = format!(r#"{base},"agent":{{"build":{{{direct}}}}}"#);
            moved(&base, &with_prompt(&base), &next, prompt);
            let local = next.replace(&direct, &format!(r#"{direct},"prompt":"SYNTHETIC""#));
            moved(&next, &local, &base, prompt);
            let same_layer = base.replace("\"mode\"", "\"agent\"");
            let local = same_layer.replace(&options, &format!(r#"{options},"prompt":"SYNTHETIC""#));
            let added = same_layer.replace(&options, &format!("{options},{direct}"));
            moved(&same_layer, &local, &added, prompt);
            let deep = next.replace(&direct, &format!(r#""options":{{{direct},"note":1}}"#));
            let p = pins(&routed(&base), &routed(&with_prompt(&base)));
            rebase(&routed(&base), &routed(&deep), &p).unwrap();
            let edit = next.replace(&direct, &format!(r#""{key}":{{"note":1}}"#));
            rebase(&routed(&next), &routed(&edit), &p).unwrap();
        }
    }

    #[test]
    fn implicit_inputs_and_agent_routes() {
        let empty = Patch::default();
        for raw in [
            r#"{"instructions":["fixture-note.txt"]}"#,
            r#"{"instructions":"/absolute"}"#,
            r#"{"skills":["~/fixture"]}"#,
            r#"{"skills":{"paths":"fixture"}}"#,
            r#"{"skills":{"paths":["fixture"]}}"#,
            r#"{"instructions":[42]}"#,
        ] {
            untrusted(doc("{}"), doc(raw), &empty);
        }
        let inputs = r#"{"instructions":["a","b"],"skills":["c"]}"#;
        let hidden = pins(&doc(inputs), &doc("{}"));
        for raw in [
            r#"{"instructions":["c"]}"#,
            r#"{"instructions":"{env:SYNTHETIC}"}"#,
            r#"{"instructions":["a"],"skills":{"paths":["b"]}}"#,
        ] {
            untrusted(doc(inputs), doc(raw), &hidden);
        }
        for raw in [
            r#"{"instructions":["b","\u0061"],"skills":{"paths":["c"]},"retry":{}}"#,
            r#"{"instructions":"b"}"#,
            "{}",
        ] {
            rebase(&doc(inputs), &doc(raw), &empty).unwrap();
        }

        let dynamic = doc(r#"{"instructions":["{env:SYNTHETIC}","a"]}"#);
        let fewer = doc(r#"{"instructions":"{env:SYNTHETIC}"}"#);
        rebase(&dynamic, &fewer, &empty).unwrap();
        let routes = r#"{"provider":{"p":{"models":{"m":{},"z":{}}},"q":{"models":{"m":{}}}},"model":"p/m"}"#;
        for field in [
            r#""agent":{"build":{"options":{"note":"{env:SYNTHETIC}"}}}"#,
            r#""agent":{"build":{"prompt":"SYNTHETIC"}}"#,
            r#""mode":{"build":{"unknown":"SYNTHETIC"}}"#,
        ] {
            let local = doc(&format!("{{{field},{}", &routes[1..]));
            let patch = pins(&doc(routes), &local);
            untrusted(doc(routes), doc(&routes.replace("p/m", "q/m")), &patch);
            untrusted(doc(routes), doc(&routes.replace("p/m", "p/m#other")), &patch);
            rebase(&doc(routes), &doc(&routes.replace("p/m", "p/z")), &patch).unwrap();
            let sibling = doc(&routes.replace("{\"provider\"", r#"{"agent":{"other":{"model":"q/m"}},"provider""#));
            rebase(&doc(routes), &sibling, &patch).unwrap();
            let added = routes.replace(r#""m":{},"z":{}"#, r#""z":{}"#);
            untrusted(doc(&added), doc(routes), &patch);
            let header = routes.replace(r#""z":{}"#, r#""z":{"headers":{"Host":"other"}}"#);
            untrusted(doc(&header), doc(&header.replace("p/m", "p/z")), &patch);
        }
        let fixed = r#"{"mode":{"build":{"model":"p/m","prompt":"{env:SYNTHETIC}"}},"agent":{"build":{"variant":"a"}}}"#;
        untrusted(doc(fixed), doc(&fixed.replace("p/m", "q/m")), &empty);
        untrusted(doc(fixed), doc(&fixed.replace("\"a\"", "\"b\"")), &empty);
        let auto = routes.replace(r#","model":"p/m""#, "");
        let first = auto.replace(r#""m":{},"z":{}"#, r#""m":{}"#);
        let local = doc(&format!(r#"{{"agent":{{"build":{{"prompt":"private"}}}},{}"#, &first[1..]));
        let patch = pins(&doc(&first), &local);
        untrusted(doc(&first), doc(&first.replacen(r#""m":{}"#, "", 1)), &patch);
        let switch = r#"{"instructions":["a"],"agent":{"build":{"model":"p/m"},"x":{"model":"q/m"}},"default_agent":"build"}"#;
        untrusted(doc(switch), doc(&switch.replace(":\"build\"", ":\"x\"")), &empty);
        let disabled = r#"{"mode":{"build":{"disable":true}},"agent":{"build":{"model":"p/m","prompt":"SYNTHETIC"}}}"#;
        untrusted(doc(disabled), doc(&disabled.replace("p/m", "q/m")), &empty);
        let filtered = routes.replace(r#""p":{"models""#, r#""p":{"blacklist":["z"],"models""#);
        untrusted(doc(routes), doc(&filtered), &empty);
        let explicit = routes.replace("p/m", "p/m#high");
        let pinned = pins(&doc(&explicit), &doc(&explicit.replace("p/m#high", "q/m")));
        let local = doc(&explicit.replace("p/m#high", "q/m"));
        let private = doc(&format!(r#"{{"instructions":["a"],{}"#, &explicit[1..]));
        let released = basis(private, &pinned, None);
        assert!(matches!(released.preview(&local, &[], &ResetTarget::All), Err(PatchError::TrustRequired)));
        assert!(matches!(released.propose(&local, &["op0".into()]), Err(PatchError::TrustRequired)));
    }

    #[test]
    fn overlay_and_container_routes() {
        let empty = Patch::default();
        let base = r#"{"provider":{"p":{"api":"A","options":null,"models":{"m":{}}}}}"#;
        let local = doc(&base.replace(r#""m":{}"#, r#""m":{"options":{"note":"SYNTHETIC"}}"#));
        let patch = pins(&doc(base), &local);
        untrusted(doc(base), doc(&base.replace("null", "{}")), &patch);
        let header = r#"{"provider":{"p":{"options":{"headers":{"Host":1}}}}}"#;
        untrusted(doc(header), doc(&header.replace('1', "1.0")), &empty);
        let key = r#"{"provider":{"p":{"options":{"api_key":"SYNTHETIC"}}}}"#;
        let (_, result) = basis(doc(r#"{"provider":{"p":{}}}"#), &empty, None)
            .propose(&doc(key), &[]).unwrap();
        equivalent(&result, key);
        for raw in [
            r#"{"agent":{"a":{"options":{"model":"x"}}}}"#,
            r#"{"mode":{"a":{"body":{"model":"x"}}}}"#,
            r#"{"agent":{"a":{"options":{ "extraBody":{"model":"u"},"body":{"model":"v"} }}}}"#,
            r#"{"agent":{"a":{"options":{"serviceTier":1,"service_tier":2}}}}"#,
            r#"{"agent":{"a":{"options":{ "extraBody":{"x":1},"body":{"x":2} }}}}"#,
        ] {
            untrusted(doc("{}"), doc(raw), &empty);
            assert!(matches!(
                basis(doc("{}"), &empty, None).propose(&doc(raw), &[]),
                Err(PatchError::TrustRequired)
            ));
        }
        let model = r#"{"provider":{"p":{"models":{"m":{"variants":{"v":{}}}}}}}"#;
        untrusted(doc(model), doc(&model.replace(r#""v":{}"#, r#""v":{"extraBody":{"model":"u"}}"#)), &empty);
        let cross = r#"{"provider":{"p":{"models":{"m":{"options":{"serviceTier":1}}}}}}"#;
        let mapped = format!(r#"{{"mode":{{"build":{{"service_tier":2}}}},{}"#, &cross[1..]);
        untrusted(doc(cross), doc(&mapped), &empty);
        let overlay = r#"{"mode":{"x":{"options":{"body":{"note":1}}}}}"#;
        let both = format!(r#"{{"agent":{{"x":{{"extraBody":{{"note":2}}}}}},{}"#, &overlay[1..]);
        untrusted(doc(overlay), doc(&both), &empty);
        let ordinary = doc(r#"{"agent":{"a":{"options":{"z":1,"a":2}}}}"#);
        let (patch, result) = basis(doc("{}"), &empty, None).propose(&ordinary, &[]).unwrap();
        assert_eq!(patch.0.len(), 2);
        assert!(result.raw.contains(r#""z":1,"a":2"#));
    }

    #[test]
    fn shadowed_rules_and_aliases() {
        for (base, local, next) in [
            (r#"{"tools":{"bash":true}}"#, r#"{"tools":{"bash":false}}"#,
             r#"{"permission":{"shell":"allow"}}"#),
            (r#"{}"#, r#"{"permission":{"edit":"deny"}}"#,
             r#"{"mode":{"a":{"tools":{"patch":true}}}}"#),
            (r#"{}"#, r#"{"agent":{"a":{"tools":{"bash":false}}}}"#,
             r#"{"agent":{"a":{"permission":{"b*":"allow"}}}}"#),
            (r#"{}"#, r#"{"mode":{"a":{"permission":{"*":"deny"}}}}"#,
             r#"{"agent":{"a":{"permission":{"read":"allow"}}}}"#),
            (r#"{}"#, r#"{"mode":{"a":{"delay":{"bash":5}}}}"#,
             r#"{"agent":{"a":{"delay":0}}}"#),
            (r#"{"mode":{"a":{"spawn":true}}}"#, r#"{"mode":{"a":{"spawn":false}}}"#,
             r#"{"agent":{"a":{"can_spawn":true}}}"#),
            (r#"{}"#, r#"{"mode":{"a":{"disabled":true}}}"#,
             r#"{"agent":{"a":{}}}"#),
        ] {
            let p = pins(&doc(base), &doc(local));
            let error = rebase(&doc(base), &doc(next), &p).unwrap_err();
            assert_eq!(error, PatchError::Conflict(vec!["op0".into()]));
            let b = basis(doc(base), &p, Some(doc(next)));
            assert!(matches!(b.propose(&doc(local), &[]), Err(PatchError::Conflict(_))));
            let reset = b.preview(&doc(local), &[], &items(&["op0"], &[])).unwrap();
            equivalent(&doc(&reset.raw_text), next);
        }
        let b = doc(r#"{"agent":{"a":null}}"#);
        let d = doc(r#"{"agent":{"a":{"can_spawn":true,"spawn":false}}}"#);
        let p = pins(&b, &d);
        assert!(matches!(apply(&b, &p), Err(PatchError::Conflict(_))));
        assert!(basis(b, &Patch::default(), None).propose(&d, &[]).is_err());
        let b = doc(r#"{"agent":{"a":{"spawn":true}},"x":{"k":1}}"#);
        let d = doc(r#"{"agent":{"a":{"spawn":false}},"x":{"k":2},"tools":{"bash":false}}"#);
        let p = pins(&b, &d);
        let c = doc(r#"{"agent":{"a":{"can_spawn":true}},"x":null,"permission":{"*":"allow"}}"#);
        let error = rebase(&b, &c, &p).unwrap_err();
        assert_eq!(error, PatchError::Conflict(vec!["op0".into(), "op1".into(), "op2".into()]));
        let b = basis(b, &p, Some(c));
        expect_preview_error(
            b.preview(&d, &[], &items(&["op2"], &[])),
            &PatchError::Conflict(vec!["op0".into(), "op1".into()]),
        );
        let fixed = r#"{"agent":{"a":{"permission":{"bash":"allow"}}}}"#;
        let local = doc(&fixed.replace(r#""permission""#, r#""tools":{"bash":false},"permission""#));
        let p = pins(&doc(fixed), &local);
        let other = doc(&fixed.replace(r#""a":"#, r#""b":{"permission":"allow"},"a":"#));
        rebase(&doc(fixed), &other, &p).unwrap();
    }

    #[test]
    fn creation_and_conditional_rule_pins() {
        let plan = r#"{"mode":{"plan":{"disable":true}},"agent":{"plan":{}}}"#;
        let restored = r#"{"agent":{"plan":{}}}"#;
        for (base, local, next, path) in [
            ("{}", r#"{"mode":{"a":{"creatable":false}}}"#,
             r#"{"agent":{"a":{"creatable":true}}}"#, "mode.a.creatable"),
            (r#"{"agent":{"a":{"spawn":true}}}"#, r#"{"agent":{"a":{}}}"#,
             r#"{"agent":{"a":{"spawn":true}},"mode":{"a":{"can_spawn":true}}}"#, "agent.a.spawn"),
            (plan, r#"{"mode":{"plan":{"disable":true}},"agent":{"plan":{}},"permission":{"edit":"deny"}}"#,
             restored, "permission"),
            (r#"{"agent":{"a":{}}}"#, r#"{"agent":{"a":{}},"mode":{"a":{"delay":5}}}"#,
             r#"{"agent":{"a":{}},"mode":{"a":{"disable":true}}}"#, "mode.a.delay"),
            (r#"{"agent":{"a":{"can_spawn":true}}}"#, r#"{"agent":{"a":{}}}"#,
             r#"{"mode":{"a":{"spawn":true}}}"#, "agent.a.can_spawn"),
            ("{}", r#"{"mode":{"a":{"delay":{"bash":5}}}}"#,
             r#"{"mode":{"a":{"disabled":true}},"agent":{"a":{}}}"#, "mode.a.delay"),
            (plan, r#"{"mode":{"plan":{"disable":true}},"agent":{"plan":{}},"tools":{"shell":false}}"#,
             restored, "tools"),
            (r#"{"mode":{"explore":{"disabled":true}},"permission":{"read":"deny"}}"#,
             r#"{"mode":{"explore":{"disabled":true}}}"#,
             r#"{"permission":{"read":"deny"}}"#, "permission"),
            (r#"{"agent":{"a":{"creatable":true}}}"#, r#"{"agent":{"a":{"creatable":null}}}"#,
             r#"{"agent":{"a":{"creatable":true}},"mode":{"a":{"creatable":true}}}"#, "agent.a.creatable"),
            (r#"{"mode":{"a":{"disable":true,"delay":{"bash":0}}},"agent":{"a":{}}}"#,
             r#"{"mode":{"a":{"disable":true,"delay":{"bash":0}}},"agent":{"a":{}},"delay":{"bash":5}}"#,
             r#"{"mode":{"a":{"delay":{"bash":0}}},"agent":{"a":{}}}"#, "delay"),
        ] {
            let (b, d, n) = (doc(base), doc(local), doc(next));
            let p = saved_pin(&b, &d, &path.split('.').collect::<Vec<_>>());
            apply(&n, &p).unwrap();
            let blocked = PatchError::Conflict(vec!["op0".into()]);
            assert_eq!(rebase(&b, &n, &p).unwrap_err(), blocked);
            let c = basis(b, &p, Some(n));
            assert_eq!(c.propose(&d, &[]).unwrap_err(), blocked);
            for target in [items(&["op0"], &[]), ResetTarget::All] {
                let reset = c.preview(&d, &[], &target).unwrap();
                assert!(reset.raw_text == next, "unexpected reset content");
                assert!(reset.release_ids == ["op0"], "unexpected reset IDs");
                let (patch, result) = c.propose(&doc(&reset.raw_text), &reset.release_ids).unwrap();
                assert!(patch.0.is_empty());
                assert!(result.raw == next, "unexpected proposed content");
            }
        }

        let b = doc("{}");
        let empty = doc(r#"{"mode":{"a":{}}}"#);
        let parent = saved_pin(&b, &empty, &["mode", "a"]);
        let d = doc(r#"{"mode":{"a":{"creatable":false}}}"#);
        let n = doc(r#"{"agent":{"a":{"creatable":true}}}"#);
        let c = basis(b, &parent, None);
        let (p, _) = c.propose(&d, &[]).unwrap();
        assert_eq!(p.0[0].path, ["mode", "a"]);
        assert_eq!(rebase(&c.base, &n, &p).unwrap_err(), PatchError::Conflict(vec!["op0".into()]));

        let b = doc(r#"{"agent":{"b":{"spawn":true}},"x":{"v":1}}"#);
        let d = doc(r#"{"agent":{"b":{"spawn":false}},"mode":{"a":{"creatable":false}},"retry":{"max_delay":2},"x":{"v":2}}"#);
        let n = doc(r#"{"agent":{"b":{"can_spawn":true},"a":{"creatable":true}},"x":null}"#);
        let p = pins(&b, &d);
        let all = PatchError::Conflict(vec!["op0".into(), "op1".into(), "op3".into()]);
        assert_eq!(rebase(&b, &n, &p).unwrap_err(), all);
        let c = basis(b, &p, Some(n));
        assert_eq!(c.propose(c.latest(), &["op2".into()]).unwrap_err(), all);
        assert_eq!(c.propose(&d, &["bad".into()]).unwrap_err(), PatchError::InvalidReset);
        expect_preview_error(
            c.preview(&d, &[], &items(&["op0", "op3"], &[])),
            &PatchError::Conflict(vec!["op1".into()]),
        );
        let reset = c.preview(&d, &[], &items(&["op0", "op1", "op3"], &[])).unwrap();
        assert_eq!(reset.changes.len(), 1);
        assert!(reset.changes[0].id.as_deref() == Some("op2"), "unexpected retained ID");

        // Releasing the pin which kept the mode active must not make us
        // forget that the delay itself was blocked in the original replay.
        let b = doc(r#"{"mode":{"a":{"disabled":true}},"agent":{"a":{}}}"#);
        let d = doc(r#"{"mode":{"a":{"disabled":false,"delay":5}},"agent":{"a":{}}}"#);
        let n = doc(r#"{"mode":{"a":{"disabled":true}},"agent":{"a":{"disable":true}}}"#);
        let p = pins(&b, &d);
        let c = basis(b, &p, Some(n));
        assert_eq!(c.propose(c.latest(), &["op0".into()]).unwrap_err(),
            PatchError::Conflict(vec!["op1".into()]));

        for (base, local, next) in [
            (plan, r#"{"mode":{"plan":{"disable":true}},"agent":{"plan":{}},"tools":{"read":false}}"#, restored),
            ("{}", r#"{"mode":{"a":{"creatable":false}}}"#, r#"{"agent":{"b":{"creatable":true}}}"#),
            ("{}", r#"{"mode":{"a":{"delay":{"bash":5}}}}"#,
             r#"{"mode":{"a":{"disable":false}},"agent":{"a":{"delay":{"shell":0}}}}"#),
            ("{}", r#"{"mode":{"a":{"delay":5}}}"#,
             r#"{"mode":{"a":{"disable":null,"disabled":true}}}"#),
            ("{}", r#"{"mode":{"a":{"permission":{"edit":"deny"}}}}"#,
             r#"{"mode":{"a":{"disable":true}},"agent":{"a":{}}}"#),
            (r#"{"mode":{"a":{"disable":true,"delay":{"bash":0}}}}"#,
             r#"{"mode":{"a":{"disable":true,"delay":{"bash":0}}},"delay":{"shell":5}}"#,
             r#"{"mode":{"a":{"delay":{"bash":0}}}}"#),
            (r#"{"agent":{"a":{"spawn":true}}}"#, r#"{"agent":{"a":{"can_spawn":false}}}"#,
             r#"{"agent":{"a":{"spawn":true}},"mode":{"a":{"can_spawn":true}}}"#),
            (r#"{"agent":{"a":{"creatable":false}}}"#, r#"{"agent":{"a":{"creatable":false}},"mode":{"a":{"creatable":false}}}"#,
             r#"{"agent":{"a":{"creatable":false,"display_description":"label"}}}"#),
        ] {
            let p = pins(&doc(base), &doc(local));
            rebase(&doc(base), &doc(next), &p).unwrap();
        }
    }

    fn with_retry(d: &Document) -> Document {
        let rest = d.raw.strip_prefix('{').unwrap();
        doc(&format!(r#"{{"retry":{{"max_delay":2}},{rest}"#))
    }

    // Add a real second pin so a partial release is valid, not InvalidReset.
    fn assert_m4_partial(c: &Basis<'_>, d: &Document, ids: &[&str], expected: PatchError) {
        let (mut both, old) = basis(doc(&c.base.raw), c.saved, None)
            .propose(&with_retry(d), &[]).unwrap();
        assert_eq!(both.0.len(), 2);
        assert_eq!(both.0[0], c.saved.0[0]);
        assert!(both.0[1].path == ["retry", "max_delay"], "unexpected second pin path");
        both.0[1].id = Some("op1".into());
        let two = basis(doc(&c.base.raw), &both, Some(doc(&c.latest().raw)));
        for &id in ids {
            expect_preview_error(two.preview(&old, &[], &items(&[id], &[])), &expected);
            assert_eq!(two.propose(two.latest(), &[id.into()]).unwrap_err(), expected);
        }
    }

    fn assert_m4_conflict(b: Document, d: Document, n: Document, path: &[&str]) {
        let p = saved_pin(&b, &d, path);
        assert!(matches!(p.0[0].action, Action::Put(_)));
        apply(&n, &p).unwrap();
        assert_eq!(check_source(&b, &n, &p), Ok(()));
        let blocked = PatchError::Conflict(vec!["op0".into()]);
        assert_eq!(rebase(&b, &n, &p).unwrap_err(), blocked);
        let c = basis(b, &p, Some(n));
        assert_eq!(c.propose(&d, &[]).unwrap_err(), blocked);
        assert_eq!(c.propose(&d, &["unknown".into()]).unwrap_err(), PatchError::InvalidReset);
        for target in [items(&["op0"], &[]), ResetTarget::All] {
            let reset = c.preview(&d, &[], &target).unwrap();
            assert!(reset.raw_text == c.latest().raw);
            assert!(reset.release_ids == ["op0"], "unexpected reset IDs");
            assert!(reset.changes.is_empty());
            let draft = doc(&reset.raw_text);
            assert_eq!(c.propose(&draft, &[]).unwrap_err(), blocked);
            let (after, effective) = c.propose(&draft, &reset.release_ids).unwrap();
            assert!(after.0.is_empty());
            assert!(effective.raw == c.latest().raw);
        }
        assert_m4_partial(&c, &d, &["op1"], blocked);
    }

    #[test]
    fn m4_a3_alias() {
        // A lower disable:false can defeat only the new spelling.
        let b = r#"{"mode":{"plan":{"disable":true}},"agent":{"plan":{}}}"#;
        let d = r#"{"mode":{"plan":{"disable":true}},"agent":{"plan":{}},"permission":{"edit":"deny"}}"#;
        let n = b.replace("disable", "disabled");
        assert_m4_conflict(doc(b), doc(d), doc(&n), &["permission"]);
        let p = pins(&doc(b), &doc(d));
        rebase(&doc(&n), &with_retry(&doc(&n)), &p).unwrap();
    }

    #[test]
    fn m4_a4_alias() {
        let b = r#"{"mode":{"a":{"disabled":true}},"agent":{"a":{}}}"#;
        let d = r#"{"mode":{"a":{"disabled":true,"delay":5}},"agent":{"a":{}}}"#;
        let n = b.replace("disabled", "disable");
        assert_m4_conflict(doc(b), doc(d), doc(&n), &["mode", "a", "delay"]);

        // Changing only the alias cannot bypass a fixed primary key.
        let p = pins(&doc(b), &doc(d));
        for primary in ["false", "null"] {
            let before = b.replace(r#""disabled""#, &format!(r#""disable":{primary},"disabled""#));
            let after = before.replace("true", "false");
            rebase(&doc(&before), &doc(&after), &p).unwrap();
        }
    }

    #[test]
    fn m4_a4_lower() {
        let b = r#"{"mode":{"a":{"disable":true}},"agent":{"a":{}}}"#;
        let d = r#"{"mode":{"a":{"disable":true}},"agent":{"a":{}},"delay":{"bash":5}}"#;
        let n = r#"{"mode":{"a":{}},"agent":{"a":{}}}"#;
        assert_m4_conflict(doc(b), doc(d), doc(n), &["delay"]);

        // Unlike a missing delay, null masks the lower mode's delay.
        let p = pins(&doc(b), &doc(d));
        let masked = doc(r#"{"mode":{"a":{"disable":true,"delay":null}},"agent":{"a":{}}}"#);
        let resumed = doc(r#"{"mode":{"a":{"delay":null}},"agent":{"a":{}}}"#);
        rebase(&masked, &resumed, &p).unwrap();
    }

    #[test]
    fn m4_spawn_mask() {
        // A lower can_spawn:null masks spawn but does not assign a boolean.
        let b = r#"{"agent":{"a":{"spawn":true}}}"#;
        let d = r#"{"agent":{"a":{"spawn":false}}}"#;
        let n = r#"{"agent":{"a":{"spawn":true}},"mode":{"a":{"can_spawn":true}}}"#;
        assert_m4_conflict(doc(b), doc(d), doc(n), &["agent", "a", "spawn"]);
        let other = n.replace(r#""mode":{"a""#, r#""mode":{"b""#);
        rebase(&doc(b), &doc(&other), &pins(&doc(b), &doc(d))).unwrap();
    }

    fn direct_routed(fields: &str) -> Document {
        routed(&format!(r#""proxy":"direct",{fields}"#))
    }

    fn assert_m4_trust(b: Document, d: Document, n: Document, path: &[&str]) {
        let p = saved_pin(&b, &d, path);
        assert!(matches!(p.0[0].action, Action::Put(_)));
        let replay = apply(&n, &p).unwrap();
        assert!(!same(Some(&b.root), Some(&n.root), Scope::Root));
        let e = apply(&b, &p).unwrap();
        assert_eq!(check_source(&b, &n, &p), Err(PatchError::TrustRequired));
        assert_eq!(check_destinations(&n, &replay, &p), Ok(()));
        assert_eq!(check_transition(&e, &replay, &p, Transition::Remote), Err(PatchError::TrustRequired));
        let c = basis(doc(&b.raw), &p, Some(doc(&n.raw)));
        untrusted(b, n, &p); // rebase, All, and full release with both old and new drafts
        // Even without a stored trust flag, releasing the input cannot authorize the source.
        expect_preview_error(c.preview(&d, &[], &items(&["op0"], &[])), &PatchError::TrustRequired);
        assert_eq!(c.propose(&d, &[]).unwrap_err(), PatchError::TrustRequired);
        for draft in [replay, with_retry(c.latest())] {
            assert_eq!(c.propose(&draft, &["op0".into()]).unwrap_err(), PatchError::TrustRequired);
        }
        assert_m4_partial(&c, &d, &["op0", "op1"], PatchError::TrustRequired);
    }

    const GR_BUILD: &[&str] = &["agent", "build", "prompt"];
    const GR_CHILD: &[&str] = &["agent", "t", "prompt"];
    const GR_MODE: &[&str] = &["mode", "build", "model"];
    const GR_MODEL: &[&str] = &["agent", "build", "model"];
    const GR_ALIAS: &str = r#""model":"p/m","mode":{"build":{"disabled":true,"model":"p/m"}},"agent":{"build":{}}"#;
    const GR_FALLBACK: &str = r#""agent":{"build":{"model":"p/m"},
        "a":{"model":"q/m","can_spawn":true,"hidden":true},"t":{}}"#;
    const GR_AFTER_LOSS: &str = r#""default_agent":"build","agent":{
        "build":{"disable":false,"model":"p/m"},"t":{}}"#;
    const GR_RELOAD: &str = r#""agent":{"build":{"model":"p/m"}}"#;

    // Plain JSON fixtures only. Change one field without touching other references
    // or using the patch implementation to compute the expected replay.
    fn gr_set(base: &Document, path: &[&str], value: Value) -> Document {
        let mut root: Value = serde_json::from_str(&base.raw).unwrap();
        let (key, parents) = path.split_last().unwrap();
        let mut parent = &mut root;
        for &part in parents {
            parent = parent.as_object_mut().expect("invalid fixture parent")
                .entry(part).or_insert_with(|| json!({}));
        }
        assert!(parent.is_object(), "invalid fixture parent");
        parent[*key] = value;
        doc(&root.to_string())
    }

    fn gr_checks(b: &Document, d: &Document, n: &Document, path: &[&str]) -> [Result<()>; 3] {
        let p = saved_pin(b, d, path);
        assert_eq!(p.0.len(), 1, "GR_PIN_COUNT");
        let op = &p.0[0];
        assert!(op.id.as_deref() == Some("op0") && op.path.as_slice() == path, "GR_PIN");
        assert!(matches!(op.action, Action::Put(_)), "GR_PUT");
        assert!(!same(Some(&b.root), Some(&n.root), Scope::Root), "GR_UNCHANGED");
        let e = apply(b, &p).unwrap();
        equivalent(&e, &d.raw);
        let replay = apply(n, &p).unwrap();
        equivalent(&replay, &gr_set(n, path, json!("MARKER")).raw);
        assert!(shadowed(&e, n, &p).unwrap().is_empty(), "GR_SHADOWED");
        assert_eq!(check_destinations(n, &replay, &p), Ok(()), "GR_OVERLAY");
        let source = check_source(b, n, &p);
        let remote = check_transition(&e, &replay, &p, Transition::Remote);
        let rebased = rebase(b, n, &p).map(|_| ());
        [source, remote, rebased]
    }

    fn gr_trust(b: Document, d: Document, n: Document, path: &[&str]) {
        let [source, remote, rebased] = gr_checks(&b, &d, &n, path);
        if source.is_ok() && remote.is_ok() && rebased.is_ok() {
            panic!("GR_ROUTE_ACCEPTED");
        }
        assert_eq!(source, Err(PatchError::TrustRequired), "GR_SOURCE");
        assert_eq!(remote, Err(PatchError::TrustRequired), "GR_REMOTE");
        assert_eq!(rebased, Err(PatchError::TrustRequired), "GR_REBASE");
        assert_m4_trust(b, d, n, path);
    }

    #[test]
    fn gr_alias_provider() {
        let b = direct_routed(GR_ALIAS);
        let d = gr_set(&b, GR_BUILD, json!("MARKER"));
        let n = gr_set(&b, GR_MODE, json!("q/m"));
        gr_trust(b, d, n, GR_BUILD);
    }

    #[test]
    fn gr_alias_variant() {
        let models = json!({
            "m": {"variants": {"v": {}}},
            "z": {"variants": {"v": {"body": {"model": "u"}}}}
        });
        let b = gr_set(&direct_routed(GR_ALIAS), &["provider", "p", "models"], models);
        let d = gr_set(&b, GR_BUILD, json!("MARKER"));
        let n = gr_set(&b, GR_MODE, json!("p/z"));
        gr_trust(b, d, n, GR_BUILD);
    }

    #[test]
    fn gr_lower_top() {
        let b = direct_routed(r#""model":"p/m","mode":{"build":{"model":"p/m"}},"agent":{"build":{}}"#);
        let d = gr_set(&b, GR_BUILD, json!("MARKER"));
        let n = gr_set(&b, &["model"], json!("q/m"));
        gr_trust(b, d, n, GR_BUILD);
    }

    #[test]
    fn gr_fallback_child() {
        let b = direct_routed(GR_FALLBACK);
        let d = gr_set(&b, GR_CHILD, json!("MARKER"));
        let n = gr_set(&b, &["agent", "a", "hidden"], json!(false));
        gr_trust(b, d, n, GR_CHILD);
    }

    fn gr_twins(fields: &str, model: Value) -> Document {
        let models = json!({"m": model, "z": model});
        gr_set(&direct_routed(fields), &["provider", "p", "models"], models)
    }

    fn gr_wire() -> Value {
        json!({"options": {"body": {"model": "u"}}, "variants": {"v": {"body": {"model": "m"}}}})
    }

    #[test]
    fn gr_reload_variant() {
        let b = gr_twins(GR_RELOAD, gr_wire());
        let d = gr_set(&b, GR_BUILD, json!("MARKER"));
        let n = gr_set(&b, GR_MODEL, json!("p/z"));
        gr_trust(b, d, n, GR_BUILD);
    }

    #[test]
    fn gr_reload_parent() {
        let n = direct_routed(GR_AFTER_LOSS);
        let b = gr_set(&n, &["agent", "x"], json!({}));
        let d = gr_set(&b, GR_CHILD, json!("MARKER"));
        gr_trust(b, d, n, GR_CHILD);
    }

    fn gr_control(b: &Document, n: &Document, path: &[&str]) -> [Result<()>; 3] {
        gr_checks(b, &gr_set(b, path, json!("MARKER")), n, path)
    }

    #[track_caller]
    fn gr_safe(b: &Document, n: &Document, path: &[&str]) {
        assert_eq!(gr_control(b, n, path), [Ok(()), Ok(()), Ok(())], "GR_SAFE");
    }

    // Report each failing control even when several routes are accepted on the baseline.
    #[track_caller]
    fn gr_rejections(cases: &[(&str, [Result<()>; 3])]) {
        let mut failures = Vec::new();
        for (case, checks) in cases {
            for (stage, result) in ["source", "remote", "rebase"].into_iter().zip(checks) {
                let mismatch = match result {
                    Err(PatchError::TrustRequired) => continue,
                    Err(PatchError::Conflict(_)) => "Conflict".to_owned(),
                    other => format!("{other:?}"),
                };
                failures.push((case, stage, mismatch));
            }
        }
        assert!(failures.is_empty(), "GR_CONTROL: {failures:?}");
    }

    #[test]
    fn gr_gate_controls() {
        let b = direct_routed(GR_ALIAS);
        for model in [json!("p/m"), Value::Null] {
            let fixed = gr_set(&b, GR_MODEL, model);
            gr_safe(&fixed, &gr_set(&fixed, GR_MODE, json!("q/m")), GR_BUILD);
        }
        let skipped = direct_routed(&GR_ALIAS.replace("disabled", "disable"));
        gr_safe(&skipped, &gr_set(&skipped, GR_MODE, json!("q/m")), GR_BUILD);
        gr_safe(&b, &with_retry(&b), GR_BUILD);
        gr_safe(&b, &gr_set(&b, GR_MODE, json!("p/z")), GR_BUILD);

        // Lower disable:false and disable:null give the same pure inputs. Only
        // the integration controls load those two different compatibility files.
        let q = gr_set(&b, GR_MODE, json!("q/m"));
        let other = direct_routed(&GR_ALIAS.replace("build", "worker"));
        let moved = gr_set(&other, &["mode", "worker", "model"], json!("q/m"));
        // Availability only: q/m could not send before the new catalog entry.
        let missing = gr_set(&q, &["provider", "q", "models"], json!({}));
        gr_rejections(&[
            ("lower_primary", gr_control(&b, &q, GR_BUILD)),
            ("custom", gr_control(&other, &moved, &["agent", "worker", "prompt"])),
            ("option", gr_control(&b, &q, &["agent", "build", "options", "note"])),
            ("reverse", gr_control(&q, &b, GR_BUILD)),
            ("activation", gr_control(&missing, &q, GR_BUILD)),
        ]);
    }

    #[test]
    fn gr_parent_controls() {
        let b = direct_routed(GR_FALLBACK);
        let fixed = gr_set(&b, &["default_agent"], json!("build"));
        let show = |base: &Document| gr_set(base, &["agent", "a", "hidden"], json!(false));
        for base in [
            gr_set(&b, &["agent", "t", "model"], json!("p/m")),
            gr_set(&b, &["model"], json!("p/m")),
            gr_set(&fixed, &["agent", "build", "disable"], json!(false)),
        ] {
            gr_safe(&base, &show(&base), GR_CHILD);
        }
        let n = gr_set(&direct_routed(GR_AFTER_LOSS), &["agent", "t", "model"], json!("p/m"));
        let old = gr_set(&n, &["agent", "x"], json!({}));
        gr_safe(&old, &n, GR_CHILD);
        gr_rejections(&[("hide_parent", gr_control(&show(&b), &b, GR_CHILD))]);
    }

    #[test]
    fn gr_variant_controls() {
        let switch = |b: &Document| gr_set(b, GR_MODEL, json!("p/z"));
        for model in [
            json!({}),
            json!({"variants": {"v": {}}}),
            json!({"variants": {"v": {"temperature": 0.2}}}),
        ] {
            let b = gr_twins(GR_RELOAD, model);
            gr_safe(&b, &switch(&b), GR_BUILD);
        }
        let b = gr_twins(GR_RELOAD, gr_wire());
        gr_safe(&b, &with_retry(&b), GR_BUILD);

        let clear = gr_set(&b, &["agent", "build", "variant"], json!(""));
        let top = gr_twins(r#""model":"p/m","agent":{"build":{}}"#, gr_wire());
        let extra = gr_twins(GR_RELOAD, json!({"variants": {"v": {"extraBody": {"model": "m"}}}}));

        // A fixed v still requires exact content, including when agent.variant
        // masks its own lower key but leaves the mode assignment intact.
        let plain = gr_twins(GR_RELOAD, json!({"variants": {"v": {}}}));
        let changed = gr_set(&plain, &["provider", "p", "models", "z", "variants", "v"],
            json!({"temperature": 0.2}));
        let explicit = gr_set(&changed, GR_MODEL, json!("p/m#v"));
        let tagged = gr_set(&explicit, GR_MODEL, json!("p/z#v"));
        let mode = gr_set(&changed, &["mode"], json!({"build": {"disable": false, "variant": "v"}}));
        let through = gr_set(&mode, &["agent", "build", "variant"], Value::Null);
        let variants = &["provider", "p", "models", "m", "variants"];
        let disabled = gr_set(&plain, variants, json!({"v": {"disabled": true}}));
        let removed = gr_set(&plain, variants, json!({}));
        let route = |value| gr_set(&direct_routed(GR_RELOAD), &["provider", "p", "models", "z"], value);
        let mapped = route(json!({"id": "u"}));
        let header = route(json!({"headers": {"X-Test": "value"}}));
        let body = route(json!({"options": {"body": {"model": "u"}}}));
        gr_rejections(&[
            ("clear", gr_control(&clear, &switch(&clear), GR_BUILD)),
            ("top", gr_control(&top, &gr_set(&top, &["model"], json!("p/z")), GR_BUILD)),
            ("extra_body", gr_control(&extra, &switch(&extra), GR_BUILD)),
            ("explicit", gr_control(&explicit, &tagged, GR_BUILD)),
            ("through_mode", gr_control(&through, &switch(&through), GR_BUILD)),
            ("disabled", gr_control(&plain, &disabled, GR_BUILD)),
            ("removed", gr_control(&plain, &removed, GR_BUILD)),
            ("mapping", gr_control(&mapped, &switch(&mapped), GR_BUILD)),
            ("headers", gr_control(&header, &switch(&header), GR_BUILD)),
            ("route", gr_control(&body, &switch(&body), GR_BUILD)),
        ]);
    }

    #[test]
    fn gr_budget() {
        let make = |count: usize, model: &str| {
            let mut agents = json!({});
            for i in 0..count {
                agents[format!("worker{i}")] = json!({"model": model});
            }
            let fields = format!(r#""agent":{agents}"#);
            gr_twins(&fields, json!({"name": "a".repeat(262_144), "variants": {"v": {}}}))
        };
        let p = Patch::default();
        for count in [31, 32] {
            let b = make(count, "p/m");
            let n = make(count, "p/z");
            let x = Catalog::new(&b.root);
            let y = Catalog::new(&n.root);
            let sum = x.get("p", "m").unwrap().span.len() + y.get("p", "z").unwrap().span.len();
            assert!(31 * sum <= BYTES * 4, "GR_BUDGET_LOWER");
            assert!(BYTES * 4 < 32 * sum, "GR_BUDGET_UPPER");
            let source = check_source(&b, &n, &p);
            let rebased = rebase(&b, &n, &p).map(|_| ());
            if count == 31 {
                assert_eq!(source, Ok(()));
                assert_eq!(rebased, Ok(()));
            } else {
                assert_eq!(source, Err(PatchError::Limit));
                assert_eq!(rebased, Err(PatchError::Limit));
                let retry = with_retry(&b);
                assert_eq!(check_source(&b, &retry, &p), Ok(()));
                equivalent(&rebase(&b, &retry, &p).unwrap(), &retry.raw);
            }
        }
    }

    #[test]
    fn gr_narrow_scope() {
        let b = doc(r#"{"agent":{"build":{"can_spawn":true},"a":{"description":"label"}}}"#);
        let d = doc(r#"{"agent":{"build":{"can_spawn":false},"a":{"description":"label"}}}"#);
        let p = saved_pin(&b, &d, &["agent", "build", "can_spawn"]);
        assert_eq!(p.0[0].action, Action::Put("false".into()));
        assert!(p.0[0].id.as_deref() == Some("op0"), "GR_NARROW_PIN");
        let n = with_retry(&b);
        let replay = apply(&n, &p).unwrap();
        equivalent(&replay, &with_retry(&d).raw);
        assert_eq!(pins(&n, &replay), p);
        assert_eq!(check_source(&b, &n, &p), Ok(()));
        assert_eq!(check_destinations(&n, &replay, &p), Ok(()));
        assert_eq!(check_transition(&d, &replay, &p, Transition::Remote), Ok(()));
        let next = rebase(&b, &n, &p).unwrap();
        equivalent(&next, &replay.raw);
        let (kept, _) = basis(n, &p, None).propose(&next, &[]).unwrap();
        assert_eq!(kept, p);

        // A local retry changes latest -> draft as well, even if the restriction
        // was saved separately first. Neither case is an ordered one-leaf edit.
        let empty = Patch::default();
        for saved in [&empty, &p] {
            let local = basis(doc(&b.raw), saved, None);
            assert_eq!(local.propose(&with_retry(&d), &[]).unwrap_err(), PatchError::TrustRequired);
        }
        let deny = |base, draft: &Document| {
            let result = basis(base, &empty, None).propose(draft, &[]);
            assert_eq!(result.unwrap_err(), PatchError::TrustRequired);
        };
        deny(d, &b);
        let alias = doc(&b.raw.replace("can_spawn", "spawn"));
        let restricted = gr_set(&alias, &["agent", "build", "spawn"], json!(false));
        deny(alias, &restricted);
        let creatable = gr_set(&b, &["agent", "a", "creatable"], json!(true));
        let restricted = gr_set(&creatable, &["agent", "a", "creatable"], json!(false));
        deny(creatable, &restricted);

        // The deferred narrow_hidden case is still rejected on the first local save.
        let visible = doc(r#"{"default_agent":"build","agent":{
            "build":{"disable":false,"can_spawn":true},"a":{"description":"label","hidden":false}}}"#);
        let hidden = gr_set(&visible, &["agent", "a", "hidden"], json!(true));
        deny(visible, &hidden);
    }

    #[test]
    fn m4_fallback_lower() {
        let b = r#""model":"p/m","agent":{"a":{"model":"q/m","hidden":true}}"#;
        let d = format!(r#"{b},"instructions":["note"]"#);
        let n = b.replace("true", "false");
        assert_m4_trust(direct_routed(b), direct_routed(&d), direct_routed(&n), &["instructions"]);
    }

    #[test]
    fn m4_fallback_hide() {
        let b = r#""model":"p/m","agent":{"a":{"model":"q/m","hidden":false}}"#;
        let d = format!(r#"{b},"instructions":["note"]"#);
        let n = b.replace("false", "true");
        assert_m4_trust(direct_routed(b), direct_routed(&d), direct_routed(&n), &["instructions"]);
    }

    #[test]
    fn m4_reload_child() {
        // No top-level model: an existing child a can retain x's explicit q/m on reload.
        let b = r#""agent":{"build":{"model":"p/m"},"x":{"model":"q/m","can_spawn":true},"a":{}}"#;
        let d = b.replace(r#""build":{"#, r#""build":{"prompt":"MARKER","#);
        let n = r#""agent":{"build":{"model":"p/m"},"x":{"model":"q/m","can_spawn":true}}"#;
        assert_m4_trust(direct_routed(b), direct_routed(&d), direct_routed(n),
            &["agent", "build", "prompt"]);
    }

    #[test]
    fn m4_reload_disabled() {
        let b = r#""default_agent":"build","agent":{"build":{"model":"p/m","disable":false},
            "x":{"model":"q/m","can_spawn":true},"a":{}}"#;
        let d = b.replace(r#""build":{"#, r#""build":{"prompt":"MARKER","#);
        let n = b.replace(r#""a":{}"#, r#""a":{"disable":true}"#);
        assert_m4_trust(direct_routed(b), direct_routed(&d), direct_routed(&n),
            &["agent", "build", "prompt"]);
    }

    #[test]
    fn m4_default_mask() {
        let b = r#""model":"p/m","default_agent":"build","agent":{"build":{"model":null},"a":{}}"#;
        let d = format!(r#"{b},"instructions":["note"]"#);
        let n = b.replace(r#""default_agent":"build""#, r#""default_agent":"a""#);
        assert_m4_trust(direct_routed(b), direct_routed(&d), direct_routed(&n), &["instructions"]);
    }

    #[test]
    fn m4_variant_wire() {
        let b = r#"{"proxy":"direct","provider":{
            "p":{"api":"chat","options":{"baseURL":"https://p.invalid"},"models":{
                "m":{"variants":{"v":{}}},"z":{"variants":{"v":{"body":{"model":"u"}}}}}},
            "q":{"api":"chat","options":{"baseURL":"https://q.invalid"},"models":{"m":{}}}
        },"agent":{"build":{"model":"p/m"}}}"#;
        let d = b.replace(r#""build":{"#, r#""build":{"prompt":"MARKER","#);
        let n = b.replace("p/m", "p/z");
        assert_m4_trust(doc(b), doc(&d), doc(&n), &["agent", "build", "prompt"]);

        // The same model change with identical ordinary variants is safe.
        let plain = b.replace(r#""body":{"model":"u"}"#, "");
        rebase(&doc(&plain), &doc(&plain.replace("p/m", "p/z")), &pins(&doc(b), &doc(&d))).unwrap();
    }

    #[test]
    fn m4_narrow_spawn() {
        let b = doc(r#"{"agent":{"build":{"can_spawn":true},"a":{"description":"label"}}}"#);
        let d = doc(r#"{"agent":{"build":{"can_spawn":false},"a":{"description":"label"}}}"#);
        let p = saved_pin(&b, &d, &["agent", "build", "can_spawn"]);
        assert_eq!(p.0[0].action, Action::Put("false".into()));
        let n = with_retry(&b);
        let next = rebase(&b, &n, &p).unwrap();
        equivalent(&next, &with_retry(&d).raw);
        let refreshed = basis(n, &p, None);
        let (kept, _) = refreshed.propose(&next, &[]).unwrap();
        assert_eq!(kept, p);

        // Neither a fresh grant nor releasing the narrowing pin is a restriction.
        let grant = basis(d, &Patch::default(), None).propose(&b, &[]);
        assert_eq!(grant.unwrap_err(), PatchError::TrustRequired);
        let reset = refreshed.preview(&next, &[], &ResetTarget::All);
        expect_preview_error(reset, &PatchError::TrustRequired);
        let release = refreshed.propose(&refreshed.base, &["op0".into()]);
        assert_eq!(release.unwrap_err(), PatchError::TrustRequired);
    }

    #[test]
    fn numeric_runtime_domains() {
        let raw = r#"{"mcp":{"x":{"timeout":1000.0}},"provider":{"p":{"options":{"chunkTimeout":1000.0},"models":{"m":{"limit":{"context":1000.0}}}}},"unknown":1.00e3}"#;
        let draft = doc(&raw.replace("1000.0", "1000").replace("1.00e3", "1000"));
        let (p, e) = basis(doc(raw), &Patch::default(), None).propose(&draft, &[]).unwrap();
        assert_eq!(p.0.len(), 3);
        assert!(e.raw.contains("1.00e3") && !e.raw.contains("1000.0"));
        assert_eq!(pins(&doc(r#"{"x":0.10000000000000001}"#), &doc(r#"{"x":0.1}"#)).0.len(), 1);
    }

    #[test]
    fn sticky_atomic_put() {
        let zero = doc(r#"{"x":0}"#);
        let one = doc(r#"{"x":{"a":1,"b":1}}"#);
        let p = pins(&zero, &one);
        let b = doc(r#"{"x":{"a":1,"b":2}}"#);
        let anchor = rebase(&zero, &b, &p).unwrap();
        let b = basis(b, &p, None);
        let draft = doc(r#"{"x":{"a":1,"b":3}}"#);
        let (next, _) = b.propose(&draft, &[]).unwrap();
        assert_eq!(next.0.len(), 1);
        assert_eq!(next.0[0].path, ["x"]);
        assert_eq!(next.0[0].id, p.0[0].id);
        let upstream = doc(r#"{"x":{"a":9}}"#);
        equivalent(&rebase(&b.base, &upstream, &next).unwrap(), &draft.raw);
        assert!(b.propose(&b.base, &[]).unwrap().0.0.is_empty());
        let reset = b.preview(&anchor, &[], &ResetTarget::All).unwrap();
        let (again, _) = b.propose(&draft, &reset.release_ids).unwrap();
        assert_eq!(again.0[0].path, ["x", "b"]);
    }

    #[test]
    fn preview_hides_unseen_deletions() {
        let b = doc(r#"{"s":{"SYNTHETIC":0},"x":1}"#);
        let local = doc(r#"{"x":2}"#);
        let p = pins(&b, &local);
        assert!(!serde_json::to_string(&changes(&b, &p, &[])).unwrap().contains("SYNTHETIC"),
            "unredacted changes");
        let b = basis(b, &p, None);
        let draft = doc(r#"{"s":{},"x":2}"#);
        for target in [items(&["op1"], &[]), items(&[], &[&["s", "SYNTHETIC"]])] {
            let Err(error) = b.preview(&draft, &[], &target) else {
                panic!("unexpected preview success");
            };
            assert_eq!(error, PatchError::InvalidReset);
            assert!(!format!("{error:?}").contains("SYNTHETIC"), "unredacted preview error");
        }
        let restore = b.preview(&draft, &[], &items(&["op0"], &[])).unwrap();
        assert!(restore.raw_text.contains("SYNTHETIC"), "missing restored content");
        let hidden = b.preview(&local, &[], &items(&["op1"], &[])).unwrap();
        assert!(!serde_json::to_string(&hidden).unwrap().contains("SYNTHETIC"), "unredacted preview");
        let visible = basis(doc(r#"{"s":{"a":1},"x":1}"#), &Patch::default(), None)
            .preview(&draft, &[], &items(&[], &[&["x"]])).unwrap();
        assert!(visible.changes[0].path == ["s", "a"], "unexpected visible path");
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
