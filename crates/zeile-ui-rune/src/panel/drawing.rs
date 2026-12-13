//! Declarative vector graphics (`NodeKind::Drawing`) rendered via Rune custom painting
//! (`rune::canvas_with` + `rune::shape::{Shape, Path, StrokeStyle}`), with theme face
//! colors, exact geometric pointer hit-testing, positioned text annotations, and
//! keyboard-focusable accessible fallbacks.

use std::f64::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;

use rune::shape::{
    FillRule, LineCap, LineJoin, Path, Shape, StrokeStyle, SvgPathSink, parse_svg_path,
};
use rune::tok::{TextStyle, motion};
use rune::{Color, Cursor, Drag, El, Key, KeyEvent, Phase, Tx, canvas_with, col, el, row, text};
use zeile_protocol::{Action, Face, NodeKind, UiDocument, UiNode};

use super::{PanelBindings, Surface, a11y_label, inspectable, node_key};
use crate::theme::Theme;

/// Cubic Bézier handle ratio for a 90° circular arc: `4/3 * tan(π/8)`.
const CIRCLE_KAPPA: f32 = 0.552_284_8;
/// Maximum pointer travel (in logical points) still treated as a click on the canvas.
const CLICK_SLOP: f32 = 8.0;
/// Minimum hit-target size (in logical points) for accessible interactive overlays.
const MIN_HIT_TARGET: f32 = 18.0;
/// Minimum geometric hit-test slop in viewBox units for thin lines and small dots.
const MIN_HIT_SLOP_VB: f32 = 6.0;

/// Uniform aspect-fit (`meet`, centered) transform between viewBox units and laid-out canvas
/// logical points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ViewTransform {
    pub scale: f32,
    pub ox: f32,
    pub oy: f32,
    pub vw: f32,
    pub vh: f32,
}

impl ViewTransform {
    pub(crate) fn from_bounds(vw: f32, vh: f32, box_size: [f32; 2]) -> Self {
        let vw = if vw.is_finite() && vw > 0.0 {
            vw
        } else {
            320.0
        };
        let vh = if vh.is_finite() && vh > 0.0 {
            vh
        } else {
            180.0
        };
        let bw = if box_size[0].is_finite() && box_size[0] > 0.0 {
            box_size[0]
        } else {
            vw
        };
        let bh = if box_size[1].is_finite() && box_size[1] > 0.0 {
            box_size[1]
        } else {
            vh
        };
        let scale = (bw / vw).min(bh / vh).max(1e-4);
        let ox = (bw - vw * scale) * 0.5;
        let oy = (bh - vh * scale) * 0.5;
        Self {
            scale,
            ox,
            oy,
            vw,
            vh,
        }
    }

    #[inline]
    pub(crate) fn to_canvas(self, p: [f32; 2]) -> [f32; 2] {
        [self.ox + p[0] * self.scale, self.oy + p[1] * self.scale]
    }

    #[inline]
    pub(crate) fn to_viewbox(self, p: [f32; 2]) -> [f32; 2] {
        [(p[0] - self.ox) / self.scale, (p[1] - self.oy) / self.scale]
    }

    #[inline]
    pub(crate) fn scale_stroke(self, width: f32) -> f32 {
        if width <= 0.0 {
            0.0
        } else {
            (width * self.scale).max(0.75)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrawTextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone)]
enum PrimitiveGeom {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
    },
    Circle {
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
    },
    Line {
        points: Vec<[f32; 2]>,
        closed: bool,
    },
    Path {
        d: String,
        fill_rule: FillRule,
        cap: LineCap,
        join: LineJoin,
        contours: Vec<Vec<[f32; 2]>>,
        closed: Vec<bool>,
        bounds: Option<[f32; 4]>,
    },
    Text {
        x: f32,
        y: f32,
        align: DrawTextAlign,
        size: f32,
        weight: f32,
        mono: bool,
    },
}

#[derive(Debug, Clone)]
struct CompiledPrimitive {
    node_idx: usize,
    id: String,
    label: String,
    detail: String,
    color: Color,
    active: bool,
    action: Option<Action>,
    fill_alpha: Option<f32>,
    stroke_width: f32,
    dash: Option<f32>,
    geom: PrimitiveGeom,
}

#[derive(Debug, Clone)]
pub(crate) struct CompiledDrawing {
    pub vw: f32,
    pub vh: f32,
    pub display_h: f32,
    pub detail: String,
    pub action: Option<Action>,
    primitives: Vec<CompiledPrimitive>,
}

/// Maps a semantic [`Face`] to a distinct color from the active [`Theme`] so charts and
/// diagrams automatically adapt to dark, light, Omarchy, and custom themes.
pub(crate) const fn drawing_face_color(t: &Theme, face: Face) -> Color {
    match face {
        Face::Default => t.text,
        Face::Muted => t.muted,
        Face::Accent => t.accent,
        Face::Success | Face::DiffAdd => t.success,
        Face::Warning => t.warning,
        Face::Error | Face::DiffDel => t.error,
        Face::Keyword => t.keyword,
        Face::Heading => t.heading,
        Face::Code => t.info,
    }
}

/// Compiles a [`NodeKind::Drawing`] node and its bounded primitive children into a
/// renderable, hit-testable scene.
pub(crate) fn compile_drawing(t: &Theme, doc: &UiDocument, idx: usize) -> CompiledDrawing {
    let n = &doc.nodes[idx];
    let (vw, vh) = n.drawing_view_box();
    let display_h = n.drawing_height();
    let mut primitives = Vec::with_capacity(n.children.len().min(UiNode::MAX_DRAWING_PRIMITIVES));

    for &child_idx in n.children.iter().take(UiNode::MAX_DRAWING_PRIMITIVES) {
        let Some(child) = doc.nodes.get(child_idx) else {
            continue;
        };
        if let Some(prim) = compile_primitive(t, child_idx, child) {
            primitives.push(prim);
        }
    }

    CompiledDrawing {
        vw,
        vh,
        display_h,
        detail: n.detail.clone(),
        action: n.action.clone(),
        primitives,
    }
}

