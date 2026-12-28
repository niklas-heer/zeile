//! Where the sidebar rail docks (`layout.sidebar`): a column on the left or right edge, a
//! full-width strip above or below the panes, or a panel floating over them. The plugin
//! panels of `layout.panels` dock the same way.
//!
//! [`arrange()`] shares the window out each frame. The editor comes first and keeps room for
//! some fifty characters. Panels at the same edge share a column or strip: one above the
//! other while there is room, else as tabs. What finds no room at all folds into a bar
//! below the editor, and opens from there over the code.
//!
//! The config sets the placement and the starting size. Dragging a grip resizes the rail
//! for this session, and dragging the floating panel's header moves it. Those changes
//! live only in [`DockState`]: they never rewrite `config.mr`, and a new config value for
//! the same field replaces them.

mod arrange;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::tok::TextStyle;
use rune::{Color, Cursor, Drag, El, Key, KeyEvent, Phase, Transition, Tx, col, el, row, text};
use zeile_core::CommandId;
use zeile_protocol::{
    EditorLayout, MAX_SIDEBAR_HEIGHT, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_HEIGHT, MIN_SIDEBAR_WIDTH,
    PanelLayout, Part, PartStyle, SidebarSide,
};

use arrange::{FOLDED_H, Group, Item, Plan, Room, arrange};

use crate::host::{EditorHost, SidebarPanel, UiCommand};
use crate::icons;
use crate::metrics::{Bars, CodeMetrics, RULER_W};
use crate::motion;
use crate::state::UiState;
use crate::style::{Dress, Look, Wear};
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
/// What docked panels always leave the editor, in columns and rows of code.
const EDITOR_COLUMNS: f32 = 50.0;
const EDITOR_ROWS: f32 = 8.0;
/// The focus group of the bar that holds folded panels.
const FOLDED: &str = "dock-folded";
/// How much of the code a folded panel leaves in view when it opens.
const DRAWER_KEEP: f32 = 48.0;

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
    /// What docks above and right of the panes, where a floating panel starts.
    beside: Cell<[f32; 2]>,
    /// When the panel last came to the front, counted in [`Docking::clock`].
    used: u64,
}

impl DockState {
    /// The rail (and floating panel) width: the dragged width while the config keeps the
    /// value it replaced, else the configured width.
    pub(crate) fn width(&self, layout: &EditorLayout) -> f32 {
        self.dragged_width(layout)
            .unwrap_or_else(|| layout.clamped_sidebar_width())
    }

    fn dragged_width(&self, layout: &EditorLayout) -> Option<f32> {
        let (cfg, w) = self.width?;
        (cfg == layout.sidebar_width).then_some(w)
    }

    /// The strip (and floating panel) height, as [`Self::width`] for `sidebar_height`.
    pub(crate) fn height(&self, layout: &EditorLayout) -> f32 {
        self.dragged_height(layout)
            .unwrap_or_else(|| layout.clamped_sidebar_height())
    }

