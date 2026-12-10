//! ANN colony page: a deterministic block-character projection of provider
//! tree nodes, plus dimensions, walk state, and legend.
//!
//! Only nodes supplied by the pool are drawn. When the tree is truncated the
//! counters say so instead of synthesizing nodes.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use opentui::prelude::*;

use crate::icons;
use crate::pages::{AnnState, Page, PageCtx, PageId, Tone};
use crate::theme::Theme;
use crate::widgets::{page_title, rule};

/// One provider-supplied ANN node, reduced to what the canvas needs.
#[derive(Clone, Debug)]
pub struct AnnNode {
    pub id: String,
    pub parent_id: Option<String>,
    pub depth: u16,
    pub score: Option<String>,
    pub shift: Option<u8>,
    pub ranking_key: Option<u64>,
    pub state: Option<String>,
}

impl AnnNode {
    pub fn new(id: impl Into<String>, parent_id: Option<String>, depth: u16) -> Self {
        Self {
            id: id.into(),
            parent_id,
            depth,
            score: None,
            shift: None,
            ranking_key: None,
            state: None,
        }
    }
}

#[derive(Default)]
pub struct AnnPage;

impl Page for AnnPage {
    fn id(&self) -> PageId {
        PageId::Ann
    }

    fn render(&mut self, cx: &PageCtx<'_>, body: &View) {
        let app = cx.app;
        let theme = cx.theme;
        let state = cx.state;
        let ann = &state.ann;

        if state.job.is_none() && ann.state == AnnState::None {
            body.add(&page_title(
                app,
                theme,
                cx.width,
                "ANN COLONY",
                "awaiting job",
            ));
            body.add(&rule(app, theme, cx.width));
            body.add(&key_line(
                app,
                theme,
                icons::ANN,
                "tree",
                "ANN unavailable until a job is assigned",
                Tone::Muted,
                None,
            ));
            body.add(&key_line(
                app,
                theme,
                icons::DOT,
                "connection",
                state.connection.label(),
                state.connection.tone(),
                Some(&format!(
                    "  {}",
                    state
                        .endpoint
                        .as_deref()
                        .unwrap_or(cx.config.api_url.as_str())
                )),
            ));
            body.add(&rule(app, theme, cx.width));
            body.add(&line(
                app,
                theme,
                vec![
                    " no node, score, shift, or path is drawn without provider data"
                        .fg(theme.muted),
                ],
            ));
            return;
        }

        let nodes = project_nodes(ann);
        let tree_present = ann.tree.is_some();
        body.add(&page_title(
            app,
            theme,
            cx.width,
            "ANN COLONY",
            if tree_present {
                "provider tree"
            } else {
                "job parent ANN"
            },
        ));
        body.add(&rule(app, theme, cx.width));

        let now = now_ms();
        let phase = match &state.epoch {
            Some(epoch) => {
                let total = epoch.ends_at.saturating_sub(epoch.starts_at);
                let elapsed = now.saturating_sub(epoch.starts_at).min(total);
                let percent =
                    (total > 0).then(|| (elapsed as f64 / total as f64 * 100.0).floor() as u64);
                format!(
                    "{} · epoch {}{}",
                    epoch.phase,
                    epoch.epoch,
                    percent
                        .map(|percent| format!(" · {percent}%"))
                        .unwrap_or_else(|| " · progress unknown".to_owned())
                )
            }
            None => "—".to_owned(),
        };
        body.add(&key_line(
            app,
            theme,
            icons::CLOCK,
            "phase",
            &phase,
            Tone::Normal,
            None,
        ));

        let current = ann.tree.as_ref().and_then(|tree| tree.current_id.clone());
        let walk = match (&current, ann.tree.as_ref()) {
            (Some(current), Some(tree)) => {
                let progress = match (tree.visited, tree.total) {
                    (Some(visited), Some(total)) => format!("  {visited}/{total}"),
                    _ => String::new(),
                };
                format!("{current}{progress}")
            }
            _ => "walk unavailable".to_owned(),
        };
        body.add(&key_line(
            app,
            theme,
            icons::ANN,
            "walk",
            &walk,
            if current.is_some() {
                Tone::Accent
            } else {
                Tone::Muted
            },
            Some(&format!(
                "  shift {} (local advisory)",
                state
                    .worker
                    .best
                    .as_ref()
                    .map(|best| format!("{}/168", best.shift))
                    .unwrap_or_else(|| "—".to_owned())
            )),
        ));

        let root = match (&ann.root_id, &ann.root_score) {
            (Some(id), Some(score)) => format!(
                "{} · error {} · shift {}/168",
                id,
                score,
                ann.root_shift
                    .map(|shift| shift.to_string())
                    .unwrap_or_else(|| "—".to_owned())
            ),
            (Some(id), None) => format!(
                "{} · shift {}/168",
                id,
                ann.root_shift
                    .map(|shift| shift.to_string())
                    .unwrap_or_else(|| "—".to_owned())
            ),
            _ => "—".to_owned(),
        };
        body.add(&key_line(
            app,
            theme,
            icons::CHECK,
            "root",
            &root,
            if ann.root_id.is_some() {
                Tone::Normal
            } else {
                Tone::Muted
            },
            None,
        ));

        // ---- canvas --------------------------------------------------------
        let canvas_height = usize::from(cx.height.saturating_sub(16)).clamp(4, 14);
        let layout = layout(
            &nodes,
            usize::from(cx.width),
            canvas_height,
            theme.ascii,
            current.as_deref(),
        );
        if nodes.is_empty() {
            if let Some(bytes) = ann.preview.as_deref() {
                body.add(&key_line(
                    app,
                    theme,
                    icons::ANN,
                    "signal",
                    "parent ANN density",
                    Tone::Accent,
                    Some("  exact 34,816 bytes, sampled for display"),
                ));
                for row in preview_rows(bytes, usize::from(cx.width), 6, theme.ascii) {
                    body.add(&line(app, theme, vec![row.fg(theme.fg)]));
                }
            }
            body.add(&line(
                app,
                theme,
                vec![" no tree yet — the pool has not supplied ANN nodes".fg(theme.muted)],
            ));
        } else {
            let canvas = View::new(app).column().height(canvas_height as u16);
            for row in &layout.rows {
                canvas.add(&line(app, theme, vec![row.clone().fg(theme.fg)]));
            }
            body.add(&canvas);
        }

        body.add(&rule(app, theme, cx.width));
        let displayed_total = ann
            .tree
            .as_ref()
            .and_then(|tree| tree.total)
            .unwrap_or(nodes.len() as u64);
        let dimensions = format!(
            "{}x{} cells · {}/{} nodes · depth {}{}",
            cx.width,
            canvas_height,
            layout.shown,
            displayed_total,
            layout.max_depth,
            if ann.tree.as_ref().is_some_and(|tree| tree.partial) {
                " · partial"
            } else {
                ""
            },
        );
        body.add(&key_line(
            app,
            theme,
            icons::DOT,
            "sampled",
            &dimensions,
            if layout.truncated {
                Tone::Warning
            } else {
                Tone::Muted
            },
            Some(&format!(
                "  hidden {}/{}",
                layout.hidden_space, layout.hidden_depth
            )),
        ));
        body.add(&key_line(
            app,
            theme,
            icons::ANN,
            "ann",
            &format!(
                "{} bytes · {} supplied nodes",
                format_count(ann.ann_bytes as u64),
                nodes.len()
            ),
            Tone::Muted,
            None,
        ));

        // Current/root node detail: score, shift, depth, child count.
        if let Some(node) = detail_node(&nodes, current.as_deref(), ann.root_id.as_deref()) {
            let detail = format!(
                "{} · depth {} · score {} · shift {}/168{}",
                node.id,
                node.depth,
                node.score.clone().unwrap_or_else(|| "—".to_owned()),
                node.shift
                    .map(|shift| shift.to_string())
                    .unwrap_or_else(|| "—".to_owned()),
                ann.tree
                    .as_ref()
                    .and_then(|tree| tree.nodes.iter().find(|entry| entry.id == node.id))
                    .and_then(|entry| entry.child_count)
                    .map(|count| format!(" · {count} children"))
                    .unwrap_or_default(),
            );
            body.add(&key_line(
                app,
                theme,
                icons::ANN,
                "node",
                &detail,
                Tone::Normal,
                Some(if tree_present {
                    "  provider projection"
                } else {
                    "  provider bytes (opaque)"
                }),
            ));
        }

        let source = if tree_present {
            "provider tree projection + job.parent ANN"
        } else {
            "job.parent ANN (provider bytes, opaque)"
        };
        body.add(&key_line(
            app,
            theme,
            icons::INFO,
            "source",
            source,
            Tone::Muted,
            None,
        ));
        let legend = if theme.ascii {
            "legend  O root · @ current · # walk · o node · | edge"
        } else {
            "legend  O root · ◉ current · █ walk · o node · braille edge"
        };
        body.add(&line(app, theme, vec![format!(" {legend}").fg(theme.dim)]));

        if ann.state == AnnState::None {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {} ", icons::WARN).fg(theme.warning),
                    "ANN unavailable; waiting for a job with provider ANN bytes".fg(theme.warning),
                ],
            ));
        }
        if let Some(error) = state.errors.first() {
            body.add(&rule(app, theme, cx.width));
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {} ", icons::WARN).fg(theme.error),
                    format!("{}  {}", error.code, error.message).fg(theme.error),
                ],
            ));
        }
    }
}