fn compile_primitive(t: &Theme, node_idx: usize, n: &UiNode) -> Option<CompiledPrimitive> {
    let color = drawing_face_color(t, n.face);
    let fill_alpha = n.drawing_fill_alpha();
    let stroke_width = n.drawing_stroke_width();
    let dash = n.drawing_dash();

    let (geom, detail) = match n.kind {
        NodeKind::DrawRect => {
            if n.values.len() < 4 {
                return None;
            }
            let x = UiNode::clamp_draw_coord(n.values[0]);
            let y = UiNode::clamp_draw_coord(n.values[1]);
            let w = UiNode::clamp_draw_coord(n.values[2]);
            let h = UiNode::clamp_draw_coord(n.values[3]);
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            let radius = n
                .values
                .get(4)
                .copied()
                .map_or(0.0, |r| UiNode::clamp_draw_coord(r.max(0)))
                .min(w.min(h) * 0.5);
            (PrimitiveGeom::Rect { x, y, w, h, radius }, n.detail.clone())
        }
        NodeKind::DrawCircle => {
            if n.values.len() < 3 {
                return None;
            }
            let cx = UiNode::clamp_draw_coord(n.values[0]);
            let cy = UiNode::clamp_draw_coord(n.values[1]);
            let rx = UiNode::clamp_draw_coord(n.values[2]);
            let ry = n
                .values
                .get(3)
                .copied()
                .map_or(rx, UiNode::clamp_draw_coord);
            if rx <= 0.0 || ry <= 0.0 {
                return None;
            }
            (PrimitiveGeom::Circle { cx, cy, rx, ry }, n.detail.clone())
        }
        NodeKind::DrawLine => {
            if n.values.len() < 4 || !n.values.len().is_multiple_of(2) {
                return None;
            }
            let points: Vec<[f32; 2]> = n
                .values
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    [
                        UiNode::clamp_draw_coord(pair[0]),
                        UiNode::clamp_draw_coord(pair[1]),
                    ]
                })
                .collect();
            let closed = n.max != 0;
            (PrimitiveGeom::Line { points, closed }, n.detail.clone())
        }
        NodeKind::DrawPath => {
            if UiNode::validate_draw_path(&n.detail).is_err() {
                return None;
            }
            let fill_rule = match n.values.first().copied().unwrap_or(0) {
                1 => FillRule::EvenOdd,
                _ => FillRule::NonZero,
            };
            let cap = match n.values.get(1).copied().unwrap_or(0) {
                1 => LineCap::Butt,
                2 => LineCap::Square,
                _ => LineCap::Round,
            };
            let join = match n.values.get(2).copied().unwrap_or(0) {
                1 => LineJoin::Miter,
                2 => LineJoin::Bevel,
                _ => LineJoin::Round,
            };
            let extracted = extract_svg_contours(&n.detail);
            if extracted.contours.is_empty() {
                return None;
            }
            (
                PrimitiveGeom::Path {
                    d: n.detail.clone(),
                    fill_rule,
                    cap,
                    join,
                    contours: extracted.contours,
                    closed: extracted.closed,
                    bounds: extracted.bounds,
                },
                // `detail` on DrawPath holds SVG commands, never surface raw path text as a11y prose.
                String::new(),
            )
        }
        NodeKind::DrawText => {
            if n.values.len() < 2 || n.text.is_empty() {
                return None;
            }
            let x = UiNode::clamp_draw_coord(n.values[0]);
            let y = UiNode::clamp_draw_coord(n.values[1]);
            let align = match n.values.get(2).copied().unwrap_or(0) {
                1 => DrawTextAlign::Center,
                2 => DrawTextAlign::Right,
                _ => DrawTextAlign::Left,
            };
            (
                PrimitiveGeom::Text {
                    x,
                    y,
                    align,
                    size: n.drawing_font_size(),
                    weight: n.drawing_font_weight(),
                    mono: n.indent > 0,
                },
                n.detail.clone(),
            )
        }
        _ => return None,
    };

    Some(CompiledPrimitive {
        node_idx,
        id: n.id.clone(),
        label: n.text.clone(),
        detail,
        color,
        active: n.active,
        action: n.action.clone(),
        fill_alpha,
        stroke_width,
        dash,
        geom,
    })
}

/// Builds a concise accessible summary describing the drawing when the plugin did not provide
/// an explicit `detail` description.
pub(crate) fn accessible_summary(drawing: &CompiledDrawing) -> String {
    if !drawing.detail.is_empty() {
        return drawing.detail.clone();
    }
    let total = drawing.primitives.len();
    let interactive = drawing
        .primitives
        .iter()
        .filter(|p| p.action.is_some())
        .count();
    let mut labels: Vec<&str> = Vec::new();
    for p in &drawing.primitives {
        if !p.label.is_empty() && !labels.contains(&p.label.as_str()) {
            labels.push(p.label.as_str());
            if labels.len() >= 6 {
                break;
            }
        }
    }
    let shape_word = if total == 1 { "shape" } else { "shapes" };
    let mut out = format!(
        "Vector drawing ({}x{}): {total} {shape_word}",
        drawing.vw.round() as i64,
        drawing.vh.round() as i64
    );
    if interactive > 0 {
        out.push_str(&format!(", {interactive} interactive"));
    }
    if !labels.is_empty() {
        out.push_str("; ");
        out.push_str(&labels.join(", "));
    }
    out
}

/// Paints every vector primitive of `drawing` into a [`Shape`] fitted uniformly into `size`.
pub(crate) fn paint_drawing(drawing: &CompiledDrawing, size: [f32; 2]) -> Shape {
    let vt = ViewTransform::from_bounds(drawing.vw, drawing.vh, size);
    let mut shape = Shape::with_capacity(drawing.primitives.len() * 2);
    for prim in &drawing.primitives {
        shape = paint_primitive(shape, prim, vt);
    }
    shape
}

fn stroke_style(cap: LineCap, join: LineJoin, dash: Option<f32>, scale: f32) -> StrokeStyle {
    let mut style = StrokeStyle::new().with_cap(cap).with_join(join);
    if let Some(d) = dash {
        let len = (d * scale).max(2.0);
        style = style.with_dash_array([len, len * 0.8]);
    }
    style
}

