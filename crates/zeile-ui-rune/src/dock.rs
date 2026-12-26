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
use zeile_protocol::live::LIVE_PREFIX;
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
    identity: Option<(String, SidebarSide)>,
    placement: Option<SidebarSide>,
    offset: Cell<f32>,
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
        let [x, y] = self.float_pos.unwrap_or_else(|| {
            let offset = self.offset.get();
            [bw - w - FLOAT_INSET - offset, FLOAT_INSET + offset]
        });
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

/// A slot a docked panel keeps while it is there, see [`slots`]. The main rail has no index.
#[derive(Clone, Copy)]
struct Dock(Option<usize>);
impl Dock {
    fn state(self, s: &UiState) -> &DockState {
        match self.0 {
            Some(i) => &s.extra_docks[i],
            None => &s.dock,
        }
    }
    fn get(self, s: &mut UiState) -> &mut DockState {
        match self.0 {
            Some(i) => &mut s.extra_docks[i],
            None => &mut s.dock,
        }
    }
    fn key(self, k: &str) -> String {
        self.0.map_or_else(|| k.into(), |i| format!("dock-{i}-{k}"))
    }
}

#[derive(Default)]
pub(crate) struct Detached {
    pub(crate) name: Option<String>,
    handle: Option<rune::WindowHandle>,
    pub(crate) inputs: crate::panel::PanelInputs,
    epoch: u64,
}

pub(crate) fn window_enabled(s: &UiState) -> bool {
    !s.trusted_prompt() && s.host.overlay().is_none()
}

fn detached_view<const I: usize>(s: &UiState, _cx: &mut rune::Cx<UiState>) -> El {
    let t = s.theme();
    let mut root = col()
        .key("detached-panel")
        .w_full()
        .h_full()
        .padding(14.)
        .fill(t.bg)
        .scroll(rune::ScrollSpec::default());
    if !window_enabled(s) {
        return root.child(rune::text("Finish the prompt in the editor").color(t.text));
    }
    let Some(name) = &s.windows[I].name else {
        return root;
    };
    if let Some(panel) = s.host.dock_panel(name) {
        root = root.child(crate::live::attributed(
            s,
            &t,
            name,
            crate::panel::render_detached::<I>(s, name, &panel.document),
        ));
    }
    root
}

fn detach<const I: usize>(s: &mut UiState, tx: &mut Tx) {
    let Some((name, _)) = slots(s, &s.host.chrome().layout)[I].clone() else {
        return;
    };
    if s.host.dock_panel(&name).is_none() || !window_enabled(s) || s.windows[I].name.is_some() {
        return;
    }
    let spec = rune::SharedWindowSpec::new(
        format!("zeile-panel-{I}"),
        // The byline is inside. The system shows only this, and an agent may write the title.
        format!(
            "Zeile · {}",
            crate::live::origin(&name).unwrap_or_else(|| name.clone())
        ),
        (460., 570.),
        detached_view::<I>,
    )
    .chrome(crate::WINDOW_CHROME)
    .on_key_capture(|s, ev, tx| {
        if crate::live::way_out(s, ev) {
            return true;
        }
        if !window_enabled(s) {
            tx.focus_window("main");
            return true;
        }
        if ev.key == Key::Function(6) {
            tx.focus("detached-panel", true);
            return true;
        }
        if ev.key == Key::Escape && !tx.text_focused() {
            tx.close_window();
            return true;
        }
        false
    })
    .on_close(|s, _| s.windows[I] = Detached::default());
    s.windows[I] = Detached {
        name: Some(name),
        handle: Some(tx.open_shared_window(spec)),
        epoch: s.host.workspace_epoch(),
        ..Default::default()
    };
}

pub(crate) fn sync_windows(s: &mut UiState, refresh: bool) -> bool {
    let mut changed = false;
    for window in &mut s.windows {
        let Some(handle) = &window.handle else {
            continue;
        };
        if handle.is_closed() {
            *window = Detached::default();
            changed = true;
        } else if refresh
            && let Some(name) = window.name.as_ref()
            && (window.epoch != s.host.workspace_epoch()
                || !s.host.chrome().layout.panels.contains_key(name)
                || s.host.dock_panel(name).is_none())
        {
            handle.close();
            window.name = None;
            changed = true;
        }
    }
    changed
}

