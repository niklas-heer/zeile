//! Inspect mode: point at any part of the editor and ask where it comes from.
//!
//! `Ctrl+Shift+I` (`Cmd+Shift+I` on macOS) or the toolbar's inspect button turns the mode
//! on. While it is on, a transparent shield covers the window: the pointer highlights the
//! element under it, a primary click sends [`UiCommand::InspectElement`] for that element
//! and leaves the mode, and nothing underneath receives the click. `Tab`, `Shift+Tab`, and
//! the arrow keys step through the window's regions, `Enter` or `Space` inspects the
//! highlighted one, and `Escape`, a secondary click, or the toggle again cancels.
//!
//! The capability approval and quit confirmation prompts always win: inspect mode cannot
//! start while one is on screen and ends the moment one appears, so the shield never sits
//! above a trusted prompt.
//!
//! Hits are classified from Rune's presented-frame pick ([`rune::Tx::elements_at`]): plugin
//! (Morrow) nodes carry an [`InspectNode`] marker, and editor chrome is recognised from the
//! layout keys on the picked element's path. `docs/inspect.md` lists the targets.

mod style;

use std::cell::{Cell, RefCell};

use rune::tok::TextStyle;
use rune::{
    Color, Cursor, Cx, Drag, El, Phase, Picked, PointerPress, Transition, Tx, el, row, text,
};
use zeile_core::{KeyInput, LogicalKey};

use crate::host::{PickerKind, UiCommand, UiOverlay};
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::style::Wear;
use crate::theme::Theme;

pub(crate) use style::{StyleView, poll};

/// Key prefix of every element inspect mode draws; picks skip them.
const OWN_PREFIX: &str = "inspect-";
/// The toolbar toggle's key. A click on it while inspecting ends the mode.
pub(crate) const TOGGLE_KEY: &str = "btn-inspect";

/// Marks the element a plugin (Morrow) node renders to, so a pick knows its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InspectNode {
    /// The plugin that built the node (the real owner, never a render scope).
    pub plugin: String,
    /// The node's id, or `#index` for a node without one.
    pub node: String,
}

/// One inspectable element: what [`UiCommand::InspectElement`] reports and where it is.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Hit {
    pub target: String,
    pub node: String,
    /// `[x, y, w, h]` in window points.
    pub rect: [f32; 4],
}

/// Inspect-mode state. Cells, because the view (which only reads [`UiState`]) ends the
/// mode when a trusted prompt appears.
#[derive(Default)]
pub(crate) struct Inspect {
    active: Cell<bool>,
    hover: RefCell<Option<Hit>>,
    /// The window's regions in keyboard order, refreshed each frame while active.
    landmarks: RefCell<Vec<Hit>>,
    /// The landmark the keyboard last moved to.
    cursor: Cell<Option<usize>>,
    /// The other view of the mode: what a part looks like instead of where it comes from.
    pub(crate) style: StyleView,
}

impl Inspect {
    pub(crate) fn active(&self) -> bool {
        self.active.get()
    }

    fn start(&self) {
        self.active.set(true);
        self.hover.replace(None);
        self.cursor.set(None);
    }

    pub(crate) fn stop(&self) {
        self.active.set(false);
        self.hover.replace(None);
        self.landmarks.borrow_mut().clear();
        self.cursor.set(None);
        self.style.stop();
    }

    fn set_hover(&self, hit: Option<Hit>) {
        self.cursor.set(None);
        self.hover.replace(hit);
    }

    fn hover(&self) -> Option<Hit> {
        self.hover.borrow().clone()
    }

    /// Moves the keyboard highlight `step` landmarks on, wrapping.
    fn step(&self, forward: bool) {
        let marks = self.landmarks.borrow();
        if marks.is_empty() {
            return;
        }
        let n = marks.len();
        let next = match (self.cursor.get(), forward) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        };
        self.cursor.set(Some(next));
        self.style.step();
        self.hover.replace(Some(marks[next].clone()));
    }
}