    fn dragged_height(&self, layout: &EditorLayout) -> Option<f32> {
        let (cfg, h) = self.height?;
        (cfg == layout.sidebar_height).then_some(h)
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
            let [right, top] = self.beside.get();
            [
                (bw - right - w - FLOAT_INSET - offset).max(0.0),
                top + FLOAT_INSET + offset,
            ]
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

/// What the window remembers about docking as a whole.
#[derive(Default)]
pub(crate) struct Docking {
    /// How the last frame was arranged.
    plan: RefCell<Plan>,
    /// The folded panel that is open over the code. A frame that has room for it docks it
    /// instead and clears this.
    drawer: Cell<Option<Dock>>,
    clock: u64,
    /// The sidebar the window started with is known. One that comes later was asked for.
    started: bool,
}

/// One frame's [`Plan`] with the plugin and the title of the panels it places.
pub(crate) struct Docks {
    plan: Plan,
    panels: [Option<(String, String)>; 4],
    body: [f32; 2],
}

impl Docks {
    pub(crate) fn reserved(&self) -> [f32; 2] {
        self.plan.reserved()
    }

    fn panel(&self, id: Dock) -> Option<&(String, String)> {
        self.panels[id.0?].as_ref()
    }
}

/// What the editor keeps free of docked panels.
fn editor_room(t: &Theme, m: CodeMetrics) -> [f32; 2] {
    let bars = Bars::of(t, false);
    [
        (m.code_text_x() + EDITOR_COLUMNS * m.char_w + RULER_W).ceil(),
        bars.tabs + bars.crumb + EDITOR_ROWS * m.line_h,
    ]
}

/// Arranges the `body` for this frame, with the `rail` when it is open.
pub(crate) fn plan(s: &UiState, layout: &EditorLayout, body: [f32; 2], rail: bool) -> Docks {
    let slots = slots(s, layout);
    let mut panels = [const { None }; 4];
    let mut items = Vec::new();
    let dragged = |dock: &DockState, side: SidebarSide| {
        if side.is_horizontal() {
            dock.dragged_height(layout)
        } else {
            dock.dragged_width(layout)
        }
    };
    if rail {
        items.push(Item {
            dock: Dock(None),
            side: layout.sidebar,
            dragged: dragged(&s.dock, layout.sidebar),
            used: s.dock.used,
        });
    }
    for (i, slot) in slots.into_iter().enumerate() {
        let dock = &s.extra_docks[i];
        let known = dock.identity == slot;
        let Some((name, side)) = slot.filter(|_| s.windows[i].name.is_none()) else {
            continue;
        };
        let Some(title) = s.host.dock_title(&name) else {
            continue;
        };
        let side = dock.placement.unwrap_or(side);
        panels[i] = Some((name, title));
        items.push(Item {
            dock: Dock(Some(i)),
            side,
            dragged: dragged(dock, side),
            // One that just came has no turn yet, and is the newest.
            used: if known { dock.used } else { u64::MAX },
        });
    }
    let room = Room {
        body,
        // A picture of a panel has no editor beside it.
        editor: if s.live.is_picture() {
            [0.0; 2]
        } else {
            editor_room(&s.theme(), s.metrics())
        },
        size: [
            layout.clamped_sidebar_width(),
            layout.clamped_sidebar_height(),
        ],
    };
    let plan = arrange(&room, &items, &s.docking.plan.borrow());
    let stage = [body[0], body[1] - plan.bar_h()];
    let beside = [plan.at(SidebarSide::Right), plan.at(SidebarSide::Top)];
    for (i, dock) in s.extra_docks.iter().chain([&s.dock]).enumerate() {
        dock.set_body(Some(stage));
        dock.beside.set(beside);
        dock.offset
            .set([26., 52., 78., 104., 0.].get(i).copied().unwrap_or(0.));
    }
    let drawer = &s.docking.drawer;
    drawer.set(drawer.get().filter(|id| plan.folded.contains(id)));
    s.docking.plan.replace(plan.clone());
    Docks { plan, panels, body }
}

/// The width or height panel `id` has on screen.
fn shown_size(s: &UiState, id: Dock) -> Option<f32> {
    let plan = s.docking.plan.borrow();
    let group = plan.groups.iter().find(|g| g.members.contains(&id))?;
    Some(group.size)
}

/// The width of the sidebar rail when it is a column or floats.
pub(crate) fn rail_width(s: &UiState, layout: &EditorLayout) -> f32 {
    if layout.sidebar.is_floating() {
        return s.dock.float_size(layout)[0];
    }
    let in_strip = s
        .docking
        .plan
        .borrow()
        .groups
        .iter()
        .any(|g| g.holds_rail() && g.side.is_horizontal());
    // A strip is as wide as the window; what the rail draws keeps its usual size there.
    shown_size(s, Dock(None))
        .filter(|_| !in_strip)
        .unwrap_or_else(|| layout.clamped_sidebar_width())
}

/// The switcher and the scroll area of the sidebar rail.
pub(crate) type Rail = (Option<El>, El);

/// A slot a docked panel keeps while it is there, see [`slots`]. The main rail has no index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Dock(Option<usize>);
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
    /// The key of its tab, or of its name in the folded bar.
    fn chip_key(self, k: &str) -> String {
        self.0
            .map_or_else(|| format!("dock-sidebar-{k}"), |_| self.key(k))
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
    (!s.trusted_prompt() || crate::live::uninvited(s)) && s.host.overlay().is_none()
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
    if s.host.dock_title(&name).is_none() || !window_enabled(s) || s.windows[I].name.is_some() {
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
        if crate::live::way_out(s, ev, tx) {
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
        } else if refresh && let Some(name) = window.name.as_ref() {
            let panels = &s.host.chrome().layout.panels;
            let other = panels
                .keys()
                .find(|other| same_panel(&*s.host, name, other));
            let next = match other {
                Some(other) if !panels.contains_key(name) => other.clone(),
                _ => name.clone(),
            };
            if window.epoch != s.host.workspace_epoch()
                || !panels.contains_key(&next)
                || s.host.dock_title(&next).is_none()
            {
                handle.close();
                window.name = None;
                changed = true;
            } else if next != *name {
                window.inputs.rename(name, &next);
                window.name = Some(next);
                changed = true;
            }
        }
    }
    changed
}

/// Whether one of the two is a live module that runs in place of the other. A name alone
/// does not tell: a live module `outline` has nothing to do with the plugin of that name.
fn same_panel(host: &dyn EditorHost, a: &str, b: &str) -> bool {
    host.stands_in_for(a) == Some(b) || host.stands_in_for(b) == Some(a)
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
        let mut panels = layout.panels.iter();
        let (other, &side) =
            panels.find(|(other, _)| same_panel(&*s.host, name, other) && !docked(other))?;
        Some((other.clone(), side))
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

/// Notes which panels came, went or moved, and which one is the newest. Returns the panels
/// that another version took over, with its name.
pub(crate) fn sync_docks(s: &mut UiState) -> Vec<(String, String)> {
    let mut taken_over = Vec::new();
    let host = &*s.host;
    let mut took_over = |old: &DockState, next: &Option<(String, SidebarSide)>| {
        let pair = old.identity.as_ref().zip(next.as_ref());
        let pair = pair.filter(|((old, _), (new, _))| same_panel(host, old, new));
        let Some(((old, was), (new, side))) = pair else {
            return false;
        };
        taken_over.push((old.clone(), new.clone()));
        was == side
    };
    let slots = slots(s, &s.host.chrome().layout);
    let mut clock = s.docking.clock;
    let mut turn = || {
        clock += 1;
        clock
    };
    for (dock, next) in s.extra_docks.iter_mut().zip(slots) {
        if next == dock.identity {
            continue;
        }
        if took_over(dock, &next) {
            dock.identity = next;
        } else {
            *dock = DockState {
                used: if next.is_some() { turn() } else { 0 },
                identity: next,
                ..Default::default()
            };
        }
    }
    // Zen mode only puts the sidebar aside.
    if !s.host.chrome().zen_mode {
        let next = rail_panel(s).map(|p| (p.plugin.clone(), SidebarSide::default()));
        if took_over(&s.dock, &next) {
            s.dock.identity = next;
        } else if next != s.dock.identity {
            // Nobody but the person opens the sidebar, so it may come over the code.
            // A live module only stands in for what they opened.
            let asked = s.docking.started
                && next
                    .as_ref()
                    .is_some_and(|(plugin, _)| crate::live::origin(plugin).is_none());
            if next.is_some() {
                s.dock.used = turn();
            }
            s.dock.identity = next;
            if asked {
                s.docking.drawer.set(Some(Dock(None)));
            }
        }
    }
    s.docking.started = true;
    s.docking.clock = clock;
    for (old, new) in &taken_over {
        s.panel_inputs.rename(old, new);
        for dock in s.extra_docks.iter_mut().chain([&mut s.dock]) {
            let control = dock.last_control.as_mut();
            if let Some((key, renamed)) = control.and_then(|k| Some((renamed(k, old, new)?, k))) {
                *renamed = key;
            }
        }
    }
    taken_over
}

/// The key of the same control in the panel of `new`, if `key` is one in that of `old`.
pub(crate) fn renamed(key: &str, old: &str, new: &str) -> Option<String> {
    let rest = key.strip_prefix(old).filter(|rest| rest.starts_with(':'))?;
    Some(format!("{new}{rest}"))
}

/// The panel in the sidebar rail.
fn rail_panel(s: &UiState) -> Option<&SidebarPanel> {
    let rail = |p: &&SidebarPanel| p.document.panel_layout() != PanelLayout::Canvas;
    s.host.sidebar().iter().find(rail)
}

/// Where the panel of `plugin` docks, if it does.
fn dock_of(s: &UiState, plugin: &str) -> Option<Dock> {
    if rail_panel(s).is_some_and(|p| p.plugin == plugin) {
        return Some(Dock(None));
    }
    slots(s, &s.host.chrome().layout)
        .iter()
        .position(|slot| slot.as_ref().is_some_and(|(name, _)| name == plugin))
        .map(|i| Dock(Some(i)))
}

/// Whether the panel of `plugin` is in this window, in front or not.
pub(crate) fn holds(s: &UiState, plugin: &str) -> bool {
    let plan = s.docking.plan.borrow();
    dock_of(s, plugin).is_some_and(|id| {
        plan.folded.contains(&id)
            || plan.floats.contains(&id)
            || plan.groups.iter().any(|g| g.members.contains(&id))
    })
}

/// Brings the panel of `plugin` into view: to the front of its column, or over the code when
/// it is folded.
pub(crate) fn bring_up(s: &mut UiState, plugin: &str) {
    if let Some(id) = dock_of(s, plugin) {
        to_front(s, id);
        s.docking.drawer.set(Some(id));
    }
}

fn to_front(s: &mut UiState, id: Dock) {
    s.docking.clock += 1;
    id.get(s).used = s.docking.clock;
}

/// Whether a folded panel is open over the code.
pub(crate) fn drawer_open(s: &UiState) -> bool {
    s.docking.drawer.get().is_some()
}

/// Folds the panel that is open over the code. Returns whether there was one.
pub(crate) fn fold(s: &UiState) -> bool {
    s.docking.drawer.take().is_some()
}

/// The body: `panes` with everything that docks around them, and what floats over them.
pub(crate) fn body(
    s: &UiState,
    t: &Theme,
    docks: &Docks,
    panes: El,
    rail: &dyn Fn() -> Rail,
) -> El {
    let layout = s.host.chrome().layout;
    let plan = &docks.plan;
    let line = t.hairline;
    let t = &*t.inside(t.part(Part::Sidebar));
    let frame = Frame {
        s,
        t,
        layout: &layout,
        docks,
        rail,
        line,
    };
    let mut outer = None;
    let mut around = [None, None, None, None];
    for g in &plan.groups {
        let shell = frame.group(g);
        if g.is_rail() {
            outer = Some((g.side, shell));
            continue;
        }
        let i = match g.side {
            SidebarSide::Left => 0,
            SidebarSide::Right | SidebarSide::Floating => 1,
            SidebarSide::Top => 2,
            SidebarSide::Bottom => 3,
        };
        around[i] = Some(shell);
    }
    let [left, right, top, bottom] = around;
    // The panes stay inside the same elements whatever docks: another path would lose their
    // scroll position.
    let strips = beside("dock-strips", true, top, panes, bottom);
    let columns = beside("dock-columns", false, left, strips, right);
    let (side, shell) = outer.map_or((SidebarSide::Right, None), |(side, e)| (side, Some(e)));
    let (before, after) = match side {
        SidebarSide::Left | SidebarSide::Top => (shell, None),
        _ => (None, shell),
    };
    let stage = beside("dock-stage", side.is_horizontal(), before, columns, after)
        .children(
            plan.floats
                .iter()
                .map(|&id| frame.float(id))
                .collect::<Vec<_>>(),
        )
        .children(frame.drawer());
    col()
        .key("body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .animate_layout()
        .child(stage)
        .children(frame.folded())
}

/// `center` between what docks before and after it, in a column when `vertical`.
fn beside(key: &str, vertical: bool, before: Option<El>, center: El, after: Option<El>) -> El {
    let center = if vertical {
        center.w_full().grow(1.0).min_h(0.0)
    } else {
        center.grow(1.0).min_w(0.0).h_full()
    };
    if vertical { col() } else { row() }
        .key(key.to_owned())
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .animate_layout()
        .children(before)
        .child(center)
        .children(after)
}

/// What building the docks of one frame needs.
struct Frame<'a> {
    s: &'a UiState,
    t: &'a Theme,
    layout: &'a EditorLayout,
    docks: &'a Docks,
    rail: &'a dyn Fn() -> Rail,
    /// The hairlines around and between the panels.
    line: Color,
}

impl Frame<'_> {
    fn zone(&self, key: String) {
        self.s.focus_zones.borrow_mut().push(key);
    }

    /// Makes panel `id` a stop of F6.
    fn panel_zone(&self, id: Dock) {
        if id.0.is_some() {
            self.zone(id.key("sidebar"));
        } else if rail_has_controls(self.s) {
            self.zone("sidebar-scroll".into());
        }
    }

    /// What people call panel `id`.
    fn name(&self, id: Dock) -> String {
        match self.docks.panel(id) {
            Some((name, title)) => crate::live::panel_name(name, title),
            None => {
                let title = rail_panel(self.s).map(|p| crate::live::plain(&p.title, 40));
                title
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "Sidebar".into())
            }
        }
    }

    /// The icon of panel `id` on a tab or in the folded bar. With `many` beside it, only a
    /// live module keeps its mark and the names get the room.
    fn mark(&self, id: Dock, on: bool, many: bool) -> Option<El> {
        let plugin = match self.docks.panel(id) {
            Some((name, _)) => Some(name.as_str()),
            None => rail_panel(self.s).map(|p| p.plugin.as_str()),
        };
        let live = plugin.and_then(|p| crate::live::mark(self.t, p, 11.0));
        live.or_else(|| {
            let icon = if id.0.is_some() {
                "layers"
            } else {
                "panel-right"
            };
            let color = if on { self.t.text } else { self.t.muted };
            let look = self.t.look_on(Part::Button, on);
            (!many).then(|| icons::glyph(icon, 11.0, color).ink(&look))
        })
    }

    /// The header and the scroll area of panel `id`, docked at `side`.
    fn parts(&self, id: Dock, side: SidebarSide) -> Rail {
        let (s, t) = (self.s, self.t);
        let Some((name, _)) = self.docks.panel(id) else {
            return (self.rail)();
        };
        // Only a panel in view needs its document.
        let panel = s.host.dock_panel(name).map(|p| {
            crate::panel::render_document_with_inputs(t, name, &p.document, &s.panel_inputs)
        });
        let scroll = col()
            .key(id.key("scroll"))
            .w_full()
            .grow(1.)
            .min_h(0.)
            .padding(10.)
            .dress(&rail_room(t))
            .scroll(rune::ScrollSpec::default())
            .child(crate::live::attributed(
                s,
                t,
                name,
                panel.unwrap_or_else(el),
            ));
        (Some(header(t, id, name, &self.name(id), side)), scroll)
    }

    /// Panel `id` as one of several in a column, a strip or the drawer.
    fn member(&self, id: Dock, side: SidebarSide) -> El {
        self.panel_zone(id);
        let (header, scroll) = self.parts(id, side);
        col()
            .key(id.key("sidebar"))
            .w_full()
            .h_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .animate_layout()
            .children(header)
            .child(scroll)
    }

    /// The shell of a column or strip, with its hairline toward the panes.
    fn shell(&self, key: String, side: SidebarSide, size: f32) -> El {
        // The hairline faces the panes, and the shell slides in from its own edge.
        let (border, slide) = match side {
            SidebarSide::Left => ([0.0, 1.0, 0.0, 0.0], (-12.0, 0.0)),
            SidebarSide::Top => ([0.0, 0.0, 1.0, 0.0], (0.0, -12.0)),
            SidebarSide::Bottom => ([1.0, 0.0, 0.0, 0.0], (0.0, 12.0)),
            SidebarSide::Right | SidebarSide::Floating => ([0.0, 0.0, 0.0, 1.0], (12.0, 0.0)),
        };
        let shell = col().key(key);
        let shell = if side.is_horizontal() {
            shell.w_full().h(size).min_h(size)
        } else {
            shell.w(size).min_w(size).h_full()
        };
        let style = PartStyle {
            pad_x: None,
            gap: None,
            ..*self.t.part(Part::Sidebar)
        };
        motion::reflow(
            shell
                .fill(self.t.chrome)
                .wear_bar(&style, border, self.line)
                .animate_layout()
                .transition(Transition::opacity().combined(Transition::offset(slide.0, slide.1))),
        )
    }

    fn group(&self, g: &Group) -> El {
        let grip = || {
            let Some(&first) = g.members.first() else {
                return el();
            };
            self.zone(first.key("sidebar-resize"));
            edge_grip(self.t, g.side, first, g.members.clone())
        };
        if g.is_rail() {
            self.panel_zone(Dock(None));
            let (switcher, scroll) = (self.rail)();
            return self
                .shell("sidebar".into(), g.side, g.size)
                .children(switcher)
                .child(scroll)
                .child(grip());
        }
        let key = format!("dock-{}", g.side.name().to_lowercase());
        let shell = self.shell(key.clone(), g.side, g.size);
        let shell = if let Some(front) = g.front {
            for &id in g.members.iter().filter(|&&id| id != front) {
                self.keep_drafts(id);
            }
            shell
                .child(self.tabs(format!("{key}-tabs"), &g.members, front))
                .child(self.member(front, g.side))
        } else {
            let line = if g.side.is_horizontal() {
                [0.0, 0.0, 0.0, 1.0]
            } else {
                [1.0, 0.0, 0.0, 0.0]
            };
            let members = g.members.iter().enumerate().map(|(i, &id)| {
                let member = self.member(id, g.side);
                if i == 0 {
                    member
                } else {
                    member.border_sides(line, self.line)
                }
            });
            let share = if g.side.is_horizontal() { row() } else { col() };
            shell.child(
                share
                    .key(format!("{key}-panels"))
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .animate_layout()
                    .children(members.collect::<Vec<_>>()),
            )
        };
        shell.child(grip())
    }

    /// What someone typed into a panel that is out of sight stays there.
    fn keep_drafts(&self, id: Dock) {
        let inputs = &self.s.panel_inputs;
        match self.docks.panel(id) {
            Some((name, _)) => inputs.keep(name),
            None => self
                .s
                .host
                .sidebar()
                .iter()
                .for_each(|p| inputs.keep(&p.plugin)),
        }
    }

    fn tabs(&self, key: String, members: &[Dock], front: Dock) -> El {
        let t = self.t;
        self.zone(key.clone());
        let tabs = members.iter().enumerate().map(|(i, &id)| {
            let name = self.name(id);
            let on = id == front;
            chip(t, id.chip_key("tab"), on, &t.look_on(Part::Button, on))
                .role("tab")
                .label(name.clone())
                .help(format!("Show {name}"))
                .checked(on)
                .position_in_set(i + 1, members.len())
                .on_press(move |s: &mut UiState| to_front(s, id))
                .children(self.mark(id, on, members.len() > 3))
                .child(chip_text(t, name, on))
        });
        row()
            .key(key)
            .w_full()
            .h(FOLDED_H)
            .px(6.0)
            .gap(2.0)
            .center_y()
            .shrink_by(0.0)
            .clip_x()
            .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
            .role("tablist")
            .label("Panels")
            .children(tabs.collect::<Vec<_>>())
    }

    fn float(&self, id: Dock) -> El {
        self.panel_zone(id);
        self.zone(id.key("sidebar-resize"));
        let (title, scroll) = self.parts(id, SidebarSide::Floating);
        floating(id.state(self.s), id, self.t, self.layout, title, scroll)
    }

    /// The bar with every folded panel. Each opens over the code from here.
    fn folded(&self) -> Option<El> {
        let t = self.t;
        let folded = &self.docks.plan.folded;
        if folded.is_empty() {
            return None;
        }
        let open = self.s.docking.drawer.get();
        for &id in folded.iter().filter(|&&id| Some(id) != open) {
            self.keep_drafts(id);
        }
        self.zone(FOLDED.into());
        let chips = folded.iter().map(|&id| {
            let name = self.name(id);
            let on = open == Some(id);
            let verb = if on { "Fold" } else { "Open" };
            chip(t, id.chip_key("folded"), on, &t.look_on(Part::Button, on))
                .role("button")
                .label(format!("{verb} {name}"))
                .help(if on {
                    format!("Fold {name} again")
                } else {
                    format!("Open {name} over the code. A wider window has room beside it.")
                })
                .expanded(on)
                .on_press(move |s: &mut UiState, tx: &mut Tx| {
                    if s.docking.drawer.get() == Some(id) {
                        fold(s);
                        return;
                    }
                    to_front(s, id);
                    s.docking.drawer.set(Some(id));
                    if tx.focus_within(FOLDED) {
                        tx.focus_when_shown(panel_focus(s, id), true);
                    }
                })
                .children(self.mark(id, on, folded.len() > 3))
                .child(chip_text(t, name, on))
        });
        Some(
            row()
                .key(FOLDED)
                .w_full()
                .h(FOLDED_H)
                .px(6.0)
                .gap(2.0)
                .center_y()
                .shrink_by(0.0)
                .clip_x()
                .fill(t.chrome)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline)
                .role("toolbar")
                .label("Folded panels")
                .children(chips.collect::<Vec<_>>()),
        )
    }