/// The panel in each slot. A panel stays in its slot while others come and go, so a live
/// panel never takes the size or the place of one that was there. New ones fill free slots
/// by name. A live change of a plugin takes over its slot, and gives it back.
pub(crate) fn slots(s: &UiState, layout: &EditorLayout) -> [Option<(String, SidebarSide)>; 4] {
    let docked = |name: &str| {
        s.extra_docks
            .iter()
            .any(|dock| dock.identity.as_ref().is_some_and(|(n, _)| n == name))
    };
    let mut out = s.extra_docks.each_ref().map(|dock| {
        let (name, _) = dock.identity.as_ref()?;
        if let Some(&side) = layout.panels.get(name) {
            return Some((name.clone(), side));
        }
        let other = match name.strip_prefix(LIVE_PREFIX) {
            Some(plugin) => plugin.to_owned(),
            None => format!("{LIVE_PREFIX}{name}"),
        };
        let &side = layout.panels.get(&other).filter(|_| !docked(&other))?;
        Some((other, side))
    });
    for (name, &side) in &layout.panels {
        if !out.iter().flatten().any(|(n, _)| n == name)
            && let Some(free) = out.iter_mut().find(|slot| slot.is_none())
        {
            *free = Some((name.clone(), side));
        }
    }
    out
}

pub(crate) fn sync_docks(s: &mut UiState) {
    let slots = slots(s, &s.host.chrome().layout);
    for (dock, next) in s.extra_docks.iter_mut().zip(slots) {
        if next == dock.identity {
            continue;
        }
        let plugin = |of: &Option<(String, SidebarSide)>| {
            let (name, side) = of.as_ref()?;
            let name = name.strip_prefix(LIVE_PREFIX).unwrap_or(name);
            Some((name.to_owned(), *side))
        };
        if next.is_some() && plugin(&next) == plugin(&dock.identity) {
            dock.identity = next;
        } else {
            *dock = DockState {
                identity: next,
                ..Default::default()
            };
        }
    }
}

/// Wrap the center independently for each additional plugin. Floating frames
/// share the outer bounds so a redock never changes another float's coordinates.
pub(crate) fn with_panels(
    s: &UiState,
    t: &Theme,
    cx: &rune::Cx<UiState>,
    layout: &EditorLayout,
    mut center: El,
) -> El {
    let mut floats = Vec::new();
    // Every slot wraps the center, filled or not: a wrapper that came and went would give
    // the panes another path, and their scroll position is kept by path.
    for (i, slot) in slots(s, layout).iter().enumerate() {
        let id = Dock(Some(i));
        let slot = slot
            .as_ref()
            .filter(|_| s.windows[i].name.is_none())
            .and_then(|(name, side)| Some((name, *side, s.host.dock_panel(name)?)));
        let Some((name, configured, p)) = slot else {
            center = wrap(id, layout, center, None);
            continue;
        };
        let dock = id.state(s);
        let side = dock.placement.unwrap_or(configured);
        let local = EditorLayout {
            sidebar: side,
            ..layout.clone()
        };
        dock.offset.set([26., 52., 78., 104.][i]);
        dock.set_body(cx.layout_size("body"));
        let next = match side {
            SidebarSide::Left => SidebarSide::Bottom,
            SidebarSide::Bottom => SidebarSide::Right,
            SidebarSide::Right => SidebarSide::Top,
            SidebarSide::Top => SidebarSide::Floating,
            SidebarSide::Floating => SidebarSide::Left,
        };
        let shown = crate::live::panel_name(name, &p.title);
        let title = rune::row()
            .key(id.key("placement"))
            .h(26.)
            .w_full()
            .center_y()
            .px(9.)
            .gap(6.)
            .shrink_by(0.)
            .hover_fill(t.raised)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .focus_ring(1.5, 0., t.accent)
            .help(format!("Move {shown} to {}", next.name()))
            .label(format!("{shown} · Move to {}", next.name()))
            .child(icons::glyph("layers", 12., t.muted))
            .child(
                rune::text(format!("{shown} · {}", side.name()))
                    .color(t.muted)
                    .truncate(),
            )
            .on_press(move |s: &mut UiState| id.get(s).placement = Some(next));
        let open: [fn(&mut UiState, &mut Tx); 4] =
            [detach::<0>, detach::<1>, detach::<2>, detach::<3>];
        let title = row()
            .w_full()
            .center_y()
            .child(title.shrink().min_w(0.))
            .child(
                el().key(id.key("detach"))
                    .size(24., 24.)
                    .center()
                    .shrink_by(0.)
                    .hover_fill(t.raised)
                    .role("button")
                    .focusable(true)
                    .keyboard_focus_only()
                    .press_on_return()
                    .focus_ring(1.5, 0., t.accent)
                    .label(format!("Detach {shown}"))
                    .help("Open in a separate window · close to dock again")
                    .on_press(open[i])
                    .child(icons::glyph("external-link", 13., t.muted)),
            );
        let key = id.key("scroll");
        s.focus_zones
            .borrow_mut()
            .extend([id.key("sidebar"), id.key("sidebar-resize")]);
        let scroll = col()
            .key(key)
            .w_full()
            .grow(1.)
            .min_h(0.)
            .padding(10.)
            .scroll(rune::ScrollSpec::default())
            .child(crate::live::attributed(
                s,
                t,
                name,
                crate::panel::render_document_with_inputs(t, name, &p.document, &s.panel_inputs),
            ));
        let frame = rail_at(s, t, &local, id, Some(title), scroll);
        let docked = if side.is_floating() {
            floats.push(frame);
            None
        } else {
            Some(frame)
        };
        center = wrap(id, &local, center, docked);
    }
    center.children(floats)
}