/// Turns inspect mode on or off. It never starts over a trusted prompt.
pub(crate) fn toggle(s: &mut UiState) {
    if s.inspect.active() {
        s.inspect.stop();
    } else if !s.trusted_prompt() {
        // An open context menu stays under the shield, so that it can be picked too.
        s.inspect.start();
    }
}

/// Sends the inspect command for `hit` and leaves the mode. A hit on the toolbar toggle
/// only leaves the mode.
fn pick(s: &mut UiState, hit: Option<Hit>) {
    let Some(hit) = hit else {
        return;
    };
    s.inspect.stop();
    if hit.node == TOGGLE_KEY {
        return;
    }
    s.surface_menu = None;
    let node = match hit.target.as_str() {
        "start" => s.host.start_page().and_then(|p| p.source_node(&hit.node)),
        "theme_picker" => match s.host.overlay() {
            Some(UiOverlay::ThemePicker(p)) => hit
                .node
                .strip_prefix("theme-row-")
                .and_then(|i| p.rows.get(i.parse::<usize>().ok()?))
                .map(|r| r.source_node.as_str()),
            _ => None,
        },
        "keymap_picker" => match s.host.overlay() {
            Some(UiOverlay::KeymapPicker(p)) => hit
                .node
                .strip_prefix("keymap-row-")
                .and_then(|i| p.rows.get(i.parse::<usize>().ok()?))
                .map(|r| r.source_node.as_str()),
            _ => None,
        },
        _ => None,
    }
    .filter(|n| !n.is_empty())
    .map(str::to_owned)
    .unwrap_or(hit.node);
    if crate::live::pointed_at(s, &hit.target, &node) {
        return;
    }
    s.host.command(UiCommand::InspectElement {
        target: hit.target,
        node,
    });
}

/// Picks the highlighted element, as `Enter` does.
pub(crate) fn pick_highlighted(s: &mut UiState) {
    if s.inspect.style.on() && can_style(s) {
        style::pin_hovered(s);
        return;
    }
    let hit = s.inspect.hover();
    pick(s, hit);
}

/// `Ctrl+Shift+I`, or `Cmd+Shift+I` on macOS.
fn is_toggle_chord(k: KeyInput) -> bool {
    let LogicalKey::Char(c) = k.key else {
        return false;
    };
    (k.ctrl || k.super_key) && !k.alt && (c == 'I' || (c == 'i' && k.shift))
}

/// Inspect mode's share of the keyboard, ahead of everything else. `Some(used)` ends the
/// key's route. While the mode is on it owns plain keys; `Ctrl`/`Cmd` chords other than the
/// toggle still reach the editor. Only a control of the style card comes before that.
pub(crate) fn on_keys(s: &mut UiState, keys: &[KeyInput], tx: &mut Tx) -> Option<bool> {
    if keys.iter().any(|k| is_toggle_chord(*k)) {
        toggle(s);
        return Some(true);
    }
    if !s.inspect.active() {
        return None;
    }
    if s.trusted_prompt() {
        s.inspect.stop();
        return None;
    }
    let styling = s.inspect.style.on();
    let in_card = styling && tx.focus_within(style::CARD);
    let mut used = false;
    for k in keys {
        match k.key {
            LogicalKey::Escape => {
                if !styling || !style::escape(s, tx) {
                    s.inspect.stop();
                }
                return Some(true);
            }
            _ if styling && style::on_key(s, *k, tx) => return Some(true),
            _ if in_card => return Some(false),
            LogicalKey::Tab if s.inspect.style.open() => {
                tx.focus(style::CARD, true);
                return Some(true);
            }
            LogicalKey::Tab => s.inspect.step(!k.shift),
            LogicalKey::Down | LogicalKey::Right => s.inspect.step(true),
            LogicalKey::Up | LogicalKey::Left => s.inspect.step(false),
            LogicalKey::Enter | LogicalKey::Char(' ') if !k.ctrl && !k.super_key => {
                pick_highlighted(s);
                return Some(true);
            }
            // Shift is often still down from the chord that turned the mode on.
            LogicalKey::Char('s' | 'S') if !k.ctrl && !k.super_key && can_style(s) => {
                style::switch(s, !styling);
                return Some(true);
            }
            LogicalKey::Char('/') if styling && !k.ctrl && !k.super_key => {
                style::show_parts(s, tx);
                return Some(true);
            }
            LogicalKey::Char('c' | 'C') if styling && !k.ctrl && !k.super_key => {
                style::show_colours(s, tx);
                return Some(true);
            }
            _ if k.ctrl || k.super_key => continue,
            _ => {}
        }
        used = true;
    }
    used.then_some(true)
}

