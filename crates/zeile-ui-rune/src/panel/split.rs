//! User-resizable split layouts (`NodeKind::Split`) inside plugin panels.
//!
//! A split lays 2 to 8 panes side by side or stacked, with a draggable, focusable gutter
//! between each pair. Splits nest: a pane that is itself a split fills its pane. The host
//! keeps the live pane fractions in [`PanelInputs`] (per panel, so sidebar, canvas and each
//! detached window resize independently) and reports a finished resize to the plugin
//! through the split's optional action.

use rune::tok::motion;
use rune::{Cursor, Drag, El, Key, KeyEvent, Orientation, Phase, ScrollSpec, Tx, col, el, row};
use zeile_protocol::abi::SplitAxis;
use zeile_protocol::{Action, MAX_UI_DEPTH, NodeKind, UiDocument, UiNode};

use super::{PanelBindings, PanelInputs, Surface, a11y_label, mark_node, node_key, render_node};
use crate::theme::Theme;

/// Thickness of a gutter's grab area in points; a 1pt hairline sits in its middle.
pub(super) const GUTTER: f32 = 8.0;
/// Points one arrow press moves a focused gutter; Shift moves four times as far.
const KEY_STEP: f32 = 16.0;
/// Height of a stacked split that sets no `indent`, per surface.
const SIDEBAR_STACK_H: f32 = 360.0;
const CANVAS_STACK_H: f32 = 520.0;

/// Host-side state of one mounted split.
#[derive(Debug, Clone, Default)]
pub(super) struct SplitEntry {
    /// Fractions the plugin last asked for; a change resets [`Self::live`].
    synced: Vec<f32>,
    /// Fractions currently drawn.
    live: Vec<f32>,
    /// Pane space along the axis in points (gutters excluded), from the last layout.
    extent: f32,
    /// Fractions when the current drag started, so Escape can restore them.
    drag_start: Option<Vec<f32>>,
}

impl PanelInputs {
    /// Live fractions of split `key`, resynced when the plugin's own fractions changed.
    pub(super) fn split_fractions(&self, key: &str, plugin: &[f32]) -> Vec<f32> {
        self.mounted_splits.borrow_mut().insert(key.to_owned());
        let mut splits = self.splits.borrow_mut();
        let entry = splits.entry(key.to_owned()).or_default();
        if entry.synced != plugin || entry.live.len() != plugin.len() {
            entry.synced = plugin.to_vec();
            entry.live = plugin.to_vec();
            entry.drag_start = None;
        }
        entry.live.clone()
    }

    /// Measured pane space of split `key` along its axis, if laid out yet.
    pub(crate) fn split_extent(&self, key: &str) -> Option<f32> {
        self.splits
            .borrow()
            .get(key)
            .map(|e| e.extent)
            .filter(|e| *e > 1.0)
    }

    /// Live fractions of split `key`, if mounted.
    #[cfg(test)]
    pub(crate) fn split_live(&self, key: &str) -> Option<Vec<f32>> {
        self.splits.borrow().get(key).map(|e| e.live.clone())
    }

    fn split_mut(&mut self, key: &str) -> &mut SplitEntry {
        self.splits.get_mut().entry(key.to_owned()).or_default()
    }
}

/// Moves the boundary after pane `gutter` by `delta` (a fraction of the pane space),
/// keeping both neighbours at least `min` wide. Other panes never move.
pub(super) fn resize_fractions(fracs: &[f32], gutter: usize, delta: f32, min: f32) -> Vec<f32> {
    let mut out = fracs.to_vec();
    if gutter + 1 >= out.len() || !delta.is_finite() {
        return out;
    }
    let pair = out[gutter] + out[gutter + 1];
    let min = min.clamp(0.0, pair / 2.0);
    let first = (out[gutter] + delta).clamp(min, pair - min);
    out[gutter] = first;
    out[gutter + 1] = pair - first;
    out
}