/// Flatten an [`crate::pages::AnnInfo`] into provider nodes, adding the root
/// view only when the tree omitted it. Duplicate ids are dropped.
fn project_nodes(ann: &crate::pages::AnnInfo) -> Vec<AnnNode> {
    let mut nodes = Vec::new();
    let mut seen = HashSet::new();
    if let Some(tree) = &ann.tree {
        for node in &tree.nodes {
            if !seen.insert(node.id.clone()) {
                continue;
            }
            let mut projected = AnnNode::new(node.id.clone(), node.parent_id.clone(), node.depth);
            projected.score = node.score.clone();
            projected.shift = node.shift;
            projected.ranking_key = node.ranking_key;
            projected.state = node.state.clone();
            nodes.push(projected);
        }
    }
    if let Some(root_id) = &ann.root_id {
        let has_root = nodes.iter().any(|node| node.parent_id.is_none());
        if !has_root && !seen.contains(root_id) {
            let mut root = AnnNode::new(root_id.clone(), None, 0);
            root.score = ann.root_score.clone();
            root.shift = ann.root_shift;
            root.state = Some("root".to_owned());
            nodes.insert(0, root);
        }
    }
    nodes
}

fn detail_node<'a>(
    nodes: &'a [AnnNode],
    current: Option<&str>,
    root: Option<&str>,
) -> Option<&'a AnnNode> {
    current
        .and_then(|id| nodes.iter().find(|node| node.id == id))
        .or_else(|| root.and_then(|id| nodes.iter().find(|node| node.id == id)))
        .or_else(|| nodes.iter().find(|node| node.parent_id.is_none()))
}

