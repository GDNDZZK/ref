//! Split view: tiling algorithm and tile chrome.

use std::collections::{HashMap, HashSet};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ref_proto::SessionInfo;

use super::dialog::draw_rounded_border;
use super::theme;
use crate::state::SessionView;
use crate::text::{self, width};

const MIN_TILE_W: u16 = 30;
const MIN_TILE_H: u16 = 8;
/// A terminal cell is about this many times taller than wide.
const CELL_ASPECT: f64 = 2.0;
/// Preferred width / height of a tile in pixel terms.
const TARGET_TILE_ASPECT: f64 = 1.6;
/// Score cost of each empty cell in the grid.
const EMPTY_CELL_PENALTY: f64 = 0.35;
/// Score cost of a grid whose tiles are below the minimum size.
const UNDERSIZED_TILE_PENALTY: f64 = 100.0;
/// Weights when picking a neighbour tile: distance across the direction, and distance
/// along a vertical direction (a row is about twice as tall as a column is wide).
const OFF_AXIS_WEIGHT: i64 = 3;
const VERTICAL_WEIGHT: i64 = 2;
/// Rows the focused tile reserves for its input (separator and one line).
const TILE_INPUT_ROWS: u16 = 2;
const ROOT_CHIP_NAME_MAX: usize = 16;

/// The session `id` among the live + history sessions, if either lists it.
fn known_session<'a>(
    id: &str,
    live: &'a [SessionInfo],
    history: &'a [SessionInfo],
) -> Option<&'a SessionInfo> {
    live.iter().chain(history.iter()).find(|s| s.id == id)
}

/// Walks `parent` up the live + history session lists, giving the ancestors of `info` from its
/// direct parent to the root task. The walk ends at a session without a parent, at an id nobody
/// knows (which stands as the root) or where the chain forms a cycle. A session without a
/// `parent` has no ancestors.
fn ancestor_ids<'a>(
    info: &'a SessionInfo,
    live: &'a [SessionInfo],
    history: &'a [SessionInfo],
) -> Vec<&'a str> {
    let mut visited = HashSet::from([info.id.as_str()]);
    let mut ids = Vec::new();
    let mut next = info.parent.as_deref().filter(|p| !p.is_empty());
    while let Some(id) = next {
        if !visited.insert(id) {
            break;
        }
        ids.push(id);
        next = known_session(id, live, history)
            .and_then(|s| s.parent.as_deref())
            .filter(|p| !p.is_empty());
    }
    ids
}

/// The root task `(id, name)` of `info`: the last of its `ancestor_ids`. User-created sessions
/// (no `parent`) return `None`, and so does a session that is its own parent.
pub fn root_task(
    info: &SessionInfo,
    live: &[SessionInfo],
    history: &[SessionInfo],
) -> Option<(String, String)> {
    let root = *ancestor_ids(info, live, history).last()?;
    let name = known_session(root, live, history)
        .map(crate::util::session_label)
        .unwrap_or_else(|| root.to_string());
    Some((root.to_string(), name))
}

/// A session's place among its siblings: creation time, then id.
type CreationKey<'a> = (i64, &'a str);

fn creation_key(s: &SessionInfo) -> CreationKey<'_> {
    (s.created_at, s.id.as_str())
}

/// A tile with the root task of its group and its path of known ancestors from the top down to
/// itself.
struct Placed<'a> {
    root: &'a str,
    path: Vec<CreationKey<'a>>,
    tile: &'a SessionInfo,
}