/// Renders a split. `fill` is set for a split that is the direct child of another split's
/// pane: it fills that pane instead of taking its own height.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn split_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
    fill: bool,
) -> El {
    let n = &doc.nodes[idx];
    let key = node_key(plugin, &n.id, idx);
    let axis = n.split_axis();
    let panes = n.children.len();
    let plugin_fracs = n.split_fractions(panes);
    let fracs = bindings.inputs.map_or_else(
        || plugin_fracs.clone(),
        |i| i.split_fractions(&key, &plugin_fracs),
    );
    let extent = bindings.inputs.and_then(|i| i.split_extent(&key));
    let label = a11y_label(&n.text, &n.id);
    let min_px = n.split_min_pane();

    // A split with a definite height lets each pane scroll on its own.
    let height = n.split_height().or(match (fill, axis) {
        (true, _) | (false, SplitAxis::Row) => None,
        (false, SplitAxis::Column) => Some(if surface.is_canvas() {
            CANVAS_STACK_H
        } else {
            SIDEBAR_STACK_H
        }),
    });
    let scrolls = height.is_some() || fill;
    let pad = if surface.is_canvas() { 12.0 } else { 8.0 };

    let mut out = match axis {
        SplitAxis::Row => row(),
        SplitAxis::Column => col(),
    }
    .key(key.clone())
    .w_full()
    .min_w(0.0)
    .label(label.clone())
    .role("group");
    out = match height {
        Some(h) => out.h(h),
        None if fill => out.h_full().min_h(0.0),
        None => out,
    };
    if !fill {
        out = out
            .radius(8.0)
            .fill(t.surface)
            .border(1.0, t.hairline)
            .clip_rounded(8.0);
    }
    if let Some(inputs_mut) = bindings.inputs_mut {
        let layout_key = key.clone();
        out = out.on_layout(move |s: &mut S, rect: [f32; 4]| {
            let [_, _, w, h] = rect;
            let along = match axis {
                SplitAxis::Row => w,
                SplitAxis::Column => h,
            };
            let space = (along - GUTTER * (panes.saturating_sub(1)) as f32).max(0.0);
            let entry = (inputs_mut)(s).split_mut(&layout_key);
            if (entry.extent - space).abs() > 0.5 {
                entry.extent = space;
            }
        });
    }

    let mut kids = Vec::with_capacity(panes * 2);
    for (i, &child) in n.children.iter().enumerate() {
        let frac = fracs.get(i).copied().unwrap_or(0.0).max(0.0001);
        let body = render_pane_child(t, plugin, doc, child, depth + 1, budget, surface, bindings);
        let nested = doc
            .nodes
            .get(child)
            .is_some_and(|c| c.kind == NodeKind::Split);
        let mut pane = match axis {
            SplitAxis::Row => col().grow(frac).min_w(0.0).h_full(),
            SplitAxis::Column => col().grow(frac).min_h(0.0).w_full(),
        }
        .key(format!("{key}:pane{i}"))
        .min_h(0.0);
        // Padding lives inside the pane: a padded flex item would add its padding to the
        // zero flex basis and skew the shares.
        let body = if nested {
            body
        } else {
            col().w_full().min_w(0.0).padding(pad).gap(6.0).child(body)
        };
        if scrolls && !nested {
            pane = pane.scroll(ScrollSpec::default());
        }
        kids.push(pane.child(body));
        if i + 1 < panes {
            kids.push(gutter(
                t,
                plugin,
                n,
                &key,
                i,
                &fracs,
                &plugin_fracs,
                extent,
                min_px,
                &label,
                bindings,
            ));
        }
    }
    out.children(kids)
}

/// Renders a pane's content. A nested split takes the `fill` path; everything else is an
/// ordinary panel node.
#[allow(clippy::too_many_arguments)]
fn render_pane_child<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let Some(node) = doc.nodes.get(idx) else {
        return el();
    };
    if node.kind != NodeKind::Split {
        return render_node(t, plugin, doc, idx, depth, budget, surface, bindings);
    }
    if depth > MAX_UI_DEPTH || *budget == 0 {
        return el();
    }
    *budget -= 1;
    let built = split_widget(t, plugin, doc, idx, depth, budget, surface, bindings, true);
    mark_node(built, plugin, doc, idx, bindings)
}