    /// The folded panel that is open, over the code at its own edge. Part of the code stays
    /// in view, and a click there folds the panel again.
    fn drawer(&self) -> Vec<El> {
        let (s, t) = (self.s, self.t);
        let Some(id) = s.docking.drawer.get() else {
            return Vec::new();
        };
        let side = match id.0 {
            Some(i) => {
                let dock = &s.extra_docks[i];
                dock.placement.or_else(|| {
                    let name = &self.docks.panel(id)?.0;
                    self.layout.panels.get(name).copied()
                })
            }
            None => Some(self.layout.sidebar),
        }
        .unwrap_or_default();
        let dock = id.state(s);
        let [bw, bh] = [self.docks.body[0], self.docks.body[1] - FOLDED_H];
        let size = if side.is_horizontal() {
            dock.height(self.layout).min(bh - DRAWER_KEEP)
        } else {
            dock.width(self.layout).min(bw - DRAWER_KEEP)
        };
        let shell = self.shell("dock-drawer".into(), side, size.max(0.0));
        let edge = Some(0.0);
        let shell = match side {
            SidebarSide::Left => shell.pin(edge, edge, None, edge),
            SidebarSide::Top => shell.pin(edge, edge, edge, None),
            SidebarSide::Bottom => shell.pin(edge, None, edge, edge),
            SidebarSide::Right | SidebarSide::Floating => shell.pin(None, edge, edge, edge),
        };
        let behind = el()
            .key("dock-behind")
            .pin(edge, edge, edge, edge)
            .fill(t.scrim.alpha(if t.dark { 0.35 } else { 0.14 }))
            .transition(Transition::opacity())
            .on_background_press(|s: &mut UiState| {
                fold(s);
            });
        vec![
            behind,
            shell
                .shadow(0.0, 24.0, t.shadow)
                .on_background_press(|_: &mut UiState| {})
                .child(self.member(id, side)),
        ]
    }
}

