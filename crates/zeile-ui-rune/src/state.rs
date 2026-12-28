//! The Rune app state: the boxed host plus per-pane row caches.
//!
//! Rune builds virtual rows lazily through `Fn(&UiState, usize)` callbacks, so a row can't
//! borrow a [`Projection`] across frames. Instead each pane keeps the row specs it built for
//! the current host version; a cache miss projects a window of rows around the request so a
//! viewport costs one projection, not one per row.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rune::Live;
use zeile_core::{BufferId, BufferKind, LanguageId, PaneId, ProjectionKind, Revision};
use zeile_display::{
    BufferDecorations, ParsedMarkdown, ParsedOrg, Projection, ProjectionOptions, RowSpec,
    parse_markdown_document, parse_org_document,
};
use zeile_protocol::Part;

use crate::host::{EditorHost, GitWorkbenchTab};
use crate::metrics::{CodeMetrics, DRAWER_MAX_H, DRAWER_MIN_H, MONO_ADVANCE_EM, ZEN_TEXT_X};
use crate::theme::{Theme, ThemePalette};

/// Columns of room kept between the caret and the right or left edge of a code pane.
const HSCROLL_MARGIN_COLS: f32 = 6.0;

/// The caret position the view last scrolled to: pane, buffer, row, and caret byte.
pub(crate) type FollowKey = (PaneId, BufferId, usize, usize);

/// Whether a pane already had the saved scroll of the buffer it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Restored {
    /// The pane is laid out for the first time.
    New,
    /// The pane showed another buffer before.
    Switched,
    Already,
}

/// Rows projected around a cache miss.
const WINDOW_BEFORE: usize = 24;
const WINDOW_AFTER: usize = 72;

/// Knowledge graph node positions by node id.
pub(crate) type GraphPositions = HashMap<String, [f32; 2]>;

/// What the view needs to know about a pane before building rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PaneMeta {
    pub row_count: usize,
    pub fixed_height: bool,
    pub active_row: Option<usize>,
    /// Columns per indent stop (indent guides).
    pub indent_width: usize,
    /// Source line of the primary caret (relative line numbers).
    pub caret_line: usize,
}

impl PaneMeta {
    const EMPTY: Self = Self {
        row_count: 0,
        fixed_height: true,
        active_row: None,
        indent_width: zeile_display::DEFAULT_INDENT_WIDTH,
        caret_line: 0,
    };
}

/// Pan and zoom of one graph canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GraphView {
    pub pan: [f32; 2],
    pub zoom: f32,
    /// The pan when the current drag started.
    pub grab: [f32; 2],
}

impl Default for GraphView {
    fn default() -> Self {
        Self {
            pan: [0.0, 0.0],
            zoom: 1.0,
            grab: [0.0, 0.0],
        }
    }
}

impl GraphView {
    pub(crate) const MIN_ZOOM: f32 = 0.4;
    pub(crate) const MAX_ZOOM: f32 = 3.0;

    /// Zooms by `factor` around canvas point `at`, keeping that point still.
    pub(crate) fn zoom_at(&mut self, factor: f32, at: [f32; 2]) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let z = (self.zoom * factor).clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        let k = z / self.zoom;
        self.pan = [
            at[0] - (at[0] - self.pan[0]) * k,
            at[1] - (at[1] - self.pan[1]) * k,
        ];
        self.zoom = z;
    }

    /// Whether the view is moved or zoomed away from the fitted layout.
    pub(crate) fn is_moved(&self) -> bool {
        self.pan != [0.0, 0.0] || (self.zoom - 1.0).abs() > f32::EPSILON
    }

    /// Where layout point `p` lands on the canvas.
    pub(crate) fn apply(&self, p: [f32; 2]) -> [f32; 2] {
        [
            self.pan[0] + p[0] * self.zoom,
            self.pan[1] + p[1] * self.zoom,
        ]
    }
}

/// The overview ruler's scroll thumb, moved by live values so it follows the scroll exactly.
#[derive(Clone)]
pub(crate) struct RulerThumb {
    pub top: Live<f32>,
    pub height: Live<f32>,
}

#[derive(Debug, Default)]
struct PaneCache {
    version: u64,
    /// `host.style().rev` the rows were projected with.
    style_rev: u64,
    /// [`CodeMetrics::cache_key`] the rows were projected with.
    metrics: [u32; 6],
    meta: Option<PaneMeta>,
    estimates: Rc<Vec<f32>>,
    rows: HashMap<usize, RowSpec>,
}

/// How many drawn rows to remember, far more than a screen shows.
const HIT_ROWS: usize = 2048;

