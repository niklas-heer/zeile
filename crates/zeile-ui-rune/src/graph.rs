//! The knowledge graph: a deterministic force-directed layout of a plugin's
//! [`GraphNode`]s and [`GraphEdge`]s, drawn natively with curved vector edges under
//! clickable node elements.
//!
//! The layout is pure (no Rune types) so it is unit-tested directly: the same nodes, edges,
//! and size always give the same positions, and every node keeps its label inside the box.
//! The layout never depends on which note is active, and [`UiState`] caches it per canvas,
//! so clicking a node only moves the highlight, never the graph.

use std::collections::{BTreeSet, HashMap};
use std::hash::{Hash, Hasher};

use rune::tok::TextStyle;
use rune::{
    Color, Cursor, Drag, El, Phase, Tx, WheelEvent, canvas, col, el, row, shape::Shape, text,
};
use zeile_protocol::{Action, GraphEdge, GraphNode, UiDocument};

use crate::host::UiCommand;
use crate::icons;
use crate::motion;
use crate::state::{GraphView, UiState};
use crate::theme::Theme;

/// The plugin whose panel carries the graph.
pub(crate) const GRAPH_PLUGIN: &str = "vault_graph";

/// Force-directed iterations; enough to settle the few hundred nodes a panel may carry.
const ITERATIONS: usize = 80;
/// Smallest and largest node radius in points (10 to 22 points across).
const MIN_RADIUS: f32 = 5.0;
const MAX_RADIUS: f32 = 11.0;
/// Degree at which a node reaches [`MAX_RADIUS`].
const DEGREE_CAP: i64 = 10;
/// Widest label pill in points.
const MAX_LABEL_W: f32 = 150.0;
/// Space kept around the graph so labels never clip: half a label to the sides, the label
/// below each node, and a little room above.
const PAD_X: f32 = MAX_LABEL_W / 2.0 + 6.0;
const PAD_TOP: f32 = 22.0;
const PAD_BOTTOM: f32 = 36.0;
/// Golden angle in radians, for the deterministic seed spiral.
const GOLDEN_ANGLE: f32 = 2.399_963;
/// Height of the graph pane header, matching the generic pane header beside it.
pub(crate) const GRAPH_HEADER_H: f32 = 32.0;
/// Height of a label pill, and the gap between a node and its label.
const LABEL_H: f32 = 20.0;
const LABEL_GAP: f32 = 4.0;
/// Passes of the label repulsion that runs after the force layout.
const LABEL_PASSES: usize = 12;
/// Above this many nodes, low-degree labels are hidden to keep the graph legible.
const LABEL_CROWD: usize = 30;
/// Canvas sizes are bucketed to this many points, so a tiny resize reuses the layout.
const SIZE_QUANTUM: f32 = 16.0;

/// Positions and radii of laid-out nodes, index-aligned with the input nodes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GraphLayout {
    pub pos: Vec<[f32; 2]>,
    pub radius: Vec<f32>,
    /// Deduplicated, in-range edges as node index pairs with their `broken` flag.
    pub edges: Vec<(usize, usize, bool)>,
}

/// The radius of a node of `degree` links; plugin data is clamped first.
pub(crate) fn node_radius(degree: i64) -> f32 {
    let d = degree.clamp(0, DEGREE_CAP) as f32 / DEGREE_CAP as f32;
    MIN_RADIUS + (MAX_RADIUS - MIN_RADIUS) * d.sqrt()
}

/// Whether `node` shows its label in a graph of `count` nodes: crowded graphs hide the
/// labels of leaf notes, except the active one.
pub(crate) fn shows_label(node: &GraphNode, count: usize) -> bool {
    count <= LABEL_CROWD || node.active || node.degree > 1
}

/// The label text drawn for `node`, shortened in the compact sidebar card.
fn display_label(node: &GraphNode, compact: bool) -> String {
    if compact && node.label.chars().count() > 16 {
        format!("{}…", node.label.chars().take(15).collect::<String>())
    } else {
        node.label.clone()
    }
}

/// The node pinned to the center: the active note in the compact local graph (which is
/// built around it), otherwise the best-connected note, so the layout of the full graph
/// does not depend on which note is active.
fn pinned_node(nodes: &[GraphNode], compact: bool) -> usize {
    if compact && let Some(i) = nodes.iter().position(|n| n.active) {
        return i;
    }
    nodes
        .iter()
        .enumerate()
        .max_by(|(ia, a), (ib, b)| {
            a.degree
                .cmp(&b.degree)
                .then_with(|| b.id.cmp(&a.id))
                .then_with(|| ib.cmp(ia))
        })
        .map_or(0, |(i, _)| i)
}

/// The approximate width of a node's label pill.
pub(crate) fn label_width(label: &str, todo_open: i64) -> f32 {
    let chars = label.chars().count().min(24) as f32;
    let todo = if todo_open > 0 { 22.0 } else { 0.0 };
    (chars * 7.1 + 20.0 + todo).clamp(32.0, MAX_LABEL_W)
}