/// The center and what docks to it in slot `id`.
fn wrap(id: Dock, layout: &EditorLayout, center: El, docked: Option<El>) -> El {
    body(layout, center, docked)
        .key(id.key("body"))
        .min_w(0.)
        .min_h(0.)
}
/// Wraps the rail's switcher and scroll area in the shell for its placement.
pub(crate) fn rail(s: &UiState, t: &Theme, switcher: Option<El>, scroll: El) -> El {
    rail_at(s, t, &s.host.chrome().layout, Dock(None), switcher, scroll)
}

fn rail_at(
    s: &UiState,
    t: &Theme,
    layout: &EditorLayout,
    id: Dock,
    switcher: Option<El>,
    scroll: El,
) -> El {
    let dock = id.state(s);
    let side = layout.sidebar;
    if side.is_floating() {
        return floating(dock, id, t, layout, switcher, scroll);
    }
    let w = dock.width(layout);
    let h = dock.height(layout);
    // The hairline faces the panes, and the rail slides in from its own edge.
    let (border, slide) = match side {
        SidebarSide::Left => ([0.0, 1.0, 0.0, 0.0], (-12.0, 0.0)),
        SidebarSide::Top => ([0.0, 0.0, 1.0, 0.0], (0.0, -12.0)),
        SidebarSide::Bottom => ([1.0, 0.0, 0.0, 0.0], (0.0, 12.0)),
        SidebarSide::Right | SidebarSide::Floating => ([0.0, 0.0, 0.0, 1.0], (12.0, 0.0)),
    };
    let shell = col().key(id.key("sidebar"));
    let shell = if side.is_horizontal() {
        shell.w_full().h(h).min_h(h)
    } else {
        shell.w(w).min_w(w).h_full()
    };
    let shell = if id.0.is_some() {
        if side.is_horizontal() {
            shell.shrink().min_h(50.)
        } else {
            shell.shrink().min_w(84.)
        }
    } else {
        shell
    };
    motion::reflow(
        shell
            .fill(t.chrome)
            .border_sides(border, t.hairline)
            .animate_layout()
            .transition(Transition::opacity().combined(Transition::offset(slide.0, slide.1)))
            .children(switcher)
            .child(scroll)
            .child(edge_grip(t, side, id)),
    )
}

/// The resize grip on the edge of a docked rail that faces the panes. Drag it to resize
/// the rail for this session; double-click it to go back to the configured size.
fn edge_grip(t: &Theme, side: SidebarSide, id: Dock) -> El {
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
    grip.key(id.key("sidebar-resize"))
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
                return reset_key(id.get(s), ev);
            };
            // Arrows toward the panes grow the rail.
            let grow = match side {
                SidebarSide::Left => dx,
                SidebarSide::Right | SidebarSide::Floating => -dx,
                SidebarSide::Top => dy,
                SidebarSide::Bottom => -dy,
            };
            let layout = s.host.chrome().layout;
            let dock = id.get(s);
            if vertical {
                dock.nudge(&layout, grow, 0.0);
            } else {
                dock.nudge(&layout, 0.0, grow);
            }
            true
        })
        .on_drag(move |s: &mut UiState, d: &mut Drag, _tx: &mut Tx| {
            let layout = s.host.chrome().layout;
            let dock = id.get(s);
            if d.phase == Phase::Down {
                if d.clicks >= 2 {
                    dock.width = None;
                    dock.height = None;
                    return;
                }
                d.data = if vertical {
                    dock.width(&layout)
                } else {
                    dock.height(&layout)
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
                dock.set_width(&layout, d.data + travel);
            } else {
                dock.set_height(&layout, d.data + travel);
            }
        })
}