/// Pointing for the Ask field is about where something comes from.
fn can_style(s: &UiState) -> bool {
    !crate::live::pointing(s)
}

/// The toolbar's inspect toggle.
pub(crate) fn toolbar_toggle(
    s: &UiState,
    t: &Theme,
    compact: bool,
    room: &crate::chrome::StripRoom,
) -> El {
    let on = s.inspect.active();
    let (size, look) = room.button(t.look_on(zeile_protocol::Part::Button, on));
    motion::quick(
        el().key(TOGGLE_KEY)
            .size(size, size)
            .radius(if compact { 5.0 } else { 6.0 })
            .center()
            .fill(if on {
                t.accent_soft
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.raised)
            .press_scale(0.94)
            .wear(&look)
            .label("Inspect element")
            .help(if on {
                "Inspect element (on): click a part of the editor"
            } else {
                "Inspect element"
            })
            .help_keys(crate::live::POINT_KEYS)
            .on_press(|s: &mut UiState| toggle(s))
            .child(
                icons::glyph(
                    "zoom-in",
                    if compact { 13.5 } else { 15.0 },
                    if on { t.accent } else { t.muted },
                )
                .ink(&look),
            ),
    )
}

/// Rune's `view`: the editor's view with the inspect layer on top while the mode is on.
pub(crate) fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    crate::parts::want_tags(s.inspect.active() && s.inspect.style.on());
    let root = crate::view::view(s, cx);
    if !s.inspect.active() {
        return crate::shortcuts::draw(s, root, cx.window_size());
    }
    if s.trusted_prompt() {
        s.inspect.stop();
        return root;
    }
    let styling = s.inspect.style.on();
    let mut marks = landmarks(s, cx);
    if styling {
        marks.retain_mut(|hit| match crate::parts::part_of_key(&hit.node) {
            Some(part) => {
                hit.target = part.id().to_owned();
                true
            }
            None => false,
        });
    }
    s.inspect.landmarks.replace(marks);
    // A person who restyles everything can still read what they do.
    let t = s.plain_theme();
    let window = cx.window_size();
    let mut root = root.child(shield());
    if let Some(hit) = s.inspect.hover() {
        root = root.child(highlight(&t, &hit)).child(tag(&t, &hit, window));
    }
    if styling {
        root = style::draw(s, root, cx);
    }
    root.child(banner(s, &t, window.0))
}

/// The transparent layer that takes every pointer press while inspecting. The wheel still
/// scrolls what lies under it.
fn shield() -> El {
    el().key("inspect-shield")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .cursor(Cursor::Crosshair)
        .wheel_passes_below()
        .label("Inspect mode: click a part of the editor to inspect it")
        .on_pointer_move_local(|s: &mut UiState, p, tx: &mut Tx| {
            if s.inspect.style.on() {
                return style::point(p.window_x, p.window_y, false, tx);
            }
            tx.elements_at(p.window_x, p.window_y, |s: &mut UiState, stack, _| {
                let hit = classify(s, &stack);
                s.inspect.set_hover(hit);
            });
        })
        .on_hover_change(|s: &mut UiState, inside, _: &mut Tx| {
            if !inside {
                s.inspect.set_hover(None);
                s.inspect.style.step();
            }
        })
        .on_drag(|s: &mut UiState, d: &mut Drag, tx: &mut Tx| {
            // The shield sits at the window's origin, so its points are window points.
            if d.phase == Phase::Down && s.inspect.style.on() {
                style::point(d.x, d.y, true, tx);
            } else if d.phase == Phase::Down {
                tx.elements_at(d.x, d.y, |s: &mut UiState, stack, _| {
                    let hit = classify(s, &stack);
                    pick(s, hit);
                });
            }
        })
        .on_secondary_press(|s: &mut UiState, _: PointerPress, _: &mut Tx| s.inspect.stop())
}