/// Lays out `nodes` and `edges` in a `width` × `height` box. One node (see [`pinned_node`])
/// is pinned to the center; the rest start on a golden-angle spiral in id order, then
/// settle under Fruchterman–Reingold forces with gentle gravity. A final pass nudges
/// overlapping labels apart. Every center stays at least a label's half-width from the
/// sides, so labels never clip.
pub(crate) fn layout_graph(
    nodes: &[GraphNode],
    edges: &[GraphEdge],
    width: f32,
    height: f32,
    compact: bool,
) -> GraphLayout {
    let n = nodes.len();
    let width = if width.is_finite() {
        width.max(80.0)
    } else {
        640.0
    };
    let height = if height.is_finite() {
        height.max(80.0)
    } else {
        480.0
    };
    let radius: Vec<f32> = nodes.iter().map(|n| node_radius(n.degree)).collect();
    let edge_list = layout_edges(nodes, edges);
    // The usable box for node centers.
    let pad_x = PAD_X.min(width / 3.0);
    let (x0, x1) = (pad_x, (width - pad_x).max(pad_x + 1.0));
    let (y0, y1) = (
        PAD_TOP.min(height / 4.0),
        (height - PAD_BOTTOM.min(height / 3.0)).max(PAD_TOP.min(height / 4.0) + 1.0),
    );
    let center = [(x0 + x1) / 2.0, (y0 + y1) / 2.0];
    if n == 0 {
        return GraphLayout {
            pos: Vec::new(),
            radius,
            edges: edge_list,
        };
    }
    let pinned = pinned_node(nodes, compact);
    // Seed: the pinned node at the center, the rest on a spiral in sorted-id order.
    let mut order: Vec<usize> = (0..n).filter(|&i| i != pinned).collect();
    order.sort_by(|&a, &b| nodes[a].id.cmp(&nodes[b].id).then(a.cmp(&b)));
    let mut pos = vec![center; n];
    let span = ((x1 - x0).min(y1 - y0) / 2.0).max(1.0);
    let ring = span / ((n as f32).sqrt() + 0.5);
    for (k, &i) in order.iter().enumerate() {
        let r = ring * ((k + 1) as f32).sqrt();
        let a = k as f32 * GOLDEN_ANGLE;
        pos[i] = [center[0] + r * a.cos(), center[1] + r * a.sin()];
    }
    let area = (x1 - x0) * (y1 - y0);
    let k = (area / n as f32).sqrt() * 0.62;
    let mut temp = (x1 - x0).max(y1 - y0) / 8.0;
    let cool = temp / (ITERATIONS as f32 + 1.0);
    let mut disp = vec![[0.0_f32; 2]; n];
    for _ in 0..ITERATIONS {
        disp.fill([0.0, 0.0]);
        for i in 0..n {
            for j in (i + 1)..n {
                let mut dx = pos[i][0] - pos[j][0];
                let mut dy = pos[i][1] - pos[j][1];
                if dx.abs() + dy.abs() < 0.01 {
                    // Coincident nodes: a fixed nudge keeps the run deterministic.
                    dx = 0.5 + (i % 7) as f32 * 0.1;
                    dy = 0.3 + (j % 5) as f32 * 0.1;
                }
                let d2 = (dx * dx + dy * dy).max(0.01);
                let f = k * k / d2;
                disp[i][0] += dx * f;
                disp[i][1] += dy * f;
                disp[j][0] -= dx * f;
                disp[j][1] -= dy * f;
            }
        }
        for &(a, b, _) in &edge_list {
            let dx = pos[a][0] - pos[b][0];
            let dy = pos[a][1] - pos[b][1];
            let d = (dx * dx + dy * dy).sqrt().max(0.01);
            let f = d / k;
            disp[a][0] -= dx * f;
            disp[a][1] -= dy * f;
            disp[b][0] += dx * f;
            disp[b][1] += dy * f;
        }
        for i in 0..n {
            if i == pinned {
                continue;
            }
            // Gentle gravity keeps loose components on screen.
            disp[i][0] += (center[0] - pos[i][0]) * 0.06;
            disp[i][1] += (center[1] - pos[i][1]) * 0.06;
            let len = (disp[i][0].powi(2) + disp[i][1].powi(2)).sqrt();
            if len > 0.0 && len.is_finite() {
                let step = len.min(temp);
                pos[i][0] += disp[i][0] / len * step;
                pos[i][1] += disp[i][1] / len * step;
            }
            pos[i][0] = pos[i][0].clamp(x0, x1);
            pos[i][1] = pos[i][1].clamp(y0, y1);
        }
        temp = (temp - cool).max(0.5);
    }
    // Stretch the settled layout to use the box, keeping the pinned node in place.
    let reach_x = pos
        .iter()
        .map(|p| (p[0] - center[0]).abs())
        .fold(0.0_f32, f32::max);
    let reach_y = pos
        .iter()
        .map(|p| (p[1] - center[1]).abs())
        .fold(0.0_f32, f32::max);
    let sx = if reach_x > 1.0 {
        ((x1 - x0) / 2.0 / reach_x).min(2.5)
    } else {
        1.0
    };
    let sy = if reach_y > 1.0 {
        ((y1 - y0) / 2.0 / reach_y).min(2.5)
    } else {
        1.0
    };
    for p in &mut pos {
        p[0] = (center[0] + (p[0] - center[0]) * sx).clamp(x0, x1);
        p[1] = (center[1] + (p[1] - center[1]) * sy).clamp(y0, y1);
        if !p[0].is_finite() || !p[1].is_finite() {
            *p = center;
        }
    }
    let widths: Vec<Option<f32>> = nodes
        .iter()
        .map(|node| {
            shows_label(node, n).then(|| label_width(&display_label(node, compact), node.todo_open))
        })
        .collect();
    separate_labels(&mut pos, &radius, &widths, pinned, [x0, x1, y0, y1]);
    GraphLayout {
        pos,
        radius,
        edges: edge_list,
    }
}

/// The box a node and its label pill cover: `[left, right, top, bottom]`.
fn node_box(at: [f32; 2], r: f32, label_w: Option<f32>) -> [f32; 4] {
    let half = label_w.unwrap_or(0.0).max(2.0 * r) / 2.0;
    let bottom = match label_w {
        Some(_) => at[1] + r + LABEL_GAP + LABEL_H,
        None => at[1] + r,
    };
    [at[0] - half, at[0] + half, at[1] - r, bottom]
}

/// Gently pushes apart nodes whose label boxes overlap, along the axis that needs the
/// smaller move, for [`LABEL_PASSES`] passes; the pinned node stays put and every center
/// stays inside `bounds` (`[x0, x1, y0, y1]`).
fn separate_labels(
    pos: &mut [[f32; 2]],
    radius: &[f32],
    widths: &[Option<f32>],
    pinned: usize,
    bounds: [f32; 4],
) {
    const MARGIN: f32 = 4.0;
    let n = pos.len();
    for _ in 0..LABEL_PASSES {
        let mut moved = false;
        for i in 0..n {
            for j in (i + 1)..n {
                let a = node_box(pos[i], radius[i], widths[i]);
                let b = node_box(pos[j], radius[j], widths[j]);
                let ox = a[1].min(b[1]) - a[0].max(b[0]) + MARGIN;
                let oy = a[3].min(b[3]) - a[2].max(b[2]) + MARGIN;
                if ox <= 0.0 || oy <= 0.0 {
                    continue;
                }
                // Vertical moves are cheaper for wide pills; prefer them unless much larger.
                let (axis, amount) = if oy <= ox * 1.5 { (1, oy) } else { (0, ox) };
                let mut dir = (pos[j][axis] - pos[i][axis]).signum();
                if dir == 0.0 {
                    dir = 1.0;
                }
                let (si, sj) = match (i == pinned, j == pinned) {
                    (true, _) => (0.0, 1.0),
                    (_, true) => (1.0, 0.0),
                    _ => (0.5, 0.5),
                };
                pos[i][axis] -= dir * amount * si;
                pos[j][axis] += dir * amount * sj;
                moved = true;
            }
        }
        for p in pos.iter_mut() {
            p[0] = p[0].clamp(bounds[0], bounds[1]);
            p[1] = p[1].clamp(bounds[2], bounds[3]);
        }
        if !moved {
            break;
        }
    }
}