/// Puts split tiles in reading order so that a task tree reads as one block (the GUI and the Web
/// UI order theirs the same way). Tiles are grouped by root task, following `parent` through the
/// live and history sessions whether or not the ancestors have a tile of their own; the groups go
/// by their oldest tile, then the root id. Inside a group the tree is walked depth-first through
/// every known session, so that the tiles spawned under a session without a tile of its own
/// (closed, current, or open in another window) stay together; siblings go by creation time,
/// then id:
///
/// ```text
///   root ── a ── a1, a2           a1, a2, b1
///         └─ b ── b1     becomes
/// ```
///
/// (`root`, `a` and `b` have no tile; a1 is older and a2 younger than b1.) Sorting by each tile's
/// path (its known ancestors from the top down, then itself) gives that order, since a parent's
/// path is the prefix of its children's.
pub fn order_tiles<'a>(
    tiles: &[&'a SessionInfo],
    live: &'a [SessionInfo],
    history: &'a [SessionInfo],
) -> Vec<&'a SessionInfo> {
    let mut placed: Vec<Placed> = Vec::with_capacity(tiles.len());
    // The creation time of the oldest tile of each root task's group.
    let mut oldest: HashMap<&str, i64> = HashMap::new();
    for &s in tiles {
        let ancestors = ancestor_ids(s, live, history);
        let root = ancestors.last().copied().unwrap_or(s.id.as_str());
        let path: Vec<CreationKey> = ancestors
            .iter()
            .rev()
            .filter_map(|id| known_session(id, live, history))
            .chain(std::iter::once(s))
            .map(creation_key)
            .collect();
        oldest
            .entry(root)
            .and_modify(|time| *time = (*time).min(s.created_at))
            .or_insert(s.created_at);
        placed.push(Placed {
            root,
            path,
            tile: s,
        });
    }
    // Groups by their oldest tile, then their root task; inside a group by the path.
    placed.sort_by(|a, b| {
        (oldest[a.root], a.root)
            .cmp(&(oldest[b.root], b.root))
            .then_with(|| a.path.cmp(&b.path))
    });
    placed.into_iter().map(|placed| placed.tile).collect()
}

/// Resolves the immediate direct parent `(parent_id, display_name)` of `info` (never walking to root).
pub fn direct_parent(
    info: &SessionInfo,
    live: &[SessionInfo],
    history: &[SessionInfo],
) -> Option<(String, String)> {
    let pid = info.parent.as_deref().filter(|p| !p.is_empty())?;
    let name = live
        .iter()
        .chain(history.iter())
        .find(|s| s.id == pid)
        .map(crate::util::session_label)
        .unwrap_or_else(|| pid.to_string());
    Some((pid.to_string(), name))
}
/// Picks (cols, rows) for `n` tiles in a `w`×`h` cell area: target tile aspect ≈1.6 in pixel terms
/// (cells are ~2:1), with a penalty for empty grid cells.
pub fn grid(n: usize, w: u16, h: u16) -> (usize, usize) {
    if n == 0 {
        return (1, 1);
    }
    let mut best = (1usize, n);
    let mut best_score = f64::MAX;
    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        let tw = w as f64 / cols as f64;
        let th = h as f64 / rows as f64;
        let aspect = tw / (th * CELL_ASPECT);
        let empty = (cols * rows - n) as f64;
        let mut score = (aspect - TARGET_TILE_ASPECT).abs() + empty * EMPTY_CELL_PENALTY;
        // Tiles below the minimum size are strongly discouraged.
        if tw < MIN_TILE_W as f64 || th < MIN_TILE_H as f64 {
            score += UNDERSIZED_TILE_PENALTY;
        }
        if score < best_score {
            best_score = score;
            best = (cols, rows);
        }
    }
    best
}

/// Maximum tiles per page that keep tiles at least MIN size.
pub fn per_page(w: u16, h: u16) -> usize {
    let c = (w / MIN_TILE_W).max(1) as usize;
    let r = (h / MIN_TILE_H).max(1) as usize;
    c * r
}

/// Tile rectangles for `n` tiles, in a serpentine: the first, third, ... rows run left to right and
/// the second, fourth, ... right to left, so that a run of related tiles is not cut by the end of
/// a row. The last row's tiles stretch to fill the width, its first tile at the right when the row
/// runs right to left:
///
/// ```text
///   0  1  2
///   4  3
/// ```
pub fn layout(n: usize, area: Rect) -> Vec<Rect> {
    if n == 0 || area.width == 0 || area.height == 0 {
        return Vec::new();
    }
    let (cols, rows) = grid(n, area.width, area.height);
    let mut out = Vec::with_capacity(n);
    let mut placed = 0;
    for r in 0..rows {
        let y0 = area.y + (area.height as usize * r / rows) as u16;
        let y1 = area.y + (area.height as usize * (r + 1) / rows) as u16;
        let in_row = (n - placed).min(cols);
        for c in 0..in_row {
            // Right-to-left rows mirror the columns.
            let column = if r % 2 == 0 { c } else { in_row - 1 - c };
            let x0 = area.x + (area.width as usize * column / in_row) as u16;
            let x1 = area.x + (area.width as usize * (column + 1) / in_row) as u16;
            out.push(Rect::new(x0, y0, x1 - x0, y1 - y0));
        }
        placed += in_row;
    }
    out
}