fn paint_primitive(mut shape: Shape, prim: &CompiledPrimitive, vt: ViewTransform) -> Shape {
    let sw = vt.scale_stroke(prim.stroke_width);
    match &prim.geom {
        PrimitiveGeom::Rect { x, y, w, h, radius } => {
            let [cx, cy] = vt.to_canvas([*x, *y]);
            let cw = (*w * vt.scale).max(0.5);
            let ch = (*h * vt.scale).max(0.5);
            let cr = (*radius * vt.scale).clamp(0.0, cw.min(ch) * 0.5);
            if let Some(alpha) = prim.fill_alpha {
                let c = prim.color.alpha(alpha);
                shape = if cr > 0.0 {
                    shape.rounded_rect([cx, cy, cw, ch], cr, c)
                } else {
                    shape.rect([cx, cy, cw, ch], c)
                };
            }
            if sw > 0.0 {
                let path = rounded_rect_path(cx, cy, cw, ch, cr);
                if prim.dash.is_some() {
                    let style = stroke_style(LineCap::Round, LineJoin::Round, prim.dash, vt.scale);
                    shape = shape.stroke_path_styled(&path, sw, &style, prim.color);
                } else {
                    shape = shape.stroke_path(&path, sw, LineCap::Round, prim.color);
                }
            }
            if prim.active {
                let pad = 2.0;
                let halo = rounded_rect_path(
                    cx - pad,
                    cy - pad,
                    cw + pad * 2.0,
                    ch + pad * 2.0,
                    if cr > 0.0 { cr + pad } else { 2.0 },
                );
                shape = shape.stroke_path(
                    &halo,
                    (sw + 1.5).max(2.0),
                    LineCap::Round,
                    prim.color.alpha(0.9),
                );
            }
        }
        PrimitiveGeom::Circle { cx, cy, rx, ry } => {
            let [scx, scy] = vt.to_canvas([*cx, *cy]);
            let srx = (*rx * vt.scale).max(0.5);
            let sry = (*ry * vt.scale).max(0.5);
            let path = ellipse_path(scx, scy, srx, sry);
            if let Some(alpha) = prim.fill_alpha {
                shape = shape.fill_path(&path, prim.color.alpha(alpha));
            }
            if sw > 0.0 {
                if prim.dash.is_some() {
                    let style = stroke_style(LineCap::Round, LineJoin::Round, prim.dash, vt.scale);
                    shape = shape.stroke_path_styled(&path, sw, &style, prim.color);
                } else {
                    shape = shape.stroke_path(&path, sw, LineCap::Round, prim.color);
                }
            }
            if prim.active {
                let ring = ellipse_path(scx, scy, srx + 3.0, sry + 3.0);
                shape = shape.stroke_path(
                    &ring,
                    (sw + 1.5).max(2.0),
                    LineCap::Round,
                    prim.color.alpha(0.9),
                );
            }
        }
        PrimitiveGeom::Line { points, closed } => {
            if points.len() < 2 {
                return shape;
            }
            let pts: Vec<[f32; 2]> = points.iter().map(|&p| vt.to_canvas(p)).collect();
            if let Some(alpha) = prim.fill_alpha
                && pts.len() >= 3
            {
                let poly = Path::new().polygon(pts.clone());
                shape = shape.fill_path(&poly, prim.color.alpha(alpha));
            }
            if sw > 0.0 {
                if prim.active {
                    shape = shape.stroke_with(
                        pts.clone(),
                        *closed,
                        sw + 4.0,
                        LineCap::Round,
                        prim.color.alpha(0.28),
                    );
                }
                if prim.dash.is_some() {
                    let style = stroke_style(LineCap::Round, LineJoin::Round, prim.dash, vt.scale);
                    shape = shape.stroke_styled(pts, *closed, sw, style, prim.color);
                } else {
                    shape = shape.stroke_with(pts, *closed, sw, LineCap::Round, prim.color);
                }
            }
        }
        PrimitiveGeom::Path {
            d,
            fill_rule,
            cap,
            join,
            ..
        } => {
            let path = build_scaled_svg_path(d, vt);
            if let Some(alpha) = prim.fill_alpha {
                shape = shape.fill_path_with(&path, *fill_rule, prim.color.alpha(alpha));
            }
            if sw > 0.0 {
                if prim.active {
                    shape = shape.stroke_path(&path, sw + 4.0, *cap, prim.color.alpha(0.28));
                }
                if prim.dash.is_some() || *join != LineJoin::Round || *cap == LineCap::Square {
                    let style = stroke_style(*cap, *join, prim.dash, vt.scale);
                    shape = shape.stroke_path_styled(&path, sw, &style, prim.color);
                } else {
                    shape = shape.stroke_path(&path, sw, *cap, prim.color);
                }
            } else if prim.active {
                shape = shape.stroke_path(&path, 2.0, LineCap::Round, prim.color.alpha(0.9));
            }
        }
        PrimitiveGeom::Text { .. } => {
            // Rendered as crisp Rune `text(...)` overlays so glyphs use real font shaping
            // and remain readable in the accessibility tree.
        }
    }
    shape
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let r = r.clamp(0.0, w.min(h) * 0.5);
    if r <= 0.01 {
        return Path::new()
            .move_to([x, y])
            .line_to([x + w, y])
            .line_to([x + w, y + h])
            .line_to([x, y + h])
            .close();
    }
    let k = r * CIRCLE_KAPPA;
    let x1 = x + w;
    let y1 = y + h;
    Path::new()
        .move_to([x + r, y])
        .line_to([x1 - r, y])
        .cubic_to([x1 - r + k, y], [x1, y + r - k], [x1, y + r])
        .line_to([x1, y1 - r])
        .cubic_to([x1, y1 - r + k], [x1 - r + k, y1], [x1 - r, y1])
        .line_to([x + r, y1])
        .cubic_to([x + r - k, y1], [x, y1 - r + k], [x, y1 - r])
        .line_to([x, y + r])
        .cubic_to([x, y + r - k], [x + r - k, y], [x + r, y])
        .close()
}

fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Path {
    let kx = rx * CIRCLE_KAPPA;
    let ky = ry * CIRCLE_KAPPA;
    Path::new()
        .move_to([cx + rx, cy])
        .cubic_to([cx + rx, cy + ky], [cx + kx, cy + ry], [cx, cy + ry])
        .cubic_to([cx - kx, cy + ry], [cx - rx, cy + ky], [cx - rx, cy])
        .cubic_to([cx - rx, cy - ky], [cx - kx, cy - ry], [cx, cy - ry])
        .cubic_to([cx + kx, cy - ry], [cx + rx, cy - ky], [cx + rx, cy])
        .close()
}

// --- SVG 2 path scaling & contour extraction ---------------------------------------------

struct ScaledSvgSink {
    vt: ViewTransform,
    path: Path,
    empty: bool,
    subpath_start: [f32; 2],
    after_close: bool,
}

impl ScaledSvgSink {
    fn new(vt: ViewTransform) -> Self {
        Self {
            vt,
            path: Path::new(),
            empty: true,
            subpath_start: [0.0, 0.0],
            after_close: false,
        }
    }

    fn ensure_open(&mut self) {
        if self.after_close {
            self.path = std::mem::take(&mut self.path).move_to(self.subpath_start);
            self.after_close = false;
        }
    }
}

impl SvgPathSink for ScaledSvgSink {
    fn is_empty(&self) -> bool {
        self.empty
    }

    fn move_to(&mut self, p: [f32; 2]) {
        let sp = self.vt.to_canvas(p);
        self.path = std::mem::take(&mut self.path).move_to(sp);
        self.subpath_start = sp;
        self.empty = false;
        self.after_close = false;
    }

    fn line_to(&mut self, p: [f32; 2]) {
        self.ensure_open();
        self.path = std::mem::take(&mut self.path).line_to(self.vt.to_canvas(p));
        self.empty = false;
    }

    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2]) {
        self.ensure_open();
        self.path =
            std::mem::take(&mut self.path).quad_to(self.vt.to_canvas(c), self.vt.to_canvas(p));
        self.empty = false;
    }

    fn curve_to(&mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]) {
        self.ensure_open();
        self.path = std::mem::take(&mut self.path).cubic_to(
            self.vt.to_canvas(c1),
            self.vt.to_canvas(c2),
            self.vt.to_canvas(p),
        );
        self.empty = false;
    }

    fn arc_to(
        &mut self,
        from: [f32; 2],
        rx: f32,
        ry: f32,
        angle: f32,
        large: bool,
        sweep: bool,
        to: [f32; 2],
    ) {
        self.ensure_open();
        let sfrom = self.vt.to_canvas(from);
        let sto = self.vt.to_canvas(to);
        let srx = rx.abs() * self.vt.scale;
        let sry = ry.abs() * self.vt.scale;
        for [c1, c2, end] in arc_to_cubics(sfrom, srx, sry, angle, large, sweep, sto) {
            self.path = std::mem::take(&mut self.path).cubic_to(c1, c2, end);
        }
        self.empty = false;
    }

    fn close(&mut self) {
        self.path = std::mem::take(&mut self.path).close();
        self.after_close = true;
    }
}

fn build_scaled_svg_path(d: &str, vt: ViewTransform) -> Path {
    let mut sink = ScaledSvgSink::new(vt);
    let _ = parse_svg_path(d, &mut sink);
    sink.path
}