/// The cache key of a layout: everything [`layout_graph`] reads except which node is
/// active (unless `compact`, where the active note is the pinned center), with the size
/// bucketed to [`SIZE_QUANTUM`].
fn layout_key(nodes: &[GraphNode], edges: &[GraphEdge], size: [f32; 2], compact: bool) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let mut ids: Vec<(&str, &str, i64, i64, bool)> = nodes
        .iter()
        .map(|n| {
            (
                n.id.as_str(),
                n.label.as_str(),
                n.degree,
                n.todo_open,
                n.broken,
            )
        })
        .collect();
    ids.sort_unstable();
    ids.hash(&mut h);
    let mut links: Vec<(&str, &str, bool)> = edges
        .iter()
        .map(|e| (e.from.as_str(), e.to.as_str(), e.broken))
        .collect();
    links.sort_unstable();
    links.hash(&mut h);
    (size[0].to_bits(), size[1].to_bits(), compact).hash(&mut h);
    if compact {
        nodes.iter().find(|n| n.active).map(|n| &n.id).hash(&mut h);
    }
    h.finish()
}

/// `size` bucketed down to [`SIZE_QUANTUM`] points.
fn quantize(size: f32) -> f32 {
    if size.is_finite() {
        (size / SIZE_QUANTUM).floor().max(1.0) * SIZE_QUANTUM
    } else {
        size
    }
}

/// The layout for canvas `slot`, reused from the last frame while its inputs (and bucketed
/// size) are unchanged. Positions are cached by node id, so a reordered or re-highlighted
/// node list keeps every node where it was.
fn cached_layout(
    s: &UiState,
    slot: &str,
    nodes: &[GraphNode],
    edges: &[GraphEdge],
    width: f32,
    height: f32,
    compact: bool,
) -> GraphLayout {
    let size = [quantize(width), quantize(height)];
    let key = layout_key(nodes, edges, size, compact);
    let positions = s.graph_positions(slot, key, || {
        let layout = layout_graph(nodes, edges, size[0], size[1], compact);
        nodes
            .iter()
            .zip(layout.pos)
            .map(|(n, p)| (n.id.clone(), p))
            .collect()
    });
    GraphLayout {
        pos: nodes
            .iter()
            .map(|n| {
                positions
                    .get(&n.id)
                    .copied()
                    .unwrap_or([size[0] / 2.0, size[1] / 2.0])
            })
            .collect(),
        radius: nodes.iter().map(|n| node_radius(n.degree)).collect(),
        edges: layout_edges(nodes, edges),
    }
}

/// Deduplicated, in-range edges as node index pairs with their `broken` flag.
fn layout_edges(nodes: &[GraphNode], edges: &[GraphEdge]) -> Vec<(usize, usize, bool)> {
    let index: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let mut pairs: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut out = Vec::new();
    for e in edges {
        let (Some(&a), Some(&b)) = (index.get(e.from.as_str()), index.get(e.to.as_str())) else {
            continue;
        };
        if a != b && pairs.insert((a.min(b), a.max(b))) {
            out.push((a, b, e.broken));
        }
    }
    out
}

/// Points along the quadratic Bézier from `a` to `b` bowed sideways by `bend` of its length.
fn curve(a: [f32; 2], b: [f32; 2], bend: f32, steps: usize) -> Vec<[f32; 2]> {
    let mid = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let c = [mid[0] - dy * bend, mid[1] + dx * bend];
    (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let u = 1.0 - t;
            [
                u * u * a[0] + 2.0 * u * t * c[0] + t * t * b[0],
                u * u * a[1] + 2.0 * u * t * c[1] + t * t * b[1],
            ]
        })
        .collect()
}

/// `points` trimmed by `start` and `end` points of arc length, so edges stop at node rims.
fn trim(points: &[[f32; 2]], start: f32, end: f32) -> Vec<[f32; 2]> {
    let len = |a: [f32; 2], b: [f32; 2]| ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
    let total: f32 = points.windows(2).map(|w| len(w[0], w[1])).sum();
    if total <= start + end + 2.0 {
        return Vec::new();
    }
    let (from, to) = (start, total - end);
    let mut out = Vec::with_capacity(points.len());
    let mut walked = 0.0;
    for w in points.windows(2) {
        let seg = len(w[0], w[1]);
        let (s, e) = (walked, walked + seg);
        walked = e;
        if e < from || s > to || seg <= 0.0 {
            continue;
        }
        let at = |d: f32| {
            let t = ((d - s) / seg).clamp(0.0, 1.0);
            [
                w[0][0] + (w[1][0] - w[0][0]) * t,
                w[0][1] + (w[1][1] - w[0][1]) * t,
            ]
        };
        if out.is_empty() {
            out.push(at(from.max(s)));
        }
        out.push(at(to.min(e)));
    }
    out
}

/// Splits a polyline into dashes of `on` points separated by `off` points.
fn dashes(points: &[[f32; 2]], on: f32, off: f32) -> Vec<Vec<[f32; 2]>> {
    let mut out = Vec::new();
    let mut cur: Vec<[f32; 2]> = Vec::new();
    let mut drawing = true;
    let mut left = on;
    for w in points.windows(2) {
        let (mut a, b) = (w[0], w[1]);
        let mut seg = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        while seg > 0.0 {
            let step = seg.min(left);
            let t = step / seg;
            let p = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
            if drawing {
                if cur.is_empty() {
                    cur.push(a);
                }
                cur.push(p);
            }
            a = p;
            seg -= step;
            left -= step;
            if left <= 0.0 {
                if drawing && cur.len() >= 2 {
                    out.push(std::mem::take(&mut cur));
                }
                cur.clear();
                drawing = !drawing;
                left = if drawing { on } else { off };
            }
        }
    }
    if drawing && cur.len() >= 2 {
        out.push(cur);
    }
    out
}