/// The state Rune owns: the editor host and render caches.
pub struct UiState {
    pub(crate) host: Box<dyn EditorHost>,
    workspace_epoch: Cell<u64>,
    pub(crate) scenes: Vec<&'static str>,
    cache: RefCell<HashMap<PaneId, PaneCache>>,
    empty: BufferDecorations,
    /// The caret last scrolled into view.
    pub(crate) followed: Cell<Option<FollowKey>>,
    /// The row height the panes' scroll offsets were made for.
    pub(crate) scrolled_line_h: Cell<f32>,
    /// Parsed Markdown per buffer revision, so caret moves never re-parse the document.
    parsed: RefCell<HashMap<BufferId, (Revision, Rc<ParsedMarkdown>)>>,
    /// Parsed Org per buffer revision, alongside [`Self::parsed`].
    parsed_org: RefCell<HashMap<BufferId, (Revision, Rc<ParsedOrg>)>>,
    /// Width of each pane's row surface in the last frame.
    pane_widths: RefCell<HashMap<PaneId, f32>>,
    /// Horizontal scroll of monospace rows, and the pane width it was made for, per pane.
    hscroll: RefCell<HashMap<PaneId, (f32, f32)>>,
    theme: RefCell<Option<(ThemePalette, u64, Rc<Theme>)>>,
    plain_theme: RefCell<Option<(ThemePalette, Rc<Theme>)>>,
    /// The size of the window in the frame drawn last, endless before the first one.
    pub(crate) window: Cell<(f32, f32)>,
    /// The size [`Self::theme`] was made for.
    themed_window: Cell<(f32, f32)>,
    /// Source lines of the rows built since the last poll, per pane.
    visible: RefCell<HashMap<PaneId, (usize, usize)>>,
    /// Height of each pane's body (below its header) in the last frame.
    pane_heights: RefCell<HashMap<PaneId, f32>>,
    /// Zen mode as of the frame being built (rows drop their gutter).
    pub(crate) zen: Cell<bool>,
    /// Size of each pane's body in the last frame (the graph pane lays out to it).
    pane_bodies: RefCell<HashMap<PaneId, [f32; 2]>>,
    /// Knowledge graph node positions by id, per canvas, with the key they were laid out for.
    graph_layouts: RefCell<HashMap<String, (u64, Rc<GraphPositions>)>>,
    /// Seconds of the last poll; drives the terminal caret and the agent HUD pulse.
    pub(crate) now: Cell<f64>,
    /// The controls under the pointer that a style rule makes larger there.
    pub(crate) swell: RefCell<crate::swell::Swell>,
    /// The tab under the pointer (its close button shows).
    pub(crate) hover_tab: Option<(PaneId, BufferId)>,
    /// Pan and zoom of each graph canvas, by slot.
    pub(crate) graph_views: HashMap<String, GraphView>,
    /// The graph node under the pointer, as (canvas slot, node id): its neighbourhood lights up.
    pub(crate) graph_hover: Option<(String, String)>,
    /// Height of the terminal drawer, dragged by its handle.
    pub(crate) drawer_h: f32,
    /// Seconds when the pending chord started (the which-key sheet waits a beat).
    pub(crate) pending_since: Cell<Option<f64>>,
    /// Scroll thumbs of the overview rulers.
    ruler_thumbs: RefCell<HashMap<PaneId, RulerThumb>>,
    /// The vertical offset each pane's row viewport last reported, until the next poll reads it.
    scroll_probes: RefCell<HashMap<PaneId, Rc<Cell<Option<f32>>>>>,
    /// The buffer whose saved scroll was last applied to each pane.
    scroll_restored: RefCell<HashMap<PaneId, BufferId>>,
    /// Code typography for the frame being built.
    metrics: Cell<CodeMetrics>,
    /// The `(sans, mono)` families Rune's slots hold, as last applied.
    pub(crate) applied_families: RefCell<(String, String)>,
    /// The Git Workbench row under the pointer (its quick actions show).
    pub(crate) git_hover: Option<(GitWorkbenchTab, usize)>,
    /// The Git Workbench selection last scrolled into view: tab, row, and hunk.
    pub(crate) followed_git: Cell<Option<(GitWorkbenchTab, usize, usize, u64)>>,
    /// The Config Studio setting last scrolled into view.
    pub(crate) followed_setting: RefCell<Option<String>>,
    /// The Config Studio's `config.mr` footer card is expanded.
    pub(crate) settings_source_open: bool,
    /// The plugin context menu opened by a secondary click in a source pane.
    pub(crate) panel_inputs: crate::panel::PanelInputs,
    /// The chosen row of the popup a plugin drew this frame, and the one last scrolled to.
    pub(crate) popup_row: RefCell<Option<String>>,
    pub(crate) followed_popup_row: Option<String>,
    /// What the person clicked once in a popup that a plugin draws.
    pub(crate) asked: Option<crate::asked::Asked>,
    /// The question in front, and since when ([`crate::consent`]).
    pub(crate) question: RefCell<Option<(crate::consent::Question, std::time::Instant)>>,
    /// A plugin draws the open palette in this frame, or the context menu.
    pub(crate) palette_drawn: Cell<bool>,
    pub(crate) menu_drawn: Cell<bool>,
    /// The row the person clicked in the palette of a plugin, whose page stays where it is.
    pub(crate) popup_page: Option<crate::popup::Page>,
    /// The chosen row of the native list that is open, as last scrolled to.
    pub(crate) followed_choice: Option<crate::overlay::Choice>,
    /// The version of the host after which a poll last looked for that row.
    pub(crate) popup_look: u64,
    pub(crate) studio_ui: crate::agent_studio::StudioUi,
    pub(crate) surface_menu: Option<crate::surface::SurfaceMenu>,
    /// Inspect mode: the hover highlight and the keyboard's region cursor.
    pub(crate) guide: crate::shortcuts::Guide,
    pub(crate) clipboard: crate::clipboard::Clipboard,
    /// The rows drawn last, for clicks and drags in their text.
    hit_rows: RefCell<HashMap<(PaneId, usize), Rc<crate::pane::HitRow>>>,
    pub(crate) reader: crate::reader::Reader,
    /// Where the caret of the pane with the focus was drawn, in window points.
    pub(crate) caret_at: Live<[f32; 4]>,
    /// Where the body of that pane was drawn.
    pub(crate) body_at: Live<[f32; 4]>,
    /// The mouse button is down in a pane's text.
    pub(crate) text_drag: Option<crate::pointer::TextDrag>,
    pub(crate) inspect: crate::inspect::Inspect,
    /// Session rail geometry: a dragged size and the floating panel's position.
    pub(crate) dock: crate::dock::DockState,
    pub(crate) windows: [crate::dock::Detached; 4],
    pub(crate) extra_docks: [crate::dock::DockState; 4],
    pub(crate) docking: crate::dock::Docking,
    pub(crate) focus_zones: RefCell<Vec<String>>,
    pub(crate) live: crate::live::LiveState,
}