/// The gutter after pane `i`: a hairline in a grab area that drags, takes arrow keys when
/// focused, and resets on a double-click or Home.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn gutter<S: 'static>(
    t: &Theme,
    plugin: &str,
    n: &UiNode,
    key: &str,
    i: usize,
    fracs: &[f32],
    plugin_fracs: &[f32],
    extent: Option<f32>,
    min_px: f32,
    label: &str,
    bindings: PanelBindings<'_, S>,
) -> El {
    let axis = n.split_axis();
    let gutter_key = format!("{key}:gutter{i}");
    if let Some(inputs) = bindings.inputs {
        // Arrow keys reach a focused gutter before the editor's own bindings.
        inputs.sliders.borrow_mut().insert(gutter_key.clone());
    }
    let (line, hit) = match axis {
        SplitAxis::Row => (
            el().w(1.0).h_full().fill(t.hairline),
            row().w(GUTTER).h_full().justify_center(),
        ),
        SplitAxis::Column => (
            el().h(1.0).w_full().fill(t.hairline),
            col().h(GUTTER).w_full().justify_center(),
        ),
    };
    let boundary: f32 = fracs.iter().take(i + 1).sum();
    let mut g = hit
        .key(gutter_key)
        .shrink_by(0.0)
        .hover_fill(t.accent_soft)
        .focus_fill(t.accent_soft)
        .focusable(true)
        .keyboard_focus_only()
        .focus_ring(1.5, 0.0, t.accent)
        .cursor(match axis {
            SplitAxis::Row => Cursor::ResizeColumn,
            SplitAxis::Column => Cursor::ResizeRow,
        })
        .role("separator")
        .orientation(match axis {
            SplitAxis::Row => Orientation::Vertical,
            SplitAxis::Column => Orientation::Horizontal,
        })
        .label(format!("Resize {label}"))
        .range_value(f64::from((boundary * 100.0).round()), 0.0, 100.0)
        .help(match axis {
            SplitAxis::Row => {
                "Drag, or focus and press Left/Right · Shift for larger steps · Home resets"
            }
            SplitAxis::Column => {
                "Drag, or focus and press Up/Down · Shift for larger steps · Home resets"
            }
        })
        .motion(motion::SNAPPY)
        .child(line);

    let report = Reporter {
        plugin: plugin.to_owned(),
        action: n.action.clone(),
        dispatch: bindings.dispatch,
    };
    let min_frac = move |space: f32| if space > 1.0 { min_px / space } else { 0.05 };

    // Keyboard: arrows along the axis move the boundary; Home resets the whole split.
    {
        let key = key.to_owned();
        let fallback = fracs.to_vec();
        let plugin_fracs = plugin_fracs.to_vec();
        let report = report.clone();
        let inputs_mut = bindings.inputs_mut;
        g = g.on_key(move |s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
            let m = ev.mods;
            if m.ctrl || m.cmd || m.logo || m.alt {
                return false;
            }
            let step = if m.shift { 4.0 * KEY_STEP } else { KEY_STEP };
            let dir = match (axis, &ev.key) {
                (SplitAxis::Row, Key::Left) | (SplitAxis::Column, Key::Up) => -1.0,
                (SplitAxis::Row, Key::Right) | (SplitAxis::Column, Key::Down) => 1.0,
                (_, Key::Home) => {
                    if let Some(inputs_mut) = inputs_mut {
                        (inputs_mut)(s).split_mut(&key).live = plugin_fracs.clone();
                    }
                    report.send(s, -1, &plugin_fracs);
                    return true;
                }
                _ => return false,
            };
            let (current, space) = match inputs_mut {
                Some(inputs_mut) => {
                    let e = (inputs_mut)(s).split_mut(&key);
                    let current = if e.live.len() == fallback.len() {
                        e.live.clone()
                    } else {
                        fallback.clone()
                    };
                    (current, e.extent)
                }
                None => (fallback.clone(), extent.unwrap_or(0.0)),
            };
            let delta = if space > 1.0 {
                step / space
            } else {
                0.02 * step / KEY_STEP
            };
            let next = resize_fractions(&current, i, dir * delta, min_frac(space));
            if next != current {
                if let Some(inputs_mut) = inputs_mut {
                    (inputs_mut)(s).split_mut(&key).live = next.clone();
                }
                report.send(s, i as i64, &next);
            }
            true
        });
    }

    // Pointer: drag the boundary; Escape restores it; a double-click resets the split.
    let key = key.to_owned();
    let fallback = fracs.to_vec();
    let plugin_fracs = plugin_fracs.to_vec();
    let inputs_mut = bindings.inputs_mut;
    g.on_drag(move |s: &mut S, d: &mut Drag, _tx: &mut Tx| {
        if d.phase == Phase::Down {
            if d.clicks >= 2 {
                if let Some(inputs_mut) = inputs_mut {
                    let e = (inputs_mut)(s).split_mut(&key);
                    e.live = plugin_fracs.clone();
                    e.drag_start = None;
                }
                report.send(s, -1, &plugin_fracs);
                return;
            }
            if let Some(inputs_mut) = inputs_mut {
                let e = (inputs_mut)(s).split_mut(&key);
                let start = if e.live.len() == fallback.len() {
                    e.live.clone()
                } else {
                    fallback.clone()
                };
                e.drag_start = Some(start);
            }
            return;
        }
        let travel = match axis {
            SplitAxis::Row => d.dx,
            SplitAxis::Column => d.dy,
        };
        let (start, space) = match inputs_mut {
            Some(inputs_mut) => {
                let e = (inputs_mut)(s).split_mut(&key);
                (
                    e.drag_start.clone().unwrap_or_else(|| fallback.clone()),
                    e.extent,
                )
            }
            None => (fallback.clone(), extent.unwrap_or(0.0)),
        };
        let next = if d.cancelled() || space <= 1.0 {
            start.clone()
        } else {
            resize_fractions(&start, i, travel / space, min_frac(space))
        };
        if let Some(inputs_mut) = inputs_mut {
            let e = (inputs_mut)(s).split_mut(&key);
            e.live = next.clone();
            if d.phase == Phase::Up || d.cancelled() {
                e.drag_start = None;
            }
        }
        if d.phase == Phase::Up && !d.cancelled() && next != start {
            report.send(s, i as i64, &next);
        }
    })
}

