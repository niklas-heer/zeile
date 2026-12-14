//! Where the sidebar rail docks (`layout.sidebar`): a column on the left or right edge, a
//! full-width strip above or below the panes, or a panel floating over them.
//!
//! The config sets the placement and the starting size. Dragging a grip resizes the rail
//! for this session, and dragging the floating panel's header moves it. Those changes
//! live only in [`DockState`]: they never rewrite `config.mr`, and a new config value for
//! the same field replaces them.

use std::cell::Cell;

use rune::{Cursor, Drag, El, Key, KeyEvent, Phase, Transition, Tx, col, el, row};
use zeile_core::CommandId;
use zeile_protocol::{
    EditorLayout, MAX_SIDEBAR_HEIGHT, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_HEIGHT, MIN_SIDEBAR_WIDTH,
    SidebarSide,
};

use crate::host::UiCommand;
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::theme::Theme;

/// Gap between the floating panel and the body edges when it starts, and the least of it
/// that stays on screen when dragged off.
const FLOAT_INSET: f32 = 14.0;
/// Height of the floating panel's drag header.
const FLOAT_HEADER_H: f32 = 20.0;
/// Width of an edge resize grip.
const GRIP: f32 = 6.0;
/// The part of a floating panel kept inside the body when dragged past an edge.
const FLOAT_KEEP: f32 = 48.0;

/// Session-only rail geometry: a dragged size and the floating panel's position.
#[derive(Debug, Clone, Default)]
pub(crate) struct DockState {
    /// A dragged rail or floating width, with the `sidebar_width` it replaced.
    width: Option<(u32, f32)>,
    /// A dragged strip or floating height, with the `sidebar_height` it replaced.
    height: Option<(u32, f32)>,
    /// The floating panel's top-left corner inside the body, once moved.
    float_pos: Option<[f32; 2]>,
    /// The body (panes plus rail) size in the last frame; bounds the floating panel.
    body: Cell<Option<[f32; 2]>>,
    /// The sidebar control focus last left with F6 or Escape; F6 returns to it.
    last_control: Option<String>,
}

impl DockState {
    /// The rail (and floating panel) width: the dragged width while the config keeps the
    /// value it replaced, else the configured width.
    pub(crate) fn width(&self, layout: &EditorLayout) -> f32 {
        match self.width {
            Some((cfg, w)) if cfg == layout.sidebar_width => w,
            _ => layout.clamped_sidebar_width(),
        }
    }

    /// The strip (and floating panel) height, as [`Self::width`] for `sidebar_height`.
    pub(crate) fn height(&self, layout: &EditorLayout) -> f32 {
        match self.height {
            Some((cfg, h)) if cfg == layout.sidebar_height => h,
            _ => layout.clamped_sidebar_height(),
        }
    }

    /// Remembers the focused sidebar control so F6 can come back to it.
    pub(crate) fn remember_control(&mut self, key: Option<&str>) {
        if let Some(key) = key {
            self.last_control = Some(key.to_owned());
        }
    }

    /// The sidebar control F6 returns to, if one was left.
    pub(crate) fn last_control(&self) -> Option<&str> {
        self.last_control.as_deref()
    }

    /// Resizes the rail from the keyboard: `grow` pixels wider (or taller for a strip),
    /// both for a floating panel's `[dw, dh]`.
    fn nudge(&mut self, layout: &EditorLayout, dw: f32, dh: f32) {
        if dw != 0.0 {
            let w = self.width(layout) + dw;
            self.set_width(layout, w);
        }
        if dh != 0.0 {
            let h = self.height(layout) + dh;
            self.set_height(layout, h);
        }
    }

    /// Records the body size laid out last frame.
    pub(crate) fn set_body(&self, size: Option<[f32; 2]>) {
        if let Some([w, h]) = size
            && w.is_finite()
            && h.is_finite()
        {
            self.body.set(Some([w, h]));
        }
    }