/// The accent outline over the highlighted element.
fn highlight(t: &Theme, hit: &Hit) -> El {
    let [x, y, w, h] = hit.rect;
    el().key("inspect-highlight")
        .absolute(x, y)
        .size(w.max(1.0), h.max(1.0))
        .radius(3.0)
        .fill(t.accent.alpha(0.12))
        .border(1.5, t.accent)
        .transition(Transition::opacity())
}

/// The `target · node` label beside the highlight, kept inside the window.
fn tag(t: &Theme, hit: &Hit, (win_w, win_h): (f32, f32)) -> El {
    const TAG_H: f32 = 22.0;
    const TAG_MAX_W: f32 = 360.0;
    let [x, y, _, h] = hit.rect;
    let below = y + h + 4.0;
    let top = if below + TAG_H <= win_h {
        below
    } else {
        (y - TAG_H - 4.0).max(0.0)
    };
    let left = x.clamp(0.0, (win_w - TAG_MAX_W).max(0.0));
    row()
        .key("inspect-tag")
        .absolute(left, top)
        .h(TAG_H)
        .max_w(TAG_MAX_W)
        .px(8.0)
        .gap(6.0)
        .radius(5.0)
        .center_y()
        .fill(t.accent)
        .shadow(4.0, 12.0, t.shadow)
        .child(
            text(hit.target.clone())
                .key("inspect-tag-target")
                .font(TextStyle::new(11.0, 700.0))
                .color(t.on_accent)
                .nowrap(),
        )
        .child(
            text(hit.node.clone())
                .key("inspect-tag-node")
                .font(TextStyle::new(11.0, 500.0).mono())
                .color(t.on_accent.alpha(0.8))
                .min_w(0.0)
                .truncate(),
        )
}

/// The floating hint that says how to use and leave the mode.
fn banner(s: &UiState, t: &Theme, win_w: f32) -> El {
    let styling = s.inspect.style.on();
    let hint = if styling {
        "Click a part, or Tab and Enter · Esc to close"
    } else {
        "Inspect · click an element · Tab to step · Enter to inspect · Esc to cancel"
    };
    let view = |name: &'static str, key: &'static str, help: &'static str, on: bool| {
        crate::live::pressable(el().key(key), t)
            .h(20.0)
            .px(8.0)
            .radius(10.0)
            .center()
            .fill(if on { t.accent } else { Color::TRANSPARENT })
            .a11y_selected(on)
            .label(name)
            .help(help)
            .on_press(move |s: &mut UiState| style::switch(s, name == "Style"))
            .child(
                text(name)
                    .font(TextStyle::new(11.0, 650.0))
                    .color(if on { t.on_accent } else { t.muted })
                    .nowrap(),
            )
    };
    let page = |name, key, help, open: fn(&mut UiState, &mut Tx)| {
        crate::live::pressable(el().key(key), t)
            .h(20.0)
            .px(8.0)
            .radius(10.0)
            .center()
            .fill(t.raised)
            .label(name)
            .help(help)
            .on_press(open)
            .child(
                text(name)
                    .font(TextStyle::new(11.0, 650.0))
                    .color(t.text)
                    .nowrap(),
            )
    };
    row()
        .key("inspect-banner-dock")
        .pin(Some(0.0), None, Some(0.0), Some(40.0))
        .justify_center()
        .child(
            row()
                .key("inspect-banner")
                .max_w((win_w - 16.0).max(0.0))
                .flex_wrap()
                .justify_center()
                .px(12.0)
                .py(6.0)
                .gap(8.0)
                .radius(14.0)
                .center_y()
                .fill(t.float.alpha(0.92))
                .backdrop_blur(18.0)
                .border(1.0, t.accent)
                .transition(Transition::opacity())
                .child(icons::glyph("zoom-in", 13.0, t.accent))
                .child(
                    text(hint)
                        .font(TextStyle::new(11.5, 550.0))
                        .color(t.text)
                        .nowrap(),
                )
                .children(styling.then(|| {
                    page(
                        "All parts",
                        "inspect-all-parts",
                        "Find a part by name (/)",
                        |s, tx| {
                            style::show_parts(s, tx);
                        },
                    )
                }))
                .children(styling.then(|| {
                    page(
                        "Colours",
                        "inspect-colours",
                        "The colours of the theme and of all rules (C)",
                        style::show_colours,
                    )
                }))
                .children(can_style(s).then(|| {
                    row()
                        .gap(2.0)
                        .child(view(
                            "Source",
                            "inspect-view-source",
                            "Where it comes from (S)",
                            !styling,
                        ))
                        .child(view(
                            "Style",
                            "inspect-view-style",
                            "What it looks like, and change it (S)",
                            styling,
                        ))
                })),
        )
}