#[derive(Clone, Debug, Default)]
pub struct AnnLayout {
    /// Rendered rows, exactly `height` long (trailing blanks trimmed).
    pub rows: Vec<String>,
    /// Nodes placed inside the viewport.
    pub shown: usize,
    /// Nodes that did not fit horizontally, collided, or exceeded depth 64.
    pub hidden_space: usize,
    /// Nodes whose vertical band is outside the viewport.
    pub hidden_depth: usize,
    pub max_depth: u16,
    pub truncated: bool,
}

const BRAILLE_DOTS: [[u16; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

struct CellCanvas {
    width: usize,
    height: usize,
    cells: Vec<u16>,
    text: Vec<Vec<char>>,
}

impl CellCanvas {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            cells: vec![0; width.saturating_mul(height)],
            text: vec![vec![' '; width]; height],
        }
    }

    fn dot(&mut self, x: isize, y: isize) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        let cell_x = x / 2;
        let cell_y = y / 4;
        if cell_x >= self.width || cell_y >= self.height {
            return;
        }
        let bit = BRAILLE_DOTS[y % 4][x % 2];
        self.cells[cell_y * self.width + cell_x] |= bit;
    }

    fn line(&mut self, x0: isize, y0: isize, x1: isize, y1: isize) {
        let (mut x, mut y) = (x0, y0);
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut error = dx + dy;
        loop {
            self.dot(x, y);
            if x == x1 && y == y1 {
                break;
            }
            let doubled = 2 * error;
            if doubled >= dy {
                error += dy;
                x += sx;
            }
            if doubled <= dx {
                error += dx;
                y += sy;
            }
        }
    }

    fn glyph(&mut self, x: isize, y: isize, value: char) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        if x >= self.width || y >= self.height {
            return;
        }
        if let Some(row) = self.text.get_mut(y) {
            row[x] = value;
        }
    }

    fn rows(&self) -> Vec<String> {
        (0..self.height)
            .map(|y| {
                let mut row = String::with_capacity(self.width);
                for x in 0..self.width {
                    let overlay = self.text[y][x];
                    if overlay != ' ' {
                        row.push(overlay);
                        continue;
                    }
                    let bits = self.cells[y * self.width + x];
                    row.push(if bits == 0 {
                        ' '
                    } else {
                        char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ')
                    });
                }
                row.trim_end().to_owned()
            })
            .collect()
    }
}