/// Rune cannot focus a group without any focusable children. The grip of an empty or
/// read-only sidebar stays reachable.
fn rail_has_controls(s: &UiState) -> bool {
    s.host.sidebar().iter().any(|panel| {
        panel
            .document
            .nodes
            .iter()
            .any(|node| node.action.is_some())
            || panel.document.has_graph()
    })
}

/// Where the keyboard goes in panel `id`.
fn panel_focus(s: &UiState, id: Dock) -> String {
    if id.0.is_none() && rail_has_controls(s) {
        "sidebar-scroll".into()
    } else {
        id.key("sidebar")
    }
}

/// The space a sidebar rule asks for around what is in a panel.
pub(crate) fn rail_room(t: &Theme) -> PartStyle {
    let rail = t.part(Part::Sidebar);
    PartStyle {
        pad_x: rail.pad_x,
        gap: rail.gap,
        ..PartStyle::PLAIN
    }
}

/// A tab of a shared column, or a folded panel.
fn chip(t: &Theme, key: String, on: bool, look: &Look) -> El {
    motion::quick(
        crate::live::pressable(row().key(key), t)
            .tall(22.0, look)
            .px(7.0)
            .gap(5.0)
            .radius(6.0)
            .center_y()
            .min_w(24.0)
            .max_w(150.0)
            // The name of the one that shows stays whole.
            .shrink_by(if on { 0.0 } else { 1.0 })
            .clip_x()
            .fill(if on {
                t.raised
            } else {
                rune::Color::TRANSPARENT
            })
            .hover_fill(t.raised)
            .wear(look),
    )
}