/// The fill of a node: accent when active, red for broken targets, else a stable hue per
/// group (its first tag, `org`, or `markdown`).
pub(crate) fn group_color(t: &Theme, node: &GraphNode) -> Color {
    if node.broken {
        return t.error;
    }
    if node.active {
        return t.accent;
    }
    let hues = [
        t.function, t.keyword, t.string, t.info, t.number, t.type_, t.macro_,
    ];
    match node.group.as_str() {
        "org" => t.string,
        "markdown" | "" => t.function,
        g => {
            let h = g.bytes().fold(0x811c_9dc5_u32, |h, b| {
                (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
            });
            hues[h as usize % hues.len()]
        }
    }
}

/// The action a click on `node` dispatches: open the note (a broken target creates it).
pub(crate) fn open_action(node: &GraphNode) -> Action {
    let target = node.id.strip_prefix("broken:").unwrap_or(&node.id);
    Action::new(format!("vault:open:{target}"))
}

/// How a node reads while another node is hovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spot {
    /// Nothing is hovered.
    Normal,
    /// The hovered node or one of its neighbours.
    Lit,
    /// Outside the hovered neighbourhood.
    Dim,
}

/// The hovered node of canvas `slot` and its direct neighbours, as node indices.
fn spotlight(
    s: &UiState,
    slot: &str,
    nodes: &[GraphNode],
    layout: &GraphLayout,
) -> Option<(usize, BTreeSet<usize>)> {
    let (hover_slot, id) = s.graph_hover.as_ref()?;
    if hover_slot != slot {
        return None;
    }
    let h = nodes.iter().position(|n| &n.id == id)?;
    let mut lit: BTreeSet<usize> = BTreeSet::new();
    lit.insert(h);
    for &(a, b, _) in &layout.edges {
        if a == h {
            lit.insert(b);
        } else if b == h {
            lit.insert(a);
        }
    }
    Some((h, lit))
}

/// The layout as drawn under `view`: positions panned and zoomed, radii scaled gently so
/// zooming out never shrinks a node below a clickable size.
fn viewed(layout: &GraphLayout, view: GraphView) -> GraphLayout {
    let scale = view.zoom.sqrt().clamp(0.75, 1.5);
    GraphLayout {
        pos: layout.pos.iter().map(|&p| view.apply(p)).collect(),
        radius: layout.radius.iter().map(|r| r * scale).collect(),
        edges: layout.edges.clone(),
    }
}

fn edge_shape(
    t: &Theme,
    nodes: &[GraphNode],
    layout: &GraphLayout,
    spot: Option<&(usize, BTreeSet<usize>)>,
) -> Shape {
    let mut shape = Shape::new();
    let touches = |a: usize, b: usize| spot.is_some_and(|(h, _)| a == *h || b == *h);
    // Quiet edges first, then edges touching the active or hovered note on top.
    let mut ordered: Vec<&(usize, usize, bool)> = layout.edges.iter().collect();
    ordered.sort_by_key(|(a, b, broken)| {
        (
            touches(*a, *b),
            nodes[*a].active || nodes[*b].active,
            *broken,
        )
    });
    let lit_color = spot.map(|(h, _)| group_color(t, &nodes[*h]));
    for &&(a, b, broken) in &ordered {
        let (pa, pb) = (layout.pos[a], layout.pos[b]);
        let bend = if (a + b) % 2 == 0 { 0.14 } else { -0.14 };
        let points = trim(
            &curve(pa, pb, bend, 24),
            layout.radius[a] + 3.0,
            layout.radius[b] + 3.0,
        );
        if points.len() < 2 {
            continue;
        }
        let lit = touches(a, b);
        let dim = spot.is_some() && !lit;
        let hot = nodes[a].active || nodes[b].active;
        if broken || nodes[a].broken || nodes[b].broken {
            let alpha = if dim { 0.2 } else { 0.75 };
            for dash in dashes(&points, 5.0, 4.0) {
                shape = shape.stroke(dash, 1.4, t.error.alpha(alpha));
            }
        } else if lit {
            let c = lit_color.unwrap_or(t.accent);
            shape = shape.stroke(points, 2.2, c.alpha(0.9));
        } else if hot && !dim {
            shape = shape.stroke(points, 2.0, t.accent.alpha(0.8));
        } else {
            let alpha = match (dim, t.dark) {
                (true, _) => 0.12,
                (false, true) => 0.4,
                (false, false) => 0.45,
            };
            shape = shape.stroke(points, 1.2, t.muted.alpha(alpha));
        }
    }
    shape
}