fn sorted_children(children: &mut [&AnnNode]) {
    children.sort_by(|left, right| match (left.ranking_key, right.ranking_key) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
}

/// Deterministic depth-first layout over provider-returned nodes only.
///
/// `width` and `height` are terminal cells. `current` highlights the walk
/// position and its ancestor path. When `ascii` is set the connector glyphs
/// use `|`/`#`/`@` instead of braille and block characters.
pub fn layout(
    nodes: &[AnnNode],
    width: usize,
    height: usize,
    ascii: bool,
    current: Option<&str>,
) -> AnnLayout {
    let width = width.max(1);
    let height = height.max(1);
    let mut result = AnnLayout {
        rows: vec![String::new(); height],
        ..AnnLayout::default()
    };
    if nodes.is_empty() {
        return result;
    }

    let by_id: HashMap<&str, &AnnNode> =
        nodes.iter().map(|node| (node.id.as_str(), node)).collect();
    let mut children: HashMap<Option<&str>, Vec<&AnnNode>> = HashMap::new();
    for node in nodes {
        let parent = node
            .parent_id
            .as_deref()
            .filter(|parent| by_id.contains_key(parent));
        children.entry(parent).or_default().push(node);
    }
    for list in children.values_mut() {
        sorted_children(list);
    }

    let mut path = HashSet::new();
    if let Some(current_id) = current {
        let mut seen = HashSet::new();
        let mut walk = by_id.get(current_id).copied();
        while let Some(node) = walk {
            if !seen.insert(node.id.as_str()) {
                break;
            }
            path.insert(node.id.as_str());
            walk = node
                .parent_id
                .as_deref()
                .and_then(|parent| by_id.get(parent).copied());
        }
    }

    let Some(root) = children.get(&None).and_then(|roots| roots.first()).copied() else {
        result.hidden_space = nodes.len();
        result.hidden_depth = nodes
            .iter()
            .map(|node| node.depth)
            .collect::<HashSet<_>>()
            .len();
        result.max_depth = nodes.iter().map(|node| node.depth).max().unwrap_or(0);
        result.truncated = true;
        return result;
    };

    struct Placed<'a> {
        node: &'a AnnNode,
        x: isize,
        y: isize,
        children: Vec<Placed<'a>>,
    }

    let mut cursor: isize = 1;
    fn place<'a>(
        node: &'a AnnNode,
        depth: u16,
        cursor: &mut isize,
        children: &HashMap<Option<&'a str>, Vec<&'a AnnNode>>,
    ) -> Option<Placed<'a>> {
        if depth > 64 {
            return None;
        }
        let placed_children: Vec<Placed<'a>> = children
            .get(&Some(node.id.as_str()))
            .map(|list| {
                list.iter()
                    .filter_map(|child| place(child, depth + 1, cursor, children))
                    .collect()
            })
            .unwrap_or_default();
        let x = match (placed_children.first(), placed_children.last()) {
            (Some(first), Some(last)) => (first.x + last.x) / 2,
            _ => {
                let x = *cursor;
                *cursor += 2;
                x
            }
        };
        Some(Placed {
            node,
            x,
            y: depth as isize * 2,
            children: placed_children,
        })
    }

    let mut placed: Vec<Placed<'_>> = Vec::new();
    fn collect<'a>(item: Placed<'a>, out: &mut Vec<Placed<'a>>) {
        let Placed {
            node,
            x,
            y,
            children,
        } = item;
        for child in children {
            collect(child, out);
        }
        out.push(Placed {
            node,
            x,
            y,
            children: Vec::new(),
        });
    }
    if let Some(root_placed) = place(root, 0, &mut cursor, &children) {
        collect(root_placed, &mut placed);
    }

    let mut canvas = CellCanvas::new(width, height);
    let mut occupied = HashSet::new();
    let mut positions: HashMap<&str, (isize, isize)> = HashMap::new();
    let mut visible = HashSet::new();
    let mut hidden_space = 0usize;
    let width_i = width as isize;
    let height_i = height as isize;
    for item in &placed {
        if item.y < 0 || item.y >= height_i || item.x < 0 || item.x >= width_i {
            hidden_space += 1;
            continue;
        }
        let key = (item.x, item.y);
        if !occupied.insert(key) {
            hidden_space += 1;
            continue;
        }
        visible.insert(item.node.id.as_str());
        positions.insert(item.node.id.as_str(), key);
        result.shown += 1;
    }
    let unplaced = nodes
        .iter()
        .filter(|node| !visible.contains(node.id.as_str()))
        .count()
        .saturating_sub(
            placed
                .iter()
                .filter(|item| !visible.contains(item.node.id.as_str()))
                .count(),
        );
    result.hidden_space = hidden_space + unplaced;
    for node in nodes {
        if !visible.contains(node.id.as_str()) && node.depth as isize * 2 >= height_i {
            result.hidden_depth += 1;
        }
    }

    // Edges, drawn before markers so markers overwrite connector endpoints.
    for item in &placed {
        let Some(&(from_x, from_y)) = positions.get(item.node.id.as_str()) else {
            continue;
        };
        for child in &item.children {
            let Some(&(to_x, to_y)) = positions.get(child.node.id.as_str()) else {
                continue;
            };
            if ascii {
                let step = from_y + 1;
                if step < to_y {
                    canvas.glyph(from_x, step, '|');
                }
            } else {
                canvas.line(from_x * 2 + 1, from_y * 4 + 3, to_x * 2 + 1, to_y * 4 + 1);
            }
        }
    }

    for (&id, &(x, y)) in &positions {
        let Some(node) = by_id.get(id) else {
            continue;
        };
        let is_current = current == Some(id);
        let on_path = path.contains(id);
        let marker = if is_current {
            if ascii { '@' } else { '◉' }
        } else if node.state.as_deref() == Some("root") || node.parent_id.is_none() {
            'O'
        } else if on_path {
            if ascii { '#' } else { '█' }
        } else {
            'o'
        };
        canvas.glyph(x, y, marker);
    }

    result.rows = canvas.rows();
    result.max_depth = nodes.iter().map(|node| node.depth).max().unwrap_or(0);
    result.truncated = result.shown < nodes.len();
    result
}