/// Sends a finished resize to the plugin, when the split has an action.
struct Reporter<S: 'static> {
    plugin: String,
    action: Option<Action>,
    dispatch: fn(&mut S, String, Action),
}

impl<S: 'static> Clone for Reporter<S> {
    fn clone(&self) -> Self {
        Self {
            plugin: self.plugin.clone(),
            action: self.action.clone(),
            dispatch: self.dispatch,
        }
    }
}

impl<S: 'static> Reporter<S> {
    fn send(&self, s: &mut S, gutter: i64, fracs: &[f32]) {
        if let Some(action) = &self.action {
            let mut sent = action.clone();
            sent.int_arg = gutter;
            sent.text_arg = UiNode::split_weights_text(fracs);
            (self.dispatch)(s, self.plugin.clone(), sent);
        }
    }
}

#[cfg(test)]
mod tests {
    use rune::{App, AppSpec, Cx, Env, Key, KeyEvent, Mods, Runtime};
    use zeile_protocol::{Action, LAYOUT_CANVAS, LAYOUT_SIDEBAR, NodeKind, UiDocument, UiNode};

    use super::*;
    use crate::panel::{CanvasChrome, render_canvas_for, render_document_for};
    use crate::theme::{Theme, ThemePalette};

    /// `outer` (side by side): a list pane and `inner` (stacked) with two text panes.
    fn nested_doc(layout: &str) -> UiDocument {
        let mut outer = UiNode::split("outer", SplitAxis::Row, vec![1, 2]);
        outer.text = "Workspace".into();
        outer.indent = 320;
        outer.action = Some(Action::new("resize").with_text("outer"));
        let mut inner = UiNode::split("inner", SplitAxis::Column, vec![3, 4]);
        inner.values = vec![1, 3];
        inner.action = Some(Action::new("resize"));
        UiDocument {
            roots: vec![0],
            nodes: vec![
                outer,
                UiNode::list_item("files", "main.rs", "src"),
                inner,
                UiNode {
                    text: "Preview".into(),
                    ..UiNode::new("top", NodeKind::Text)
                },
                UiNode {
                    text: "Log".into(),
                    ..UiNode::new("bottom", NodeKind::Text)
                },
            ],
            layout: layout.to_owned(),
            ..UiDocument::default()
        }
    }