#[allow(clippy::too_many_arguments)]
fn node_els(
    t: &Theme,
    slot: &str,
    key: &str,
    node: &GraphNode,
    at: [f32; 2],
    r: f32,
    compact: bool,
    show_label: bool,
    spot: Spot,
) -> Vec<El> {
    let fill = group_color(t, node);
    let action = open_action(node);
    let press = move |s: &mut UiState| {
        s.host.command(UiCommand::PluginAction {
            plugin: GRAPH_PLUGIN.to_owned(),
            action: action.clone(),
        });
    };
    let hover_id = (slot.to_owned(), node.id.clone());
    let hover = move |s: &mut UiState, on: bool, _tx: &mut Tx| {
        if on {
            s.graph_hover = Some(hover_id.clone());
        } else if s.graph_hover.as_ref() == Some(&hover_id) {
            s.graph_hover = None;
        }
    };
    let dim = spot == Spot::Dim;
    let dot = if node.broken {
        el().size(2.0 * r, 2.0 * r)
            .radius(r)
            .fill(t.error.alpha(0.12))
            .border(1.5, t.error.alpha(0.8))
    } else if node.active {
        el().size(2.0 * r, 2.0 * r)
            .radius(r)
            .fill(fill)
            .border(2.0, t.bg)
    } else {
        el().size(2.0 * r, 2.0 * r)
            .radius(r)
            .fill(fill)
            .border(1.5, fill.alpha(0.55))
    };
    let mut out: Vec<El> = Vec::new();
    if node.active {
        // "You are here": the caret's amber, so the open note reads like the cursor.
        let ring = r + 6.0;
        out.push(
            el().key(format!("{key}-here"))
                .absolute(at[0] - ring, at[1] - ring)
                .size(2.0 * ring, 2.0 * ring)
                .radius(ring)
                .fill(t.caret.alpha(0.12))
                .border(2.0, t.caret.alpha(0.9))
                .shadow(0.0, 12.0, t.caret.alpha(if t.dark { 0.35 } else { 0.2 })),
        );
    } else if spot == Spot::Lit {
        let ring = r + 4.0;
        out.push(
            el().absolute(at[0] - ring, at[1] - ring)
                .size(2.0 * ring, 2.0 * ring)
                .radius(ring)
                .fill(fill.alpha(0.14)),
        );
    }
    out.push(motion::quick(
        dot.key(format!("{key}-dot"))
            .absolute(at[0] - r, at[1] - r)
            .opacity(if dim { 0.3 } else { 1.0 })
            .hover_fill(fill.alpha(0.85))
            .press_scale(0.9)
            .cursor(Cursor::Pointer)
            .label(display_label(node, false))
            .on_hover_change(hover)
            .on_press(press.clone()),
    ));
    if !(show_label || spot == Spot::Lit) {
        return out;
    }
    let label = display_label(node, compact);
    let lw = label_width(&label, node.todo_open);
    let todo = node.todo_open.clamp(0, 999);
    let color = if node.broken {
        t.error
    } else if node.active {
        t.heading
    } else if spot == Spot::Lit {
        t.text
    } else {
        t.muted
    };
    // A halo in the canvas colour keeps the label legible over the edges behind it.
    let mut label_row = row()
        .key(format!("{key}-label"))
        .absolute(at[0] - lw / 2.0, at[1] + r + LABEL_GAP)
        .w(lw)
        .h(LABEL_H)
        .gap(4.0)
        .center_y()
        .justify_center()
        .opacity(if dim { 0.35 } else { 1.0 })
        .on_press(press)
        .child(
            text(label)
                .font(TextStyle::new(
                    if compact { 10.0 } else { 11.0 },
                    if node.active { 700.0 } else { 560.0 },
                ))
                .color(color)
                .text_stroke(3.0, t.bg)
                .min_w(0.0)
                .truncate(),
        );
    if todo > 0 {
        label_row = label_row.child(
            el().px(4.0).radius(5.0).fill(t.warning.alpha(0.2)).child(
                text(todo.to_string())
                    .font(TextStyle::new(9.5, 750.0))
                    .color(t.warning)
                    .nowrap(),
            ),
        );
    }
    out.push(label_row);
    out
}

/// The graph drawn in a `width` × `height` box: curved edges on a canvas, clickable nodes
/// with haloed labels on top. `compact` shrinks labels for the sidebar card. The wheel
/// zooms around the pointer, a drag on the background pans, and hovering a node lights up
/// its neighbourhood.
pub(crate) fn graph_canvas(
    s: &UiState,
    t: &Theme,
    key: &str,
    nodes: &[GraphNode],
    edges: &[GraphEdge],
    [width, height]: [f32; 2],
    compact: bool,
) -> El {
    let fitted = cached_layout(s, key, nodes, edges, width, height, compact);
    let view = s.graph_view(key);
    let layout = viewed(&fitted, view);
    let spot = spotlight(s, key, nodes, &layout);
    let wheel_slot = key.to_owned();
    let drag_slot = key.to_owned();
    let mut root = el()
        .key(key.to_owned())
        .size(width, height)
        .clip_x()
        .clip_y()
        .on_wheel(move |s: &mut UiState, e: WheelEvent, tx: &mut Tx| {
            let zooming = e.mods.cmd || e.mods.ctrl || !(e.precise || e.touch);
            let v = s.graph_view_mut(&wheel_slot);
            if zooming {
                v.zoom_at((e.dy * 0.002).exp(), [e.x, e.y]);
            } else {
                v.pan = [v.pan[0] + e.dx, v.pan[1] + e.dy];
            }
            tx.live_only();
            true
        })
        .on_drag(move |s: &mut UiState, d: &mut Drag, _tx: &mut Tx| {
            let v = s.graph_view_mut(&drag_slot);
            match d.phase {
                Phase::Down => {
                    if d.clicks >= 2 {
                        *v = GraphView::default();
                    }
                    v.grab = v.pan;
                }
                _ if d.cancelled() => v.pan = v.grab,
                _ => v.pan = [v.grab[0] + d.dx, v.grab[1] + d.dy],
            }
        })
        .child(
            canvas(edge_shape(t, nodes, &layout, spot.as_ref()))
                .absolute(0.0, 0.0)
                .size(width, height),
        );
    for (i, node) in nodes.iter().enumerate() {
        let node_spot = match &spot {
            None => Spot::Normal,
            Some((_, lit)) if lit.contains(&i) => Spot::Lit,
            Some(_) => Spot::Dim,
        };
        root = root.children(node_els(
            t,
            key,
            &format!("{key}-n{i}"),
            node,
            layout.pos[i],
            layout.radius[i],
            compact,
            shows_label(node, nodes.len()),
            node_spot,
        ));
    }
    root
}

/// The drawn notes (broken targets excluded) and the distinct resolved links between them.
fn counts(doc: &UiDocument) -> (usize, usize) {
    let notes = doc.graph_nodes.iter().filter(|n| !n.broken).count();
    let ids: BTreeSet<&str> = doc
        .graph_nodes
        .iter()
        .filter(|n| !n.broken)
        .map(|n| n.id.as_str())
        .collect();
    let links: BTreeSet<(&str, &str)> = doc
        .graph_edges
        .iter()
        .filter(|e| !e.broken && ids.contains(e.from.as_str()) && ids.contains(e.to.as_str()))
        .map(|e| (e.from.as_str(), e.to.as_str()))
        .collect();
    (notes, links.len())
}

/// The active tag filter the vault panel shows, if any.
fn active_tag(doc: &UiDocument) -> Option<String> {
    doc.nodes.iter().find_map(|n| {
        let tag = n.action.as_ref()?.name.strip_prefix("vault:tag:")?;
        n.active.then(|| tag.to_owned())
    })
}