    fn set_width(&mut self, layout: &EditorLayout, w: f32) {
        if w.is_finite() {
            let w = w.clamp(MIN_SIDEBAR_WIDTH as f32, MAX_SIDEBAR_WIDTH as f32);
            self.width = Some((layout.sidebar_width, w));
        }
    }

    fn set_height(&mut self, layout: &EditorLayout, h: f32) {
        if h.is_finite() {
            let h = h.clamp(MIN_SIDEBAR_HEIGHT as f32, MAX_SIDEBAR_HEIGHT as f32);
            self.height = Some((layout.sidebar_height, h));
        }
    }

    /// The floating panel's size, shrunk to the body so it never outgrows the window.
    pub(crate) fn float_size(&self, layout: &EditorLayout) -> [f32; 2] {
        let [w, h] = [self.width(layout), self.height(layout)];
        match self.body.get() {
            Some([bw, bh]) => [
                w.min((bw - 2.0 * FLOAT_INSET).max(FLOAT_KEEP)),
                h.min((bh - 2.0 * FLOAT_INSET).max(FLOAT_HEADER_H)),
            ],
            None => [w, h],
        }
    }

    /// The floating panel's top-left corner: where it was dragged, kept reachable inside
    /// the body, or the top-right corner of the body before it moves.
    pub(crate) fn float_origin(&self, layout: &EditorLayout) -> Option<[f32; 2]> {
        let [w, _] = self.float_size(layout);
        let [bw, bh] = self.body.get()?;
        let [x, y] = self
            .float_pos
            .unwrap_or([bw - w - FLOAT_INSET, FLOAT_INSET]);
        Some(clamp_origin([x, y], w, [bw, bh]))
    }
}

/// Keeps at least [`FLOAT_KEEP`] of the panel and all of its header inside the body.
fn clamp_origin([x, y]: [f32; 2], w: f32, [bw, bh]: [f32; 2]) -> [f32; 2] {
    let keep = FLOAT_KEEP.min(w);
    let x_min = keep - w;
    let x_max = (bw - keep).max(x_min);
    let y_max = (bh - FLOAT_HEADER_H).max(0.0);
    [x.clamp(x_min, x_max), y.clamp(0.0, y_max)]
}

/// The pixels the docked rail takes from the panes: `[width, height]`. A floating panel
/// takes none.
pub(crate) fn reserved(dock: &DockState, layout: &EditorLayout) -> [f32; 2] {
    match layout.sidebar {
        SidebarSide::Left | SidebarSide::Right => [dock.width(layout), 0.0],
        SidebarSide::Top | SidebarSide::Bottom => [0.0, dock.height(layout)],
        SidebarSide::Floating => [0.0, 0.0],
    }
}