/// Nearest tile from `from` in direction (dx, dy).
pub fn neighbor(rects: &[Rect], from: usize, dx: i32, dy: i32) -> Option<usize> {
    let a = rects.get(from)?;
    let (ax, ay) = (
        a.x as i32 + a.width as i32 / 2,
        a.y as i32 + a.height as i32 / 2,
    );
    let mut best: Option<(i64, usize)> = None;
    for (i, r) in rects.iter().enumerate() {
        if i == from {
            continue;
        }
        let (bx, by) = (
            r.x as i32 + r.width as i32 / 2,
            r.y as i32 + r.height as i32 / 2,
        );
        let (ddx, ddy) = (bx - ax, by - ay);
        let in_direction = ddx * dx > 0 || ddy * dy > 0;
        if !in_direction {
            continue;
        }
        // Penalise off-axis distance.
        let d = if dx != 0 {
            (ddx.abs() as i64) + OFF_AXIS_WEIGHT * ddy.abs() as i64
        } else {
            (ddy.abs() as i64) * VERTICAL_WEIGHT + OFF_AXIS_WEIGHT * ddx.abs() as i64
        };
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, i));
        }
    }
    best.map(|b| b.1)
}

fn status_text(v: &SessionView, tick: u64) -> (String, ratatui::style::Color) {
    use ref_proto::SessionStatus::*;
    match &v.info.status {
        Idle => ("idle".into(), theme::MUTED),
        Busy => (format!("{} working", theme::spinner(tick)), theme::PRIMARY),
        Running => (format!("{} running", theme::spinner(tick)), theme::PRIMARY),
        WaitingPermission => ("? permission".into(), theme::WARNING),
        WaitingQuestion => ("? question".into(), theme::WARNING),
        Retrying { attempt, .. } => (
            format!("{} retry #{attempt}", theme::spinner(tick)),
            theme::WARNING,
        ),
        Compacting => (
            format!("{} compacting", theme::spinner(tick)),
            theme::ACCENT,
        ),
    }
}

/// Styling and metadata context for [`draw_frame`].
pub struct FrameCtx<'a> {
    pub tick: u64,
    pub agents: &'a [ref_proto::AgentInfo],
    pub root: Option<(&'a str, Color)>,
    pub readonly: bool,
}