fn chip(t: &Theme, label: String, tone: Color) -> El {
    el().px(8.0)
        .py(2.0)
        .radius(9.0)
        .fill(tone.alpha(if t.dark { 0.14 } else { 0.1 }))
        .child(
            text(label)
                .font(TextStyle::new(10.5, 600.0))
                .color(tone)
                .nowrap(),
        )
}

/// The legend's display name for a node group.
fn group_name(group: &str) -> String {
    match group {
        "" | "markdown" => "Markdown".to_owned(),
        "org" => "Org".to_owned(),
        g => {
            let mut c = g.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        }
    }
}

/// One legend entry per node group, with its colour, plus broken links when any are drawn.
pub(crate) fn legend_entries(t: &Theme, nodes: &[GraphNode]) -> Vec<(String, Color)> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for n in nodes.iter().filter(|n| !n.broken) {
        let name = group_name(&n.group);
        if seen.insert(name.clone()) {
            // The group's own colour, not the active note's accent.
            let probe = GraphNode {
                active: false,
                ..n.clone()
            };
            out.push((name, group_color(t, &probe)));
        }
    }
    if nodes.iter().any(|n| n.broken) {
        out.push(("Missing note".to_owned(), t.error));
    }
    out
}

/// Compact horizontal group legend footer below the graph canvas (never overlaps nodes).
fn legend(t: &Theme, nodes: &[GraphNode]) -> Option<El> {
    let entries = legend_entries(t, nodes);
    if entries.is_empty() {
        return None;
    }
    let mut bar = row()
        .key("graph-legend")
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(6.0)
        .gap(8.0)
        .wrap()
        .center_y()
        .fill(t.chrome)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline);
    for (name, color) in entries {
        bar = bar.child(
            row()
                .gap(5.0)
                .center_y()
                .child(el().size(6.5, 6.5).radius(3.25).fill(color))
                .child(
                    text(name)
                        .font(TextStyle::new(10.0, 520.0))
                        .color(t.muted)
                        .nowrap(),
                ),
        );
    }
    Some(bar)
}

/// A quiet icon control in the graph header.
fn graph_control(
    t: &Theme,
    key: &str,
    icon: &str,
    label: &str,
    lit: bool,
    on: impl Fn(&mut UiState) + 'static,
) -> El {
    motion::quick(
        el().key(key.to_owned())
            .size(24.0, 24.0)
            .radius(6.0)
            .center()
            .hover_fill(t.surface_alt)
            .press_scale(0.94)
            .cursor(Cursor::Pointer)
            .label(label.to_owned())
            .help(label.to_owned())
            .on_press(on)
            .child(icons::glyph(
                icon,
                14.0,
                if lit { t.accent } else { t.muted },
            )),
    )
}

/// The Knowledge Graph pane body: a header with counts and view controls over the graph,
/// with the group legend floating in its corner.
pub(crate) fn graph_pane(
    s: &UiState,
    t: &Theme,
    doc: &UiDocument,
    size: Option<[f32; 2]>,
    focused: bool,
    on_focus: impl Fn(&mut UiState) + 'static,
) -> El {
    let legend_el = legend(t, &doc.graph_nodes);
    let legend_reserve = if legend_el.is_some() { 34.0 } else { 0.0 };
    let [w, h] = size.unwrap_or([640.0, 560.0]);
    let graph_h = (h - GRAPH_HEADER_H - legend_reserve).max(160.0);
    let graph_w = w.max(200.0);
    let (notes, links) = counts(doc);
    let view = s.graph_view("graph");
    let mut left = row()
        .gap(8.0)
        .center_y()
        .min_w(0.0)
        .child(icons::glyph("network", 15.0, t.accent))
        .child(
            text("Knowledge Graph")
                .font(TextStyle::new(13.0, 650.0))
                .color(if focused { t.heading } else { t.text_inactive })
                .nowrap(),
        )
        .child(chip(t, format!("{notes} notes · {links} links"), t.muted));
    if let Some(tag) = active_tag(doc) {
        left = left.child(chip(t, format!("#{tag}"), t.keyword));
    }
    let center = [graph_w / 2.0, graph_h / 2.0];
    let zoom =
        |factor: f32| move |s: &mut UiState| s.graph_view_mut("graph").zoom_at(factor, center);
    let controls = row()
        .gap(2.0)
        .center_y()
        .child(
            text(format!("{:.0}%", view.zoom * 100.0))
                .key("graph-zoom")
                .font(TextStyle::new(10.5, 500.0))
                .color(t.dim)
                .nowrap(),
        )
        .child(graph_control(
            t,
            "graph-zoom-out",
            "zoom-out",
            "Zoom out",
            false,
            zoom(1.0 / 1.25),
        ))
        .child(graph_control(
            t,
            "graph-zoom-in",
            "zoom-in",
            "Zoom in",
            false,
            zoom(1.25),
        ))
        .child(graph_control(
            t,
            "graph-reset",
            "rotate-ccw",
            "Reset view",
            view.is_moved(),
            |s: &mut UiState| {
                s.graph_views.remove("graph");
            },
        ))
        .child(el().w(1.0).h(16.0).mx(4.0).fill(t.hairline))
        .child(graph_control(
            t,
            "graph-close",
            "x",
            "Close graph",
            false,
            |s: &mut UiState| {
                s.host.command(UiCommand::OpenVaultGraph);
            },
        ));
    // The pane's only header: it focuses the pane like a tab strip would.
    let header = row()
        .key("graph-header")
        .w_full()
        .h(GRAPH_HEADER_H)
        .fill(t.chrome)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .on_press(on_focus)
        .px(12.0)
        .gap(10.0)
        .center_y()
        .justify_between()
        .child(left)
        .child(controls);
    let stage = el().grow(1.0).min_h(0.0).w_full().clip_x().child(
        row().w_full().h_full().justify_center().child(graph_canvas(
            s,
            t,
            "graph",
            &doc.graph_nodes,
            &doc.graph_edges,
            [graph_w, graph_h],
            false,
        )),
    );
    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.bg)
        .child(header)
        .child(stage)
        .children(legend_el)
}