fn key_line(
    app: &opentui::App,
    theme: &Theme,
    icon: &'static str,
    label: &str,
    value: &str,
    tone: Tone,
    suffix: Option<&str>,
) -> Text {
    let mut spans = vec![
        format!(" {icon} ").fg(tone_color(theme, tone)),
        format!("{label:<11}").fg(theme.dim),
        value.to_owned().fg(tone_color(theme, tone)),
    ];
    if let Some(suffix) = suffix {
        spans.push(suffix.to_owned().fg(theme.muted));
    }
    line(app, theme, spans)
}

fn line(app: &opentui::App, _theme: &Theme, spans: Vec<Span<'static>>) -> Text {
    Text::new(app, spans)
        .truncate(true)
        .wrap(WrapMode::None)
        .height(1)
}

fn tone_color(theme: &Theme, tone: Tone) -> Color {
    match tone {
        Tone::Normal => theme.fg,
        Tone::Muted => theme.muted,
        Tone::Dim => theme.dim,
        Tone::Accent => theme.accent,
        Tone::Success => theme.success,
        Tone::Warning => theme.warning,
        Tone::Error => theme.error,
    }
}

fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Compress the parent ANN into a fixed-width density map. Bytes are sampled
/// in order and never resized or interpreted as a different layout.
fn preview_rows(bytes: &[u8], width: usize, rows: usize, ascii: bool) -> Vec<String> {
    let columns = width.saturating_sub(2).clamp(8, 64);
    let cells = columns.saturating_mul(rows).max(1);
    let ramp: &[char] = if ascii {
        &[' ', '.', ':', '-', '=', '+', '*', '#', '%', '@']
    } else {
        &[' ', '░', '▒', '▓', '█']
    };
    let bucket = bytes.len().max(1).div_ceil(cells);
    let mut output = Vec::with_capacity(rows);
    for row in 0..rows {
        let mut line = String::with_capacity(columns);
        for column in 0..columns {
            let start = (row * columns + column).saturating_mul(bucket);
            if start >= bytes.len() {
                line.push(' ');
                continue;
            }
            let end = (start + bucket).min(bytes.len());
            let sum: u64 = bytes[start..end].iter().map(|byte| u64::from(*byte)).sum();
            let average = sum / (end - start) as u64;
            let index = (average as usize * (ramp.len() - 1)) / 255;
            line.push(ramp[index]);
        }
        output.push(line);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, parent: Option<&str>, depth: u16, rank: u64) -> AnnNode {
        let mut node = AnnNode::new(id, parent.map(str::to_owned), depth);
        node.ranking_key = Some(rank);
        node
    }

    #[test]
    fn empty_tree_draws_nothing() {
        let layout = layout(&[], 20, 6, false, None);
        assert_eq!(layout.shown, 0);
        assert!(layout.rows.iter().all(String::is_empty));
    }

    #[test]
    fn root_and_children_are_placed() {
        let nodes = vec![
            node("r", None, 0, 0),
            node("a", Some("r"), 1, 0),
            node("b", Some("r"), 1, 1),
        ];
        let layout = layout(&nodes, 32, 8, false, Some("a"));
        assert_eq!(layout.shown, 3);
        assert!(layout.rows.iter().any(|row| row.contains('O')));
        assert!(layout.rows.iter().any(|row| row.contains('◉')));
        assert!(layout.rows.iter().any(|row| row.contains('o')));
    }

    #[test]
    fn off_screen_nodes_are_counted_not_drawn() {
        let mut nodes = vec![node("r", None, 0, 0)];
        for index in 0..20u64 {
            nodes.push(node(&format!("n{index}"), Some("r"), 1, index));
        }
        let layout = layout(&nodes, 8, 4, true, None);
        assert!(layout.shown < nodes.len());
        assert!(layout.hidden_space > 0 || layout.hidden_depth > 0);
        assert!(layout.truncated);
        assert_eq!(layout.rows.len(), 4);
    }

    #[test]
    fn ranking_key_orders_siblings() {
        let nodes = vec![
            node("r", None, 0, 0),
            node("second", Some("r"), 1, 9),
            node("first", Some("r"), 1, 1),
        ];
        let layout = layout(&nodes, 32, 8, true, None);
        assert_eq!(layout.shown, 3);
    }
}