/// Draws the frame of a tile; returns the body rect (inside borders, above the input row if focused).
pub fn draw_frame(
    buf: &mut Buffer,
    r: Rect,
    v: &SessionView,
    focused: bool,
    cx: &FrameCtx<'_>,
) -> Rect {
    if r.width < 4 || r.height < 3 {
        return Rect::default();
    }
    let busy = v.is_busy();
    let needs_attention = !v.permissions.is_empty()
        || !v.questions.is_empty()
        || matches!(
            v.info.status,
            ref_proto::SessionStatus::WaitingPermission | ref_proto::SessionStatus::WaitingQuestion
        );
    let has_error = v.info.last_error.is_some() || v.error.is_some();
    let root_color = cx.root.map(|(_, color)| color);
    let bc = if focused {
        theme::PRIMARY
    } else if needs_attention {
        theme::WARNING
    } else if has_error {
        theme::ERROR
    } else if let Some(rc) = root_color {
        rc
    } else if busy {
        theme::BORDER_ACTIVE
    } else {
        theme::BORDER
    };
    let bst = Style::new().fg(bc);
    let (x0, y0, x1) = (r.x, r.y, r.x + r.width - 1);
    draw_rounded_border(buf, r, bst);
    let (st, sc) = status_text(v, cx.tick);
    let ac = theme::agent_color(cx.agents, &v.info.agent);
    let mut x = x0 + 2;
    let maxx = x1.saturating_sub(1);
    let mut put = |s: &str, style: Style, x: &mut u16| {
        if *x >= maxx {
            return;
        }
        let avail = (maxx - *x) as usize;
        let t = text::truncate(s, avail);
        buf.set_string(*x, y0, &t, style);
        *x += width(&t) as u16;
    };
    put(" ", bst, &mut x);
    let name_style = if focused {
        theme::bold(theme::PRIMARY)
    } else {
        theme::bold(theme::TEXT)
    };
    put(&crate::util::session_label(&v.info), name_style, &mut x);
    if let Some((rname, rcolor)) = cx.root {
        let chip = format!(
            " ⟲ {}",
            text::truncate(&text::one_line(rname), ROOT_CHIP_NAME_MAX)
        );
        put(&chip, theme::fg(rcolor), &mut x);
    }
    put(text::SEPARATOR, theme::muted(), &mut x);
    put(&v.info.agent, theme::fg(ac), &mut x);
    if cx.readonly && !v.info.model.model.is_empty() {
        put(text::SEPARATOR, theme::muted(), &mut x);
        put(&v.info.model.model, theme::muted(), &mut x);
    }
    put(text::SEPARATOR, theme::muted(), &mut x);
    put(&st, Style::new().fg(sc), &mut x);
    if let Some(p) = v.context_pct() {
        put(&format!(" · {p}%"), theme::muted(), &mut x);
    }
    if cx.readonly && !v.info.cwd.is_empty() {
        put(text::SEPARATOR, theme::muted(), &mut x);
        put(&text::tilde(&v.info.cwd), theme::fg(theme::DIM), &mut x);
    }
    // Current todo item, compactly: ` · ◐ Fix bug · 2/5`.
    let avail = (maxx.saturating_sub(x) as usize).saturating_sub(4);
    if let Some(spans) = super::todo::progress_spans(&v.info.todos, avail) {
        put(text::SEPARATOR, theme::muted(), &mut x);
        for s in spans {
            put(&s.content, s.style, &mut x);
        }
    }
    put(" ", bst, &mut x);
    let input_h = if focused && !cx.readonly {
        TILE_INPUT_ROWS
    } else {
        0
    };
    Rect::new(
        x0 + 1,
        y0 + 1,
        r.width - 2,
        (r.height - 2).saturating_sub(input_h),
    )
}

/// Input rect of a focused tile `r`, if `r` is large enough to host one.
pub fn input_rect(r: Rect) -> Option<Rect> {
    if r.width < 6 || r.height < 5 {
        return None;
    }
    let y = r.y + r.height - TILE_INPUT_ROWS;
    Some(Rect::new(r.x + 3, y, r.width - 5, 1))
}