impl UiState {
    /// Wraps a host.
    #[must_use]
    pub fn new(host: Box<dyn EditorHost>) -> Self {
        Self {
            workspace_epoch: Cell::new(host.workspace_epoch()),
            host,
            scenes: Vec::new(),
            cache: RefCell::new(HashMap::new()),
            empty: BufferDecorations::default(),
            followed: Cell::new(None),
            scrolled_line_h: Cell::new(0.0),
            parsed: RefCell::new(HashMap::new()),
            parsed_org: RefCell::new(HashMap::new()),
            pane_widths: RefCell::new(HashMap::new()),
            hscroll: RefCell::new(HashMap::new()),
            theme: RefCell::default(),
            plain_theme: RefCell::default(),
            window: Cell::new((f32::INFINITY, f32::INFINITY)),
            themed_window: Cell::default(),
            visible: RefCell::new(HashMap::new()),
            pane_heights: RefCell::new(HashMap::new()),
            zen: Cell::new(false),
            pane_bodies: RefCell::new(HashMap::new()),
            graph_layouts: RefCell::new(HashMap::new()),
            now: Cell::new(0.0),
            swell: RefCell::default(),
            hover_tab: None,
            graph_views: HashMap::new(),
            graph_hover: None,
            drawer_h: crate::terminal::TERMINAL_DRAWER_H,
            pending_since: Cell::new(None),
            ruler_thumbs: RefCell::new(HashMap::new()),
            scroll_probes: RefCell::new(HashMap::new()),
            scroll_restored: RefCell::new(HashMap::new()),
            metrics: Cell::new(CodeMetrics::default()),
            applied_families: RefCell::new((
                crate::host::BUNDLED_UI_FAMILY.to_owned(),
                crate::host::FALLBACK_MONO_FAMILY.to_owned(),
            )),
            git_hover: None,
            followed_git: Cell::new(None),
            followed_setting: RefCell::new(None),
            settings_source_open: false,
            panel_inputs: Default::default(),
            studio_ui: Default::default(),
            surface_menu: None,
            popup_row: RefCell::default(),
            followed_popup_row: None,
            asked: None,
            question: RefCell::default(),
            palette_drawn: Cell::new(false),
            menu_drawn: Cell::new(false),
            popup_page: None,
            followed_choice: None,
            popup_look: 0,
            inspect: Default::default(),
            guide: Default::default(),
            clipboard: Default::default(),
            hit_rows: Default::default(),
            reader: Default::default(),
            caret_at: Live::new([0.0; 4]),
            body_at: Live::new([0.0; 4]),
            text_drag: None,
            dock: crate::dock::DockState::default(),
            extra_docks: Default::default(),
            windows: Default::default(),
            docking: Default::default(),
            focus_zones: Default::default(),
            live: Default::default(),
        }
    }

    /// A permission or quit question has the keyboard. One of an agent that opened on its own
    /// leaves the keys where they were.
    pub(crate) fn asked(&self) -> bool {
        match self.host.capability_prompt() {
            Some(p) => !p
                .ask
                .as_ref()
                .is_some_and(crate::host::CapabilityAsk::is_uninvited),
            None => self.host.quit_confirm().is_some(),
        }
    }

    /// One of Zeile's own questions (capability approval, quit confirmation, a client
    /// asking to connect) is on screen. Nothing may cover it or take its keys.
    pub(crate) fn trusted_prompt(&self) -> bool {
        self.host.capability_prompt().is_some()
            || self.host.quit_confirm().is_some()
            || self.live.asks_to_connect()
    }

    /// Code typography for the frame being built.
    pub(crate) fn metrics(&self) -> CodeMetrics {
        self.metrics.get()
    }

    /// Reads the host's font size, line height, ligatures, and active style geometry
    /// (`editor.text`, `editor.gutter`) for the next frame.
    ///
    /// The column width is measured every frame. Rune draws the first frames before the code
    /// font has loaded and does not announce the switch, so a width kept here would stay the
    /// fallback font's. Rune caches the measurement itself.
    pub(crate) fn refresh_metrics(&self) {
        let prefs = self.host.view_prefs();
        let font = prefs.code_font_size();
        let t = self.theme();
        let text = t.part(Part::Text);
        let gutter = t.part(Part::Gutter);
        let letter_spacing = text.spacing.map_or(0.0, |s| f32::from(s) / 10.0);
        let text_pad_x = text.pad_x.map_or(0.0, f32::from);
        let gutter_width = gutter.width.map(f32::from);
        let gutter_pad_x = gutter.pad_x.map_or(0.0, f32::from);
        self.metrics.set(CodeMetrics {
            font,
            line_h: prefs.row_height(),
            char_w: measure_column(font, letter_spacing),
            ligatures: prefs.ligatures,
            letter_spacing,
            text_pad_x,
            gutter_width,
            gutter_pad_x,
        });
    }

    /// Points the Rune font slots at the host's families, when they changed since the last
    /// call. Returns true when it switched them.
    pub(crate) fn sync_font_families(&self, tx: &mut rune::Tx) -> bool {
        let families = self.host.view_prefs().font_families();
        if *self.applied_families.borrow() == families {
            return false;
        }
        tx.set_font_families(families.0.clone(), families.1.clone());
        *self.applied_families.borrow_mut() = families;
        true
    }

    /// Sets the drawer height, clamped to its drag limits.
    pub(crate) fn set_drawer_h(&mut self, h: f32) {
        if h.is_finite() {
            self.drawer_h = h.clamp(DRAWER_MIN_H, DRAWER_MAX_H);
        }
    }

    /// The pan and zoom of graph canvas `slot`.
    pub(crate) fn graph_view(&self, slot: &str) -> GraphView {
        self.graph_views.get(slot).copied().unwrap_or_default()
    }

    /// The pan and zoom of graph canvas `slot`, for changing.
    pub(crate) fn graph_view_mut(&mut self, slot: &str) -> &mut GraphView {
        self.graph_views.entry(slot.to_owned()).or_default()
    }