/// Pixels one arrow press resizes the rail by; Shift moves four times as far.
const KEY_STEP: f32 = 16.0;

/// The resize an arrow key asks for, as `(dx, dy)` in pixels.
fn arrow(ev: &KeyEvent) -> Option<(f32, f32)> {
    let m = ev.mods;
    if m.ctrl || m.cmd || m.logo {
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
fn reset_key(dock: &mut DockState, ev: &KeyEvent) -> bool {
    if ev.key == Key::Home && ev.mods == rune::Mods::default() {
        dock.width = None;
        dock.height = None;
        return true;
    }
    false
}

/// The floating panel: a raised card over the panes, moved by its header and resized by
/// its lower-right corner.
fn floating(
    dock: &DockState,
    id: Dock,
    t: &Theme,
    layout: &EditorLayout,
    switcher: Option<El>,
    scroll: El,
) -> El {
    let [w, h] = dock.float_size(layout);

    let header = row()
        .key(id.key("sidebar-move"))
        .w_full()
        .h(FLOAT_HEADER_H)
        .px(6.0)
        .center_y()
        .shrink_by(0.0)
        .cursor(Cursor::Move)
        .label("Move sidebar")
        .help("Drag to move · double-click to reset")
        .on_drag(move |s: &mut UiState, d: &mut Drag, _tx: &mut Tx| {
            let layout = s.host.chrome().layout;
            let dock = id.get(s);
            if d.phase == Phase::Down {
                if d.clicks >= 2 {
                    dock.float_pos = None;
                    return;
                }
                let origin = dock.float_origin(&layout).unwrap_or([0.0, 0.0]);
                d.set_data_xy(origin);
                dock.float_pos = Some(origin);
                return;
            }
            let [x, y] = d.data_xy();
            let pos = if d.cancelled() {
                [x, y]
            } else {
                [x + d.dx, y + d.dy]
            };
            let [fw, _] = dock.float_size(&layout);
            dock.float_pos = Some(match dock.body.get() {
                Some(body) => clamp_origin(pos, fw, body),
                None => pos,
            });
        })
        .child(el().grow(1.0))
        .child(el().w(36.0).h(3.0).radius(1.5).fill(t.hairline_strong))
        .child(
            row().grow(1.0).justify_end().child(
                el().key(id.key("sidebar-close"))
                    .size(16.0, 16.0)
                    .radius(4.0)
                    .center()
                    .hover_fill(t.raised)
                    .label(if id.0.is_some() {
                        "Dock panel on the left"
                    } else {
                        "Close sidebar"
                    })
                    .on_press(move |s: &mut UiState| {
                        if id.0.is_some() {
                            id.get(s).placement = Some(SidebarSide::Left);
                        } else {
                            s.host
                                .command(UiCommand::RunCommand(CommandId::ToggleSidebar));
                        }
                    })
                    .child(icons::glyph("x", 11.0, t.dim)),
            ),
        );
    let corner = el()
        .key(id.key("sidebar-resize"))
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
            move |s: &mut UiState, ev: &KeyEvent, _tx: &mut Tx| match arrow(ev) {
                Some((dx, dy)) => {
                    let layout = s.host.chrome().layout;
                    let dock = id.get(s);
                    if ev.mods.alt {
                        if let Some([x, y]) = dock.float_origin(&layout) {
                            dock.float_pos = Some([x + dx, y + dy]);
                        }
                    } else {
                        dock.nudge(&layout, dx, dy);
                    }
                    true
                }
                None => reset_key(id.get(s), ev),
            },
        )
        .on_drag(move |s: &mut UiState, d: &mut Drag, _tx: &mut Tx| {
            let layout = s.host.chrome().layout;
            let dock = id.get(s);
            if d.phase == Phase::Down {
                if d.clicks >= 2 {
                    dock.width = None;
                    dock.height = None;
                    return;
                }
                d.set_data_xy([dock.width(&layout), dock.height(&layout)]);
                return;
            }
            let [w0, h0] = d.data_xy();
            let (dx, dy) = if d.cancelled() {
                (0.0, 0.0)
            } else {
                (d.dx, d.dy)
            };
            dock.set_width(&layout, w0 + dx);
            dock.set_height(&layout, h0 + dy);
        });
    let card = col()
        .key(id.key("sidebar"))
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
    match dock.float_origin(layout) {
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