    struct Harness {
        theme: Theme,
        doc: UiDocument,
        inputs: PanelInputs,
        actions: Vec<(String, Action)>,
        canvas: bool,
    }

    fn view(s: &Harness, _cx: &mut Cx<Harness>) -> El {
        s.inputs.begin_frame();
        let bindings = PanelBindings {
            inputs: Some(&s.inputs),
            inputs_mut: Some(|st: &mut Harness| &mut st.inputs),
            inspect: None,
            dispatch: |st: &mut Harness, plugin, action| st.actions.push((plugin, action)),
        };
        let body = if s.canvas {
            render_canvas_for(&s.theme, "p", &s.doc, bindings, &CanvasChrome::default())
        } else {
            col()
                .w(400.0)
                .h_full()
                .padding(12.0)
                .child(render_document_for(&s.theme, "p", &s.doc, bindings))
        };
        s.inputs.end_frame();
        col().w_full().h_full().fill(s.theme.bg).child(body)
    }

    fn runtime(canvas: bool) -> Runtime<Harness> {
        let layout = if canvas {
            LAYOUT_CANVAS
        } else {
            LAYOUT_SIDEBAR
        };
        let harness = Harness {
            theme: Theme::from_palette(&ThemePalette::dark()),
            doc: nested_doc(layout),
            inputs: PanelInputs::default(),
            actions: Vec::new(),
            canvas,
        };
        let spec = AppSpec::new("split-test", (960.0, 640.0), || unreachable!(), view);
        let mut rt = App::new(spec)
            .init(move || harness)
            .headless_runtime((960.0, 640.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    fn rect(rt: &Runtime<Harness>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("no element `{key}`"))
            .rect
    }

    fn press(rt: &mut Runtime<Harness>, key: Key, shift: bool, at: f64) {
        rt.key(KeyEvent {
            key,
            mods: Mods {
                shift,
                ..Mods::default()
            },
        });
        rt.frame(at);
    }

    #[test]
    fn resizing_moves_only_the_neighbours_and_respects_the_minimum() {
        let f = [0.25, 0.25, 0.5];
        assert_eq!(resize_fractions(&f, 0, 0.1, 0.05), vec![0.35, 0.15, 0.5]);
        // Clamped so the second pane keeps its minimum.
        let clamped = resize_fractions(&f, 0, 0.4, 0.1);
        assert!((clamped[0] - 0.4).abs() < 1e-6 && (clamped[1] - 0.1).abs() < 1e-6);
        assert_eq!(clamped[2], 0.5);
        // The last gutter index and NaN are no-ops.
        assert_eq!(resize_fractions(&f, 2, 0.1, 0.0), f.to_vec());
        assert_eq!(resize_fractions(&f, 1, f32::NAN, 0.0), f.to_vec());
    }

    #[test]
    fn nested_splits_render_side_by_side_and_stacked_on_both_surfaces() {
        for canvas in [false, true] {
            let rt = runtime(canvas);
            let left = rect(&rt, "p:outer:pane0");
            let right = rect(&rt, "p:outer:pane1");
            let gutter = rect(&rt, "p:outer:gutter0");
            assert!(
                left[0] < gutter[0] && gutter[0] < right[0],
                "row order ({canvas})"
            );
            assert!((left[2] - right[2]).abs() < 2.0, "equal shares ({canvas})");
            assert!((gutter[2] - GUTTER).abs() < 0.5);
            assert!(
                (rect(&rt, "p:outer")[3] - 320.0).abs() < 0.5,
                "fixed height"
            );

            // The nested split fills its pane and stacks 1:3.
            let top = rect(&rt, "p:inner:pane0");
            let bottom = rect(&rt, "p:inner:pane1");
            assert!(top[1] < bottom[1]);
            assert!((bottom[3] / top[3] - 3.0).abs() < 0.1, "{top:?} {bottom:?}");
            assert!(
                (rect(&rt, "p:inner")[3] - right[3]).abs() < 1.0,
                "fills the pane"
            );
            assert!(rt.state.inputs.split_extent("p:outer").is_some());
        }
    }

    #[test]
    fn dragging_a_gutter_resizes_live_and_reports_weights_once() {
        let mut rt = runtime(false);
        let g = rect(&rt, "p:outer:gutter0");
        let (x, y) = (g[0] + g[2] / 2.0, g[1] + g[3] / 2.0);
        let before = rect(&rt, "p:outer:pane0")[2];
        rt.pointer_down(x, y);
        rt.frame(2.0 / 60.0);
        rt.pointer_move(x + 30.0, y);
        rt.frame(3.0 / 60.0);
        rt.pointer_move(x + 60.0, y);
        rt.frame(4.0 / 60.0);
        assert!(rt.state.actions.is_empty(), "nothing is sent mid-drag");
        rt.pointer_up(x + 60.0, y);
        rt.frame(5.0 / 60.0);
        rt.frame(30.0 / 60.0);
        let after = rect(&rt, "p:outer:pane0")[2];
        assert!((after - before - 60.0).abs() < 3.0, "{before} -> {after}");
        assert_eq!(rt.state.actions.len(), 1);
        let (plugin, action) = &rt.state.actions[0];
        assert_eq!(plugin, "p");
        assert_eq!((action.name.as_str(), action.int_arg), ("resize", 0));
        assert_eq!(action.text_arg.split(',').count(), 2);
        let first: i64 = action.text_arg.split(',').next().unwrap().parse().unwrap();
        assert!(first > 620 && first < 700, "{}", action.text_arg);

        // The plugin echoing those weights back keeps the size; a new value resets it.
        let live = rt.state.inputs.split_live("p:outer").unwrap();
        let echoed: Vec<i64> = action
            .text_arg
            .split(',')
            .map(|w| w.parse().unwrap())
            .collect();
        rt.update(move |s, _| s.doc.nodes[0].values = echoed);
        rt.frame(31.0 / 60.0);
        let synced = rt.state.inputs.split_live("p:outer").unwrap();
        assert!((synced[0] - live[0]).abs() < 0.002);
        rt.update(|s, _| s.doc.nodes[0].values = vec![1, 1]);
        rt.frame(32.0 / 60.0);
        assert_eq!(
            rt.state.inputs.split_live("p:outer").unwrap(),
            vec![0.5, 0.5]
        );
    }

    #[test]
    fn keyboard_moves_a_focused_gutter_and_home_resets() {
        let mut rt = runtime(false);
        assert!(rt.state.inputs.slider_focused(Some("p:inner:gutter0")));
        rt.update(|_, tx| tx.focus("p:inner:gutter0", true));
        rt.frame(2.0 / 60.0);
        let start = rt.state.inputs.split_live("p:inner").unwrap();
        // Left/Right do nothing on a stacked split.
        press(&mut rt, Key::Left, false, 3.0 / 60.0);
        assert!(rt.state.actions.is_empty());
        press(&mut rt, Key::Down, false, 4.0 / 60.0);
        press(&mut rt, Key::Down, true, 5.0 / 60.0);
        let moved = rt.state.inputs.split_live("p:inner").unwrap();
        let extent = rt.state.inputs.split_extent("p:inner").unwrap();
        assert!(
            ((moved[0] - start[0]) * extent - 80.0).abs() < 1.0,
            "16pt + 64pt"
        );
        assert_eq!(rt.state.actions.len(), 2);
        assert!(rt.state.actions.iter().all(|(_, a)| a.int_arg == 0));
        press(&mut rt, Key::Home, false, 6.0 / 60.0);
        assert_eq!(rt.state.inputs.split_live("p:inner").unwrap(), start);
        let (_, reset) = rt.state.actions.last().unwrap();
        assert_eq!((reset.int_arg, reset.text_arg.as_str()), (-1, "250,750"));
    }

    #[test]
    fn a_split_without_host_state_still_renders() {
        let theme = Theme::from_palette(&ThemePalette::light());
        let doc = nested_doc(LAYOUT_SIDEBAR);
        let _ = crate::panel::render_document(&theme, "p", &doc);
        let _ = crate::panel::render_canvas(&theme, "p", &doc);
    }
}