/// The regions the keyboard steps through, in reading order, as laid out last frame.
fn landmarks(s: &UiState, cx: &Cx<UiState>) -> Vec<Hit> {
    region_keys(s)
        .into_iter()
        .filter_map(|(key, target)| {
            let rect = cx.window_layout(&key)?;
            (rect[2] > 0.0 && rect[3] > 0.0).then_some(Hit {
                target,
                node: key,
                rect,
            })
        })
        .collect()
}

/// The layout key and target of every region the window may hold, in reading order.
pub(crate) fn region_keys(s: &UiState) -> Vec<(String, String)> {
    let ws = s.host.workspace();
    let mut keys: Vec<String> = Vec::new();
    if let Some(o) = s.host.overlay() {
        keys.push(overlay_key(o).to_owned());
    }
    keys.extend(["top-bar", "conflict-banner"].map(str::to_owned));
    keys.extend(
        [
            "start-page",
            "agent-studio",
            "git-workbench",
            "settings-studio",
        ]
        .map(str::to_owned),
    );
    for p in s.host.sidebar() {
        keys.push(format!("canvas-{}", p.plugin));
    }
    for pane in ws.layout().panes() {
        let id = pane.0;
        keys.extend([
            format!("tabs-{id}"),
            format!("crumb-{id}"),
            format!("compact-crumb-{id}"),
            format!("pane-{id}"),
            format!("ruler-{id}"),
        ]);
    }
    keys.push("sidebar-tabs".to_owned());
    for p in s.host.sidebar() {
        keys.push(format!("sidebar-{}", p.plugin));
    }
    keys.extend(["terminal-drawer", "agent-hud", "status-bar", "toasts"].map(str::to_owned));
    keys.into_iter()
        .filter_map(|key| region(s, &key).map(|target| (key, target)))
        .collect()
}

fn overlay_key(o: &UiOverlay) -> &'static str {
    match o {
        UiOverlay::Picker(_) => "overlay-picker",
        UiOverlay::Search(_) => "overlay-search",
        UiOverlay::Hover(_) => "overlay-hover",
        UiOverlay::Completion(_) => "overlay-completion",
        UiOverlay::Prompt(_) => "overlay-prompt",
        UiOverlay::ThemePicker(_) => "overlay-theme-picker",
        UiOverlay::KeymapPicker(_) => "overlay-keymap-picker",
        UiOverlay::EnvironmentChooser(_) => "overlay-environment-chooser",
        UiOverlay::EnvironmentImport(_) => "overlay-environment-import",
    }
}