/// Converts an SVG 2 elliptical arc (endpoint parameterization, W3C SVG 2 Appendix B.2.4)
/// into cubic Bézier segments of at most 90° each.
#[allow(clippy::too_many_arguments, clippy::cast_possible_truncation)]
fn arc_to_cubics(
    from: [f32; 2],
    rx: f32,
    ry: f32,
    angle_deg: f32,
    large: bool,
    sweep: bool,
    to: [f32; 2],
) -> Vec<[[f32; 2]; 3]> {
    let (x1, y1) = (f64::from(from[0]), f64::from(from[1]));
    let (x2, y2) = (f64::from(to[0]), f64::from(to[1]));
    let (mut rx, mut ry) = (f64::from(rx).abs(), f64::from(ry).abs());
    if rx < 1e-6 || ry < 1e-6 || ((x1 - x2).abs() < 1e-6 && (y1 - y2).abs() < 1e-6) {
        return vec![[from, to, to]];
    }
    let phi = f64::from(angle_deg).to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx2 = (x1 - x2) * 0.5;
    let dy2 = (y1 - y2) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }

    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let num = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let den = (rx2 * y1p2 + ry2 * x1p2).max(1e-12);
    let coef = (num / den).sqrt() * if large == sweep { -1.0 } else { 1.0 };
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * (-ry * x1p / rx);
    let cx = cos_phi * cxp - sin_phi * cyp + (x1 + x2) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (y1 + y2) * 0.5;

    let vec_angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let dot = ux * vx + uy * vy;
        let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy))
            .sqrt()
            .max(1e-12);
        let a = (dot / len).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 { -a } else { a }
    };

    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let theta1 = vec_angle(1.0, 0.0, ux, uy);
    let mut dtheta = vec_angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += TAU;
    }

    let segs = (dtheta.abs() / FRAC_PI_2).ceil().clamp(1.0, 8.0) as usize;
    let step = dtheta / segs as f64;
    let alpha = (4.0 / 3.0) * (step * 0.25).tan();
    let map = |x: f64, y: f64| -> [f32; 2] {
        [
            (cx + cos_phi * (rx * x) - sin_phi * (ry * y)) as f32,
            (cy + sin_phi * (rx * x) + cos_phi * (ry * y)) as f32,
        ]
    };

    let mut out = Vec::with_capacity(segs);
    for i in 0..segs {
        let t1 = theta1 + step * i as f64;
        let t2 = t1 + step;
        let (s1, c1) = t1.sin_cos();
        let (s2, c2) = t2.sin_cos();
        let p1 = map(c1 - alpha * s1, s1 + alpha * c1);
        let p2 = map(c2 + alpha * s2, s2 - alpha * c2);
        let end = if i + 1 == segs { to } else { map(c2, s2) };
        out.push([p1, p2, end]);
    }
    out
}

/// Flattens an SVG 2 path in viewBox coordinates into polyline contours + closed flags + bounds
/// for exact geometric hit-testing and accessible bounding-box placement.
struct ContourSink {
    contours: Vec<Vec<[f32; 2]>>,
    closed: Vec<bool>,
    subpath_start: [f32; 2],
    after_close: bool,
}

impl ContourSink {
    fn new() -> Self {
        Self {
            contours: Vec::new(),
            closed: Vec::new(),
            subpath_start: [0.0, 0.0],
            after_close: false,
        }
    }

    fn last(&self) -> [f32; 2] {
        self.contours
            .last()
            .and_then(|c| c.last().copied())
            .unwrap_or([0.0, 0.0])
    }

    fn ensure_open(&mut self) {
        if self.after_close || self.contours.is_empty() {
            self.contours.push(vec![self.subpath_start]);
            self.closed.push(false);
            self.after_close = false;
        }
    }

    fn push_point(&mut self, p: [f32; 2]) {
        self.ensure_open();
        if let Some(c) = self.contours.last_mut() {
            c.push(p);
        }
    }
}

impl SvgPathSink for ContourSink {
    fn is_empty(&self) -> bool {
        self.contours.is_empty()
    }

    fn move_to(&mut self, p: [f32; 2]) {
        self.contours.push(vec![p]);
        self.closed.push(false);
        self.subpath_start = p;
        self.after_close = false;
    }

    fn line_to(&mut self, p: [f32; 2]) {
        self.push_point(p);
    }

    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2]) {
        self.ensure_open();
        let a = self.last();
        const STEPS: usize = 12;
        for i in 1..=STEPS {
            let t = i as f32 / STEPS as f32;
            let u = 1.0 - t;
            self.push_point([
                u * u * a[0] + 2.0 * u * t * c[0] + t * t * p[0],
                u * u * a[1] + 2.0 * u * t * c[1] + t * t * p[1],
            ]);
        }
    }

    fn curve_to(&mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]) {
        self.ensure_open();
        let a = self.last();
        const STEPS: usize = 14;
        for i in 1..=STEPS {
            let t = i as f32 / STEPS as f32;
            let u = 1.0 - t;
            let (b0, b1, b2, b3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            self.push_point([
                b0 * a[0] + b1 * c1[0] + b2 * c2[0] + b3 * p[0],
                b0 * a[1] + b1 * c1[1] + b2 * c2[1] + b3 * p[1],
            ]);
        }
    }

    fn arc_to(
        &mut self,
        from: [f32; 2],
        rx: f32,
        ry: f32,
        angle: f32,
        large: bool,
        sweep: bool,
        to: [f32; 2],
    ) {
        for [c1, c2, end] in arc_to_cubics(from, rx, ry, angle, large, sweep, to) {
            self.curve_to(c1, c2, end);
        }
    }

    fn close(&mut self) {
        if let Some(flag) = self.closed.last_mut() {
            *flag = true;
        }
        self.after_close = true;
    }
}

struct ExtractedContours {
    contours: Vec<Vec<[f32; 2]>>,
    closed: Vec<bool>,
    bounds: Option<[f32; 4]>,
}

fn extract_svg_contours(d: &str) -> ExtractedContours {
    let mut sink = ContourSink::new();
    let _ = parse_svg_path(d, &mut sink);
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for contour in &sink.contours {
        for &[x, y] in contour {
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    let bounds = if min_x.is_finite() && max_x.is_finite() {
        Some([
            min_x,
            min_y,
            (max_x - min_x).max(1.0),
            (max_y - min_y).max(1.0),
        ])
    } else {
        None
    };
    ExtractedContours {
        contours: sink.contours,
        closed: sink.closed,
        bounds,
    }
}

// --- Geometric hit-testing ---------------------------------------------------------------

/// Resolves a canvas-local click `[px, py]` in a box of `size` to the topmost interactive
/// primitive's [`Action`], falling back to the [`CompiledDrawing`]'s own action (populating
/// `text_arg` as `"x,y"` in viewBox units when empty).
pub(crate) fn hit_test_drawing(
    drawing: &CompiledDrawing,
    size: [f32; 2],
    point: [f32; 2],
) -> Option<Action> {
    let vt = ViewTransform::from_bounds(drawing.vw, drawing.vh, size);
    let vb = vt.to_viewbox(point);
    let slop = (MIN_HIT_SLOP_VB / vt.scale).max(MIN_HIT_SLOP_VB);

    for prim in drawing.primitives.iter().rev() {
        let Some(action) = &prim.action else {
            continue;
        };
        if hit_test_primitive(prim, vb, slop) {
            return Some(action.clone());
        }
    }

    drawing.action.clone().map(|mut action| {
        if action.text_arg.is_empty() {
            let vx = vb[0].clamp(0.0, drawing.vw).round() as i64;
            let vy = vb[1].clamp(0.0, drawing.vh).round() as i64;
            action.text_arg = format!("{vx},{vy}");
        }
        action
    })
}

fn hit_test_primitive(prim: &CompiledPrimitive, p: [f32; 2], slop: f32) -> bool {
    let pad = (prim.stroke_width * 0.5).max(slop * 0.5);
    match &prim.geom {
        PrimitiveGeom::Rect { x, y, w, h, .. } => {
            p[0] >= *x - pad && p[0] <= *x + *w + pad && p[1] >= *y - pad && p[1] <= *y + *h + pad
        }
        PrimitiveGeom::Circle { cx, cy, rx, ry } => {
            let rx_h = (*rx + pad).max(slop);
            let ry_h = (*ry + pad).max(slop);
            let dx = (p[0] - *cx) / rx_h;
            let dy = (p[1] - *cy) / ry_h;
            dx * dx + dy * dy <= 1.0
        }
        PrimitiveGeom::Line { points, closed } => {
            let stroke_tol = (prim.stroke_width * 0.5).max(slop);
            if prim.fill_alpha.is_some()
                && points.len() >= 3
                && point_in_polygon(p, points, FillRule::NonZero)
            {
                return true;
            }
            point_near_polyline(p, points, *closed, stroke_tol)
        }
        PrimitiveGeom::Path {
            fill_rule,
            contours,
            closed,
            ..
        } => {
            let stroke_tol = (prim.stroke_width * 0.5).max(slop);
            if prim.fill_alpha.is_some() && point_in_contours(p, contours, *fill_rule) {
                return true;
            }
            contours
                .iter()
                .zip(closed.iter())
                .any(|(pts, &is_closed)| point_near_polyline(p, pts, is_closed, stroke_tol))
        }
        PrimitiveGeom::Text { .. } => {
            if let Some([bx, by, bw, bh]) = primitive_vb_bounds(prim) {
                p[0] >= bx - 2.0
                    && p[0] <= bx + bw + 2.0
                    && p[1] >= by - 2.0
                    && p[1] <= by + bh + 2.0
            } else {
                false
            }
        }
    }
}

fn dist_to_segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let ap = [p[0] - a[0], p[1] - a[1]];
    let len2 = ab[0] * ab[0] + ab[1] * ab[1];
    if len2 <= 1e-9 {
        return ap[0].hypot(ap[1]);
    }
    let t = ((ap[0] * ab[0] + ap[1] * ab[1]) / len2).clamp(0.0, 1.0);
    let q = [a[0] + ab[0] * t, a[1] + ab[1] * t];
    (p[0] - q[0]).hypot(p[1] - q[1])
}

fn point_near_polyline(p: [f32; 2], pts: &[[f32; 2]], closed: bool, tol: f32) -> bool {
    if pts.len() < 2 {
        return false;
    }
    for w in pts.windows(2) {
        if dist_to_segment(p, w[0], w[1]) <= tol {
            return true;
        }
    }
    closed && pts.len() >= 3 && dist_to_segment(p, pts[pts.len() - 1], pts[0]) <= tol
}

fn contour_winding(p: [f32; 2], pts: &[[f32; 2]]) -> i32 {
    if pts.len() < 3 {
        return 0;
    }
    let mut wn = 0_i32;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        if a[1] <= p[1] {
            if b[1] > p[1] && (b[0] - a[0]) * (p[1] - a[1]) - (p[0] - a[0]) * (b[1] - a[1]) > 0.0 {
                wn += 1;
            }
        } else if b[1] <= p[1]
            && (b[0] - a[0]) * (p[1] - a[1]) - (p[0] - a[0]) * (b[1] - a[1]) < 0.0
        {
            wn -= 1;
        }
    }
    wn
}