/// The body: the panes with the rail docked beside, above, or below them, or floating
/// over them.
pub(crate) fn body(layout: &EditorLayout, panes: El, rail: Option<El>) -> El {
    let side = layout.sidebar;
    let body = if side.is_horizontal() { col() } else { row() }
        .key("body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .animate_layout();
    let panes = if side.is_horizontal() {
        panes.w_full().grow(1.0).min_h(0.0)
    } else {
        panes.grow(1.0).min_w(0.0).h_full()
    };
    match side {
        SidebarSide::Left | SidebarSide::Top => body.children(rail).child(panes),
        SidebarSide::Right | SidebarSide::Bottom | SidebarSide::Floating => {
            body.child(panes).children(rail)
        }
    }
}

/// Wraps the rail's switcher and scroll area in the shell for its placement.
pub(crate) fn rail(s: &UiState, t: &Theme, switcher: Option<El>, scroll: El) -> El {
    let layout = &s.host.chrome().layout;
    let side = layout.sidebar;
    if side.is_floating() {
        return floating(s, t, layout, switcher, scroll);
    }
    let w = s.dock.width(layout);
    let h = s.dock.height(layout);
    // The hairline faces the panes, and the rail slides in from its own edge.
    let (border, slide) = match side {
        SidebarSide::Left => ([0.0, 1.0, 0.0, 0.0], (-12.0, 0.0)),
        SidebarSide::Top => ([0.0, 0.0, 1.0, 0.0], (0.0, -12.0)),
        SidebarSide::Bottom => ([1.0, 0.0, 0.0, 0.0], (0.0, 12.0)),
        SidebarSide::Right | SidebarSide::Floating => ([0.0, 0.0, 0.0, 1.0], (12.0, 0.0)),
    };
    let shell = col().key("sidebar");
    let shell = if side.is_horizontal() {
        shell.w_full().h(h).min_h(h)
    } else {
        shell.w(w).min_w(w).h_full()
    };
    motion::reflow(
        shell
            .fill(t.chrome)
            .border_sides(border, t.hairline)
            .animate_layout()
            .transition(Transition::opacity().combined(Transition::offset(slide.0, slide.1)))
            .children(switcher)
            .child(scroll)
            .child(edge_grip(t, side)),
    )
}

/// The resize grip on the edge of a docked rail that faces the panes. Drag it to resize
/// the rail for this session; double-click it to go back to the configured size.
fn edge_grip(t: &Theme, side: SidebarSide) -> El {
    let vertical = side.is_vertical();
    let grip = if vertical {
        el().w(GRIP).h_full()
    } else {
        el().h(GRIP).w_full()
    };
    let grip = match side {
        SidebarSide::Left => grip.pin(None, Some(0.0), Some(0.0), None),
        SidebarSide::Top => grip.pin(Some(0.0), None, None, Some(0.0)),
        SidebarSide::Bottom => grip.pin(Some(0.0), Some(0.0), None, None),
        SidebarSide::Right | SidebarSide::Floating => grip.pin(Some(0.0), Some(0.0), None, None),
    };
    grip.key("sidebar-resize")
        .hover_fill(t.accent_soft)
        .cursor(if vertical {
            Cursor::ResizeColumn
        } else {
            Cursor::ResizeRow
        })
        .label("Resize sidebar")
        .help("Drag, or focus with F6 and use the arrow keys · Home resets")
        .focusable(true)
        .focus_fill(t.accent_soft)
        .focus_ring(1.5, 0.0, t.accent)
        .on_key(move |s: &mut UiState, ev: &KeyEvent, _tx: &mut Tx| {
            let Some((dx, dy)) = arrow(ev) else {
                return reset_key(s, ev);
            };
            // Arrows toward the panes grow the rail.
            let grow = match side {
                SidebarSide::Left => dx,
                SidebarSide::Right | SidebarSide::Floating => -dx,
                SidebarSide::Top => dy,
                SidebarSide::Bottom => -dy,
            };
            let layout = s.host.chrome().layout;
            if vertical {
                s.dock.nudge(&layout, grow, 0.0);
            } else {
                s.dock.nudge(&layout, 0.0, grow);
            }
            true
        })
        .on_drag(move |s: &mut UiState, d: &mut Drag, _tx: &mut Tx| {
            let layout = s.host.chrome().layout;
            if d.phase == Phase::Down {
                if d.clicks >= 2 {
                    s.dock.width = None;
                    s.dock.height = None;
                    return;
                }
                d.data = if vertical {
                    s.dock.width(&layout)
                } else {
                    s.dock.height(&layout)
                };
                return;
            }
            // Escape restores the size the drag started from.
            let travel = if d.cancelled() {
                0.0
            } else {
                match side {
                    SidebarSide::Left => d.dx,
                    SidebarSide::Right | SidebarSide::Floating => -d.dx,
                    SidebarSide::Top => d.dy,
                    SidebarSide::Bottom => -d.dy,
                }
            };
            if vertical {
                s.dock.set_width(&layout, d.data + travel);
            } else {
                s.dock.set_height(&layout, d.data + travel);
            }
        })
}

/// Pixels one arrow press resizes the rail by; Shift moves four times as far.
const KEY_STEP: f32 = 16.0;

/// The resize an arrow key asks for, as `(dx, dy)` in pixels.
fn arrow(ev: &KeyEvent) -> Option<(f32, f32)> {
    let m = ev.mods;
    if m.ctrl || m.alt || m.cmd || m.logo {
        return None;
    }
    let step = if m.shift { 4.0 * KEY_STEP } else { KEY_STEP };
    match ev.key {
        Key::Left => Some((-step, 0.0)),
        Key::Right => Some((step, 0.0)),
        Key::Up => Some((0.0, -step)),
        Key::Down => Some((0.0, step)),
        _ => None,
    }
}

/// Home on a focused grip goes back to the configured size, as a double-click does.
fn reset_key(s: &mut UiState, ev: &KeyEvent) -> bool {
    if ev.key == Key::Home && ev.mods == rune::Mods::default() {
        s.dock.width = None;
        s.dock.height = None;
        return true;
    }
    false
}

/// The floating panel: a raised card over the panes, moved by its header and resized by
/// its lower-right corner.
fn floating(s: &UiState, t: &Theme, layout: &EditorLayout, switcher: Option<El>, scroll: El) -> El {
    let [w, h] = s.dock.float_size(layout);
    let header = row()
        .key("sidebar-move")
        .w_full()
        .h(FLOAT_HEADER_H)
        .px(6.0)
        .center_y()
        .shrink_by(0.0)
        .cursor(Cursor::Move)
        .label("Move sidebar")
        .help("Drag to move · double-click to reset")
        .on_drag(|s: &mut UiState, d: &mut Drag, _tx: &mut Tx| {
            let layout = s.host.chrome().layout;
            if d.phase == Phase::Down {
                if d.clicks >= 2 {
                    s.dock.float_pos = None;
                    return;
                }
                let origin = s.dock.float_origin(&layout).unwrap_or([0.0, 0.0]);
                d.set_data_xy(origin);
                s.dock.float_pos = Some(origin);
                return;
            }
            let [x, y] = d.data_xy();
            let pos = if d.cancelled() {
                [x, y]
            } else {
                [x + d.dx, y + d.dy]
            };
            let [fw, _] = s.dock.float_size(&layout);
            s.dock.float_pos = Some(match s.dock.body.get() {
                Some(body) => clamp_origin(pos, fw, body),
                None => pos,
            });
        })
        .child(el().grow(1.0))
        .child(el().w(36.0).h(3.0).radius(1.5).fill(t.hairline_strong))
        .child(
            row().grow(1.0).justify_end().child(
                el().key("sidebar-close")
                    .size(16.0, 16.0)
                    .radius(4.0)
                    .center()
                    .hover_fill(t.raised)
                    .label("Close sidebar")
                    .on_press(|s: &mut UiState| {
                        s.host
                            .command(UiCommand::RunCommand(CommandId::ToggleSidebar));
                    })
                    .child(icons::glyph("x", 11.0, t.dim)),
            ),
        );
    let corner = el()
        .key("sidebar-resize")
        .size(14.0, 14.0)
        .pin(None, None, Some(0.0), Some(0.0))
        .cursor(Cursor::Grab)
        .label("Resize sidebar")
        .help("Drag, or focus with F6 and use the arrow keys · Home resets")
        .focusable(true)
        .radius(4.0)
        .focus_fill(t.accent_soft)
        .focus_ring(1.5, 0.0, t.accent)
        .on_key(
            |s: &mut UiState, ev: &KeyEvent, _tx: &mut Tx| match arrow(ev) {
                Some((dx, dy)) => {
                    let layout = s.host.chrome().layout;
                    s.dock.nudge(&layout, dx, dy);
                    true
                }
                None => reset_key(s, ev),
            },
        )
        .on_drag(|s: &mut UiState, d: &mut Drag, _tx: &mut Tx| {
            let layout = s.host.chrome().layout;
            if d.phase == Phase::Down {
                if d.clicks >= 2 {
                    s.dock.width = None;
                    s.dock.height = None;
                    return;
                }
                d.set_data_xy([s.dock.width(&layout), s.dock.height(&layout)]);
                return;
            }
            let [w0, h0] = d.data_xy();
            let (dx, dy) = if d.cancelled() {
                (0.0, 0.0)
            } else {
                (d.dx, d.dy)
            };
            s.dock.set_width(&layout, w0 + dx);
            s.dock.set_height(&layout, h0 + dy);
        });
    let card = col()
        .key("sidebar")
        .w(w)
        .h(h)
        .radius(10.0)
        .clip_rounded(10.0)
        .fill(t.chrome)
        .border(1.0, t.hairline_strong)
        .shadow(12.0, 30.0, t.shadow)
        .transition(Transition::opacity())
        .child(header)
        .children(switcher)
        .child(scroll)
        .child(corner);
    // Before the first layout the body size is unknown: start in the top-right corner.
    match s.dock.float_origin(layout) {
        Some([x, y]) => card.pin(Some(x), Some(y), None, None),
        None => card.pin(None, Some(FLOAT_INSET), Some(FLOAT_INSET), None),
    }
}

#[cfg(test)]
mod tests {
    use zeile_protocol::{EditorLayout, SidebarSide};

    use super::{DockState, FLOAT_HEADER_H, FLOAT_INSET, clamp_origin, reserved};

    fn layout(side: SidebarSide) -> EditorLayout {
        EditorLayout {
            sidebar: side,
            ..EditorLayout::default()
        }
    }

    #[test]
    fn docked_rails_reserve_width_or_height_and_floating_reserves_none() {
        let dock = DockState::default();
        assert_eq!(reserved(&dock, &layout(SidebarSide::Right)), [316.0, 0.0]);
        assert_eq!(reserved(&dock, &layout(SidebarSide::Left)), [316.0, 0.0]);
        assert_eq!(reserved(&dock, &layout(SidebarSide::Top)), [0.0, 260.0]);
        assert_eq!(reserved(&dock, &layout(SidebarSide::Bottom)), [0.0, 260.0]);
        assert_eq!(reserved(&dock, &layout(SidebarSide::Floating)), [0.0, 0.0]);
    }

    #[test]
    fn a_dragged_size_is_clamped_and_yields_to_a_new_config_value() {
        let mut dock = DockState::default();
        let mut l = layout(SidebarSide::Left);
        dock.set_width(&l, 9000.0);
        assert_eq!(dock.width(&l), 560.0);
        dock.set_height(&l, 10.0);
        assert_eq!(dock.height(&l), 120.0);
        dock.set_width(&l, f32::NAN);
        assert_eq!(dock.width(&l), 560.0, "a non-finite drag is ignored");
        // Editing config.mr wins over the session's drag.
        l.sidebar_width = 400;
        l.sidebar_height = 300;
        assert_eq!(dock.width(&l), 400.0);
        assert_eq!(dock.height(&l), 300.0);
    }

    #[test]
    fn the_floating_panel_starts_top_right_and_stays_reachable() {
        let mut dock = DockState::default();
        let l = layout(SidebarSide::Floating);
        assert_eq!(dock.float_origin(&l), None, "no body size yet");
        dock.set_body(Some([1200.0, 800.0]));
        assert_eq!(
            dock.float_origin(&l),
            Some([1200.0 - 316.0 - FLOAT_INSET, FLOAT_INSET])
        );
        // Dragged far off: the header stays grabbable.
        dock.float_pos = Some([5000.0, -400.0]);
        let [x, y] = dock.float_origin(&l).unwrap();
        assert!(x <= 1200.0 - 48.0 && y >= 0.0);
        dock.float_pos = Some([-5000.0, 5000.0]);
        let [x, y] = dock.float_origin(&l).unwrap();
        assert!(x + 316.0 >= 48.0 && y <= 800.0 - FLOAT_HEADER_H);
        // A tiny window shrinks the panel instead of overflowing it.
        dock.set_body(Some([200.0, 100.0]));
        let [w, h] = dock.float_size(&l);
        assert!(w <= 200.0 && h <= 100.0);
        assert_eq!(clamp_origin([0.0, 0.0], 10.0, [0.0, 0.0]), [0.0, 0.0]);
    }
}