    /// The live scroll thumb of `pane`'s ruler.
    pub(crate) fn ruler_thumb(&self, pane: PaneId) -> RulerThumb {
        self.ruler_thumbs
            .borrow_mut()
            .entry(pane)
            .or_insert_with(|| RulerThumb {
                top: Live::new(0.0),
                height: Live::new(0.0),
            })
            .clone()
    }

    /// The cell a pane's row viewport writes its vertical scroll offset into.
    pub(crate) fn scroll_probe(&self, pane: PaneId) -> Rc<Cell<Option<f32>>> {
        self.scroll_probes
            .borrow_mut()
            .entry(pane)
            .or_default()
            .clone()
    }

    /// The vertical offset `pane` reported since the last call, if it scrolled.
    pub(crate) fn take_scroll(&self, pane: PaneId) -> Option<f32> {
        self.scroll_probes
            .borrow()
            .get(&pane)
            .and_then(|c| c.take())
    }

    /// Notes that `pane` has the saved scroll of `buffer`, and says what it had before.
    pub(crate) fn mark_scroll_restored(&self, pane: PaneId, buffer: BufferId) -> Restored {
        match self.scroll_restored.borrow_mut().insert(pane, buffer) {
            None => Restored::New,
            Some(old) if old != buffer => Restored::Switched,
            Some(_) => Restored::Already,
        }
    }

    /// Applies every pane's saved scroll once more.
    pub(crate) fn restore_scroll_again(&self) {
        self.scroll_restored.borrow_mut().clear();
    }

    /// The row showing source `line` in `pane`'s current projection.
    pub(crate) fn row_of_line(&self, pane: PaneId, line: usize) -> Option<usize> {
        self.with_projection(pane, |p| p.source_line_to_row(line))
    }

    /// Whether the which-key sheet should show at `now`: a chord is pending and has waited
    /// `delay_ms`. Records when the chord started.
    pub(crate) fn whichkey_due(&self, pending: bool, delay_ms: u32) -> bool {
        if !pending {
            self.pending_since.set(None);
            return false;
        }
        let now = self.now.get();
        let since = self.pending_since.get().unwrap_or_else(|| {
            self.pending_since.set(Some(now));
            now
        });
        // Headless snapshots and tests never tick the clock: show the sheet at once there.
        delay_ms == 0 || now - since >= f64::from(delay_ms) / 1000.0 || crate::is_headless()
    }

    /// The on phase of a half-second blink (terminal caret, agent HUD dot).
    pub(crate) fn blink_on(&self) -> bool {
        blink_phase(self.now.get())
    }

    /// The node positions of graph canvas `slot` laid out for `key`, computed by `layout`
    /// only when the key changed since the last frame.
    pub(crate) fn graph_positions(
        &self,
        slot: &str,
        key: u64,
        layout: impl FnOnce() -> GraphPositions,
    ) -> Rc<GraphPositions> {
        if let Some((k, pos)) = self.graph_layouts.borrow().get(slot)
            && *k == key
        {
            return Rc::clone(pos);
        }
        let pos = Rc::new(layout());
        self.graph_layouts
            .borrow_mut()
            .insert(slot.to_owned(), (key, Rc::clone(&pos)));
        pos
    }

    /// `e` drawn with [`Self::plain_theme`], on the plain canvas when a style may have changed
    /// what lies under it.
    pub(crate) fn on_plain_ground(&self, e: rune::El) -> rune::El {
        if self.host.style().layers.is_empty() {
            return e;
        }
        let ground = rune::el().shrink_by(0.0).fill(self.plain_theme().bg);
        ground.child(e)
    }

    /// The host's palette with every style layer applied.
    pub(crate) fn theme(&self) -> Rc<Theme> {
        let (palette, stack) = (self.host.theme(), self.host.style());
        let window = self.window.get();
        let mut held = self.theme.borrow_mut();
        if let Some((p, rev, theme)) = &*held
            && (*p, *rev) == (palette, stack.rev)
            && (!theme.sized || self.themed_window.get() == window)
        {
            return Rc::clone(theme);
        }
        let theme = Rc::new(crate::style::themed_for(&palette, stack, window));
        self.themed_window.set(window);
        *held = Some((palette, stack.rev, Rc::clone(&theme)));
        theme
    }

    /// The host's palette alone. Every question that can lose work or allow something draws with
    /// it, so nothing that was restyled can hide or disguise them.
    pub(crate) fn plain_theme(&self) -> Rc<Theme> {
        let palette = self.host.theme();
        let mut held = self.plain_theme.borrow_mut();
        if let Some((p, theme)) = &*held
            && *p == palette
        {
            return Rc::clone(theme);
        }
        let theme = Rc::new(Theme::from_palette(&palette));
        *held = Some((palette, Rc::clone(&theme)));
        theme
    }

    /// The editor host.
    #[must_use]
    pub fn host(&self) -> &dyn EditorHost {
        self.host.as_ref()
    }

    /// The editor host, mutably.
    pub fn host_mut(&mut self) -> &mut dyn EditorHost {
        self.host.as_mut()
    }

    /// The host as its concrete type (for tests and embedders).
    #[must_use]
    pub fn host_as<T: EditorHost>(&self) -> Option<&T> {
        let any: &dyn Any = self.host.as_ref();
        any.downcast_ref::<T>()
    }

    /// Where the caret was drawn, `[x, y, w, h]` in window points (for tests).
    #[doc(hidden)]
    #[must_use]
    pub fn caret_drawn(&self) -> [f32; 4] {
        self.caret_at.get()
    }

    /// The host as its concrete type, mutably.
    pub fn host_as_mut<T: EditorHost>(&mut self) -> Option<&mut T> {
        let any: &mut dyn Any = self.host.as_mut();
        any.downcast_mut::<T>()
    }

    /// Records that the row showing `source_line` of `pane` was built (it is on screen).
    pub(crate) fn note_visible(&self, pane: PaneId, source_line: usize) {
        let mut visible = self.visible.borrow_mut();
        let entry = visible.entry(pane).or_insert((source_line, source_line));
        entry.0 = entry.0.min(source_line);
        entry.1 = entry.1.max(source_line);
    }