fn chip_text(t: &Theme, name: String, on: bool) -> El {
    let look = t.look_on(Part::Button, on);
    text(name)
        .font(look.font(TextStyle::new(11.5, if on { 600.0 } else { 500.0 })))
        .color(if on { t.text } else { t.muted })
        .ink(&look)
        .min_w(0.0)
        .truncate()
}

/// The title of a docked panel: a press moves it on, and buttons detach and close it.
fn header(t: &Theme, id: Dock, plugin: &str, shown: &str, side: SidebarSide) -> El {
    let next = match side {
        SidebarSide::Left => SidebarSide::Bottom,
        SidebarSide::Bottom => SidebarSide::Right,
        SidebarSide::Right => SidebarSide::Top,
        SidebarSide::Top => SidebarSide::Floating,
        SidebarSide::Floating => SidebarSide::Left,
    };
    let look = t.look(Part::PanelTitle, None);
    let title = rune::row()
        .key(id.key("placement"))
        .tall(26., &look)
        .w_full()
        .center_y()
        .px(9.)
        .gap(6.)
        .hover_fill(t.raised)
        .wear(&look)
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .focus_ring(1.5, 0., t.accent)
        .help(format!("Move {shown} to {}", next.name()))
        .label(format!("{shown} · Move to {}", next.name()))
        .child(icons::glyph("layers", 12., t.muted).ink(&look))
        .child(
            rune::text(format!("{shown} · {}", side.name()))
                .font(look.font(TextStyle::new(13., 400.)))
                .color(t.muted)
                .ink(&look)
                .truncate(),
        )
        .on_press(move |s: &mut UiState, tx: &mut Tx| {
            let key = id.key("placement");
            if tx.focused() == Some(key.as_str()) {
                // Another panel may have its title in the old place now.
                tx.focus_when_shown(key, tx.focus_visible());
            }
            id.get(s).placement = Some(next);
            to_front(s, id);
        })
        .shrink()
        .min_w(0.);
    let press = t.look(Part::Button, None).square();
    let button = |key: &str, icon: &str| {
        el().key(id.key(key))
            .size(24., 24.)
            .center()
            .shrink_by(0.)
            .hover_fill(t.raised)
            .wear(&press)
            .role("button")
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .focus_ring(1.5, 0., t.accent)
            .child(icons::glyph(icon, 13., t.muted).ink(&press))
    };
    let detach: fn(&mut UiState, &mut Tx) = match id.0 {
        Some(0) => detach::<0>,
        Some(1) => detach::<1>,
        Some(2) => detach::<2>,
        _ => detach::<3>,
    };
    let plugin = plugin.to_owned();
    row()
        .w_full()
        .center_y()
        .shrink_by(0.)
        .child(title)
        .child(
            button("detach", "external-link")
                .label(format!("Detach {shown}"))
                .help("Open in a separate window · close to dock again")
                .on_press(detach),
        )
        .child(
            button("close", "x")
                .label(format!("Close {shown}"))
                .help("Close this panel · “Open panel” in the command palette brings it back")
                .on_press(move |s: &mut UiState, tx: &mut Tx| {
                    if tx.focus_within(&id.key("sidebar")) {
                        tx.blur();
                    }
                    s.host.command(UiCommand::ClosePanel(plugin.clone()));
                }),
        )
}