/// Draws the focused tile's input separator; returns the input rect.
pub fn draw_input_sep(buf: &mut Buffer, r: Rect, shell_mode: bool) -> Rect {
    if r.width < 4 || r.height < 5 {
        return Rect::default();
    }
    let y = r.y + r.height - (TILE_INPUT_ROWS + 1);
    let st = Style::new().fg(theme::BORDER);
    for x in r.x + 1..r.x + r.width - 1 {
        buf.set_string(x, y, "┄", st);
    }
    if shell_mode {
        buf.set_string(r.x + 1, y + 1, "!", theme::bold(theme::WARNING));
    } else {
        buf.set_string(r.x + 1, y + 1, "›", theme::fg(theme::PRIMARY));
    }
    input_rect(r).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_choices() {
        assert_eq!(grid(1, 200, 50), (1, 1));
        // Two tiles on a wide screen go side by side.
        assert_eq!(grid(2, 200, 50), (2, 1));
        // Two tiles on a tall narrow screen stack.
        assert_eq!(grid(2, 80, 100), (1, 2));
        let (c, r) = grid(4, 200, 60);
        assert_eq!(c * r, 4);
        let (c, r) = grid(5, 200, 60);
        assert!(c * r >= 5);
    }

    #[test]
    fn layout_covers_area() {
        let area = Rect::new(0, 0, 200, 60);
        for n in 1..10 {
            let rs = layout(n, area);
            assert_eq!(rs.len(), n);
            let total: u32 = rs.iter().map(|r| r.width as u32 * r.height as u32).sum();
            assert_eq!(total, 200 * 60, "n={n}");
        }
        assert!(layout(0, area).is_empty());
    }

    #[test]
    fn layout_snakes() {
        // Three columns in two rows; the second runs right to left and its two tiles share the width.
        let rs = layout(5, Rect::new(10, 0, 200, 60));
        let x = |i: usize| rs[i].x;
        assert!(x(0) < x(1) && x(1) < x(2));
        assert!(x(4) < x(3));
        assert_eq!((rs[4].x, rs[3].x + rs[3].width), (10, 210));
        assert_eq!((rs[3].y, rs[3].width, rs[4].width), (30, 100, 100));
        // Down from the end of the first row is the first tile of the second.
        assert_eq!(neighbor(&rs, 2, 0, 1), Some(3));
    }

    #[test]
    fn neighbors() {
        // Two serpentine rows: 0 1 over 3 2.
        let rs = layout(4, Rect::new(0, 0, 200, 60));
        let (c, _) = grid(4, 200, 60);
        assert_eq!(c, 2);
        assert_eq!(neighbor(&rs, 0, 1, 0), Some(1));
        assert_eq!(neighbor(&rs, 0, 0, 1), Some(3));
        assert_eq!(neighbor(&rs, 2, -1, 0), Some(3));
        assert_eq!(neighbor(&rs, 3, -1, 0), None);
        assert_eq!(neighbor(&rs, 0, -1, 0), None);
    }

    #[test]
    fn paging() {
        assert_eq!(per_page(90, 24), 9);
        assert_eq!(per_page(10, 5), 1);
    }

    #[test]
    fn root_task_walk_handles_chains_missing_and_cycles() {
        let mk = |id: &str, name: &str, parent: Option<&str>| SessionInfo {
            id: id.into(),
            name: name.into(),
            parent: parent.map(String::from),
            pinned_at: None,
            ..crate::util::placeholder_info(id, "/tmp")
        };
        let live = vec![
            mk("r", "root-a", None),
            mk("c", "child-a", Some("r")),
            mk("g", "grandchild-a", Some("c")),
            mk("orphan", "orphan", Some("gone")),
            mk("cyc1", "c1", Some("cyc2")),
            mk("cyc2", "c2", Some("cyc1")),
            mk("self", "self", Some("self")),
        ];
        let hist = vec![mk("hist_r", "closed-root", None)];
        let from_hist = mk("ch_h", "child-h", Some("hist_r"));
        assert_eq!(root_task(&live[0], &live, &hist), None);
        assert_eq!(
            root_task(&live[1], &live, &hist),
            Some(("r".into(), "root-a".into()))
        );
        assert_eq!(
            root_task(&live[2], &live, &hist),
            Some(("r".into(), "root-a".into()))
        );
        assert_eq!(
            root_task(&live[3], &live, &hist),
            Some(("gone".into(), "gone".into()))
        );
        assert_eq!(
            root_task(&from_hist, &live, &hist),
            Some(("hist_r".into(), "closed-root".into()))
        );
        // A cycle ends at the id before it repeats; a session parenting itself has no root task.
        assert_eq!(
            root_task(&live[4], &live, &hist),
            Some(("cyc2".into(), "c2".into()))
        );
        assert_eq!(root_task(&live[6], &live, &hist), None);
        assert_eq!(ancestor_ids(&live[2], &live, &hist), ["c", "r"]);
        assert_eq!(ancestor_ids(&live[5], &live, &hist), ["cyc1"]);
        assert!(ancestor_ids(&live[0], &live, &hist).is_empty());
    }

    fn tile(id: &str, created_at: i64, parent: Option<&str>) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            name: id.into(),
            parent: parent.map(String::from),
            created_at,
            pinned_at: None,
            ..crate::util::placeholder_info(id, "/tmp")
        }
    }

    fn tile_ids<'a>(
        tiles: &[&'a SessionInfo],
        live: &'a [SessionInfo],
        history: &'a [SessionInfo],
    ) -> Vec<&'a str> {
        order_tiles(tiles, live, history)
            .into_iter()
            .map(|s| s.id.as_str())
            .collect()
    }

    #[test]
    fn order_tiles_groups_by_root_task_and_walks_each_tree() {
        // root-a has no tile (it is the current session), root-b is closed: both still group their
        // descendants; the parent nobody knows stands as `orphan`'s root.
        let live = vec![
            tile("root-a", 1, None),
            tile("c1", 10, Some("root-a")),
            tile("gc1", 12, Some("c1")),
            tile("c2", 11, Some("root-a")),
            tile("orphan", 5, Some("gone")),
            tile("b1", 7, Some("root-b")),
            tile("u", 6, None),
        ];
        let history = vec![tile("root-b", 0, None)];
        let tiles: Vec<&SessionInfo> = live[1..].iter().collect();
        // Groups by their oldest tile: orphan (5), u (6), b1 (7), then root-a's (10), where gc1
        // follows its parent c1 although c2 is older than gc1.
        assert_eq!(
            tile_ids(&tiles, &live, &history),
            ["orphan", "u", "b1", "c1", "gc1", "c2"]
        );
    }

    #[test]
    fn order_tiles_follows_closed_ancestors_through_history() {
        let live = vec![
            tile("top", 0, None),
            tile("d1", 10, Some("top")),
            tile("d2", 8, Some("mid")),
            tile("d3", 4, Some("top")),
            tile("u", 6, None),
        ];
        let history = vec![tile("mid", 1, Some("top"))];
        let tiles: Vec<&SessionInfo> = live[1..].iter().collect();
        // d2 belongs to top's group through the closed mid, whose age (1) puts it before the older
        // tile d3 (4); the whole group comes before the older u.
        assert_eq!(tile_ids(&tiles, &live, &history), ["d2", "d3", "d1", "u"]);
        // Without the history, mid is as far as the chain goes and d2 forms a group of its own.
        assert_eq!(tile_ids(&tiles, &live, &[]), ["d3", "d1", "u", "d2"]);
    }

    #[test]
    fn order_tiles_keeps_a_subtree_together_under_a_parent_without_a_tile() {
        // Neither root nor a has a tile; a1 is older and a2 younger than b's tiles.
        let live = vec![
            tile("root", 0, None),
            tile("a", 1, Some("root")),
            tile("b", 2, Some("root")),
            tile("a1", 10, Some("a")),
            tile("b1", 11, Some("b")),
            tile("b2", 12, Some("b")),
            tile("a2", 13, Some("a")),
        ];
        let tiles: Vec<&SessionInfo> = live[2..].iter().collect();
        assert_eq!(tile_ids(&tiles, &live, &[]), ["a1", "a2", "b", "b1", "b2"]);
    }

    #[test]
    fn order_tiles_breaks_ties_by_id() {
        let live = vec![
            tile("y", 1, None),
            tile("x", 1, None),
            tile("z", 1, Some("x")),
            tile("w", 1, Some("x")),
        ];
        let tiles: Vec<&SessionInfo> = live.iter().collect();
        // x and y tie on their oldest tile: x goes first by id; so do w and z under x.
        assert_eq!(tile_ids(&tiles, &live, &[]), ["x", "w", "z", "y"]);
    }

    #[test]
    fn order_tiles_keeps_every_tile_when_parents_cycle() {
        let live = vec![
            tile("a", 1, Some("b")),
            tile("b", 2, Some("a")),
            tile("s", 3, Some("s")),
        ];
        let tiles: Vec<&SessionInfo> = live.iter().collect();
        let mut ids = tile_ids(&tiles, &live, &[]);
        ids.sort_unstable();
        assert_eq!(ids, ["a", "b", "s"]);
    }

    #[test]
    fn direct_parent_returns_immediate_parent_not_root() {
        let mk = |id: &str, name: &str, parent: Option<&str>| SessionInfo {
            id: id.into(),
            name: name.into(),
            parent: parent.map(String::from),
            pinned_at: None,
            ..crate::util::placeholder_info(id, "/tmp")
        };
        let live = vec![
            mk("root", "root-a", None),
            mk("mid", "mid-b", Some("root")),
            mk("leaf", "leaf-c", Some("mid")),
        ];
        assert_eq!(direct_parent(&live[0], &live, &[]), None);
        assert_eq!(
            direct_parent(&live[2], &live, &[]),
            Some(("mid".into(), "mid-b".into()))
        );
    }
}