    /// Source line ranges built since the last call.
    pub(crate) fn take_visible(&self) -> Vec<(PaneId, std::ops::Range<usize>)> {
        self.visible
            .borrow_mut()
            .drain()
            .map(|(pane, (a, b))| (pane, a..b + 1))
            .collect()
    }

    /// Builds a projection of `pane` and runs `f` on it.
    pub(crate) fn with_projection<R>(
        &self,
        pane_id: PaneId,
        f: impl FnOnce(&Projection<'_>) -> R,
    ) -> Option<R> {
        let ws = self.host.workspace();
        let pane = ws.pane(pane_id)?;
        let buffer = ws.buffer(pane.buffer_id)?;
        if matches!(buffer, BufferKind::Panel(_)) {
            return None;
        }
        let decorations = self.host.decorations(pane.buffer_id).unwrap_or(&self.empty);
        let active = pane_id == ws.active_pane_id();
        let ime = if active { ws.ime_preedit() } else { None };
        let options = ProjectionOptions {
            insert_mode: active && ws.has_bar_caret(),
            char_width_px: self.metrics().char_w,
            markdown: (!active && pane.projection == ProjectionKind::MarkdownRich).then_some(
                zeile_display::MarkdownOptions {
                    inactive_embeds: true,
                    ..zeile_display::MarkdownOptions::RICH
                },
            ),
        };
        let is_org = buffer
            .as_text_document()
            .is_some_and(|d| d.language() == LanguageId::Org);
        let today = self.host.today();
        let projection = match (buffer, pane.projection) {
            (BufferKind::Text(_), ProjectionKind::OrgRich | ProjectionKind::RawSource)
                if is_org =>
            {
                let parsed = self.parsed_org(pane.buffer_id, buffer)?;
                Projection::with_parsed_org(
                    buffer,
                    pane.projection,
                    &pane.selections,
                    &pane.folds,
                    decorations,
                    ime,
                    options,
                    &parsed,
                )
                .with_today(today)
            }
            (BufferKind::Text(_), ProjectionKind::MarkdownRich | ProjectionKind::RawSource) => {
                let parsed = self.parsed_markdown(pane.buffer_id, buffer)?;
                Projection::with_parsed_markdown(
                    buffer,
                    pane.projection,
                    &pane.selections,
                    &pane.folds,
                    decorations,
                    ime,
                    options,
                    &parsed,
                )
            }
            _ => Projection::with_options(
                buffer,
                pane.projection,
                &pane.selections,
                &pane.folds,
                decorations,
                ime,
                options,
            ),
        };
        Some(f(&projection))
    }

    /// The parsed Markdown of `buffer` at its current revision, parsing only on a miss.
    fn parsed_markdown(&self, id: BufferId, buffer: &BufferKind) -> Option<Rc<ParsedMarkdown>> {
        let text = buffer.text()?;
        let revision = buffer.revision();
        if let Some((rev, parsed)) = self.parsed.borrow().get(&id)
            && *rev == revision
        {
            return Some(Rc::clone(parsed));
        }
        let parsed = Rc::new(parse_markdown_document(text));
        self.parsed
            .borrow_mut()
            .insert(id, (revision, Rc::clone(&parsed)));
        Some(parsed)
    }

    /// The parsed Org of `buffer` at its current revision, parsing only on a miss.
    fn parsed_org(&self, id: BufferId, buffer: &BufferKind) -> Option<Rc<ParsedOrg>> {
        let text = buffer.text()?;
        let revision = buffer.revision();
        if let Some((rev, parsed)) = self.parsed_org.borrow().get(&id)
            && *rev == revision
        {
            return Some(Rc::clone(parsed));
        }
        let parsed = Rc::new(parse_org_document(text));
        self.parsed_org
            .borrow_mut()
            .insert(id, (revision, Rc::clone(&parsed)));
        Some(parsed)
    }

    /// Records the width of a pane's row surface from the last layout.
    pub(crate) fn set_pane_width(&self, pane: PaneId, width: f32) {
        if width.is_finite() && width > 0.0 {
            self.pane_widths.borrow_mut().insert(pane, width);
        }
    }

    /// Records the height of a pane's body from the last layout.
    pub(crate) fn set_pane_height(&self, pane: PaneId, height: f32) {
        if height.is_finite() && height > 0.0 {
            self.pane_heights.borrow_mut().insert(pane, height);
        }
    }

    /// Left edge of code text: after the gutter, or a plain margin in zen mode.
    pub(crate) fn code_text_x(&self) -> f32 {
        if self.zen.get() {
            ZEN_TEXT_X + self.metrics().text_pad_x
        } else {
            self.metrics().code_text_x()
        }
    }

    /// Records the size of a pane's body from the last layout.
    pub(crate) fn set_pane_body(&self, pane: PaneId, size: [f32; 2]) {
        if size.iter().all(|v| v.is_finite() && *v > 0.0) {
            self.pane_bodies.borrow_mut().insert(pane, size);
        }
    }

    /// The size of a pane's body, when laid out.
    pub(crate) fn pane_body(&self, pane: PaneId) -> Option<[f32; 2]> {
        self.pane_bodies.borrow().get(&pane).copied()
    }

    /// The height of a pane's body, when laid out.
    pub(crate) fn pane_height(&self, pane: PaneId) -> Option<f32> {
        self.pane_heights.borrow().get(&pane).copied()
    }

    /// The width of a pane's row surface, when laid out.
    pub(crate) fn pane_width(&self, pane: PaneId) -> Option<f32> {
        self.pane_widths.borrow().get(&pane).copied()
    }

    /// Whether the Agent Studio, the Git Workbench or Settings fill the window, so that the
    /// panes and everything docked are out of sight.
    pub(crate) fn note_hit_row(&self, pane: PaneId, row: crate::pane::HitRow) {
        let mut rows = self.hit_rows.borrow_mut();
        let at = row.spec.row_idx;
        if rows.len() >= HIT_ROWS {
            rows.retain(|&(p, r), _| p != pane || r.abs_diff(at) < HIT_ROWS / 8);
        }
        if rows.len() >= HIT_ROWS {
            rows.retain(|&(p, _), _| p == pane);
        }
        rows.insert((pane, at), Rc::new(row));
    }

    pub(crate) fn hit_row(&self, pane: PaneId, row: usize) -> Option<Rc<crate::pane::HitRow>> {
        self.hit_rows.borrow().get(&(pane, row)).cloned()
    }

    pub(crate) fn full_canvas(&self) -> bool {
        self.host.agent_studio().is_some()
            || self.host.git_workbench().is_some()
            || self.host.settings_view().is_some()
    }

    /// Horizontal scroll of a pane's monospace rows.
    pub(crate) fn hscroll(&self, pane: PaneId) -> f32 {
        self.hscroll.borrow().get(&pane).map_or(0.0, |at| at.0)
    }

    /// Scrolls a monospace pane horizontally just far enough to keep its caret visible.
    pub(crate) fn follow_caret_x(&self, pane: PaneId) {
        let meta = self.pane_meta(pane);
        if !meta.fixed_height {
            self.hscroll.borrow_mut().remove(&pane);
            return;
        }
        let Some(width) = self.pane_width(pane) else {
            return;
        };
        let caret = meta
            .active_row
            .and_then(|r| self.row_spec(pane, r))
            .and_then(|spec| {
                let c = spec.carets.iter().find(|c| c.is_primary)?;
                let at = zeile_display::floor_char_boundary(
                    &spec.text,
                    c.byte_offset.min(spec.text.len()),
                );
                Some(spec.text[..at].chars().count())
            });
        let Some(col) = caret else {
            return;
        };
        let m = self.metrics();
        let char_w = m.char_w;
        let view_w = (width - self.code_text_x() - m.text_pad_x - 8.0).max(char_w * 4.0);
        let margin = (HSCROLL_MARGIN_COLS * char_w).min(view_w / 3.0);
        let caret_x = col as f32 * char_w;
        // A pane that got wider shows as much of the line's start as the caret allows.
        let made = self.hscroll.borrow().get(&pane).copied();
        let mut sx = made.filter(|at| width <= at.1).map_or(0.0, |at| at.0);
        if caret_x < sx + margin {
            sx = (caret_x - margin).max(0.0);
        } else if caret_x + char_w > sx + view_w - margin {
            sx = caret_x + char_w - view_w + margin;
        }
        let sx = (sx / char_w).round() * char_w;
        self.hscroll.borrow_mut().insert(pane, (sx.max(0.0), width));
    }

    fn refresh(&self, pane: PaneId) {
        let version = self.host.version();
        let style_rev = self.host.style().rev;
        let metrics = self.metrics().cache_key();
        let mut cache = self.cache.borrow_mut();
        let entry = cache.entry(pane).or_default();
        if entry.meta.is_some()
            && entry.version == version
            && entry.style_rev == style_rev
            && entry.metrics == metrics
        {
            return;
        }
        entry.version = version;
        entry.style_rev = style_rev;
        entry.metrics = metrics;
        entry.rows.clear();
        self.hit_rows.borrow_mut().retain(|&(p, _), _| p != pane);
        let computed = self.with_projection(pane, |p| {
            let ws = self.host.workspace();
            let insert = pane == ws.active_pane_id() && ws.has_bar_caret();
            let active_row = ws.pane(pane).and_then(|pn| {
                let text = ws.buffer(pn.buffer_id)?.text()?;
                let sel = pn.selections.primary();
                Some(p.row_for_byte(if insert { sel.head } else { sel.cursor(text) }))
            });
            let caret_line = ws
                .pane(pane)
                .and_then(|pn| {
                    let text = ws.buffer(pn.buffer_id)?.text()?;
                    let sel = pn.selections.primary();
                    let at = if insert { sel.head } else { sel.cursor(text) };
                    Some(text.line_col_bytes(at).0.0)
                })
                .unwrap_or(0);
            let meta = PaneMeta {
                row_count: p.row_count(),
                fixed_height: p.is_fixed_height(),
                active_row,
                indent_width: p.indent_width(),
                caret_line,
            };
            let estimates = if meta.fixed_height {
                Vec::new()
            } else {
                let md_line_h = self.theme().prose_line_h();
                (0..p.row_count())
                    .map(|r| p.estimated_row_height(r, md_line_h))
                    .collect()
            };
            (meta, estimates)
        });
        let (meta, estimates) = computed.unwrap_or((PaneMeta::EMPTY, Vec::new()));
        entry.meta = Some(meta);
        entry.estimates = Rc::new(estimates);
    }

    /// Row count, height mode, and caret row of a pane at the host's current version.
    pub(crate) fn pane_meta(&self, pane: PaneId) -> PaneMeta {
        self.refresh(pane);
        self.cache
            .borrow()
            .get(&pane)
            .and_then(|c| c.meta)
            .unwrap_or(PaneMeta::EMPTY)
    }

    /// The estimated height of a rich Markdown row.
    pub(crate) fn row_estimate(&self, pane: PaneId, row: usize) -> f32 {
        self.refresh(pane);
        self.cache
            .borrow()
            .get(&pane)
            .and_then(|c| c.estimates.get(row).copied())
            .unwrap_or_else(|| self.metrics().line_h)
    }

    /// The spec of one row together with its pane metadata, refreshing the cache once.
    pub(crate) fn row_spec_and_meta(
        &self,
        pane: PaneId,
        row: usize,
    ) -> Option<(RowSpec, PaneMeta)> {
        self.refresh(pane);
        let meta = {
            let cache = self.cache.borrow();
            let entry = cache.get(&pane)?;
            let meta = entry.meta.unwrap_or(PaneMeta::EMPTY);
            if let Some(spec) = entry.rows.get(&row) {
                return Some((spec.clone(), meta));
            }
            meta
        };
        if row >= meta.row_count {
            return None;
        }
        let start = row.saturating_sub(WINDOW_BEFORE);
        let end = (row + WINDOW_AFTER).min(meta.row_count);
        let built: Vec<RowSpec> = self.with_projection(pane, |p| p.rows(start..end).collect())?;
        let mut cache = self.cache.borrow_mut();
        let entry = cache.entry(pane).or_default();
        let mut found = None;
        for spec in built {
            if spec.row_idx == row {
                found = Some(spec.clone());
            }
            entry.rows.insert(spec.row_idx, spec);
        }
        found.map(|spec| (spec, meta))
    }

    /// The spec of one row, projecting a window of rows on a miss.
    pub(crate) fn row_spec(&self, pane: PaneId, row: usize) -> Option<RowSpec> {
        self.row_spec_and_meta(pane, row).map(|(spec, _)| spec)
    }

    /// Pane and buffer numbers start over on project switch. Discard the
    /// previous project's layout before reporting offsets from the new panes.
    pub(crate) fn sync_workspace_epoch(&self) -> bool {
        let epoch = self.host.workspace_epoch();
        if self.workspace_epoch.replace(epoch) == epoch {
            return false;
        }
        self.followed.set(None);
        self.visible.borrow_mut().clear();
        self.cache.borrow_mut().clear();
        self.parsed.borrow_mut().clear();
        self.parsed_org.borrow_mut().clear();
        self.pane_widths.borrow_mut().clear();
        self.pane_heights.borrow_mut().clear();
        self.pane_bodies.borrow_mut().clear();
        self.hscroll.borrow_mut().clear();
        self.ruler_thumbs.borrow_mut().clear();
        self.scroll_restored.borrow_mut().clear();
        self.scroll_probes.borrow_mut().clear();
        self.panel_inputs.retain_keys(&HashSet::new());
        true
    }

    /// Drops caches of panes and buffers that no longer exist.
    pub(crate) fn prune(&self) {
        self.sync_workspace_epoch();
        let ws = self.host.workspace();
        self.cache
            .borrow_mut()
            .retain(|pane, _| ws.pane(*pane).is_some());
        self.pane_widths
            .borrow_mut()
            .retain(|pane, _| ws.pane(*pane).is_some());
        self.hscroll
            .borrow_mut()
            .retain(|pane, _| ws.pane(*pane).is_some());
        self.pane_heights
            .borrow_mut()
            .retain(|pane, _| ws.pane(*pane).is_some());
        self.pane_bodies
            .borrow_mut()
            .retain(|pane, _| ws.pane(*pane).is_some());
        self.ruler_thumbs
            .borrow_mut()
            .retain(|pane, _| ws.pane(*pane).is_some());
        self.scroll_probes
            .borrow_mut()
            .retain(|pane, _| ws.pane(*pane).is_some());
        self.scroll_restored
            .borrow_mut()
            .retain(|pane, _| ws.pane(*pane).is_some());
        self.parsed
            .borrow_mut()
            .retain(|id, _| ws.buffer(*id).is_some());
        self.parsed_org
            .borrow_mut()
            .retain(|id, _| ws.buffer(*id).is_some());
    }
}

/// The advance of one column of the code font at `size` points with `letter_spacing` points
/// added between letters, measured over a run of digits so rounding inside the shaper averages
/// out. Falls back to the typical 0.6em + `letter_spacing`.
fn measure_column(size: f32, letter_spacing: f32) -> f32 {
    const SAMPLE: &str = "00000000000000000000000000000000";
    let w = rune::text::advance(
        SAMPLE,
        rune::tok::TextStyle::new(size, 400.0)
            .mono()
            .tracking(letter_spacing),
    ) / SAMPLE.len() as f32;
    if w.is_finite() && w > size * 0.3 && w < size * 1.2 + letter_spacing * 1.5 {
        w
    } else {
        size * MONO_ADVANCE_EM + letter_spacing
    }
}

/// Whether a half-second blink is on at `now` seconds.
pub(crate) fn blink_phase(now: f64) -> bool {
    !now.is_finite() || (now * 2.0).floor().rem_euclid(2.0) < 1.0
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::rc::Rc;

    use zeile_core::{
        ByteOffset, CommandId, DocumentText, ProjectionKind, SelectionSet, TextDocument, Workspace,
    };

    use super::{GraphView, UiState};
    use crate::simple::SimpleHost;

    #[test]
    fn graph_zoom_keeps_the_pointer_still_and_clamps() {
        let mut v = GraphView::default();
        assert!(!v.is_moved());
        let at = [120.0, 80.0];
        let p = [40.0, 30.0];
        let before = v.apply(p);
        v.zoom_at(1.5, at);
        assert!(v.is_moved());
        // The point under the pointer stays under it.
        assert_eq!(v.apply(at), at);
        assert_ne!(v.apply(p), before);
        for _ in 0..20 {
            v.zoom_at(2.0, at);
        }
        assert!((v.zoom - GraphView::MAX_ZOOM).abs() < 1e-4);
        for _ in 0..40 {
            v.zoom_at(0.5, at);
        }
        assert!((v.zoom - GraphView::MIN_ZOOM).abs() < 1e-4);
        v.zoom_at(f32::NAN, at);
        v.zoom_at(-1.0, at);
        assert!(v.zoom.is_finite() && v.pan.iter().all(|c| c.is_finite()));
    }

    fn markdown_state() -> UiState {
        let mut t = DocumentText::from("# Title\n\nSome *live* text.\n\n- [ ] task\n");
        t.set_path(Some(PathBuf::from("notes.md")));
        let mut ws = Workspace::new();
        ws.open_document(TextDocument::new(t));
        ws.active_pane_mut().projection = ProjectionKind::MarkdownRich;
        UiState::new(Box::new(SimpleHost::new(ws)))
    }

    #[test]
    fn caret_moves_reuse_the_parsed_markdown() {
        let mut s = markdown_state();
        let id = s.host.workspace().active_buffer_id();
        let pane = s.host.workspace().active_pane_id();
        let rows = s.pane_meta(pane).row_count;
        assert!(rows > 3);
        let buffer = s.host.workspace().buffer(id).unwrap();
        let first = s.parsed_markdown(id, buffer).unwrap();

        // Moving the caret bumps the host version but not the buffer revision.
        let host = s.host_as_mut::<SimpleHost>().unwrap();
        host.workspace_mut()
            .set_selections(SelectionSet::single(ByteOffset(12)));
        let _ = s.pane_meta(pane);
        let buffer = s.host.workspace().buffer(id).unwrap();
        assert!(Rc::ptr_eq(&first, &s.parsed_markdown(id, buffer).unwrap()));

        // An edit changes the revision and re-parses.
        let host = s.host_as_mut::<SimpleHost>().unwrap();
        host.workspace_mut()
            .execute_command(CommandId::InsertText("x".into()));
        let buffer = s.host.workspace().buffer(id).unwrap();
        assert!(!Rc::ptr_eq(&first, &s.parsed_markdown(id, buffer).unwrap()));
    }

    #[test]
    fn row_cache_drops_when_style_rev_changes_and_only_then() {
        use std::sync::Arc;
        use zeile_protocol::{StyleRule, StyleSheet};

        use crate::host::{
            CapabilityPrompt, ChromeInfo, ConflictBanner, EditorHost, SidebarPanel, StyleLayer,
            StyleOwner, StyleStack, UiCommand, UiOverlay, UiWaker,
        };
        use zeile_core::{BufferId, KeyInput};
        use zeile_display::BufferDecorations;

        struct RevHost {
            inner: SimpleHost,
            layers: Vec<StyleLayer>,
            rev: u64,
        }
        impl EditorHost for RevHost {
            fn style(&self) -> StyleStack<'_> {
                StyleStack {
                    rev: self.rev,
                    layers: &self.layers,
                }
            }
            fn workspace(&self) -> &Workspace {
                self.inner.workspace()
            }
            fn decorations(&self, buffer: BufferId) -> Option<&BufferDecorations> {
                self.inner.decorations(buffer)
            }
            fn version(&self) -> u64 {
                self.inner.version()
            }
            fn chrome(&self) -> ChromeInfo {
                self.inner.chrome()
            }
            fn overlay(&self) -> Option<&UiOverlay> {
                self.inner.overlay()
            }
            fn sidebar(&self) -> &[SidebarPanel] {
                self.inner.sidebar()
            }
            fn panel_document(&self, buffer: BufferId) -> Option<&zeile_protocol::UiDocument> {
                self.inner.panel_document(buffer)
            }
            fn capability_prompt(&self) -> Option<&CapabilityPrompt> {
                self.inner.capability_prompt()
            }
            fn conflict(&self) -> Option<&ConflictBanner> {
                self.inner.conflict()
            }
            fn setup(&mut self, waker: UiWaker) {
                self.inner.setup(waker);
            }
            fn poll(&mut self, now_secs: f64) -> bool {
                self.inner.poll(now_secs)
            }
            fn handle_key(&mut self, key: KeyInput) -> bool {
                self.inner.handle_key(key)
            }
            fn ime_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) {
                self.inner.ime_preedit(text, cursor);
            }
            fn ime_commit(&mut self, text: &str) {
                self.inner.ime_commit(text);
            }
            fn command(&mut self, command: UiCommand) {
                self.inner.command(command);
            }
            fn apply_scene(&mut self, name: &str) {
                self.inner.apply_scene(name);
            }
        }