/// The active note and its direct neighbors, for the sidebar's local graph.
pub(crate) fn local_graph(doc: &UiDocument) -> (Vec<GraphNode>, Vec<GraphEdge>) {
    let Some(active) = doc.graph_nodes.iter().find(|n| n.active) else {
        let nodes: Vec<GraphNode> = doc.graph_nodes.iter().take(12).cloned().collect();
        let ids: BTreeSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        let edges = doc
            .graph_edges
            .iter()
            .filter(|e| ids.contains(e.from.as_str()) && ids.contains(e.to.as_str()))
            .cloned()
            .collect();
        return (nodes, edges);
    };
    let mut keep: BTreeSet<&str> = BTreeSet::new();
    keep.insert(active.id.as_str());
    for e in &doc.graph_edges {
        if e.from == active.id {
            keep.insert(e.to.as_str());
        } else if e.to == active.id {
            keep.insert(e.from.as_str());
        }
    }
    let nodes: Vec<GraphNode> = doc
        .graph_nodes
        .iter()
        .filter(|n| keep.contains(n.id.as_str()))
        .take(16)
        .cloned()
        .collect();
    let ids: BTreeSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    let edges = doc
        .graph_edges
        .iter()
        .filter(|e| ids.contains(e.from.as_str()) && ids.contains(e.to.as_str()))
        .cloned()
        .collect();
    (nodes, edges)
}