/// The resize grip on the edge of a column or strip that faces the panes. Drag it to resize
/// everything in it for this session; double-click it to go back to the configured size.
fn edge_grip(t: &Theme, side: SidebarSide, id: Dock, members: Rc<[Dock]>) -> El {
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
    let set = move |s: &mut UiState, members: &[Dock], size: Option<f32>| {
        let layout = s.host.chrome().layout;
        for &id in members {
            let dock = id.get(s);
            match size {
                Some(size) if vertical => dock.set_width(&layout, size),
                Some(size) => dock.set_height(&layout, size),
                None => (dock.width, dock.height) = (None, None),
            }
        }
    };
    // The way toward the panes grows it.
    let grow = move |dx: f32, dy: f32| match side {
        SidebarSide::Left => dx,
        SidebarSide::Right | SidebarSide::Floating => -dx,
        SidebarSide::Top => dy,
        SidebarSide::Bottom => -dy,
    };
    let dragged = members.clone();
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
                let reset = ev.key == Key::Home && ev.mods == rune::Mods::default();
                if reset {
                    set(s, &members, None);
                }
                return reset;
            };
            if let Some(size) = shown_size(s, id) {
                set(s, &members, Some(size + grow(dx, dy)));
            }
            true
        })
        .on_drag(move |s: &mut UiState, d: &mut Drag, _tx: &mut Tx| {
            if d.phase == Phase::Down {
                if d.clicks >= 2 {
                    set(s, &dragged, None);
                } else {
                    d.data = shown_size(s, id).unwrap_or_default();
                }
                return;
            }
            // Escape restores the size the drag started from.
            let travel = if d.cancelled() { 0.0 } else { grow(d.dx, d.dy) };
            set(s, &dragged, Some(d.data + travel));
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
        // A plugin panel has its close button in the title below.
        .child(
            row()
                .grow(1.0)
                .justify_end()
                .children(id.0.is_none().then(|| {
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
                        .child(icons::glyph("x", 11.0, t.dim))
                })),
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
    let style = PartStyle {
        pad_x: None,
        gap: None,
        ..*t.part(Part::Sidebar)
    };
    let card = col()
        .key(id.key("sidebar"))
        .w(w)
        .h(h)
        .radius(10.0)
        .clip_rounded(10.0)
        .fill(t.chrome)
        .border(1.0, t.hairline_strong)
        .dress(&style)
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
    use rune::Env;
    use zeile_core::Workspace;
    use zeile_protocol::{BarPosition, EditorLayout, SidebarSide};

    use super::{DockState, FLOAT_HEADER_H, FLOAT_INSET, clamp_origin};
    use crate::{ConflictBanner, EditorHost, LaunchSpec, SimpleHost, TerminalDrawer};

    fn layout(side: SidebarSide) -> EditorLayout {
        EditorLayout {
            sidebar: side,
            ..EditorLayout::default()
        }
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

    #[test]
    fn panels_share_the_window_as_it_is_in_this_frame() {
        type Setup = fn(&mut SimpleHost);
        let setups: [Setup; 6] = [
            |_| {},
            |h| h.set_chrome_modes(false, true),
            |h| h.set_compact_chrome(true),
            |h| {
                h.set_layout(EditorLayout {
                    status: BarPosition::Hidden,
                    ..h.chrome().layout
                });
            },
            |h| {
                h.set_terminal(Some(TerminalDrawer {
                    visible: true,
                    ..TerminalDrawer::default()
                }));
            },
            |h| {
                h.set_terminal(Some(TerminalDrawer::default()));
                h.set_conflict(Some(ConflictBanner::default()));
            },
        ];
        for (i, setup) in setups.into_iter().enumerate() {
            let mut host = SimpleHost::new(Workspace::with_text("code"));
            setup(&mut host);
            let mut rt = crate::build_app(Box::new(host), LaunchSpec::default())
                .headless_runtime((900.0, 700.0), Env::new(true, 1.0));
            for _ in 0..30 {
                rt.frame(1.0 / 60.0);
            }
            // One frame after someone pulled at the edge.
            for size in [(1200.0, 640.0), (700.0, 900.0)] {
                rt.set_viewport(size, 1.0);
                rt.frame(1.0 / 60.0);
                let known = rt.state.extra_docks[0].body.get().expect("a body");
                rt.settle_all();
                let all = rt.elements();
                let body = all.iter().find(|e| e.key.as_deref() == Some("body"));
                let [_, _, w, h] = body.expect("a body").rect;
                assert!(
                    (known[0] - w).abs() < 0.5 && (known[1] - h).abs() < 0.5,
                    "{i} at {size:?}: {known:?} is laid out as {w} by {h}"
                );
            }
        }
    }
}