        let mut ws = Workspace::new();
        ws.open_document(TextDocument::new(DocumentText::from(
            "let a = 1;\nlet b = 2;\n",
        )));
        let pane = ws.active_pane_id();
        let mut s = UiState::new(Box::new(RevHost {
            inner: SimpleHost::new(ws),
            layers: Vec::new(),
            rev: 0,
        }));

        // Populate row cache at rev 0.
        assert!(s.row_spec(pane, 0).is_some());
        assert!(s.cache.borrow()[&pane].rows.contains_key(&0));
        let theme_rev0 = s.theme();

        // Same rev and version: refresh keeps the cached rows and cached theme.
        s.refresh(pane);
        assert!(s.cache.borrow()[&pane].rows.contains_key(&0));
        assert!(Rc::ptr_eq(&theme_rev0, &s.theme()));

        // Bumping style rev alone (without host version change) invalidates cache & theme.
        let version = s.host.version();
        let host = s.host_as_mut::<RevHost>().unwrap();
        host.layers = vec![StyleLayer {
            owner: StyleOwner::Config,
            sheet: Arc::new(StyleSheet {
                rules: vec![StyleRule {
                    part: "syntax.keyword".into(),
                    fg: "#ff0000".into(),
                    ..StyleRule::default()
                }],
                ..StyleSheet::default()
            }),
        }];
        host.rev = 1;
        assert_eq!(s.host.version(), version);

        s.refresh(pane);
        assert!(s.cache.borrow()[&pane].rows.is_empty());
        assert_eq!(s.cache.borrow()[&pane].style_rev, 1);
        assert!(!Rc::ptr_eq(&theme_rev0, &s.theme()));

        // Repopulate at rev 1, then confirm it stays cached while rev stays 1.
        assert!(s.row_spec(pane, 0).is_some());
        assert!(s.cache.borrow()[&pane].rows.contains_key(&0));
        s.refresh(pane);
        assert!(s.cache.borrow()[&pane].rows.contains_key(&0));
    }
}