fn point_in_polygon(p: [f32; 2], pts: &[[f32; 2]], rule: FillRule) -> bool {
    let wn = contour_winding(p, pts);
    match rule {
        FillRule::NonZero => wn != 0,
        FillRule::EvenOdd => wn.abs() % 2 == 1,
    }
}

fn point_in_contours(p: [f32; 2], contours: &[Vec<[f32; 2]>], rule: FillRule) -> bool {
    let wn: i32 = contours.iter().map(|c| contour_winding(p, c)).sum();
    match rule {
        FillRule::NonZero => wn != 0,
        FillRule::EvenOdd => wn.abs() % 2 == 1,
    }
}

fn primitive_vb_bounds(prim: &CompiledPrimitive) -> Option<[f32; 4]> {
    match &prim.geom {
        PrimitiveGeom::Rect { x, y, w, h, .. } => Some([*x, *y, *w, *h]),
        PrimitiveGeom::Circle { cx, cy, rx, ry } => {
            Some([*cx - *rx, *cy - *ry, *rx * 2.0, *ry * 2.0])
        }
        PrimitiveGeom::Line { points, .. } => {
            if points.is_empty() {
                return None;
            }
            let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
            let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
            for &[x, y] in points {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
            Some([
                min_x,
                min_y,
                (max_x - min_x).max(1.0),
                (max_y - min_y).max(1.0),
            ])
        }
        PrimitiveGeom::Path { bounds, .. } => *bounds,
        PrimitiveGeom::Text {
            x, y, align, size, ..
        } => {
            let est_w = (prim.label.chars().count().max(1) as f32 * (*size * 0.62) + 8.0)
                .clamp(16.0, 320.0);
            let est_h = (*size * 1.35).max(14.0);
            let left = match align {
                DrawTextAlign::Left => *x,
                DrawTextAlign::Center => *x - est_w * 0.5,
                DrawTextAlign::Right => *x - est_w,
            };
            Some([left, *y - est_h * 0.5, est_w, est_h])
        }
    }
}

fn primitive_anchor_point(prim: &CompiledPrimitive) -> Option<[f32; 2]> {
    match &prim.geom {
        PrimitiveGeom::Line { points, .. } if !points.is_empty() => Some(points[points.len() / 2]),
        PrimitiveGeom::Path { contours, .. } => {
            let first = contours.first()?;
            if first.is_empty() {
                None
            } else {
                Some(first[first.len() / 2])
            }
        }
        _ => primitive_vb_bounds(prim).map(|[x, y, w, h]| [x + w * 0.5, y + h * 0.5]),
    }
}

// --- Widget builder ----------------------------------------------------------------------

/// Renders a [`NodeKind::Drawing`] container with Rune custom painting, theme face colors,
/// pointer hit-testing, positioned `DrawText` overlays, and keyboard-focusable accessible
/// fallbacks.
#[allow(clippy::too_many_arguments)]
pub(super) fn drawing_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let n = &doc.nodes[idx];
    let key = node_key(plugin, &n.id, idx);
    let compiled = Rc::new(compile_drawing(t, doc, idx));
    // Account for visited primitive children in the panel render budget.
    *budget = budget.saturating_sub(compiled.primitives.len());

    let tone = if n.face == Face::Default {
        t.accent
    } else {
        drawing_face_color(t, n.face)
    };
    let summary = accessible_summary(&compiled);
    let label = a11y_label(&n.text, &n.id);

    // Give the viewport the same intrinsic width used for its first-frame labels.
    // A wide panel centers it. Narrow panels can shrink it and report their exact
    // width on layout. Never let an extreme aspect ratio allocate a huge surface.
    let fit_width = (compiled.vw * compiled.display_h / compiled.vh).clamp(32.0, 1200.0);
    let measured = bindings
        .inputs
        .and_then(|inp| inp.drawing_size(&key))
        .unwrap_or([fit_width, compiled.display_h]);
    let vt = ViewTransform::from_bounds(compiled.vw, compiled.vh, measured);

    let paint_scene = Rc::clone(&compiled);
    let mut canvas_el = canvas_with(move |size, _scale| paint_drawing(&paint_scene, size))
        .key(format!("{key}:canvas"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .role("img")
        .label(label.clone())
        .description(summary.clone());

    let has_any_action =
        compiled.action.is_some() || compiled.primitives.iter().any(|p| p.action.is_some());
    if has_any_action {
        let hit_scene = Rc::clone(&compiled);
        let dispatch = bindings.dispatch;
        let plugin_drag = plugin.to_owned();
        canvas_el = canvas_el.cursor(Cursor::Pointer).on_drag(
            move |s: &mut S, d: &mut Drag, _tx: &mut Tx| {
                if d.phase != Phase::Up || d.cancelled() {
                    return;
                }
                if d.dx.hypot(d.dy) > CLICK_SLOP {
                    return;
                }
                if let Some(action) = hit_test_drawing(&hit_scene, [d.w, d.h], [d.x, d.y]) {
                    (dispatch)(s, plugin_drag.clone(), action);
                }
            },
        );
    }

    if let Some(bg_action) = compiled.action.clone() {
        let dispatch = bindings.dispatch;
        let plugin_key = plugin.to_owned();
        canvas_el = canvas_el
            .focusable(true)
            .keyboard_focus_only()
            .focus_ring(1.5, 1.0, tone)
            .on_key(move |s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
                let activate =
                    matches!(ev.key, Key::Enter) || matches!(&ev.key, Key::Text(t) if t == " ");
                if activate && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.cmd {
                    (dispatch)(s, plugin_key.clone(), bg_action.clone());
                    return true;
                }
                false
            });
    }

    let mut viewport = el()
        .key(format!("{key}:viewport"))
        .w_full()
        .max_w(fit_width)
        .min_w(0.0)
        .h(compiled.display_h)
        .radius(6.0)
        .fill(t.bg)
        .border(
            1.0,
            if n.active {
                tone.alpha(0.75)
            } else {
                t.hairline
            },
        )
        .clip_rounded(6.0)
        .child(canvas_el);

    if let Some(inputs_mut) = bindings.inputs_mut {
        let size_key = key.clone();
        viewport = viewport.on_layout(move |s: &mut S, rect: [f32; 4]| {
            let [_, _, w, h] = rect;
            if w > 0.0 && h > 0.0 {
                (inputs_mut)(s).set_drawing_size(&size_key, [w, h]);
            }
        });
    }

    let canvas_area = (measured[0] * measured[1]).max(1.0);
    for prim in &compiled.primitives {
        match &prim.geom {
            PrimitiveGeom::Text {
                x,
                y,
                align,
                size,
                weight,
                mono,
            } => {
                let [cx, cy] = vt.to_canvas([*x, *y]);
                let font_size = (*size * vt.scale.clamp(0.75, 1.35)).clamp(8.5, 36.0);
                let est_w = (prim.label.chars().count().max(1) as f32 * (font_size * 0.62) + 12.0)
                    .clamp(24.0, measured[0].max(40.0));
                let est_h = (font_size * 1.45).max(16.0);
                let left = match align {
                    DrawTextAlign::Left => cx,
                    DrawTextAlign::Center => cx - est_w * 0.5,
                    DrawTextAlign::Right => cx - est_w,
                }
                .clamp(0.0, (measured[0] - est_w).max(0.0));
                let top = (cy - est_h * 0.5).clamp(0.0, (measured[1] - est_h).max(0.0));

                let mut style = TextStyle::new(font_size, *weight);
                if *mono {
                    style = style.mono();
                }
                let txt = text(prim.label.clone())
                    .font(style)
                    .color(prim.color)
                    .text_stroke(2.5, t.bg)
                    .min_w(0.0)
                    .truncate();

                let mut holder = row()
                    .key(node_key(plugin, &prim.id, prim.node_idx))
                    .absolute(left, top)
                    .w(est_w)
                    .h(est_h)
                    .px(3.0)
                    .radius(4.0)
                    .center_y();
                holder = match align {
                    DrawTextAlign::Left => holder,
                    DrawTextAlign::Center => holder.justify_center(),
                    DrawTextAlign::Right => holder.justify_end(),
                };
                if prim.active {
                    holder = holder
                        .fill(prim.color.alpha(if t.dark { 0.18 } else { 0.14 }))
                        .border(1.0, prim.color.alpha(0.55));
                }
                if let Some(action) = prim.action.clone() {
                    let dispatch = bindings.dispatch;
                    let plugin_p = plugin.to_owned();
                    holder = holder
                        .role("button")
                        .label(a11y_label(&prim.label, &prim.id))
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .keyboard_focus_only()
                        .press_on_return()
                        .focus_ring(1.5, 1.0, prim.color)
                        .on_press(move |s: &mut S| {
                            (dispatch)(s, plugin_p.clone(), action.clone());
                        });
                    if !prim.detail.is_empty() {
                        holder = holder.description(prim.detail.clone());
                    }
                }
                let node_ref = &doc.nodes[prim.node_idx];
                viewport =
                    viewport.child(inspectable(holder.child(txt), plugin, node_ref, bindings));
            }
            _ => {
                let Some(action) = prim.action.clone() else {
                    continue;
                };
                let Some([vx, vy, vw_p, vh_p]) = primitive_vb_bounds(prim) else {
                    continue;
                };
                let [sx, sy] = vt.to_canvas([vx, vy]);
                let sw_p = vw_p * vt.scale;
                let sh_p = vh_p * vt.scale;

                // Keep compact shapes tightly overlaid; for large open lines/paths spanning
                // much of the canvas, anchor the focusable accessible button at the shape's
                // midpoint so empty concave interiors never steal pointer clicks from siblings.
                let is_large_non_box = matches!(
                    prim.geom,
                    PrimitiveGeom::Line { .. } | PrimitiveGeom::Path { .. }
                ) && (sw_p * sh_p) > canvas_area * 0.4;

                let (left, top, bw, bh, radius) = if is_large_non_box {
                    let anchor = primitive_anchor_point(prim)
                        .map(|p| vt.to_canvas(p))
                        .unwrap_or([sx + sw_p * 0.5, sy + sh_p * 0.5]);
                    let sz = 24.0_f32;
                    (
                        (anchor[0] - sz * 0.5).clamp(0.0, (measured[0] - sz).max(0.0)),
                        (anchor[1] - sz * 0.5).clamp(0.0, (measured[1] - sz).max(0.0)),
                        sz,
                        sz,
                        sz * 0.5,
                    )
                } else {
                    let bw = sw_p.max(MIN_HIT_TARGET);
                    let bh = sh_p.max(MIN_HIT_TARGET);
                    let cx = sx + sw_p * 0.5;
                    let cy = sy + sh_p * 0.5;
                    let r = match prim.geom {
                        PrimitiveGeom::Circle { .. } => bw.min(bh) * 0.5,
                        PrimitiveGeom::Rect { radius, .. } => {
                            (radius * vt.scale).min(bw.min(bh) * 0.5)
                        }
                        _ => 4.0,
                    };
                    (
                        (cx - bw * 0.5).clamp(0.0, (measured[0] - bw).max(0.0)),
                        (cy - bh * 0.5).clamp(0.0, (measured[1] - bh).max(0.0)),
                        bw,
                        bh,
                        r,
                    )
                };

                let dispatch = bindings.dispatch;
                let plugin_p = plugin.to_owned();
                let hit_scene = Rc::clone(&compiled);
                let mut hit = el()
                    .key(node_key(plugin, &prim.id, prim.node_idx))
                    .absolute(left, top)
                    .size(bw, bh)
                    .radius(radius)
                    .role("button")
                    .label(a11y_label(&prim.label, &prim.id))
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .keyboard_focus_only()
                    .press_on_return()
                    .focus_ring(1.5, 1.0, prim.color)
                    .on_press(move |s: &mut S, tx: &mut Tx| {
                        // Focus and assistive activation target the whole control.
                        // A pointer inside its bounding box may be in a hole or
                        // over a different path, so use the drawing's geometry.
                        let picked = match tx.press_point() {
                            Some(p) => {
                                hit_test_drawing(&hit_scene, measured, [left + p.x, top + p.y])
                            }
                            None => Some(action.clone()),
                        };
                        if let Some(picked) = picked {
                            (dispatch)(s, plugin_p.clone(), picked);
                        }
                    });
                if !prim.detail.is_empty() {
                    hit = hit.description(prim.detail.clone());
                }
                let node_ref = &doc.nodes[prim.node_idx];
                viewport = viewport.child(inspectable(hit, plugin, node_ref, bindings));
            }
        }
    }

    let mut card = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(if surface.is_canvas() { 14.0 } else { 10.0 })
        .py(if surface.is_canvas() { 12.0 } else { 9.0 })
        .gap(8.0)
        .radius(9.0)
        .fill(t.surface_alt)
        .border(
            1.0,
            if n.active {
                tone.alpha(0.6)
            } else {
                t.border.alpha(0.8)
            },
        )
        .role("figure")
        .label(label)
        .description(summary)
        .motion(motion::SNAPPY);

    if !n.text.is_empty() || !n.detail.is_empty() {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(n.text.clone())
                        .font(TextStyle::new(
                            if surface.is_canvas() { 12.5 } else { 11.5 },
                            650.0,
                        ))
                        .color(t.text)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
                .children((!n.detail.is_empty()).then(|| {
                    text(n.detail.clone())
                        .font(TextStyle::new(10.5, 500.0).mono())
                        .color(t.muted)
                        .min_w(0.0)
                        .truncate()
                })),
        );
    }

    card.child(row().w_full().min_w(0.0).justify_center().child(viewport))
}