/// The inspect target for the panel of plugin `plugin`: the replaceable surface id when it
/// is the built-in panel of one, the plain id of the other built-in panels, and
/// `plugin:<name>` for everything else.
pub(crate) fn plugin_target(plugin: &str) -> String {
    match plugin {
        "projects" => "project_picker".to_owned(),
        "buffers" => "buffer_picker".to_owned(),
        "files" | "file_tree" => "file_tree".to_owned(),
        "outline" | "diagnostics" | "wrapped" | "git_status" | "org_mode" | "vault_graph"
        | "agent_studio" | "terminal_panel" | "forge_reviews" | "editing" | "inspector"
        | "plugin_manager" => plugin.to_owned(),
        other => format!("plugin:{other}"),
    }
}

/// The plugin that owns a panel render scope: the plugin itself, or the owner inside a
/// source block's `@buffer:revision:plugin:len:id` scope.
pub(crate) fn scope_owner(scope: &str) -> &str {
    match scope.strip_prefix('@') {
        Some(rest) => rest.split(':').nth(2).unwrap_or(scope),
        None => scope,
    }
}

/// The inspect target an element keyed `key` belongs to, if the key names a region.
#[allow(clippy::too_many_lines)]
fn region(s: &UiState, key: &str) -> Option<String> {
    let starts = |p: &str| key.starts_with(p);
    let fixed = |t: &str| Some(t.to_owned());
    // Overlays first: their parts reuse words like `palette` and `theme`.
    match key {
        "overlay-picker" => {
            let target = match s.host.overlay() {
                Some(UiOverlay::Picker(p)) => match p.kind {
                    PickerKind::Files => "file_picker",
                    PickerKind::Buffers => "buffer_picker",
                    PickerKind::Commands => "command_palette",
                    PickerKind::Choices => "picker",
                },
                _ => "picker",
            };
            return fixed(target);
        }
        "overlay-search" => return fixed("global_search"),
        "overlay-theme-picker" => return fixed("theme_picker"),
        "overlay-keymap-picker" => return fixed("keymap_picker"),
        "overlay-environment-chooser" => return fixed("environment_chooser"),
        "overlay-environment-import" => return fixed("environment_import"),
        "overlay-hover" => return fixed("hover"),
        "overlay-completion" => return fixed("completion"),
        "overlay-prompt" => return fixed("prompt"),
        "top-bar" | "brand-mark" | "palette-launcher" => return fixed("toolbar"),
        "sidebar" | "sidebar-tabs" | "sidebar-scroll" => return fixed("sidebar"),
        "status-bar" | "mode-pill" | "keymap-badge" | "theme-badge" | "command-line" => {
            return fixed("status");
        }
        "mermaid-card" => return fixed("editor"),
        _ => {}
    }
    if starts("overlay-") {
        return fixed("overlay");
    }
    if starts("btn-") || starts("strip-") || starts("project-") {
        return fixed("toolbar");
    }
    if starts("status-") {
        return fixed("status");
    }
    if starts("tabs-") || starts("tab-") {
        return fixed("tabs");
    }
    if starts("crumb-") || starts("compact-crumb-") {
        return fixed("breadcrumb");
    }
    if starts("pane-header-") || starts("proj-switch-") {
        return fixed("pane-header");
    }
    if starts("ruler-") {
        return fixed("ruler");
    }
    if starts("divider-") || starts("split-") {
        return fixed("split");
    }
    if starts("pane-") || starts("fold-") || starts("source-") {
        return fixed("editor");
    }
    if starts("rail-") {
        return fixed("sidebar");
    }
    if let Some(plugin) = key.strip_prefix("sidebar-") {
        return Some(plugin_target(plugin));
    }
    if let Some(plugin) = key.strip_prefix("canvas-") {
        return Some(plugin_target(plugin));
    }
    if starts("mini-graph") || starts("graph-") {
        return fixed("vault_graph");
    }
    if starts("term-") || key == "terminal-drawer" {
        return fixed("terminal");
    }
    if starts("agent-hud") {
        return fixed("agent-hud");
    }
    if starts("agent-") {
        return fixed("agent");
    }
    if starts("git-") {
        return fixed("git");
    }
    if starts("settings") || starts("setting-") {
        return fixed("settings");
    }
    if starts("start") {
        return fixed("start");
    }
    if starts("toast") {
        return fixed("toasts");
    }
    if starts("conflict-") {
        return fixed("conflict-banner");
    }
    if starts("whichkey-") || starts("pending-") {
        return fixed("whichkey");
    }
    if starts("surface-context-") {
        return fixed("context-menu");
    }
    if starts("zen") {
        return fixed("zen");
    }
    None
}