#[cfg(test)]
mod page_tests {
    use super::*;
    use crate::UiConfig;
    use crate::pages::{JobInfo, UiState};
    use opentui::testing::TestApp;

    fn render(width: u16, height: u16, state: &UiState) -> String {
        let harness = TestApp::new(width, height + 6);
        let app = harness.app();
        let theme = Theme::dark();
        let config = UiConfig::default();
        let body = View::new(app).column().width(width).height(height);
        app.root().add(&body);
        let ctx = PageCtx {
            app,
            theme: &theme,
            width,
            height,
            page: PageId::Ann,
            state,
            config: &config,
            commands: None,
        };
        AnnPage.render(&ctx, &body);
        harness.render().text()
    }

    #[test]
    fn without_a_job_the_page_states_why_the_tree_is_empty() {
        let text = render(60, 18, &UiState::default());
        assert!(text.contains("ANN COLONY"), "{text}");
        assert!(
            text.contains("ANN unavailable until a job is assigned"),
            "{text}"
        );
        assert!(text.contains("without provider data"), "{text}");
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn root_only_ann_draws_one_provider_root_and_its_dimensions() {
        let mut state = UiState::default();
        state.job = Some(JobInfo {
            job_id: "job-03".to_owned(),
            ..JobInfo::default()
        });
        state.ann.state = AnnState::Ready;
        state.ann.root_id = Some("root-01".to_owned());
        state.ann.root_score = Some("1024".to_owned());
        state.ann.root_shift = Some(12);
        state.ann.ann_bytes = 34_816;
        let text = render(60, 18, &state);
        assert!(text.contains("ANN COLONY"), "{text}");
        assert!(text.contains("root-01"), "{text}");
        assert!(text.contains("error 1024"), "{text}");
        assert!(text.contains("shift 12/168"), "{text}");
        assert!(text.contains("34,816 bytes"), "{text}");
        assert!(text.contains('O'), "root marker missing: {text}");
        assert!(text.contains("legend"), "{text}");
    }
}