#[cfg(test)]
mod tests {
    use rune::{App, AppSpec, Cx, Env, Key, KeyEvent, Mods, Runtime};
    use zeile_protocol::{Action, Face, LAYOUT_CANVAS, LAYOUT_SIDEBAR, UiDocument, UiNode};

    use super::*;
    use crate::panel::{CanvasChrome, PanelInputs, render_canvas_for, render_document_for};
    use crate::theme::{Theme, ThemePalette};

    fn sample_drawing_doc(layout: &str, with_detail: bool) -> UiDocument {
        let mut rect0 = UiNode::draw_rect("bar-0", 20, 60, 48, 90, 6, Face::Accent);
        rect0.value = 2;
        rect0.max = 75;
        rect0.text = "Parse: 42us".into();
        rect0.action = Some(Action::new("select").with_int(0));
        rect0.active = true;

        let mut rect1 = UiNode::draw_rect("bar-1", 92, 40, 48, 110, 6, Face::Warning);
        rect1.value = 1;
        rect1.max = 50;
        rect1.text = "Layout: 68us".into();
        rect1.action = Some(Action::new("select").with_int(1));

        let mut circle = UiNode::draw_circle("dot-peak", 200, 70, 18, Face::Success);
        circle.value = 2;
        circle.max = 40;
        circle.text = "Peak marker".into();
        circle.detail = "Highest stage".into();
        circle.action = Some(Action::new("inspect").with_text("peak"));

        let mut line = UiNode::draw_line("grid", vec![10, 150, 310, 150], Face::Muted, 1);
        line.indent = 4;

        let mut poly = UiNode::draw_line(
            "diamond",
            vec![260, 45, 290, 70, 260, 95, 230, 70],
            Face::Keyword,
            2,
        );
        poly.max = 30;
        poly.text = "Gateway".into();
        poly.action = Some(Action::new("gateway"));

        let mut path = UiNode::draw_path(
            "ring",
            "M 276 130 A 20 20 0 1 0 236 130 A 20 20 0 1 0 276 130 Z M 266 130 A 10 10 0 1 0 246 130 A 10 10 0 1 0 266 130 Z",
            "Target ring",
            Face::Heading,
        );
        path.values = vec![1]; // EvenOdd hole
        path.max = 60;
        path.value = 1;
        path.action = Some(Action::new("ring_hit"));

        let mut lbl = UiNode::draw_text("note", 160, 18, "Frame Budget", Face::Default);
        lbl.values = vec![160, 18, 1];
        lbl.value = 12;
        lbl.action = Some(Action::new("header_note"));

        let mut drawing = UiNode::drawing("chart", 320, 180, "Latency", vec![1, 2, 3, 4, 5, 6, 7]);
        drawing.indent = 200;
        if with_detail {
            drawing.detail = "Live stage breakdown".into();
        }
        drawing.action = Some(Action::new("canvas_pick"));

        UiDocument {
            roots: vec![0],
            nodes: vec![drawing, rect0, rect1, circle, line, poly, path, lbl],
            layout: layout.to_owned(),
            ..UiDocument::default()
        }
    }