/// The compact local graph card at the top of the vault sidebar.
pub(crate) fn mini_graph_card(s: &UiState, t: &Theme, doc: &UiDocument, width: f32) -> El {
    let (nodes, edges) = local_graph(doc);
    let inner_w = (width - 2.0).max(120.0);
    col()
        .key("mini-graph")
        .w_full()
        .gap(4.0)
        .radius(10.0)
        .fill(t.surface)
        .border(1.0, t.hairline)
        .clip_rounded(10.0)
        .child(
            row()
                .w_full()
                .px(10.0)
                .pt(8.0)
                .gap(6.0)
                .center_y()
                .child(icons::glyph("network", 13.0, t.muted))
                .child(
                    text("Local graph")
                        .font(TextStyle::new(11.5, 600.0))
                        .color(t.text)
                        .nowrap(),
                )
                .child(el().grow(1.0))
                .child(motion::quick(
                    row()
                        .key("mini-graph-expand")
                        .h(22.0)
                        .px(7.0)
                        .gap(4.0)
                        .radius(6.0)
                        .center_y()
                        .hover_fill(t.accent_soft)
                        .press_scale(0.95)
                        .cursor(Cursor::Pointer)
                        .label("Expand Graph")
                        .help("Open the knowledge graph")
                        .on_press(|s: &mut UiState| s.host.command(UiCommand::OpenVaultGraph))
                        .child(
                            text("Expand")
                                .font(TextStyle::new(10.5, 600.0))
                                .color(t.accent)
                                .nowrap(),
                        )
                        .child(icons::glyph("arrow-up-right", 11.0, t.accent)),
                )),
        )
        .child(graph_canvas(
            s,
            t,
            "mini",
            &nodes,
            &edges,
            [inner_w, 184.0],
            true,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, degree: i64) -> GraphNode {
        GraphNode {
            degree,
            ..GraphNode::new(id, id)
        }
    }

    fn sample() -> (Vec<GraphNode>, Vec<GraphEdge>) {
        let mut nodes: Vec<GraphNode> = ["index", "arch", "morrow", "rune", "org", "themes"]
            .iter()
            .map(|id| node(id, 2))
            .collect();
        nodes[0].active = true;
        nodes[0].degree = 5;
        let mut ghost = node("broken:mobile", 1);
        ghost.broken = true;
        nodes.push(ghost);
        let mut edges: Vec<GraphEdge> = ["arch", "morrow", "rune", "org", "themes"]
            .iter()
            .map(|to| GraphEdge::new("index", *to))
            .collect();
        edges.push(GraphEdge::new("arch", "rune"));
        edges.push(GraphEdge {
            broken: true,
            ..GraphEdge::new("org", "broken:mobile")
        });
        (nodes, edges)
    }

    #[test]
    fn layout_is_deterministic_and_stays_inside_the_box() {
        let (nodes, edges) = sample();
        let a = layout_graph(&nodes, &edges, 720.0, 520.0, false);
        let b = layout_graph(&nodes, &edges, 720.0, 520.0, false);
        assert_eq!(a, b);
        assert_eq!(a.pos.len(), nodes.len());
        for (i, p) in a.pos.iter().enumerate() {
            assert!(p[0].is_finite() && p[1].is_finite());
            let half = label_width(&nodes[i].label, 0) / 2.0;
            assert!(
                p[0] - half >= 0.0 && p[0] + half <= 720.0,
                "label {i} fits: {p:?}"
            );
            assert!(p[1] - a.radius[i] >= 0.0, "node {i} below the top");
            assert!(
                p[1] + a.radius[i] + 22.0 <= 520.0,
                "label {i} above the bottom"
            );
        }
        // The active note is pinned to the center.
        let c = a.pos[0];
        assert!((c[0] - 360.0).abs() < 1.0, "{c:?}");
        // Nodes spread out instead of piling up.
        for i in 0..a.pos.len() {
            for j in (i + 1)..a.pos.len() {
                let d = ((a.pos[i][0] - a.pos[j][0]).powi(2) + (a.pos[i][1] - a.pos[j][1]).powi(2))
                    .sqrt();
                assert!(d > 18.0, "{i} and {j} overlap ({d})");
            }
        }
        assert_eq!(a.edges.len(), 7, "edges deduplicated and resolved");
    }

    #[test]
    fn layout_ignores_which_note_is_active() {
        let (mut nodes, edges) = sample();
        let a = layout_graph(&nodes, &edges, 720.0, 520.0, false);
        nodes[0].active = false;
        nodes[3].active = true;
        let b = layout_graph(&nodes, &edges, 720.0, 520.0, false);
        assert_eq!(a.pos, b.pos, "clicking a node never reshuffles the graph");
        assert_eq!(
            layout_key(&nodes, &edges, [720.0, 512.0], false),
            layout_key(&sample().0, &edges, [720.0, 512.0], false)
        );
        assert!((quantize(519.0) - 512.0).abs() < f32::EPSILON);
    }

    #[test]
    fn labels_do_not_overlap_after_layout() {
        // A crowded star: many leaves around one hub in a small box.
        let mut nodes: Vec<GraphNode> = (0..14)
            .map(|i| GraphNode {
                label: format!("Note number {i}"),
                ..node(&format!("n{i:02}"), 1)
            })
            .collect();
        nodes[0].degree = 13;
        let edges: Vec<GraphEdge> = (1..14)
            .map(|i| GraphEdge::new("n00", format!("n{i:02}")))
            .collect();
        let l = layout_graph(&nodes, &edges, 900.0, 640.0, false);
        let boxes: Vec<[f32; 4]> = (0..nodes.len())
            .map(|i| {
                let w = label_width(&nodes[i].label, 0);
                let at = l.pos[i];
                let top = at[1] + l.radius[i] + LABEL_GAP;
                [at[0] - w / 2.0, at[0] + w / 2.0, top, top + LABEL_H]
            })
            .collect();
        for i in 0..boxes.len() {
            for j in (i + 1)..boxes.len() {
                let (a, b) = (boxes[i], boxes[j]);
                let overlap =
                    a[1].min(b[1]) - a[0].max(b[0]) > 1.0 && a[3].min(b[3]) - a[2].max(b[2]) > 1.0;
                assert!(!overlap, "labels {i} and {j} overlap: {a:?} {b:?}");
            }
        }
    }

    #[test]
    fn crowded_graphs_hide_leaf_labels() {
        let leaf = node("leaf", 1);
        let hub = node("hub", 4);
        assert!(shows_label(&leaf, LABEL_CROWD));
        assert!(!shows_label(&leaf, LABEL_CROWD + 1));
        assert!(shows_label(&hub, LABEL_CROWD + 1));
        let active = GraphNode {
            active: true,
            ..leaf
        };
        assert!(shows_label(&active, 500));
    }

    #[test]
    fn layout_survives_hostile_input() {
        let mut nodes = vec![node("a", i64::MAX), node("a", i64::MIN), node("", -4)];
        nodes[1].todo_open = i64::MIN;
        let edges = vec![
            GraphEdge::new("a", "a"),
            GraphEdge::new("a", "missing"),
            GraphEdge::new("", "a"),
        ];
        let l = layout_graph(&nodes, &edges, f32::NAN, -10.0, false);
        assert!(l.pos.iter().flatten().all(|v| v.is_finite()));
        assert!(
            l.radius
                .iter()
                .all(|r| (MIN_RADIUS..=MAX_RADIUS).contains(r))
        );
        assert!(
            layout_graph(&[], &edges, 100.0, 100.0, false)
                .pos
                .is_empty()
        );
        let one = layout_graph(&nodes[..1], &[], 300.0, 200.0, false);
        assert_eq!(one.pos.len(), 1);
    }

    #[test]
    fn radius_grows_with_degree_and_clamps() {
        assert!((node_radius(-3) - MIN_RADIUS).abs() < f32::EPSILON);
        assert!(node_radius(3) > node_radius(1));
        assert!((node_radius(1_000) - MAX_RADIUS).abs() < f32::EPSILON);
    }

    #[test]
    fn curves_trim_and_dash() {
        let pts = curve([0.0, 0.0], [100.0, 0.0], 0.2, 20);
        assert_eq!(pts.len(), 21);
        assert!(pts[10][1].abs() > 5.0, "the curve bows");
        let trimmed = trim(&pts, 10.0, 10.0);
        assert!(trimmed.len() >= 2);
        assert!(trimmed[0][0] > 5.0);
        assert!(trim(&pts, 80.0, 80.0).is_empty());
        let d = dashes(&[[0.0, 0.0], [100.0, 0.0]], 5.0, 5.0);
        assert_eq!(d.len(), 10);
    }

    #[test]
    fn clicks_open_notes_and_broken_targets() {
        let (nodes, _) = sample();
        assert_eq!(open_action(&nodes[1]).name, "vault:open:arch");
        assert_eq!(open_action(&nodes[6]).name, "vault:open:mobile");
    }

    #[test]
    fn local_graph_keeps_the_active_neighborhood() {
        let (nodes, edges) = sample();
        let doc = UiDocument {
            graph_nodes: nodes,
            graph_edges: edges,
            ..UiDocument::default()
        };
        let (n, e) = local_graph(&doc);
        assert_eq!(n.len(), 6, "index and its five neighbors");
        assert!(n.iter().all(|n| !n.broken));
        assert_eq!(e.len(), 6);
        assert_eq!(counts(&doc), (6, 6));
    }

    #[test]
    fn legend_lists_each_group_once_with_missing_notes_last() {
        let t = crate::theme::Theme::from_palette(&crate::theme::ThemePalette::default());
        let mut nodes = vec![
            GraphNode {
                group: "markdown".into(),
                active: true,
                ..node("index", 2)
            },
            GraphNode {
                group: "org".into(),
                ..node("plan", 1)
            },
            GraphNode {
                group: "markdown".into(),
                ..node("ideas", 1)
            },
        ];
        let names: Vec<String> = legend_entries(&t, &nodes)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["Markdown", "Org"]);
        // The active note keeps its group's colour in the legend, not the accent.
        assert_eq!(legend_entries(&t, &nodes)[0].1, t.function);
        nodes.push(GraphNode {
            broken: true,
            ..node("broken:x", 0)
        });
        assert_eq!(
            legend_entries(&t, &nodes).last().map(|(n, _)| n.as_str()),
            Some("Missing note")
        );
    }

    #[test]
    fn viewed_layout_pans_and_zooms_positions() {
        let layout = GraphLayout {
            pos: vec![[10.0, 20.0], [100.0, 50.0]],
            radius: vec![6.0, 8.0],
            edges: vec![(0, 1, false)],
        };
        assert_eq!(viewed(&layout, GraphView::default()), layout);
        let mut view = GraphView::default();
        view.zoom_at(2.0, [10.0, 20.0]);
        let v = viewed(&layout, view);
        assert_eq!(v.pos[0], [10.0, 20.0], "the zoom anchor stays put");
        assert_eq!(v.pos[1], [190.0, 80.0]);
        assert!(v.radius[0] > 6.0 && v.radius[0] < 12.0, "radii grow gently");
    }
}