/// Whether `path` is `ancestor` or lies inside it.
fn within(path: &str, ancestor: &str) -> bool {
    path == ancestor
        || path
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether inspect mode drew the element itself.
fn own(p: &Picked) -> bool {
    p.path().split('/').any(|seg| seg.starts_with(OWN_PREFIX))
}

/// What a pick at one point inspects: `stack` is every element drawn there, topmost first.
pub(crate) fn classify(s: &UiState, stack: &[Picked]) -> Option<Hit> {
    let top = stack.iter().find(|p| !own(p))?;
    let chain: Vec<&Picked> = stack
        .iter()
        .filter(|p| !own(p) && within(top.path(), p.path()))
        .collect();
    // A plugin node: the outermost element of the innermost node under the pointer.
    if let Some(mark) = top.data::<InspectNode>() {
        let rect = chain
            .iter()
            .take_while(|p| p.data::<InspectNode>() == Some(mark))
            .last()
            .map_or(top.rect(), |p| p.rect());
        return Some(Hit {
            target: plugin_target(&mark.plugin),
            node: mark.node.clone(),
            rect,
        });
    }
    // Editor chrome: the innermost keyed element names the node, the innermost key that
    // names a region names the target.
    let node = chain.iter().find_map(|p| p.key().map(|k| (k, p.rect())));
    let target = top
        .path()
        .rsplit('/')
        .find_map(|seg| region(s, seg))
        .unwrap_or_else(|| "window".to_owned());
    let (node, rect) = node.unwrap_or(("root", top.rect()));
    Some(Hit {
        target,
        node: node.to_owned(),
        rect,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_panels_map_to_their_surface_ids_and_others_to_plugin_names() {
        assert_eq!(plugin_target("files"), "file_tree");
        assert_eq!(plugin_target("projects"), "project_picker");
        assert_eq!(plugin_target("outline"), "outline");
        assert_eq!(plugin_target("vault_graph"), "vault_graph");
        assert_eq!(plugin_target("acme"), "plugin:acme");
        assert_eq!(plugin_target("dashboard"), "plugin:dashboard");
    }

    #[test]
    fn source_block_scopes_resolve_to_their_owner() {
        assert_eq!(scope_owner("@3:17:acme:4:card"), "acme");
        assert_eq!(scope_owner("acme"), "acme");
    }

    #[test]
    fn the_toggle_chord_is_ctrl_or_cmd_shift_i() {
        let mut k = KeyInput::char('I');
        k.ctrl = true;
        assert!(is_toggle_chord(k));
        let mut k = KeyInput::char('i');
        k.super_key = true;
        k.shift = true;
        assert!(is_toggle_chord(k));
        let mut k = KeyInput::char('i');
        k.ctrl = true;
        assert!(!is_toggle_chord(k), "Ctrl+I alone stays the editor's");
        assert!(!is_toggle_chord(KeyInput::char('I')));
    }

    #[test]
    fn paths_nest_by_segment() {
        assert!(within("root/body/pane-1", "root/body"));
        assert!(within("root/body", "root/body"));
        assert!(!within("root/body-2", "root/body"));
    }
}