    struct DrawingHarness {
        theme: Theme,
        plugin: String,
        doc: UiDocument,
        inputs: PanelInputs,
        actions: Vec<(String, Action)>,
        canvas: bool,
    }

    fn harness_view(s: &DrawingHarness, _cx: &mut Cx<DrawingHarness>) -> El {
        let bindings = PanelBindings {
            inputs: Some(&s.inputs),
            inputs_mut: Some(|st: &mut DrawingHarness| &mut st.inputs),
            inspect: None,
            dispatch: |st: &mut DrawingHarness, plugin, action| {
                st.actions.push((plugin, action));
            },
        };
        let body = if s.canvas {
            render_canvas_for(
                &s.theme,
                &s.plugin,
                &s.doc,
                bindings,
                &CanvasChrome::default(),
            )
        } else {
            col()
                .w(360.0)
                .h_full()
                .padding(12.0)
                .child(render_document_for(&s.theme, &s.plugin, &s.doc, bindings))
        };
        col().w_full().h_full().fill(s.theme.bg).child(body)
    }

    fn runtime_for(
        palette: ThemePalette,
        canvas: bool,
        with_detail: bool,
    ) -> Runtime<DrawingHarness> {
        let layout = if canvas {
            LAYOUT_CANVAS
        } else {
            LAYOUT_SIDEBAR
        };
        let harness = DrawingHarness {
            theme: Theme::from_palette(&palette),
            plugin: "vec".into(),
            doc: sample_drawing_doc(layout, with_detail),
            inputs: PanelInputs::default(),
            actions: Vec::new(),
            canvas,
        };
        let spec = AppSpec::new(
            "drawing-test",
            (960.0, 640.0),
            || unreachable!(),
            harness_view,
        );
        let mut rt = App::new(spec)
            .init(move || harness)
            .headless_runtime((960.0, 640.0), Env::new(true, 1.0));
        rt.frame(0.0);
        if canvas {
            let rect = |k| {
                rt.elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(k))
                    .unwrap()
                    .rect
            };
            let [x, _, w, _] = rect("vec:chart:canvas");
            let [lx, _, lw, _] = rect("vec:note");
            assert!(
                (x + w / 2.0 - lx - lw / 2.0).abs() < 1.5,
                "centered label must align on the first frame"
            );
        }
        rt.frame(1.0 / 60.0);
        rt.frame(2.0 / 60.0);
        rt
    }

    #[test]
    fn paint_drawing_emits_vector_ops_and_adapts_to_theme() {
        let doc = sample_drawing_doc(LAYOUT_SIDEBAR, true);
        let dark = Theme::from_palette(&ThemePalette::dark());
        let light = Theme::from_palette(&ThemePalette::light());

        let compiled_dark = compile_drawing(&dark, &doc, 0);
        let compiled_light = compile_drawing(&light, &doc, 0);
        let shape_dark = paint_drawing(&compiled_dark, [320.0, 200.0]);
        let shape_light = paint_drawing(&compiled_light, [320.0, 200.0]);

        assert!(
            shape_dark.ops.len() >= 10,
            "expected fills, strokes, dashes, paths, and active halo; got {} ops",
            shape_dark.ops.len()
        );
        assert_ne!(
            shape_dark, shape_light,
            "switching dark/light themes must recolor vector primitives"
        );
    }

    #[test]
    fn hit_test_resolves_geometry_evenodd_holes_and_background_coords() {
        let doc = sample_drawing_doc(LAYOUT_SIDEBAR, true);
        let theme = Theme::from_palette(&ThemePalette::dark());
        let compiled = compile_drawing(&theme, &doc, 0);
        let size = [320.0, 180.0];

        // Hit bar-0 rect.
        assert_eq!(
            hit_test_drawing(&compiled, size, [40.0, 100.0]),
            Some(Action::new("select").with_int(0))
        );
        // Hit circle center.
        assert_eq!(
            hit_test_drawing(&compiled, size, [200.0, 70.0]),
            Some(Action::new("inspect").with_text("peak"))
        );
        // Hit filled diamond polygon interior.
        assert_eq!(
            hit_test_drawing(&compiled, size, [260.0, 70.0]),
            Some(Action::new("gateway"))
        );
        // Hit EvenOdd ring band at (271, 130) -> hits ring.
        assert_eq!(
            hit_test_drawing(&compiled, size, [271.0, 130.0]),
            Some(Action::new("ring_hit"))
        );
        // Hit empty EvenOdd hole center at (256, 130) -> falls through to Drawing background!
        assert_eq!(
            hit_test_drawing(&compiled, size, [256.0, 130.0]),
            Some(Action::new("canvas_pick").with_text("256,130"))
        );
        // Hit open background at (8, 8) -> Drawing background with clamped viewBox coords.
        assert_eq!(
            hit_test_drawing(&compiled, size, [8.0, 8.0]),
            Some(Action::new("canvas_pick").with_text("8,8"))
        );
    }

    #[test]
    fn accessible_summary_provides_fallback_when_detail_is_empty() {
        let theme = Theme::from_palette(&ThemePalette::dark());
        let explicit = compile_drawing(&theme, &sample_drawing_doc(LAYOUT_SIDEBAR, true), 0);
        assert_eq!(accessible_summary(&explicit), "Live stage breakdown");

        let fallback = compile_drawing(&theme, &sample_drawing_doc(LAYOUT_SIDEBAR, false), 0);
        let summary = accessible_summary(&fallback);
        assert!(summary.contains("320x180"), "{summary}");
        assert!(summary.contains("7 shapes"), "{summary}");
        assert!(summary.contains("6 interactive"), "{summary}");
        assert!(summary.contains("Parse: 42us"), "{summary}");
    }

    #[test]
    fn headless_runtime_paints_vector_instances_dispatches_actions_and_exposes_a11y() {
        for canvas in [false, true] {
            let mut rt = runtime_for(ThemePalette::dark(), canvas, false);

            // Real Rune custom painting emits GPU instances for the canvas element.
            let painted_dark = rt
                .paint_subtree_at_scale("vec:chart:canvas", 1.0)
                .expect("canvas subtree paints");
            assert!(
                !painted_dark.instances.is_empty(),
                "Rune canvas must emit painted vector instances (canvas={canvas})"
            );

            // Compare against light theme painted instances.
            let mut rt_light = runtime_for(ThemePalette::light(), canvas, false);
            let painted_light = rt_light
                .paint_subtree_at_scale("vec:chart:canvas", 1.0)
                .expect("light canvas subtree paints");
            assert!(
                !painted_light.instances.is_empty(),
                "light canvas must emit painted instances"
            );
            assert_ne!(
                format!("{:?}", painted_dark.instances),
                format!("{:?}", painted_light.instances),
                "light and dark themes must produce distinct painted vector instances"
            );

            // Verify accessibility roles on container, canvas, and interactive primitives.
            let elems = rt.elements();
            let role_of = |k: &str| {
                elems
                    .iter()
                    .find(|e| e.key.as_deref() == Some(k))
                    .map(|e| e.role)
            };
            assert_eq!(role_of("vec:chart"), Some("figure"));
            assert_eq!(role_of("vec:chart:canvas"), Some("img"));
            assert_eq!(role_of("vec:bar-0"), Some("button"));
            assert_eq!(role_of("vec:bar-1"), Some("button"));
            assert_eq!(role_of("vec:dot-peak"), Some("button"));
            assert_eq!(role_of("vec:note"), Some("button"));

            // Clicking an interactive primitive dispatches its exact action.
            rt.click("vec:bar-1");
            rt.frame(3.0 / 60.0);
            assert_eq!(
                rt.state.actions.last(),
                Some(&("vec".into(), Action::new("select").with_int(1))),
                "clicking bar-1 must dispatch select(1) (canvas={canvas})"
            );

            // Clicking an interactive DrawText label dispatches its action.
            rt.click("vec:note");
            rt.frame(4.0 / 60.0);
            assert_eq!(
                rt.state.actions.last(),
                Some(&("vec".into(), Action::new("header_note"))),
                "clicking DrawText note must dispatch header_note (canvas={canvas})"
            );

            // Keyboard focus + Enter activates interactive primitives cleanly.
            rt.update(|_, tx| tx.focus("vec:dot-peak", true));
            rt.frame(5.0 / 60.0);
            rt.key(KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            });
            rt.frame(6.0 / 60.0);
            assert_eq!(
                rt.state.actions.last(),
                Some(&("vec".into(), Action::new("inspect").with_text("peak"))),
                "Enter on focused circle overlay must dispatch inspect(peak) (canvas={canvas})"
            );

            // Clicking empty background of the canvas dispatches Drawing.action once with viewBox coords.
            let before_bg = rt.state.actions.len();
            let vp = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("vec:chart:canvas"))
                .expect("canvas rect")
                .rect;
            let vt = ViewTransform::from_bounds(320.0, 180.0, [vp[2], vp[3]]);
            for (x, expected) in [(256.0, "canvas_pick"), (271.0, "ring_hit")] {
                let [px, py] = vt.to_canvas([x, 130.0]);
                rt.pointer_down(vp[0] + px, vp[1] + py);
                rt.pointer_up(vp[0] + px, vp[1] + py);
                rt.frame(6.5 / 60.0);
                assert_eq!(rt.state.actions.last().unwrap().1.name, expected);
            }
            assert_eq!(rt.state.actions.len(), before_bg + 2);
            let before_bg = rt.state.actions.len();
            let bg_x = vp[0] + 6.0;
            let bg_y = vp[1] + 6.0;
            rt.pointer_down(bg_x, bg_y);
            rt.pointer_up(bg_x, bg_y);
            rt.frame(7.0 / 60.0);
            assert_eq!(
                rt.state.actions.len(),
                before_bg + 1,
                "canvas background click must dispatch exactly once (no double dispatch)"
            );
            let last = rt.state.actions.last().expect("background click action");
            assert_eq!(last.0, "vec");
            assert_eq!(last.1.name, "canvas_pick");
            assert!(
                last.1.text_arg.contains(','),
                "background click must populate viewBox x,y coordinates, got {:?}",
                last.1.text_arg
            );

            // Keyboard focus + Enter on the canvas activates Drawing.action unchanged.
            rt.update(|_, tx| tx.focus("vec:chart:canvas", true));
            rt.frame(8.0 / 60.0);
            rt.key(KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            });
            rt.frame(9.0 / 60.0);
            assert_eq!(
                rt.state.actions.last(),
                Some(&("vec".into(), Action::new("canvas_pick"))),
                "Enter on focused Drawing canvas must dispatch container action unchanged"
            );

            // Verify on_layout recorded the viewport size in PanelInputs.
            assert!(
                rt.state.inputs.drawing_size("vec:chart").is_some(),
                "on_layout must record measured viewport size"
            );
        }
    }
}
