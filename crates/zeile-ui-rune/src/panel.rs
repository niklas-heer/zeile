//! Plugin panels: a `zeile_protocol::UiDocument` flat node arena mapped to Rune elements.
//!
//! Supports both sidebar panels ([`render_document`]) and full-canvas views
//! ([`render_canvas`]). For live native [`NodeKind::TextInput`] editing, host state stores a
//! [`PanelInputs`] and renders through [`render_document_with_inputs`] /
//! [`render_canvas_with_inputs`] (see [`PanelInputs`] docs for `on_key_capture` integration).

mod drawing;
mod split;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use rune::tok::{TextStyle, motion};
use rune::{
    Color, Cursor, Drag, El, GridTrack, Key, KeyEvent, Orientation, Phase, ScrollSpec, TextEdit,
    Tx, col, edit_access_opt, el, row, text, text_input,
};
#[cfg(test)]
use zeile_core::CommandId;
use zeile_protocol::{
    Action, Face, MAX_UI_DEPTH, MAX_UI_NODES, NodeKind, Part, PartState, PartStyle, UiDocument,
    UiNode,
};

use crate::host::UiCommand;
use crate::icons;
use crate::parts::PartTag as _;
use crate::state::UiState;
use crate::style::{Dress, Look, Wear};
use crate::theme::Theme;

/// Indent of one nesting level of a list item.
const LIST_INDENT: f32 = 14.0;

/// Presentation surface: tunes spacing, grid column defaults, and header scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Surface {
    Sidebar,
    Canvas,
}

impl Surface {
    const fn is_canvas(self) -> bool {
        matches!(self, Self::Canvas)
    }
}

/// Per-panel native Rune [`TextEdit`] store for [`NodeKind::TextInput`] nodes.
///
/// The view marks mounted controls each frame. Discard local edits as soon as
/// their control disappears, including edits in a previous project.
#[derive(Default)]
pub(crate) struct PanelInputs {
    entries: RefCell<HashMap<String, PanelInputEntry>>,
    mounted: RefCell<HashSet<String>>,
    sliders: RefCell<HashSet<String>>,
    drawing_sizes: RefCell<HashMap<String, [f32; 2]>>,
    mounted_drawings: RefCell<HashSet<String>>,
    splits: RefCell<HashMap<String, split::SplitEntry>>,
    mounted_splits: RefCell<HashSet<String>>,
}

struct PanelInputEntry {
    edit: TextEdit,
    synced_text: String,
}

impl PanelInputs {
    pub(crate) fn begin_frame(&self) {
        self.mounted.borrow_mut().clear();
        self.sliders.borrow_mut().clear();
        self.mounted_drawings.borrow_mut().clear();
        self.mounted_splits.borrow_mut().clear();
    }
    pub(crate) fn end_frame(&self) {
        self.retain_keys(&self.mounted.borrow());
        let live_drawings = self.mounted_drawings.borrow();
        self.drawing_sizes
            .borrow_mut()
            .retain(|k, _| live_drawings.contains(k));
        let live_splits = self.mounted_splits.borrow();
        self.splits
            .borrow_mut()
            .retain(|k, _| live_splits.contains(k));
    }
    /// Keeps the edits in `plugin`'s panel while it is out of sight, behind a tab say.
    pub(crate) fn keep(&self, plugin: &str) {
        let of = |key: &str| {
            key.strip_prefix(plugin)
                .is_some_and(|rest| rest.starts_with(':'))
        };
        let mut mounted = self.mounted.borrow_mut();
        for (key, entry) in self.entries.borrow_mut().iter_mut() {
            if of(key) {
                entry.edit.focused = false;
                mounted.insert(key.clone());
            }
        }
        let splits = self.splits.borrow();
        let kept = splits.keys().filter(|key| of(key)).cloned();
        self.mounted_splits.borrow_mut().extend(kept);
    }
    /// Hands the edits in the panel of `old` to that of `new`, which runs in its place.
    pub(crate) fn rename(&self, old: &str, new: &str) {
        fn all<V>(map: &RefCell<HashMap<String, V>>, old: &str, new: &str) {
            let mut map = map.borrow_mut();
            let keys = map.keys().filter_map(|key| {
                let renamed = crate::dock::renamed(key, old, new)?;
                Some((key.clone(), renamed))
            });
            for (key, renamed) in keys.collect::<Vec<_>>() {
                if let Some(value) = map.remove(&key) {
                    map.insert(renamed, value);
                }
            }
        }
        all(&self.entries, old, new);
        all(&self.splits, old, new);
        all(&self.drawing_sizes, old, new);
    }
    pub(crate) fn drawing_size(&self, key: &str) -> Option<[f32; 2]> {
        self.mounted_drawings.borrow_mut().insert(key.to_owned());
        self.drawing_sizes.borrow().get(key).copied()
    }
    pub(crate) fn set_drawing_size(&mut self, key: &str, size: [f32; 2]) {
        let sizes = self.drawing_sizes.get_mut();
        if sizes.get(key).is_some_and(|prev| {
            (prev[0] - size[0]).abs() <= 0.5 && (prev[1] - size[1]).abs() <= 0.5
        }) {
            return;
        }
        sizes.insert(key.to_owned(), size);
    }
    pub(crate) fn slider_focused(&self, key: Option<&str>) -> bool {
        key.is_some_and(|k| self.sliders.borrow().contains(k))
    }

    /// Ensures an entry exists for `key`, resyncing its buffer only when the plugin changed
    /// `plugin_text` since the last sync, and returns a snapshot for `rune::text_input`.
    pub(crate) fn sync_and_snapshot(&self, key: &str, plugin_text: &str) -> TextEdit {
        self.mounted.borrow_mut().insert(key.to_owned());
        let mut entries = self.entries.borrow_mut();
        let entry = entries
            .entry(key.to_owned())
            .or_insert_with(|| PanelInputEntry {
                edit: TextEdit::new(plugin_text),
                synced_text: plugin_text.to_owned(),
            });
        if entry.synced_text != plugin_text {
            let was_focused = entry.edit.focused;
            entry.edit = TextEdit::new(plugin_text);
            entry.edit.focused = was_focused;
            entry.synced_text.clear();
            entry.synced_text.push_str(plugin_text);
        }
        entry.edit.clone()
    }

    /// Mutable borrow of the native [`TextEdit`] for `key`, for `El::on_edit_opt`.
    pub(crate) fn edit_mut(&mut self, key: &str) -> Option<&mut TextEdit> {
        self.entries.get_mut().get_mut(key).map(|e| &mut e.edit)
    }

    /// Current edited text of `key`, or empty if not mounted.
    pub(crate) fn text(&self, key: &str) -> String {
        self.entries
            .borrow()
            .get(key)
            .map(|e| e.edit.text.clone())
            .unwrap_or_default()
    }

    /// Drops entries whose keys are no longer mounted.
    pub(crate) fn retain_keys(&self, live: &HashSet<String>) {
        self.entries.borrow_mut().retain(|k, _| live.contains(k));
    }

    /// Drops all entries belonging to `plugin`.
    #[cfg(test)]
    pub(crate) fn clear_plugin(&self, plugin: &str) {
        let prefix = format!("{plugin}:");
        self.entries
            .borrow_mut()
            .retain(|k, _| !k.starts_with(&prefix));
    }
}

/// State-generic callbacks so `panel.rs` renders identically for [`UiState`] and focused
/// headless test harnesses.
struct PanelBindings<'a, S: 'static> {
    inputs: Option<&'a PanelInputs>,
    inputs_mut: Option<fn(&mut S) -> &mut PanelInputs>,
    dispatch: fn(&mut S, String, Action),
    inspect: Option<fn(&mut S, String, String)>,
}

impl<S: 'static> Clone for PanelBindings<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: 'static> Copy for PanelBindings<'_, S> {}

pub(crate) fn render_detached<const I: usize>(s: &UiState, plugin: &str, doc: &UiDocument) -> El {
    let inputs = &s.windows[I].inputs;
    inputs.begin_frame();
    let mut bindings = ui_state_bindings(Some(inputs));
    bindings.inputs_mut = Some(|s| &mut s.windows[I].inputs);
    bindings.dispatch = |s, name, action| {
        if crate::dock::window_enabled(s)
            && s.windows[I].name.as_deref() == Some(&name)
            && s.host.dock_title(&name).is_some()
        {
            dispatch_ui_state(s, name, action);
        }
    };
    let panel = render_document_for(&s.theme(), plugin, doc, bindings);
    inputs.end_frame();
    panel
}

fn dispatch_ui_state(s: &mut UiState, plugin: String, action: Action) {
    s.host.command(UiCommand::PluginAction { plugin, action });
}

fn ui_state_bindings(inputs: Option<&PanelInputs>) -> PanelBindings<'_, UiState> {
    PanelBindings {
        inputs,
        inputs_mut: Some(|s| &mut s.panel_inputs),
        dispatch: dispatch_ui_state,
        inspect: Some(|s, plugin, node| s.host.command(UiCommand::InspectPlugin { plugin, node })),
    }
}

/// Renders every root of `doc` for a sidebar panel. Malformed indices and over-deep trees
/// render nothing.
#[cfg(test)]
pub(crate) fn render_document(t: &Theme, plugin: &str, doc: &UiDocument) -> El {
    render_document_for(t, plugin, doc, ui_state_bindings(None))
}

/// Renders every root of `doc` for a sidebar panel with live [`PanelInputs`] bound to
/// [`UiState`] for interactive [`NodeKind::TextInput`] editing.
pub(crate) fn render_document_with_inputs(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    inputs: &PanelInputs,
) -> El {
    render_document_for(t, plugin, doc, ui_state_bindings(Some(inputs)))
}

/// How the scope of a popup's nodes starts. What follows is up to [`crate::popup`].
pub(crate) const POPUP_SCOPE: &str = "@popup:";

/// Renders the document of a popup. It holds no field and no inspector, and `act` decides
/// what a press does.
pub(crate) fn render_popup(
    t: &Theme,
    scope: &str,
    doc: &UiDocument,
    act: fn(&mut UiState, String, Action),
) -> El {
    let bindings = PanelBindings {
        inputs: None,
        inputs_mut: None,
        dispatch: act,
        inspect: None,
    };
    render_document_for(t, scope, doc, bindings)
}

/// Repeated blocks can use identical node ids. Scope Rune's keys and input
/// state to the block, then resolve the owning plugin at dispatch time.
/// A queued click on a source revision that has gone away is harmless.
pub(crate) fn render_source_block(
    t: &Theme,
    s: &UiState,
    plugin: &str,
    id: &str,
    doc: &UiDocument,
) -> El {
    let ws = s.host.workspace();
    let Some(text) = ws.active_document() else {
        return el();
    };
    let scope = format!(
        "@{}:{}:{}:{}:{}",
        ws.active_buffer_id().0,
        text.revision().0,
        plugin,
        id.len(),
        id
    );
    let mut bindings = ui_state_bindings(Some(&s.panel_inputs));
    bindings.dispatch = |s, key, action| {
        if let Some(owner) = source_owner(s, &key) {
            dispatch_ui_state(s, owner.to_owned(), action);
        }
    };
    bindings.inspect = Some(|s, key, node| {
        if let Some(plugin) = source_owner(s, &key) {
            s.host.command(UiCommand::InspectPlugin {
                plugin: plugin.to_owned(),
                node,
            });
        }
    });
    render_document_for(t, &scope, doc, bindings)
}

fn source_owner<'a>(s: &UiState, scope: &'a str) -> Option<&'a str> {
    let ws = s.host.workspace();
    let mut parts = scope.strip_prefix('@')?.splitn(5, ':');
    let buffer = ws.active_buffer_id();
    if parts.next()?.parse::<u64>().ok()? != buffer.0
        || parts.next()?.parse::<u64>().ok()? != ws.active_document()?.revision().0
    {
        return None;
    }
    let plugin = parts.next()?;
    let _len = parts.next()?;
    s.host.source_panel(buffer, plugin, parts.next()?)?;
    Some(plugin)
}

fn render_document_for<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    bindings: PanelBindings<'_, S>,
) -> El {
    let t = &*t.inside(t.part(Part::Panel));
    let mut out = panel_box(t, col().w_full().min_w(0.0).gap(8.0));
    let mut budget = MAX_UI_NODES.min(doc.nodes.len() * 2 + 1);
    for &root in &doc.roots {
        out = out.child(render_node(
            t,
            plugin,
            doc,
            root,
            0,
            &mut budget,
            Surface::Sidebar,
            bindings,
        ));
    }
    out
}

/// A panel's own box in its style. A panel is as tall as what it holds, and a width is the
/// most it takes, so it never runs out of its dock.
fn panel_box(t: &Theme, panel: El) -> El {
    let style = PartStyle {
        width: None,
        height: None,
        ..*t.part(Part::Panel)
    };
    let panel = panel.dress(&style);
    match t.part(Part::Panel).width {
        Some(width) => panel.max_w(f32::from(width)),
        None => panel,
    }
}

/// The look of a control inside a panel, whose text follows the panel's.
fn control_look(t: &Theme, part: Part, on: bool) -> Look {
    t.look_on(part, on).within(t.part(Part::Panel))
}

pub(crate) fn node_key(plugin: &str, id: &str, idx: usize) -> String {
    if id.is_empty() {
        format!("{plugin}:#{idx}")
    } else {
        format!("{plugin}:{id}")
    }
}

#[allow(clippy::too_many_arguments)]
fn render_children<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> Vec<El> {
    let Some(n) = doc.nodes.get(idx) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(n.children.len());
    for &c in &n.children {
        out.push(render_node(
            t,
            plugin,
            doc,
            c,
            depth + 1,
            budget,
            surface,
            bindings,
        ));
    }
    out
}

fn valid_icon(n: &UiNode) -> &str {
    if n.icon_is_valid() {
        n.icon.as_str()
    } else {
        ""
    }
}

fn a11y_label(primary: &str, fallback: &str) -> String {
    if !primary.is_empty() {
        primary.to_owned()
    } else {
        fallback.to_owned()
    }
}

/// Renders node `idx`. `budget` caps the nodes rendered, so a cyclic or shared-child
/// document stays bounded.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_node<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let built = render_widget(t, plugin, doc, idx, depth, budget, surface, bindings);
    mark_node(built, plugin, doc, idx, bindings)
}

/// Tags a rendered node for inspect mode and its secondary-click inspector.
fn mark_node<S: 'static>(
    built: El,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    bindings: PanelBindings<'_, S>,
) -> El {
    if let Some(node) = doc.nodes.get(idx)
        && !plugin.starts_with(POPUP_SCOPE)
    {
        // Inspect mode finds the owning plugin and node from this marker.
        let id = if node.id.is_empty() {
            format!("#{idx}")
        } else {
            node.id.clone()
        };
        let built = built.data(crate::inspect::InspectNode {
            plugin: crate::inspect::scope_owner(plugin).to_owned(),
            node: id,
        });
        let built = built.part_tag(crate::parts::node_part(node.kind), None);
        inspectable(built, plugin, node, bindings)
    } else {
        built
    }
}

fn inspectable<S: 'static>(
    built: El,
    plugin: &str,
    node: &UiNode,
    bindings: PanelBindings<'_, S>,
) -> El {
    let Some(inspect) = bindings.inspect.filter(|_| plugin != "inspector") else {
        return built;
    };
    let id = node.id.clone();
    let owner = plugin.to_owned();
    built.on_secondary_press(move |s: &mut S, _: rune::PointerPress, _: &mut Tx| {
        inspect(s, owner.clone(), id.clone())
    })
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let Some(n) = doc.nodes.get(idx) else {
        return el();
    };
    if depth > MAX_UI_DEPTH || *budget == 0 {
        return el();
    }
    *budget -= 1;
    let key = node_key(plugin, &n.id, idx);
    let tone = t.proto_face(n.face);
    let body = t.look(Part::Panel, None);
    let dispatch = bindings.dispatch;
    let press = n.action.clone().map(|action| {
        let plugin = plugin.to_owned();
        move |s: &mut S| {
            (dispatch)(s, plugin.clone(), action.clone());
        }
    });

    // Widgets that own their own interaction model (slider drag/step, text input edit/submit,
    // tabs container, table container) attach their handlers directly and return early.
    match n.kind {
        NodeKind::TextInput => {
            return text_input_widget(t, plugin, n, &key, surface, bindings);
        }
        NodeKind::Tabs => {
            return tabs_widget(t, plugin, doc, idx, depth, budget, surface, bindings);
        }
        NodeKind::Tab => {
            return standalone_tab_widget(t, plugin, doc, idx, depth, budget, surface, bindings);
        }
        NodeKind::Table => {
            return table_widget(t, plugin, doc, idx, depth, budget, surface, bindings);
        }
        NodeKind::TableRow => {
            let cols = n.children.len().clamp(2, UiNode::MAX_GRID_COLUMNS);
            let tracks = vec![GridTrack::new(0.0, 1.0); cols];
            return table_row_widget(
                t, plugin, doc, idx, depth, budget, surface, bindings, &tracks, 0, true,
            );
        }
        NodeKind::Slider => {
            if let Some(inputs) = bindings.inputs {
                inputs.sliders.borrow_mut().insert(key.clone());
            }
            return slider_widget(t, plugin, n, &key, surface, bindings);
        }
        NodeKind::Drawing => {
            return drawing::drawing_widget(t, plugin, doc, idx, budget, surface, bindings);
        }
        NodeKind::Split => {
            return split::split_widget(
                t, plugin, doc, idx, depth, budget, surface, bindings, false,
            );
        }
        NodeKind::DrawRect
        | NodeKind::DrawCircle
        | NodeKind::DrawLine
        | NodeKind::DrawPath
        | NodeKind::DrawText => {
            return el().key(key);
        }
        _ => {}
    }

    let built = match n.kind {
        // Panel titles are neutral text, never the accent: the accent belongs to focus.
        NodeKind::Header => header_widget(t, plugin, doc, idx, depth, budget, surface, bindings),
        // A heading-faced section (an inspector plugin card) keeps its own casing and reads
        // as a title; others are small uppercase group labels.
        NodeKind::Section if n.face == Face::Heading => col()
            .w_full()
            .pt(if surface.is_canvas() { 10.0 } else { 8.0 })
            .gap(if surface.is_canvas() { 8.0 } else { 6.0 })
            .child({
                let look = t.look(Part::PanelTitle, None);
                text(n.text.clone())
                    .font(look.font(TextStyle::new(
                        if surface.is_canvas() { 15.0 } else { 13.0 },
                        700.0,
                    )))
                    .color(t.text)
                    .w_full()
                    .min_w(0.0)
                    .truncate()
                    .wear(&look)
                    .ink(&look)
            })
            .children(render_children(
                t, plugin, doc, idx, depth, budget, surface, bindings,
            )),
        NodeKind::Section => col()
            .w_full()
            .pt(if surface.is_canvas() { 8.0 } else { 6.0 })
            .gap(if surface.is_canvas() { 6.0 } else { 4.0 })
            .child(
                text(n.text.to_uppercase())
                    .font(TextStyle::new(10.5, 700.0))
                    .color(t.muted)
                    .w_full()
                    .min_w(0.0)
                    .truncate(),
            )
            .children(render_children(
                t, plugin, doc, idx, depth, budget, surface, bindings,
            )),
        // Badges keep their natural width; everything else shares the rest. A row of only
        // badges wraps, so capability lists never overflow the sidebar.
        NodeKind::Row => {
            let kinds: Vec<Option<NodeKind>> = n
                .children
                .iter()
                .map(|&c| doc.nodes.get(c).map(|k| k.kind))
                .collect();
            let all_badges = !kinds.is_empty() && kinds.iter().all(|k| *k == Some(NodeKind::Badge));
            let all_buttons =
                !kinds.is_empty() && kinds.iter().all(|k| *k == Some(NodeKind::Button));
            let has_metric = kinds.contains(&Some(NodeKind::Metric));
            let built = render_children(t, plugin, doc, idx, depth, budget, surface, bindings);
            let mut r = row().w_full().min_w(0.0).gap(if all_buttons {
                if surface.is_canvas() { 8.0 } else { 4.0 }
            } else if surface.is_canvas() {
                10.0
            } else {
                6.0
            });
            if !has_metric {
                r = r.center_y();
            }
            if all_badges {
                r = r.flex_wrap().gaps(5.0, 5.0);
            }
            // Restyled buttons take the width of their label and use more lines before one is
            // cut.
            let own_width = all_buttons && !t.look(Part::Button, None).is_plain();
            if own_width {
                r = r.flex_wrap().gaps(4.0, 4.0);
            }
            r.children(built.into_iter().zip(kinds).map(|(c, kind)| {
                if own_width || kind == Some(NodeKind::Badge) {
                    el().min_w(0.0).shrink().child(c)
                } else {
                    col().grow(1.0).min_w(0.0).child(c)
                }
            }))
        }
        NodeKind::Col => col()
            .w_full()
            .min_w(0.0)
            .gap(if surface.is_canvas() { 10.0 } else { 6.0 })
            .children(render_children(
                t, plugin, doc, idx, depth, budget, surface, bindings,
            )),
        NodeKind::Grid => grid_widget(t, plugin, doc, idx, depth, budget, surface, bindings),
        NodeKind::Text => text(n.text.clone())
            .font(body.font(TextStyle::new(
                if surface.is_canvas() { 13.0 } else { 12.0 },
                400.0,
            )))
            .color(tone)
            .min_w(0.0)
            .wrap(),
        NodeKind::Metric => col()
            .grow(1.0)
            .min_w(0.0)
            .px(if surface.is_canvas() { 14.0 } else { 8.0 })
            .py(if surface.is_canvas() { 12.0 } else { 7.0 })
            .gap(if surface.is_canvas() { 4.0 } else { 2.0 })
            .radius(if surface.is_canvas() { 10.0 } else { 7.0 })
            .fill(t.surface_alt)
            .border(1.0, t.hairline)
            .child(
                // Long values (`412h 5m`) step down a size so a row of four still fits.
                text(n.detail.clone())
                    .font(TextStyle::new(
                        if surface.is_canvas() {
                            if n.detail.chars().count() > 8 {
                                18.0
                            } else {
                                22.0
                            }
                        } else if n.detail.chars().count() > 6 {
                            13.5
                        } else {
                            16.0
                        },
                        700.0,
                    ))
                    .color(tone)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                text(n.text.clone())
                    .font(TextStyle::new(10.5, 500.0))
                    .color(t.muted)
                    .truncate(),
            ),
        // Label truncates on the left; the detail (a count or line number) keeps its width
        // on the right, so long headings never overflow the sidebar or collide with it.
        NodeKind::Button => {
            let look = control_look(t, Part::Button, n.active);
            let mut btn = row()
                .key(key.clone())
                .w_full()
                .min_w(0.0)
                .px(if surface.is_canvas() { 11.0 } else { 7.0 })
                .py(if surface.is_canvas() { 7.0 } else { 6.0 })
                .gap(6.0)
                .radius(7.0)
                .center_y()
                .clip_x()
                .fill(if n.active { t.accent } else { t.surface_alt })
                .border(1.0, if n.active { t.accent } else { t.border })
                .hover_brightness(1.06)
                .press_scale(0.97)
                .wear(&look)
                .role("button")
                .label(a11y_label(&n.text, &n.id));
            if press.is_some() {
                btn = btn
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .keyboard_focus_only()
                    .press_on_return()
                    .focus_ring(1.5, 1.0, t.accent);
            } else {
                btn = btn.disabled(true);
            }
            btn.child(
                text(n.text.clone())
                    .font(look.font(TextStyle::new(12.0, 550.0)))
                    .color(if n.active { t.on_accent } else { t.text })
                    .ink(&look)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .children((!n.detail.is_empty()).then(|| {
                text(n.detail.clone())
                    .font(TextStyle::new(10.5, 500.0).mono())
                    .color(if n.active { t.on_accent } else { t.muted })
                    .ink(&look)
                    .min_w(0.0)
                    .truncate()
            }))
        }
        // A crisp tonal pill: tinted fill, a hairline of the same tone, never wider than
        // its row.
        NodeKind::Badge => {
            let look = t.look(Part::Badge, None);
            el().min_w(0.0)
                .px(7.0)
                .py(2.0)
                .radius(9.0)
                .fill(tone.alpha(if t.dark { 0.16 } else { 0.13 }))
                .border(1.0, tone.alpha(0.32))
                .clip_x()
                .wear(&look)
                .child(
                    text(if n.detail.is_empty() {
                        n.text.clone()
                    } else {
                        format!("{} {}", n.text, n.detail)
                    })
                    .font(look.font(TextStyle::new(10.5, 650.0)))
                    .color(tone)
                    .ink_face(&look, n.face)
                    .min_w(0.0)
                    .truncate(),
                )
        }
        NodeKind::Divider => el()
            .w_full()
            .h(1.0)
            .my(2.0)
            .fill(t.border.alpha(0.8))
            .role("separator"),
        // Label left, detail right, then a rounded track with a tonal fill.
        NodeKind::Meter => {
            let frac = n.meter_fraction().clamp(0.0, 1.0);
            let fill_tone = accent_tone(t, n.face);
            let mut track = el()
                .w_full()
                .h(6.0)
                .radius(3.0)
                .fill(t.border.alpha(if t.dark { 0.7 } else { 0.55 }))
                .clip_rounded(3.0);
            if frac > 0.0 {
                track = track.child(
                    el().w_frac(frac.max(0.02))
                        .h(6.0)
                        .radius(3.0)
                        .fill(fill_tone),
                );
            }
            col()
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .role("meter")
                .label(a11y_label(&n.text, &n.id))
                .range_value(n.meter_value() as f64, 0.0, n.max.max(0) as f64)
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(n.text.clone())
                                .font(TextStyle::new(11.5, 600.0))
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
                )
                .child(track)
        }
        NodeKind::Progress => progress_widget(t, n),
        NodeKind::Toggle => toggle_widget(t, n, press.is_some()),
        NodeKind::Sparkline => sparkline(t, n),
        NodeKind::HeroCard => hero_card(t, n, press.is_some()),
        NodeKind::ListItem => list_item(t, n, press.is_some()),
        NodeKind::StatLine => row()
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(5.0)
            .radius(6.0)
            .fill(t.raised)
            .role("status")
            .child(
                text(n.text.clone())
                    .font(TextStyle::new(11.5, 500.0))
                    .color(t.muted)
                    .min_w(0.0)
                    .truncate(),
            ),
        NodeKind::Empty => empty_state(t, n, press.is_some()),
        // Handled above via early returns.
        NodeKind::TextInput
        | NodeKind::Tabs
        | NodeKind::Tab
        | NodeKind::Table
        | NodeKind::TableRow
        | NodeKind::Slider
        | NodeKind::Drawing
        | NodeKind::Split
        | NodeKind::DrawRect
        | NodeKind::DrawCircle
        | NodeKind::DrawLine
        | NodeKind::DrawPath
        | NodeKind::DrawText => unreachable!(),
    };
    let mut built = built.key(key).motion(motion::SNAPPY);
    if let Some(f) = press {
        // List rows and toggles sit flush in a column and answer with a fill/knob, not a squeeze.
        if !matches!(n.kind, NodeKind::ListItem | NodeKind::Toggle) {
            built = built.press_scale(0.97);
        }
        built = built
            .on_press(f)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .focus_ring(1.5, 1.0, t.accent);
    }
    built
}

/// Header node: sidebar style or spacious generic canvas header (without host title actions).
#[allow(clippy::too_many_arguments)]
fn header_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let n = &doc.nodes[idx];
    let kids = render_children(t, plugin, doc, idx, depth, budget, surface, bindings);
    let look = t.look(Part::PanelTitle, None);
    if surface.is_canvas() {
        let mut h = col()
            .w_full()
            .min_w(0.0)
            .gap(10.0)
            .child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .gap(4.0)
                    .wear(&look)
                    .child(
                        text(n.text.clone())
                            .font(look.font(TextStyle::new(26.0, 740.0)))
                            .color(t.text)
                            .ink(&look)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .children((!n.detail.is_empty()).then(|| {
                        text(n.detail.clone())
                            .font(TextStyle::new(13.0, 500.0))
                            .color(t.muted)
                            .ink(&look)
                            .min_w(0.0)
                            .wrap()
                    })),
            )
            .child(el().w_full().h(1.0).fill(t.hairline));
        if !kids.is_empty() {
            h = h.children(kids);
        }
        return h;
    }
    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .wear(&look)
                .child(
                    text(n.text.clone())
                        .font(look.font(TextStyle::new(13.0, 600.0)))
                        .color(t.text)
                        .ink(&look)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
                .children((!n.detail.is_empty()).then(|| {
                    text(n.detail.clone())
                        .font(TextStyle::new(11.0, 500.0))
                        .color(t.muted)
                        .ink(&look)
                        .min_w(0.0)
                        .truncate()
                })),
        )
        .child(el().w_full().h(1.0).fill(t.hairline))
        .children(kids)
}

/// Interactive boolean switch row (`NodeKind::Toggle`): optional icon, label, optional muted
/// detail, and a pill switch track on the right.
fn toggle_widget(t: &Theme, n: &UiNode, pressable: bool) -> El {
    let tone = accent_tone(t, n.face);
    let icon_name = valid_icon(n);
    let knob = el()
        .size(14.0, 14.0)
        .radius(7.0)
        .fill(if n.active { t.on_accent } else { t.muted })
        .shadow(0.0, 2.0, t.shadow);
    let track_base = row()
        .w(30.0)
        .h(18.0)
        .px(2.0)
        .radius(9.0)
        .center_y()
        .shrink_by(0.0)
        .fill(if n.active { tone } else { t.float })
        .border(1.0, if n.active { tone } else { t.hairline_strong });
    let track = if n.active {
        track_base.justify_end().child(knob)
    } else {
        track_base.child(knob)
    };

    let mut label_col = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
        text(n.text.clone())
            .font(t.look(Part::Panel, None).font(TextStyle::new(12.5, 550.0)))
            .color(if pressable { t.text } else { t.muted })
            .min_w(0.0)
            .truncate(),
    );
    if !n.detail.is_empty() {
        label_col = label_col.child(
            text(n.detail.clone())
                .font(TextStyle::new(10.5, 450.0))
                .color(t.muted)
                .min_w(0.0)
                .truncate(),
        );
    }

    let mut r = row()
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(6.0)
        .gap(8.0)
        .radius(7.0)
        .center_y()
        .fill(t.surface_alt)
        .border(
            1.0,
            if n.active {
                tone.alpha(0.45)
            } else {
                t.hairline
            },
        )
        .role("switch")
        .label(a11y_label(&n.text, &n.id))
        .checked(n.active);
    if !n.detail.is_empty() {
        r = r.description(n.detail.clone());
    }
    if pressable {
        r = r
            .cursor(Cursor::Pointer)
            .hover_fill(t.active_row)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .focus_ring(1.5, 1.0, tone);
    } else {
        r = r.disabled(true);
    }
    if !icon_name.is_empty() {
        r = r.child(icons::glyph(
            icon_name,
            14.0,
            if n.active { tone } else { t.muted },
        ));
    }
    r.child(label_col).child(track)
}

/// Native single-line Rune text field (`NodeKind::TextInput`).
///
/// Clicking anywhere on the outer `role("textbox")` container focuses the inner
/// `rune::text_input`. `Escape` blurs focus cleanly; `Enter` dispatches `n.action` with
/// `text_arg` set to the field's current text.
fn text_input_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    n: &UiNode,
    key: &str,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let tone = accent_tone(t, n.face);
    let icon_name = valid_icon(n);
    let edit = bindings.inputs.map_or_else(
        || TextEdit::new(&n.text),
        |inputs| inputs.sync_and_snapshot(key, &n.text),
    );
    let field_key = format!("{key}:input");
    let look = t
        .look(Part::Input, edit.focused.then_some(PartState::Focused))
        .within(t.part(Part::Panel));
    let mut field = text_input(
        &edit,
        look.font(TextStyle::new(
            if surface.is_canvas() { 13.0 } else { 12.5 },
            450.0,
        )),
    )
    .key(field_key)
    .single_line()
    .w_full()
    .min_w(0.0)
    .color(t.text)
    .ink(&look)
    .caret(tone, t.selection)
    .label(a11y_label(&n.detail, &n.id))
    .no_focus_ring();
    if !n.detail.is_empty() {
        field = field.placeholder(n.detail.clone(), t.dim);
    }
    if let Some(max_len) = n.text_input_max_len() {
        field = field.max_len(max_len);
    }
    if let Some(inputs_mut) = bindings.inputs_mut {
        let edit_key = key.to_owned();
        field = field
            .on_edit_opt(edit_access_opt(move |s: &mut S| {
                (inputs_mut)(s).edit_mut(&edit_key)
            }))
            .on_input_key(|_s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key == Key::Escape {
                    tx.blur();
                    return true;
                }
                false
            });
        if let Some(action) = n.action.clone() {
            let submit_key = key.to_owned();
            let plugin_name = plugin.to_owned();
            let dispatch = bindings.dispatch;
            field = field.on_submit(move |s: &mut S, _tx: &mut Tx| {
                let current = (inputs_mut)(s).text(&submit_key);
                let mut dispatched = action.clone();
                dispatched.text_arg = current;
                (dispatch)(s, plugin_name.clone(), dispatched);
            });
        }
    }

    let mut wrapper = row()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .tall(if surface.is_canvas() { 34.0 } else { 30.0 }, &look)
        .px(9.0)
        .gap(7.0)
        .radius(7.0)
        .center_y()
        .fill(t.surface_alt)
        .border(1.0, if n.active { tone } else { t.hairline_strong })
        .hover_border(tone.alpha(0.75))
        .focus_within_ring(1.5, 1.0, tone)
        .wear(&look)
        .role("textbox")
        .label(a11y_label(&n.detail, &n.id))
        .motion(motion::SNAPPY);
    if !icon_name.is_empty() {
        wrapper = wrapper
            .child(icons::glyph(icon_name, 13.5, if n.active { tone } else { t.muted }).ink(&look));
    }
    let field = inspectable(field, plugin, n, bindings);
    wrapper.child(el().grow(1.0).shrink().min_w(0.0).child(field))
}

/// How far from the edge something 4 points below the top lies inside a corner of `radius`.
fn beside_corner(radius: Option<u16>) -> f32 {
    // The corners of a row are at most half as high as the row, which is 26 points as built.
    let radius = f32::from(radius.unwrap_or(0).min(13));
    let below = (radius - 4.0).max(0.0);
    radius.max(4.0) - (radius.max(4.0).powi(2) - below.powi(2)).sqrt()
}

/// The mark at the left of a chosen row, `top` points down. In a row that a rule makes taller
/// it takes the whole height.
fn chosen_mark(look: &Look, top: f32) -> El {
    let mark = if look.is_plain() {
        el().absolute(0.0, top).h(16.0)
    } else {
        el().pin(
            Some(beside_corner(look.now().radius)),
            Some(4.0),
            None,
            Some(4.0),
        )
    };
    mark.w(2.0).radius(1.0)
}

/// Horizontal tab strip (`NodeKind::Tabs`) plus active tab panel content when the active
/// [`NodeKind::Tab`] carries children.
#[allow(clippy::too_many_arguments)]
fn tabs_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let n = &doc.nodes[idx];
    let key = node_key(plugin, &n.id, idx);
    let container_tone = accent_tone(t, n.face);

    let mut tab_indices = Vec::new();
    let mut extra_indices = Vec::new();
    for &c in &n.children {
        match doc.nodes.get(c) {
            Some(child) if child.kind == NodeKind::Tab => tab_indices.push(c),
            Some(_) => extra_indices.push(c),
            None => {}
        }
    }

    let tab_count = tab_indices.len();
    let mut strip = row()
        .key(format!("{key}:list"))
        .w_full()
        .min_w(0.0)
        .padding(3.0)
        .gap(4.0)
        .radius(8.0)
        .flex_wrap()
        .fill(t.raised)
        .border(1.0, t.hairline)
        .role("tablist")
        .orientation(Orientation::Horizontal);
    if !n.text.is_empty() {
        strip = strip.label(n.text.clone());
    }

    let mut active_panel: Option<(String, usize)> = None;
    for (pos, &tab_idx) in tab_indices.iter().enumerate() {
        let Some(tab) = doc.nodes.get(tab_idx) else {
            continue;
        };
        if *budget == 0 || depth + 1 > MAX_UI_DEPTH {
            break;
        }
        *budget -= 1;
        let tab_key = node_key(plugin, &tab.id, tab_idx);
        let panel_key = format!("{tab_key}:panel");
        let has_panel = !tab.children.is_empty();
        if tab.active && has_panel && active_panel.is_none() {
            active_panel = Some((tab_key.clone(), tab_idx));
        }
        let tab_tone = if tab.face == Face::Default {
            container_tone
        } else {
            t.proto_face(tab.face)
        };
        strip = strip.child(tab_button(
            t,
            plugin,
            tab,
            &tab_key,
            has_panel.then_some(panel_key.as_str()),
            Some((pos + 1, tab_count)),
            tab_tone,
            bindings,
        ));
    }

    let mut out = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(if surface.is_canvas() { 12.0 } else { 8.0 })
        .child(strip);

    if let Some((tab_key, tab_idx)) = active_panel {
        let panel_key = format!("{tab_key}:panel");
        let panel_kids = render_children(
            t,
            plugin,
            doc,
            tab_idx,
            depth + 1,
            budget,
            surface,
            bindings,
        );
        out = out.child(
            col()
                .key(panel_key)
                .w_full()
                .min_w(0.0)
                .gap(if surface.is_canvas() { 10.0 } else { 8.0 })
                .role("tabpanel")
                .labelled_by(tab_key)
                .children(panel_kids),
        );
    }

    for extra_idx in extra_indices {
        out = out.child(render_node(
            t,
            plugin,
            doc,
            extra_idx,
            depth + 1,
            budget,
            surface,
            bindings,
        ));
    }

    out
}

/// Renders a single [`NodeKind::Tab`] button inside a `tablist` (or standalone).
#[allow(clippy::too_many_arguments)]
fn tab_button<S: 'static>(
    t: &Theme,
    plugin: &str,
    tab: &UiNode,
    tab_key: &str,
    controls_key: Option<&str>,
    pos_in_set: Option<(usize, usize)>,
    tone: Color,
    bindings: PanelBindings<'_, S>,
) -> El {
    let icon_name = valid_icon(tab);
    let look = control_look(t, Part::Button, tab.active);
    let mut btn = row()
        .key(tab_key.to_owned())
        .min_w(0.0)
        .px(9.0)
        .py(5.0)
        .gap(5.0)
        .radius(6.0)
        .center_y()
        .justify_center()
        .clip_x()
        .fill(if tab.active {
            t.surface_alt
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if tab.active {
                tone.alpha(0.55)
            } else {
                Color::TRANSPARENT
            },
        )
        .role("tab")
        .label(a11y_label(&tab.text, &tab.id))
        .checked(tab.active)
        .motion(motion::SNAPPY);
    // Restyled tabs take the width of their label, so the strip wraps before one is cut.
    btn = if look.is_plain() {
        btn.grow(1.0)
    } else {
        btn.shrink()
    };
    if let Some((pos, total)) = pos_in_set {
        btn = btn.position_in_set(pos, total);
    }
    if let Some(panel) = controls_key {
        btn = btn.controls(panel.to_owned());
    }
    if tab.active {
        btn = btn.child(
            el().pin(Some(10.0), None, Some(10.0), Some(0.0))
                .h(2.0)
                .radius(1.0)
                .fill(tone),
        );
    }
    if let Some(action) = tab.action.clone() {
        let plugin_name = plugin.to_owned();
        let dispatch = bindings.dispatch;
        btn = btn
            .cursor(Cursor::Pointer)
            .hover_fill(if tab.active {
                t.surface_alt
            } else {
                t.active_row
            })
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .focus_ring(1.5, 1.0, tone)
            .on_press(move |s: &mut S| {
                (dispatch)(s, plugin_name.clone(), action.clone());
            });
    }
    btn = btn.wear(&look);
    if !icon_name.is_empty() {
        btn = btn.child(
            icons::glyph(icon_name, 13.0, if tab.active { tone } else { t.muted }).ink(&look),
        );
    }
    btn = btn.child(
        text(tab.text.clone())
            .font(look.font(TextStyle::new(12.0, if tab.active { 650.0 } else { 500.0 })))
            .color(if tab.active { t.text } else { t.muted })
            .ink(&look)
            .min_w(0.0)
            .truncate(),
    );
    if !tab.detail.is_empty() {
        let badge = t.look(Part::Badge, None);
        btn = btn.child(
            el().px(5.0)
                .py(1.0)
                .radius(8.0)
                .fill(if tab.active {
                    tone.alpha(if t.dark { 0.22 } else { 0.16 })
                } else {
                    t.surface_alt
                })
                .shrink_by(0.0)
                .wear(&badge)
                .child(
                    text(tab.detail.clone())
                        .font(badge.font(TextStyle::new(10.0, 600.0).mono()))
                        .color(if tab.active { tone } else { t.dim })
                        .ink(&badge)
                        .nowrap(),
                ),
        );
    }
    btn
}

/// Standalone [`NodeKind::Tab`] placed outside a [`NodeKind::Tabs`] parent.
#[allow(clippy::too_many_arguments)]
fn standalone_tab_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let tab = &doc.nodes[idx];
    let tab_key = node_key(plugin, &tab.id, idx);
    let tone = accent_tone(t, tab.face);
    let has_panel = !tab.children.is_empty();
    let panel_key = format!("{tab_key}:panel");
    let button = tab_button(
        t,
        plugin,
        tab,
        &tab_key,
        has_panel.then_some(panel_key.as_str()),
        None,
        tone,
        bindings,
    );
    if tab.active && has_panel {
        let kids = render_children(t, plugin, doc, idx, depth, budget, surface, bindings);
        col().w_full().min_w(0.0).gap(8.0).child(button).child(
            col()
                .key(panel_key)
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .role("tabpanel")
                .labelled_by(tab_key)
                .children(kids),
        )
    } else {
        button
    }
}

/// Column-aligned table (`NodeKind::Table`) whose [`NodeKind::TableRow`] children share
/// identical fractional grid tracks.
#[allow(clippy::too_many_arguments)]
fn table_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let n = &doc.nodes[idx];
    let key = node_key(plugin, &n.id, idx);
    let mut row_count = 0_usize;
    let mut col_count = 0_usize;
    for &c in &n.children {
        if let Some(child) = doc.nodes.get(c)
            && child.kind == NodeKind::TableRow
        {
            row_count += 1;
            let cols = if child.children.is_empty() {
                2
            } else {
                child.children.len()
            };
            col_count = col_count.max(cols);
        }
    }
    let col_count = col_count.clamp(1, UiNode::MAX_GRID_COLUMNS);
    let tracks: Vec<GridTrack> = n
        .table_column_weights(col_count)
        .into_iter()
        .map(|w| GridTrack::new(0.0, w))
        .collect();

    let pad_x = if surface.is_canvas() { 14.0 } else { 8.0 };
    let mut tbl = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .radius(8.0)
        .fill(t.surface)
        .border(1.0, t.hairline)
        .clip_rounded(8.0)
        .role("table")
        .label(a11y_label(&n.text, "Table"))
        .row_count(row_count)
        .column_count(col_count);

    if !n.text.is_empty() || !n.detail.is_empty() {
        tbl = tbl.child(
            row()
                .w_full()
                .min_w(0.0)
                .px(pad_x)
                .py(if surface.is_canvas() { 8.0 } else { 6.0 })
                .gap(8.0)
                .center_y()
                .fill(t.raised)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
                .child(
                    text(n.text.clone())
                        .font(TextStyle::new(11.5, 650.0))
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
                        .shrink_by(0.0)
                        .nowrap()
                })),
        );
    }

    let last_child_pos = n.children.len().saturating_sub(1);
    let mut row_pos = 0_usize;
    for (child_pos, &c) in n.children.iter().enumerate() {
        let Some(child) = doc.nodes.get(c) else {
            continue;
        };
        if child.kind == NodeKind::TableRow {
            let is_last = child_pos == last_child_pos;
            tbl = tbl.child(table_row_widget(
                t,
                plugin,
                doc,
                c,
                depth + 1,
                budget,
                surface,
                bindings,
                &tracks,
                row_pos,
                is_last,
            ));
            row_pos += 1;
        } else {
            tbl = tbl.child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .px(pad_x)
                    .py(6.0)
                    .child(render_node(
                        t,
                        plugin,
                        doc,
                        c,
                        depth + 1,
                        budget,
                        surface,
                        bindings,
                    )),
            );
        }
    }
    tbl
}

/// One row of a [`NodeKind::Table`]: `face == Face::Heading` renders as a column-header row;
/// `active` highlights a selected row; `action` makes the row clickable.
#[allow(clippy::too_many_arguments)]
fn table_row_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
    tracks: &[GridTrack],
    row_pos: usize,
    is_last: bool,
) -> El {
    let Some(n) = doc.nodes.get(idx) else {
        return el();
    };
    if depth > MAX_UI_DEPTH || *budget == 0 {
        return el();
    }
    *budget -= 1;

    let key = node_key(plugin, &n.id, idx);
    let is_header = n.face == Face::Heading;
    let look = if is_header {
        t.look(Part::Panel, None).text_only()
    } else {
        t.row_look(n.active).within(t.part(Part::Panel))
    };
    let shown = if n.active { Face::Default } else { n.face };
    let pad_x = if surface.is_canvas() { 14.0 } else { 8.0 };
    let pad_y = if is_header {
        if surface.is_canvas() { 7.0 } else { 5.0 }
    } else if surface.is_canvas() {
        8.0
    } else {
        6.0
    };
    let col_gap = if surface.is_canvas() { 12.0 } else { 8.0 };

    let mut r = el()
        .key(key)
        .w_full()
        .min_w(0.0)
        .grid_columns(tracks)
        .gap(col_gap)
        .px(pad_x)
        .py(pad_y)
        .items_center()
        .role("row")
        .row_index(row_pos + 1)
        .motion(motion::SNAPPY);

    if !is_last || is_header {
        r = r.border_sides([0.0, 0.0, 1.0, 0.0], t.hairline);
    }
    if is_header {
        r = r.fill(t.raised);
    } else if n.active {
        r = r
            .fill(t.accent_soft)
            .child(chosen_mark(&look, 4.0).fill(t.accent));
    }
    if let Some(action) = n.action.clone() {
        let plugin_name = plugin.to_owned();
        let dispatch = bindings.dispatch;
        r = r
            .cursor(Cursor::Pointer)
            .hover_fill(if n.active {
                t.accent_soft
            } else {
                t.active_row
            })
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .focus_ring(1.5, 1.0, t.accent)
            .on_press(move |s: &mut S| {
                (dispatch)(s, plugin_name.clone(), action.clone());
            });
    }

    r = r.wear(&look);

    let cell_role = if is_header { "columnheader" } else { "cell" };
    if !n.children.is_empty() {
        for (col_i, &cell_idx) in n.children.iter().take(tracks.len()).enumerate() {
            let cell_el = match doc.nodes.get(cell_idx) {
                Some(cell_node) if is_header && cell_node.kind == NodeKind::Text => {
                    if *budget > 0 {
                        *budget -= 1;
                    }
                    text(cell_node.text.to_uppercase())
                        .key(node_key(plugin, &cell_node.id, cell_idx))
                        .font(TextStyle::new(10.5, 700.0))
                        .color(t.muted)
                        .min_w(0.0)
                        .truncate()
                }
                _ => render_node(
                    t,
                    plugin,
                    doc,
                    cell_idx,
                    depth + 1,
                    budget,
                    surface,
                    bindings,
                ),
            };
            r = r.child(
                el().min_w(0.0)
                    .w_full()
                    .clip_x()
                    .role(cell_role)
                    .column_index(col_i + 1)
                    .child(cell_el),
            );
        }
    } else {
        // Two-column shorthand when a plugin populates `text` and `detail` directly.
        let icon_name = valid_icon(n);
        let mut c0 = row().w_full().min_w(0.0).gap(6.0).center_y().clip_x();
        if !icon_name.is_empty() {
            let tint = if n.active {
                t.accent
            } else if n.face == Face::Default || is_header {
                t.muted
            } else {
                t.proto_face(n.face)
            };
            c0 = c0.child(icons::glyph(icon_name, 13.5, tint).ink_face(&look, shown));
        }
        c0 = c0.child(if is_header {
            text(n.text.to_uppercase())
                .font(TextStyle::new(10.5, 700.0))
                .color(t.muted)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate()
        } else {
            text(n.text.clone())
                .font(look.font(TextStyle::new(12.0, if n.active { 600.0 } else { 450.0 })))
                .color(if n.active || n.face == Face::Default {
                    t.text
                } else {
                    t.proto_face(n.face)
                })
                .ink_face(&look, shown)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate()
        });
        let c1 = if is_header {
            text(n.detail.to_uppercase())
                .font(TextStyle::new(10.5, 700.0))
                .color(t.muted)
                .min_w(0.0)
                .truncate()
        } else {
            text(n.detail.clone())
                .font(TextStyle::new(11.0, 500.0).mono())
                .color(t.muted)
                .ink(&look)
                .min_w(0.0)
                .truncate()
        };
        r = r
            .child(
                el().min_w(0.0)
                    .w_full()
                    .role(cell_role)
                    .column_index(1)
                    .child(c0),
            )
            .child(
                el().min_w(0.0)
                    .w_full()
                    .clip_x()
                    .role(cell_role)
                    .column_index(2)
                    .child(c1),
            );
    }
    r
}

/// Multi-column CSS Grid container (`NodeKind::Grid`): fixed equal columns when `value > 0`,
/// responsive `auto_fit_columns` when `value <= 0`.
#[allow(clippy::too_many_arguments)]
fn grid_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let n = &doc.nodes[idx];
    let gap = if surface.is_canvas() { 12.0 } else { 8.0 };
    let mut g = el().w_full().min_w(0.0).gap(gap);
    if !n.text.is_empty() {
        g = g.label(n.text.clone());
    }
    if let Some(cols) = n.grid_columns() {
        g = g.equal_columns(cols);
    } else {
        let min_w = n.grid_min_width(if surface.is_canvas() { 200.0 } else { 120.0 });
        g = g.auto_fit_columns(min_w);
    }
    let kids = render_children(t, plugin, doc, idx, depth, budget, surface, bindings);
    g.children(kids.into_iter().map(|c| col().w_full().min_w(0.0).child(c)))
}

/// Progress bar (`NodeKind::Progress`): determinate fill when `max > 0`, indeterminate bar
/// when `max <= 0`.
fn progress_widget(t: &Theme, n: &UiNode) -> El {
    let tone = accent_tone(t, n.face);
    let determinate = n.progress_fraction();
    let readout = if !n.detail.is_empty() {
        n.detail.clone()
    } else if let Some(frac) = determinate {
        format!("{}%", (frac.clamp(0.0, 1.0) * 100.0).round() as i64)
    } else if n.active {
        "Working…".to_owned()
    } else {
        String::new()
    };

    let mut track = el()
        .w_full()
        .h(7.0)
        .radius(3.5)
        .fill(t.border.alpha(if t.dark { 0.72 } else { 0.55 }))
        .clip_rounded(3.5);
    if let Some(frac) = determinate {
        let frac = frac.clamp(0.0, 1.0);
        if frac > 0.0 {
            track = track.child(el().w_frac(frac.max(0.02)).h(7.0).radius(3.5).fill(tone));
        }
    } else {
        // Indeterminate indicator: centered pill along the track.
        track = track.child(
            row().w_full().h(7.0).justify_center().child(
                el().w_frac(0.32)
                    .h(7.0)
                    .radius(3.5)
                    .fill(tone.alpha(if n.active { 0.85 } else { 0.45 })),
            ),
        );
    }

    let mut out = col()
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .role("progressbar")
        .label(a11y_label(&n.text, &n.id));
    if determinate.is_some() {
        out = out.range_value(n.meter_value() as f64, 0.0, n.max.max(0) as f64);
    } else {
        out = out.range_value(f64::NAN, 0.0, 1.0).busy(n.active);
    }
    if !n.text.is_empty() || !readout.is_empty() {
        out = out.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(n.text.clone())
                        .font(TextStyle::new(11.5, 600.0))
                        .color(t.text)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
                .children((!readout.is_empty()).then(|| {
                    text(readout)
                        .font(TextStyle::new(10.5, 550.0).mono())
                        .color(t.muted)
                        .shrink_by(0.0)
                        .nowrap()
                })),
        );
    }
    out.child(track)
}

/// Interactive range slider (`NodeKind::Slider`): pointer click/drag on the track, keyboard
/// arrow/Page/Home/End stepping, and AccessKit `SetValue`, all dispatching `n.action` with
/// `int_arg` set to the new clamped, stepped value.
fn slider_widget<S: 'static>(
    t: &Theme,
    plugin: &str,
    n: &UiNode,
    key: &str,
    surface: Surface,
    bindings: PanelBindings<'_, S>,
) -> El {
    let tone = accent_tone(t, n.face);
    let (min, max, step) = n.slider_bounds();
    let val = n.slider_value();
    let frac = n.slider_fraction().clamp(0.0, 1.0);
    let interactive = n.action.is_some();
    let readout = if n.detail.is_empty() {
        val.to_string()
    } else {
        n.detail.clone()
    };

    let rail = el()
        .w_full()
        .h(5.0)
        .radius(2.5)
        .fill(t.border.alpha(if t.dark { 0.8 } else { 0.6 }))
        .clip_rounded(2.5)
        .children((frac > 0.0).then(|| {
            el().w_frac(frac)
                .h(5.0)
                .radius(2.5)
                .fill(if interactive { tone } else { t.muted })
        }));

    let thumb = el()
        .size(14.0, 14.0)
        .radius(7.0)
        .shrink_by(0.0)
        .fill(if interactive { t.float } else { t.surface_alt })
        .border(2.0, if interactive { tone } else { t.muted })
        .shadow(0.0, 2.0, t.shadow);

    // Flex spacers keep the 14pt thumb flush inside [0%, 100%] at any track width.
    let thumb_layer = row()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center_y()
        .child(el().grow(frac).min_w(0.0))
        .child(thumb)
        .child(el().grow(1.0 - frac).min_w(0.0));

    let mut track = row()
        .key(format!("{key}:track"))
        .w_full()
        .min_w(0.0)
        .h(22.0)
        .center_y()
        .child(rail)
        .child(thumb_layer);

    let mut out = col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .px(if surface.is_canvas() { 10.0 } else { 8.0 })
        .py(if surface.is_canvas() { 8.0 } else { 6.0 })
        .gap(4.0)
        .radius(7.0)
        .fill(t.surface_alt)
        .border(1.0, t.hairline)
        .role("slider")
        .label(a11y_label(&n.text, &n.id))
        .range_value(val as f64, min as f64, max as f64)
        .range_step(step as f64)
        .motion(motion::SNAPPY);

    if let Some(action) = n.action.clone() {
        let dispatch = bindings.dispatch;
        let plugin_drag = plugin.to_owned();
        let action_drag = action.clone();
        let node_drag = n.clone();
        track =
            track
                .cursor(Cursor::Pointer)
                .on_drag(move |s: &mut S, d: &mut Drag, _tx: &mut Tx| {
                    if d.cancelled() || d.w <= 0.0 || !d.x.is_finite() {
                        return;
                    }
                    let f = (d.x / d.w).clamp(0.0, 1.0);
                    let next = node_drag.slider_from_fraction(f);
                    match d.phase {
                        Phase::Down => {
                            d.data = f;
                            let mut dispatched = action_drag.clone();
                            dispatched.int_arg = next;
                            (dispatch)(s, plugin_drag.clone(), dispatched);
                        }
                        Phase::Move => {
                            let prev = node_drag.slider_from_fraction(d.data);
                            if next != prev {
                                d.data = f;
                                let mut dispatched = action_drag.clone();
                                dispatched.int_arg = next;
                                (dispatch)(s, plugin_drag.clone(), dispatched);
                            }
                        }
                        Phase::Up => {}
                    }
                });

        let plugin_step = plugin.to_owned();
        let action_step = action.clone();
        let node_step = n.clone();
        let plugin_limit = plugin.to_owned();
        let action_limit = action.clone();
        let plugin_set = plugin.to_owned();
        let action_set = action;
        let node_set = n.clone();

        out = out
            .focusable(true)
            .focus_ring(1.5, 1.0, tone)
            .on_step(move |s: &mut S, delta: i32, _tx: &mut Tx| {
                let next = node_step.slider_step(delta);
                if next != val {
                    let mut dispatched = action_step.clone();
                    dispatched.int_arg = next;
                    (dispatch)(s, plugin_step.clone(), dispatched);
                }
            })
            .on_step_limit(move |s: &mut S, to_max: bool, _tx: &mut Tx| {
                let next = if to_max { max } else { min };
                if next != val {
                    let mut dispatched = action_limit.clone();
                    dispatched.int_arg = next;
                    (dispatch)(s, plugin_limit.clone(), dispatched);
                }
            })
            .on_set_value(move |s: &mut S, raw: f64, _tx: &mut Tx| {
                let next = node_set.slider_snap(raw);
                let mut dispatched = action_set.clone();
                dispatched.int_arg = next;
                (dispatch)(s, plugin_set.clone(), dispatched);
            });
    } else {
        out = out.disabled(true);
    }

    out.child(
        row()
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .child(
                text(n.text.clone())
                    .font(TextStyle::new(12.0, 550.0))
                    .color(if interactive { t.text } else { t.muted })
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                text(readout)
                    .font(TextStyle::new(11.0, 600.0).mono())
                    .color(if interactive { tone } else { t.muted })
                    .shrink_by(0.0)
                    .nowrap(),
            ),
    )
    .child(track)
}

/// A detail of a list row up to this long, such as a count or a time, is never cut.
const SHORT_DETAIL: usize = 16;

/// One row of a list or tree: nesting, icon, truncated label, the first line of the detail on
/// the right. The active row carries a soft accent wash and a 2pt bar at its left edge.
fn list_item(t: &Theme, n: &UiNode, pressable: bool) -> El {
    let indent = n.indent_level() as f32 * LIST_INDENT;
    let icon_name = valid_icon(n);
    let tint = if n.active {
        t.accent
    } else if n.face == Face::Default {
        icons::file_tone(t, icon_name)
    } else {
        t.proto_face(n.face)
    };
    let look = t.row_look(n.active).within(t.part(Part::Panel));
    let shown = if n.active { Face::Default } else { n.face };
    let mut r = row()
        .w_full()
        .min_w(0.0)
        .tall(26.0, &look)
        .pl(8.0 + indent)
        .pr(8.0)
        .gap(7.0)
        .radius(6.0)
        .center_y()
        .clip_x()
        .role(if n.indent_level() > 0 {
            "treeitem"
        } else {
            "listitem"
        })
        .label(a11y_label(&n.text, &n.id));
    if n.indent_level() > 0 {
        r = r.level((n.indent_level() + 1) as u32);
    }
    if n.active {
        r = r
            .fill(t.accent_soft)
            .child(chosen_mark(&look, 5.0).fill(t.accent));
    }
    if pressable {
        r = r
            .cursor(Cursor::Pointer)
            .hover_fill(if n.active {
                t.accent_soft
            } else {
                t.active_row
            })
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return();
    }
    r = r.wear(&look);
    if let Some(pad) = look.now().pad_x {
        // Nesting still shows.
        r = r.pl(f32::from(pad) + indent);
    }
    if !icon_name.is_empty() {
        r = r.child(icons::glyph(icon_name, 14.0, tint).ink_face(&look, shown));
    }
    let mut name = text(n.text.clone())
        .font(look.font(TextStyle::new(12.5, if n.active { 600.0 } else { 450.0 })))
        .color(if n.active || n.face == Face::Default {
            t.text
        } else {
            t.proto_face(n.face)
        })
        .ink_face(&look, shown)
        .shrink()
        .min_w(0.0)
        .truncate();
    let line = n.detail.lines().next();
    let long = line.is_some_and(|line| line.chars().count() > SHORT_DETAIL);
    if !long {
        name = name.grow(1.0);
    }
    r.child(name).children(line.map(|line| {
        let detail = text(line.to_owned())
            .font(TextStyle::new(11.0, 500.0).mono())
            .color(t.dim)
            .ink(&look);
        if long {
            // What the name leaves.
            detail.grow(1.0).min_w(0.0).truncate()
        } else {
            detail.shrink_by(0.0).nowrap()
        }
    }))
}

/// A calm placeholder: a large quiet icon, the headline, a hint, and a button when the
/// plugin gave it an action.
fn empty_state(t: &Theme, n: &UiNode, pressable: bool) -> El {
    let icon_name = valid_icon(n);
    let mut c = col()
        .w_full()
        .min_w(0.0)
        .py(22.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .role(if pressable { "button" } else { "status" })
        .label(a11y_label(&n.text, &n.id));
    if pressable {
        c = c
            .cursor(Cursor::Pointer)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return();
    }
    if !icon_name.is_empty() {
        c = c.child(
            el().size(44.0, 44.0)
                .radius(22.0)
                .fill(t.raised)
                .center()
                .child(icons::glyph(icon_name, 20.0, t.dim)),
        );
    }
    c = c.child(
        text(n.text.clone())
            .font(TextStyle::new(13.0, 600.0))
            .color(t.text)
            .align(rune::Align::Center)
            .min_w(0.0)
            .wrap(),
    );
    if !n.detail.is_empty() {
        c = c.child(
            text(n.detail.clone())
                .font(TextStyle::new(11.5, 450.0))
                .color(t.muted)
                .align(rune::Align::Center)
                .min_w(0.0)
                .wrap(),
        );
    }
    if pressable {
        let look = control_look(t, Part::Button, false);
        let label = n
            .action
            .as_ref()
            .map(|a| humanize(&a.name))
            .unwrap_or_default();
        c = c.child(
            el().mt(4.0)
                .px(12.0)
                .py(5.0)
                .radius(7.0)
                .fill(t.raised)
                .border(1.0, t.hairline_strong)
                .hover_fill(t.float)
                .wear(&look)
                .child(
                    text(if label.is_empty() {
                        "Open".to_owned()
                    } else {
                        label
                    })
                    .font(look.font(TextStyle::new(11.5, 600.0)))
                    .color(t.text)
                    .ink(&look),
                ),
        );
    }
    c
}

/// `open_file` -> `Open file`: an action name made readable for a button.
fn humanize(name: &str) -> String {
    let last = name.rsplit([':', '.']).next().unwrap_or(name);
    let words = last.replace(['_', '-'], " ");
    let mut chars = words.trim().chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_uppercase().chain(chars).collect::<String>()
    })
}

/// The tone of a node that defaults to the accent when its face is `Default`.
fn accent_tone(t: &Theme, face: Face) -> Color {
    if face == Face::Default {
        t.accent
    } else {
        t.proto_face(face)
    }
}

/// Height of the bar area of a sparkline card.
const SPARK_H: f32 = 44.0;

/// A labeled bar chart: label left, summary right, then rounded tonal bars that rise from a
/// common baseline. The newest bar is drawn at full strength, older ones softer.
fn sparkline(t: &Theme, n: &UiNode) -> El {
    let tone = accent_tone(t, n.face);
    let fractions = n.sparkline_fractions();
    let last = fractions.len().saturating_sub(1);
    let mut bars = row().w_full().h(SPARK_H).gap(3.0).min_w(0.0);
    for (i, f) in fractions.iter().enumerate() {
        let f = if f.is_finite() {
            f.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bar = if f <= 0.0 {
            el().w_full().h(2.0).radius(1.0).fill(t.border.alpha(0.9))
        } else {
            el().w_full()
                .h((f * SPARK_H).max(3.0))
                .radius(2.5)
                .fill(if i == last { tone } else { tone.alpha(0.55) })
        };
        bars = bars.child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .h(SPARK_H)
                .justify_end()
                .child(bar),
        );
    }
    if fractions.is_empty() {
        bars = bars.child(el().w_full().h(2.0).radius(1.0).fill(t.border));
    }
    col()
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(9.0)
        .gap(8.0)
        .radius(9.0)
        .fill(t.surface_alt)
        .border(1.0, t.border.alpha(0.8))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(n.text.clone())
                        .font(TextStyle::new(11.5, 650.0))
                        .color(t.text)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
                .children((!n.detail.is_empty()).then(|| {
                    text(n.detail.clone())
                        .font(TextStyle::new(10.5, 600.0).mono())
                        .color(tone)
                        .min_w(0.0)
                        .truncate()
                })),
        )
        .child(bars)
}

/// A standout card: a tinted, softly lit surface turned a hair away from the viewer, with
/// an accent rule, a bold headline, and a quiet subtitle. Lifts slightly under the pointer
/// when it is pressable.
fn hero_card(t: &Theme, n: &UiNode, pressable: bool) -> El {
    let tone = accent_tone(t, n.face);
    let mut card = col()
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(13.0)
        .gap(5.0)
        .radius(12.0)
        .fill(tone.alpha(if t.dark { 0.17 } else { 0.11 }))
        .border(1.0, tone.alpha(0.5))
        .shadow(10.0, 26.0, t.shadow)
        .shadow(1.0, 2.0, tone.alpha(0.18))
        .perspective(900.0)
        .rotate_y(-0.045)
        .role(if pressable { "button" } else { "region" })
        .label(a11y_label(&n.text, &n.id))
        .child(el().w(30.0).h(3.0).radius(1.5).fill(tone))
        .child(
            text(n.text.clone())
                .font(TextStyle::new(18.0, 800.0))
                .color(t.text)
                .w_full()
                .min_w(0.0)
                .wrap(),
        )
        .children((!n.detail.is_empty()).then(|| {
            text(n.detail.clone())
                .font(TextStyle::new(11.5, 500.0))
                .color(t.muted)
                .w_full()
                .min_w(0.0)
                .wrap()
        }));
    if pressable {
        card = card
            .cursor(Cursor::Pointer)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .hover_scale(1.012)
            .hover_border(tone.alpha(0.85))
            .hover_motion(motion::SNAPPY, motion::SNAPPY);
    }
    card
}

/// Host-owned actions shown beside a canvas page's title (the first root `Header`).
///
/// The renderer never chooses these from the plugin id: the host passes the commands it
/// offers for the panel it is presenting (for example a PNG export and a close command).
/// With no actions, the title row draws without buttons.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CanvasChrome {
    /// Primary "Export PNG" button (`canvas-export`).
    pub export: Option<UiCommand>,
    /// Secondary "Close" button (`canvas-close`).
    pub close: Option<UiCommand>,
}

impl CanvasChrome {
    fn is_empty(&self) -> bool {
        self.export.is_none() && self.close.is_none()
    }
}

/// A plugin view that asked for the whole canvas ([`zeile_protocol::PanelLayout::Canvas`]).
///
/// Every plugin gets the same public canvas preset: the first root `Header` becomes the page
/// title, a `HeroCard` sits under a spotlight, a `Row` of `Metric`s becomes KPI cards, a
/// `Sparkline` gets day labels and a lit peak, a `Section` of `Meter`s becomes progress bars,
/// and a `Row` of `Badge`s becomes a chip shelf. Everything else renders through the generic
/// node renderer. No plugin id changes the layout.
#[cfg(test)]
pub(crate) fn render_canvas(t: &Theme, plugin: &str, doc: &UiDocument) -> El {
    render_canvas_for(
        t,
        plugin,
        doc,
        ui_state_bindings(None),
        &CanvasChrome::default(),
    )
}

/// [`render_canvas`] with live [`PanelInputs`] bound to [`UiState`] for interactive
/// [`NodeKind::TextInput`] editing. Draws no title actions; see [`render_canvas_with_chrome`].
pub(crate) fn render_canvas_with_inputs(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    inputs: &PanelInputs,
) -> El {
    render_canvas_with_chrome(t, plugin, doc, inputs, &CanvasChrome::default())
}

/// [`render_canvas_with_inputs`] plus host-owned title actions ([`CanvasChrome`]).
pub(crate) fn render_canvas_with_chrome(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    inputs: &PanelInputs,
    chrome: &CanvasChrome,
) -> El {
    render_canvas_for(t, plugin, doc, ui_state_bindings(Some(inputs)), chrome)
}

fn render_canvas_for<S: 'static>(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    bindings: PanelBindings<'_, S>,
    chrome: &CanvasChrome,
) -> El {
    let around = t;
    let t = &*t.inside(t.part(Part::Panel));
    let mut page = panel_box(
        t,
        col()
            .key(format!("canvas-{plugin}"))
            .w_full()
            .max_w(880.0)
            .min_w(0.0)
            .px(40.0)
            .py(36.0)
            .gap(22.0),
    );
    let mut budget = MAX_UI_NODES.min(doc.nodes.len() * 2 + 1);
    let (mut titled, mut hero, mut spark, mut kpis) = (false, false, false, false);
    for &root in &doc.roots {
        let Some(n) = doc.nodes.get(root) else {
            continue;
        };
        let kinds: Vec<NodeKind> = n
            .children
            .iter()
            .filter_map(|&c| doc.nodes.get(c).map(|k| k.kind))
            .collect();
        let all = |k: NodeKind| !kinds.is_empty() && kinds.iter().all(|x| *x == k);
        // The first of each showcase block gets a stable page key; repeats use node keys.
        let built = match n.kind {
            NodeKind::Header if !titled && n.children.is_empty() => {
                titled = true;
                budget = budget.saturating_sub(1);
                canvas_title(t, n, chrome)
            }
            NodeKind::HeroCard => {
                budget = budget.saturating_sub(1);
                let key = if std::mem::replace(&mut hero, true) {
                    node_key(plugin, &n.id, root)
                } else {
                    "canvas-hero".to_owned()
                };
                inspectable(
                    canvas_hero_for(t, plugin, n, key, bindings),
                    plugin,
                    n,
                    bindings,
                )
            }
            NodeKind::Sparkline => {
                budget = budget.saturating_sub(1);
                let first = !std::mem::replace(&mut spark, true);
                let key = if first {
                    "canvas-spark".to_owned()
                } else {
                    node_key(plugin, &n.id, root)
                };
                canvas_sparkline(t, n, key, first)
            }
            NodeKind::Row if all(NodeKind::Metric) => {
                budget = budget.saturating_sub(1 + kinds.len());
                let first = !std::mem::replace(&mut kpis, true);
                kpi_row(t, plugin, doc, n, first)
            }
            NodeKind::Row if all(NodeKind::Badge) => {
                budget = budget.saturating_sub(1 + kinds.len());
                badge_shelf(t, doc, n)
            }
            NodeKind::Section if all(NodeKind::Meter) => {
                budget = budget.saturating_sub(1 + kinds.len());
                meter_bars(t, doc, n)
            }
            _ => render_node(
                t,
                plugin,
                doc,
                root,
                0,
                &mut budget,
                Surface::Canvas,
                bindings,
            ),
        };
        page = page.child(built);
    }
    if !titled && !chrome.is_empty() {
        page = col()
            .w_full()
            .max_w(880.0)
            .px(40.0)
            .pt(20.0)
            .child(canvas_actions(around, chrome))
            .child(page);
    }
    canvas_backdrop(around, page)
}

fn canvas_backdrop(t: &Theme, page: El) -> El {
    row()
        .key("canvas")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.bg)
        .radial_gradient(
            [0.5, 0.0],
            [720.0, 420.0],
            [
                (0.0, t.accent_glow.alpha(if t.dark { 0.22 } else { 0.14 })),
                (1.0, Color::TRANSPARENT),
            ],
        )
        .scroll(ScrollSpec::default())
        .justify_center()
        .child(page)
}

/// The host-owned Export PNG and Close buttons of a canvas title row.
fn canvas_actions(t: &Theme, chrome: &CanvasChrome) -> El {
    let look = control_look(t, Part::Button, false);
    let button = |key: &str, icon_name: &str, label: &str, primary: bool, cmd: UiCommand| {
        row()
            .key(key.to_owned())
            .px(11.0)
            .py(6.0)
            .gap(6.0)
            .radius(8.0)
            .center_y()
            .fill(if primary { t.accent } else { t.raised })
            .border(1.0, if primary { t.accent } else { t.hairline_strong })
            .hover_brightness(1.06)
            .press_scale(0.97)
            .wear(&look)
            .label(label.to_owned())
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(
                icons::glyph(icon_name, 14.0, if primary { t.on_accent } else { t.muted })
                    .ink(&look),
            )
            .child(
                text(label.to_owned())
                    .font(look.font(TextStyle::new(12.0, 600.0)))
                    .color(if primary { t.on_accent } else { t.text })
                    .ink(&look),
            )
    };
    row()
        .gap(8.0)
        .center_y()
        .children(
            chrome
                .export
                .clone()
                .map(|c| button("canvas-export", "download", "Export PNG", true, c)),
        )
        .children(
            chrome
                .close
                .clone()
                .map(|c| button("canvas-close", "x", "Close", false, c)),
        )
}

/// The page title: the first root `Header`, large, with any host actions on the right.
fn canvas_title(t: &Theme, n: &UiNode, chrome: &CanvasChrome) -> El {
    let look = t.look(Part::PanelTitle, None);
    row()
        .w_full()
        .min_w(0.0)
        .gap(16.0)
        .center_y()
        .wear(&look)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(n.text.clone())
                        .font(look.font(TextStyle::new(30.0, 760.0)))
                        .color(t.text)
                        .ink(&look)
                        .min_w(0.0)
                        .truncate(),
                )
                .children((!n.detail.is_empty()).then(|| {
                    text(n.detail.clone())
                        .font(TextStyle::new(13.0, 500.0))
                        .color(t.muted)
                        .ink(&look)
                })),
        )
        .children((!chrome.is_empty()).then(|| canvas_actions(t, chrome)))
}

/// The hero under a radial spotlight. Preserves `n.action` pressability when set.
fn canvas_hero_for<S: 'static>(
    t: &Theme,
    plugin: &str,
    n: &UiNode,
    key: String,
    bindings: PanelBindings<'_, S>,
) -> El {
    let tone = accent_tone(t, n.face);
    let mut card = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(32.0)
        .py(30.0)
        .gap(8.0)
        .radius(18.0)
        .fill(t.raised)
        .radial_gradient(
            [0.22, 0.0],
            [520.0, 260.0],
            [
                (0.0, tone.alpha(if t.dark { 0.34 } else { 0.22 })),
                (0.55, tone.alpha(0.08)),
                (1.0, Color::TRANSPARENT),
            ],
        )
        .border(1.0, t.hairline_strong)
        .shadow(18.0, 40.0, t.shadow)
        .role(if n.action.is_some() {
            "button"
        } else {
            "region"
        })
        .label(a11y_label(&n.text, &n.id))
        .child(
            text(n.text.clone())
                .font(TextStyle::new(40.0, 800.0))
                .color(t.text)
                .min_w(0.0)
                .wrap(),
        )
        .children((!n.detail.is_empty()).then(|| {
            text(n.detail.clone())
                .font(TextStyle::new(14.0, 500.0))
                .color(t.muted)
                .min_w(0.0)
                .wrap()
        }));
    if let Some(action) = n.action.clone() {
        let plugin_name = plugin.to_owned();
        let dispatch = bindings.dispatch;
        card = card
            .cursor(Cursor::Pointer)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .hover_scale(1.008)
            .hover_border(tone.alpha(0.8))
            .press_scale(0.985)
            .on_press(move |s: &mut S| {
                (dispatch)(s, plugin_name.clone(), action.clone());
            });
    }
    card
}

/// Metric tiles as KPI cards on canvas.
fn kpi_row(t: &Theme, plugin: &str, doc: &UiDocument, n: &UiNode, page_keys: bool) -> El {
    let mut r = row().w_full().min_w(0.0).gap(12.0);
    for (i, &c) in n.children.iter().enumerate() {
        let Some(m) = doc.nodes.get(c) else { continue };
        let tone = accent_tone(t, m.face);
        let key = if page_keys {
            format!("kpi-{i}")
        } else {
            node_key(plugin, &m.id, c)
        };
        r = r.child(
            col()
                .key(key)
                .grow(1.0)
                .min_w(0.0)
                .px(16.0)
                .py(14.0)
                .gap(4.0)
                .radius(12.0)
                .fill(t.raised)
                .border(1.0, t.hairline)
                .child(el().w(18.0).h(3.0).radius(1.5).fill(tone))
                .child(
                    text(m.detail.clone())
                        .font(TextStyle::new(26.0, 760.0))
                        .color(t.text)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(m.text.to_uppercase())
                        .font(TextStyle::new(10.5, 650.0))
                        .color(t.muted)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    r
}

/// Height of the canvas sparkline's plot area (bars reserve 22pt above for the peak label).
const CANVAS_SPARK_H: f32 = 126.0;
const CANVAS_SPARK_BAR_MAX_H: f32 = 102.0;

/// A day-labeled sparkline: gradient bars, the peak lit and labeled, `Today` at the end.
fn canvas_sparkline(t: &Theme, n: &UiNode, key: String, page_keys: bool) -> El {
    let tone = accent_tone(t, n.face);
    let fractions = n.sparkline_fractions();
    let peak = fractions
        .iter()
        .enumerate()
        .filter(|(_, f)| f.is_finite() && **f > 0.0)
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(i, _)| i);
    let count = fractions.len();
    let mut bars = row().w_full().h(CANVAS_SPARK_H).gap(5.0).min_w(0.0);
    let mut labels = row().w_full().gap(5.0).min_w(0.0);
    for (i, f) in fractions.iter().enumerate() {
        let f = if f.is_finite() {
            f.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let is_peak = Some(i) == peak;
        let bar = if f <= 0.0 {
            el().w_full().h(3.0).radius(1.5).fill(t.ruler_track)
        } else {
            let b = el()
                .w_full()
                .h((f * CANVAS_SPARK_BAR_MAX_H).max(4.0))
                .radius(4.0)
                .gradient(
                    if is_peak { tone } else { tone.alpha(0.78) },
                    tone.alpha(if is_peak { 0.55 } else { 0.22 }),
                );
            if is_peak {
                let b = b.shadow(0.0, 14.0, tone.alpha(0.55));
                if page_keys { b.key("spark-peak") } else { b }
            } else {
                b
            }
        };
        let mut cell = col()
            .grow(1.0)
            .min_w(0.0)
            .h(CANVAS_SPARK_H)
            .justify_end()
            .items_center()
            .gap(4.0);
        if is_peak && !n.values.is_empty() {
            let v = n.values.get(i).copied().unwrap_or_default();
            cell = cell.child(
                text(v.to_string())
                    .font(TextStyle::new(10.5, 700.0).mono())
                    .color(tone)
                    .nowrap(),
            );
        }
        bars = bars.child(cell.child(bar));
        let back = count - 1 - i;
        let label = match back {
            0 => "Today".to_owned(),
            _ if back.is_multiple_of(7) => format!("-{back}d"),
            _ => String::new(),
        };
        labels = labels.child(
            el().grow(1.0).min_w(0.0).items_center().child(
                text(label)
                    .font(TextStyle::new(10.0, 500.0))
                    .color(t.dim)
                    .nowrap(),
            ),
        );
    }
    col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(16.0)
        .gap(10.0)
        .radius(14.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .center_y()
                .child(
                    text(n.text.clone())
                        .font(TextStyle::new(13.0, 650.0))
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(n.detail.clone())
                        .font(TextStyle::new(12.0, 650.0).mono())
                        .color(tone),
                ),
        )
        .child(bars)
        .child(labels)
}

/// A section of meters as labeled progress bars (canvas preset).
fn meter_bars(t: &Theme, doc: &UiDocument, n: &UiNode) -> El {
    let mut c = col()
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(16.0)
        .gap(12.0)
        .radius(14.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .child(
            text(n.text.clone())
                .font(TextStyle::new(13.0, 650.0))
                .color(t.text),
        );
    for &ci in &n.children {
        let Some(m) = doc.nodes.get(ci) else { continue };
        if m.kind != NodeKind::Meter {
            continue;
        }
        let frac = m.meter_fraction().clamp(0.0, 1.0);
        let tone = accent_tone(t, m.face);
        let mut track = el()
            .w_full()
            .h(8.0)
            .radius(4.0)
            .fill(t.ruler_track)
            .clip_rounded(4.0);
        if frac > 0.0 {
            track = track.child(
                el().w_frac(frac.max(0.02))
                    .h(8.0)
                    .radius(4.0)
                    .linear_gradient(
                        std::f32::consts::FRAC_PI_2,
                        [(0.0, tone.alpha(0.65)), (1.0, tone)],
                    ),
            );
        }
        c = c.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(12.0)
                .center_y()
                .child(
                    text(m.text.clone())
                        .font(TextStyle::new(12.0, 600.0))
                        .color(t.text)
                        .w(110.0)
                        .truncate(),
                )
                .child(col().grow(1.0).min_w(0.0).child(track))
                .child(
                    text(m.detail.clone())
                        .font(TextStyle::new(11.0, 500.0).mono())
                        .color(t.muted)
                        .w(72.0)
                        .align(rune::Align::End)
                        .nowrap(),
                ),
        );
    }
    c
}

/// A row of badges as large chips (canvas preset). The icon follows the badge text.
fn badge_shelf(t: &Theme, doc: &UiDocument, n: &UiNode) -> El {
    let mut r = row().w_full().min_w(0.0).flex_wrap().gaps(8.0, 8.0);
    for &ci in &n.children {
        let Some(b) = doc.nodes.get(ci) else { continue };
        let lower = b.text.to_ascii_lowercase();
        let icon_name = if lower.contains("theme") {
            "palette"
        } else if lower.contains("keymap") {
            "keyboard"
        } else if lower.contains("hour") {
            "clock"
        } else {
            "sparkles"
        };
        let tone = accent_tone(t, b.face);
        let look = t.look(Part::Badge, None);
        r = r.child(
            row()
                .px(12.0)
                .py(7.0)
                .gap(7.0)
                .radius(16.0)
                .center_y()
                .fill(t.raised)
                .border(1.0, t.hairline_strong)
                .wear(&look)
                .child(icons::glyph(icon_name, 14.0, tone).ink_face(&look, b.face))
                .child(
                    text(b.text.clone())
                        .font(look.font(TextStyle::new(12.0, 600.0)))
                        .color(t.text)
                        .ink(&look)
                        .nowrap(),
                ),
        );
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{EditorHost, LaunchSpec, SidebarPanel};
    use crate::simple::SimpleHost;
    use crate::theme::ThemePalette;
    use rune::{App, AppSpec, Cx, Env, Ime, Mods, Runtime};
    use zeile_core::Workspace;
    use zeile_protocol::{LAYOUT_CANVAS, LAYOUT_SIDEBAR};

    #[test]
    fn malformed_documents_render_without_panicking() {
        let t = Theme::from_palette(&ThemePalette::dark());
        let mut header = UiNode::new("h", NodeKind::Header);
        header.children = vec![0, 7];
        let doc = UiDocument {
            roots: vec![0, 3],
            nodes: vec![header],
            ..UiDocument::default()
        };
        let _ = render_document(&t, "outline", &doc);
    }

    #[test]
    fn meters_badges_and_dividers_render_for_any_numbers() {
        let t = Theme::from_palette(&ThemePalette::light());
        let mut col = UiNode::new("c", NodeKind::Col);
        col.children = vec![1, 2, 3, 4];
        let doc = UiDocument {
            roots: vec![0],
            nodes: vec![
                col,
                UiNode::meter("m", "fuel", 3_700, 1_000_000, "163µs", Face::Accent),
                UiNode::meter("over", "over", 9, 3, "", Face::Error),
                UiNode::badge("b", "Running", Face::Success),
                UiNode::divider("d"),
            ],
            ..UiDocument::default()
        };
        let _ = render_document(&t, "inspector", &doc);
    }

    #[test]
    fn sparklines_and_hero_cards_render_for_any_numbers() {
        let t = Theme::from_palette(&ThemePalette::dark());
        let mut col = UiNode::new("c", NodeKind::Col);
        col.children = vec![1, 2, 3, 4];
        let doc = UiDocument {
            roots: vec![0],
            nodes: vec![
                col,
                UiNode::sparkline(
                    "s",
                    "Last 14 days",
                    vec![0, 3, -4, 9, i64::MAX],
                    "2h 14m",
                    Face::Accent,
                ),
                UiNode::sparkline("empty", "", Vec::new(), "", Face::Default),
                UiNode::hero_card("h", "128 hours", "Your year in Zeile", Face::Accent)
                    .with_action(Action::new("open")),
                UiNode::hero_card("h2", "", "", Face::Default),
            ],
            ..UiDocument::default()
        };
        let _ = render_document(&t, "wrapped", &doc);
    }

    #[test]
    fn list_items_stat_lines_and_empty_states_render_for_any_input() {
        let t = Theme::from_palette(&ThemePalette::dark());
        let mut col = UiNode::new("c", NodeKind::Col);
        col.children = vec![1, 2, 3, 4, 5];
        let mut active = UiNode::list_item("a", "main.rs", "12").with_icon("file-rust");
        active.active = true;
        let doc = UiDocument {
            roots: vec![0],
            nodes: vec![
                col,
                active,
                UiNode::list_item("deep", "x", "")
                    .with_indent(i64::MAX)
                    .with_icon("../../evil"),
                UiNode::list_item("neg", "y", "").with_indent(-4),
                UiNode::stat_line("s", "9 notes · 21 links"),
                UiNode::empty_state("e", "search", "Nothing here", "Try another query")
                    .with_action(Action::new("vault:open_file")),
            ],
            ..UiDocument::default()
        };
        let _ = render_document(&t, "outline", &doc);
        let _ = render_canvas(&t, "wrapped", &doc);
        assert_eq!(humanize("vault:open_file"), "Open file");
        assert_eq!(humanize(""), "");
    }

    #[test]
    fn the_mark_of_a_chosen_row_stays_inside_round_corners() {
        assert_eq!(beside_corner(None), 0.0);
        assert_eq!(beside_corner(Some(4)), 0.0);
        for radius in 5..=13_u16 {
            let (x, r) = (beside_corner(Some(radius)), f32::from(radius));
            let from_centre = ((r - x).powi(2) + (r - 4.0).powi(2)).sqrt();
            assert!((from_centre - r).abs() < 0.01, "{radius}: {x}");
        }
        assert!(beside_corner(Some(400)) < 4.0);
    }

    /// Builds a rich multi-widget document used across sidebar and full-canvas interactive tests.
    fn rich_widget_doc(layout: &str) -> UiDocument {
        let mut hdr = UiNode::new("hdr", NodeKind::Header);
        hdr.text = "Deploy Console".to_owned();
        hdr.detail = "staging".to_owned();

        // Tabs: 1 = Tabs, 2 = Tab("Overview", active, children: [4]), 3 = Tab("Metrics")
        let tabs = UiNode::tabs("tabs", vec![2, 3]);
        let mut tab_overview = UiNode::tab("tab-overview", "Overview", true)
            .with_icon("layers")
            .with_action(Action::new("select_tab").with_text("overview"));
        tab_overview.detail = "2".to_owned();
        tab_overview.children = vec![4];
        let tab_metrics = UiNode::tab("tab-metrics", "Metrics", false)
            .with_action(Action::new("select_tab").with_text("metrics"));

        let tab_body = UiNode {
            text: "Active tab body".to_owned(),
            ..UiNode::new("tab-body", NodeKind::Text)
        };

        // Controls
        let mut toggle = UiNode::toggle("toggle-watch", "Watch mode", true)
            .with_icon("check")
            .with_action(Action::new("toggle_watch").with_int(1));
        toggle.detail = "Rebuild on save".to_owned();

        let mut search = UiNode::text_input("search-box", "api", "Filter services...")
            .with_icon("search")
            .with_action(Action::new("submit_filter").with_int(7));
        search.max = 64;

        let progress = UiNode::progress("build-progress", "Build", 3, 4, Face::Success);
        let mut progress_indet = UiNode::progress("sync-progress", "Syncing", 0, 0, Face::Accent);
        progress_indet.active = true;

        let mut slider = UiNode::slider("workers-slider", "Workers", 4, 16, Face::Accent)
            .with_action(Action::new("set_workers").with_text("pool"));
        slider.values = vec![2, 2];

        // Table: 10 = Table, 11 = Header Row [13, 14], 12 = Data Row [15, 16]
        let mut table = UiNode::table("svc-table", vec![11, 12]);
        table.text = "Services".to_owned();
        table.detail = "1 row".to_owned();
        table.values = vec![2, 1];
        let mut hdr_row = UiNode::table_row("row-hdr", vec![13, 14]);
        hdr_row.face = Face::Heading;
        let mut data_row = UiNode::table_row("row-api", vec![15, 16])
            .with_action(Action::new("open_service").with_text("api"));
        data_row.active = true;
        let h_name = UiNode {
            text: "Service".to_owned(),
            ..UiNode::new("h-name", NodeKind::Text)
        };
        let h_state = UiNode {
            text: "State".to_owned(),
            ..UiNode::new("h-state", NodeKind::Text)
        };
        let c_name = UiNode {
            text: "gateway".to_owned(),
            ..UiNode::new("c-name", NodeKind::Text)
        };
        let c_state = UiNode::badge("c-state", "Healthy", Face::Success);

        // Grid: 17 = Grid(2 cols, [18, 19])
        let mut grid = UiNode::grid("stats-grid", 2, vec![18, 19]);
        grid.text = "Cluster stats".to_owned();
        let mut m1 = UiNode::new("m-cpu", NodeKind::Metric);
        m1.text = "CPU".to_owned();
        m1.detail = "24%".to_owned();
        let mut m2 = UiNode::new("m-mem", NodeKind::Metric);
        m2.text = "Memory".to_owned();
        m2.detail = "1.4 GB".to_owned();

        let doc = UiDocument {
            roots: vec![0, 1, 5, 6, 7, 8, 9, 10, 17],
            nodes: vec![
                hdr,            // 0
                tabs,           // 1
                tab_overview,   // 2
                tab_metrics,    // 3
                tab_body,       // 4
                toggle,         // 5
                search,         // 6
                progress,       // 7
                progress_indet, // 8
                slider,         // 9
                table,          // 10
                hdr_row,        // 11
                data_row,       // 12
                h_name,         // 13
                h_state,        // 14
                c_name,         // 15
                c_state,        // 16
                grid,           // 17
                m1,             // 18
                m2,             // 19
            ],
            layout: layout.to_owned(),
            ..UiDocument::default()
        };
        assert_eq!(doc.validate(), Ok(()));
        doc
    }

    fn ui_runtime(host: SimpleHost) -> Runtime<UiState> {
        let mut rt = crate::build_app(Box::new(host), LaunchSpec::default())
            .headless_runtime((1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    fn dispatched_actions(rt: &Runtime<UiState>) -> Vec<(String, Action)> {
        rt.state
            .host_as::<SimpleHost>()
            .expect("simple host")
            .commands()
            .iter()
            .filter_map(|c| match c {
                UiCommand::PluginAction { plugin, action } => {
                    Some((plugin.clone(), action.clone()))
                }
                _ => None,
            })
            .collect()
    }

    fn element_info<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
    }

    #[test]
    fn sidebar_widgets_render_and_dispatch_interactive_actions() {
        let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
        host.set_sidebar(vec![SidebarPanel {
            plugin: "deploy".into(),
            title: "Deploy".into(),
            document: rich_widget_doc(LAYOUT_SIDEBAR),
        }]);
        let mut rt = ui_runtime(host);

        // Verify all widgets laid out cleanly inside the sidebar.
        for key in [
            "deploy:tabs",
            "deploy:tab-overview",
            "deploy:tab-metrics",
            "deploy:tab-body",
            "deploy:toggle-watch",
            "deploy:search-box",
            "deploy:build-progress",
            "deploy:sync-progress",
            "deploy:workers-slider",
            "deploy:workers-slider:track",
            "deploy:svc-table",
            "deploy:row-hdr",
            "deploy:row-api",
            "deploy:stats-grid",
            "deploy:m-cpu",
            "deploy:m-mem",
        ] {
            let el = element_info(&rt, key)
                .unwrap_or_else(|| panic!("expected rendered sidebar widget `{key}`"));
            assert!(el.rect[2] > 0.0 && el.rect[3] > 0.0, "{key}: {:?}", el.rect);
        }

        // Toggle click dispatches action.
        rt.click("deploy:toggle-watch");
        rt.frame(2.0 / 60.0);
        assert!(
            dispatched_actions(&rt)
                .contains(&("deploy".into(), Action::new("toggle_watch").with_int(1))),
            "toggle click dispatches action: {:?}",
            dispatched_actions(&rt)
        );

        // Tab click dispatches action.
        rt.click("deploy:tab-metrics");
        rt.frame(3.0 / 60.0);
        assert!(
            dispatched_actions(&rt).contains(&(
                "deploy".into(),
                Action::new("select_tab").with_text("metrics")
            )),
            "tab click dispatches action"
        );

        // TableRow click dispatches action.
        rt.click("deploy:row-api");
        rt.frame(4.0 / 60.0);
        assert!(
            dispatched_actions(&rt).contains(&(
                "deploy".into(),
                Action::new("open_service").with_text("api")
            )),
            "table row click dispatches action"
        );

        // Slider click near right end of track dispatches stepped max value (16).
        let track = element_info(&rt, "deploy:workers-slider:track")
            .unwrap()
            .rect;
        let x = track[0] + track[2] - 2.0;
        let y = track[1] + track[3] * 0.5;
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(5.0 / 60.0);
        assert!(
            dispatched_actions(&rt).contains(&(
                "deploy".into(),
                Action::new("set_workers").with_int(16).with_text("pool")
            )),
            "slider track click dispatches stepped int_arg: {:?}",
            dispatched_actions(&rt)
        );

        // Live TextInput editing in real UiState sidebar: typing must not leak to the buffer
        // and Enter submits `text_arg` with the edited value.
        rt.click("deploy:search-box");
        rt.frame(6.0 / 60.0);
        assert!(
            element_info(&rt, "deploy:search-box:input").is_some_and(|e| e.focused),
            "sidebar TextInput focuses inside real UiState"
        );
        for ch in ["-", "o", "k"] {
            rt.key(KeyEvent {
                key: Key::Text(ch.into()),
                mods: Mods::default(),
            });
            rt.frame(7.0 / 60.0);
        }
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        rt.frame(8.0 / 60.0);
        assert!(
            dispatched_actions(&rt).contains(&(
                "deploy".into(),
                Action {
                    name: "submit_filter".into(),
                    int_arg: 7,
                    text_arg: "api-ok".into(),
                }
            )),
            "sidebar TextInput Enter dispatches text_arg: {:?}",
            dispatched_actions(&rt)
        );
        let buf_text = rt
            .state
            .host_as::<SimpleHost>()
            .unwrap()
            .workspace()
            .active_text()
            .map(ToString::to_string)
            .unwrap_or_default();
        assert_eq!(
            buf_text, "fn main() {}\n",
            "typing in TextInput must not leak into editor buffer"
        );
    }

    #[test]
    fn custom_canvas_can_close_without_requesting_an_export() {
        let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
        host.set_sidebar(vec![SidebarPanel {
            plugin: "deploy".into(),
            title: "Deploy".into(),
            document: rich_widget_doc(LAYOUT_CANVAS),
        }]);
        let mut rt = ui_runtime(host);

        assert!(rt.find("canvas-deploy").is_some(), "generic canvas mounts");
        assert!(
            rt.find("canvas-export").is_none(),
            "non-wrapped canvas must not show Wrapped Export PNG button"
        );
        assert!(
            rt.find("canvas-close").is_some(),
            "the host provides Close for every canvas"
        );

        // Interactive widgets work on full canvas too.
        rt.click("deploy:toggle-watch");
        rt.frame(2.0 / 60.0);
        assert!(
            dispatched_actions(&rt)
                .contains(&("deploy".into(), Action::new("toggle_watch").with_int(1)))
        );

        // Grid lays out its 2 metric columns side by side on canvas.
        let cpu = element_info(&rt, "deploy:m-cpu").unwrap().rect;
        let mem = element_info(&rt, "deploy:m-mem").unwrap().rect;
        assert!(
            mem[0] > cpu[0] + 10.0 && (mem[1] - cpu[1]).abs() < 2.0,
            "2-col grid aligns side by side: cpu={cpu:?}, mem={mem:?}"
        );

        // Table columns align vertically between header row and data row.
        let h_state = element_info(&rt, "deploy:h-state").unwrap().rect;
        let c_state = element_info(&rt, "deploy:c-state").unwrap().rect;
        assert!(
            (h_state[0] - c_state[0]).abs() < 2.0,
            "table column 2 aligns: header={h_state:?}, cell={c_state:?}"
        );
        rt.click("canvas-close");
        rt.frame(3.0 / 60.0);
        assert!(matches!(
            rt.state.host_as::<SimpleHost>().unwrap().commands().last(),
            Some(UiCommand::RunCommand(CommandId::ToggleSidebar))
        ));
    }

    /// Standalone harness modeling the exact `PanelInputs` + `tx.text_focused()` integration
    /// required in `state.rs` / `lib.rs` to test native Rune `text_input` editing, IME,
    /// focus isolation, Escape blur, and Enter submit with `text_arg`.
    struct InteractivePanelHarness {
        theme: Theme,
        plugin: String,
        doc: UiDocument,
        inputs: PanelInputs,
        actions: Vec<(String, Action)>,
        editor_leaked_keys: Vec<String>,
        canvas: bool,
    }

    fn harness_view(s: &InteractivePanelHarness, _cx: &mut Cx<InteractivePanelHarness>) -> El {
        let bindings = PanelBindings {
            inputs: Some(&s.inputs),
            inputs_mut: Some(|st: &mut InteractivePanelHarness| &mut st.inputs),
            inspect: None,
            dispatch: |st: &mut InteractivePanelHarness, plugin, action| {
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
                .w(320.0)
                .h_full()
                .padding(12.0)
                .child(render_document_for(&s.theme, &s.plugin, &s.doc, bindings))
        };
        col().w_full().h_full().fill(s.theme.bg).child(body)
    }

    fn harness_key_capture(s: &mut InteractivePanelHarness, ev: &KeyEvent, tx: &mut Tx) -> bool {
        // Exact guard required in `crates/zeile-ui-rune/src/lib.rs::on_key_capture`:
        // while a native Rune text input has focus, editor modal keys must not steal input.
        if tx.text_focused() {
            return false;
        }
        if let Key::Text(ch) = &ev.key {
            s.editor_leaked_keys.push(ch.clone());
            return true;
        }
        false
    }

    fn interactive_runtime(canvas: bool) -> Runtime<InteractivePanelHarness> {
        let layout = if canvas {
            LAYOUT_CANVAS
        } else {
            LAYOUT_SIDEBAR
        };
        let harness = InteractivePanelHarness {
            theme: Theme::from_palette(&ThemePalette::dark()),
            plugin: "deploy".into(),
            doc: rich_widget_doc(layout),
            inputs: PanelInputs::default(),
            actions: Vec::new(),
            editor_leaked_keys: Vec::new(),
            canvas,
        };
        let spec = AppSpec::new(
            "panel-test",
            (960.0, 720.0),
            || unreachable!(),
            harness_view,
        );
        let mut rt = App::new(spec)
            .init(move || harness)
            .on_key_capture(harness_key_capture)
            .headless_runtime((960.0, 720.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    #[test]
    fn native_text_input_edits_submits_with_text_arg_and_isolates_focus() {
        for canvas in [false, true] {
            let mut rt = interactive_runtime(canvas);

            // Before focusing the TextInput, editor key capture receives plain keys.
            rt.key(KeyEvent {
                key: Key::Text("j".into()),
                mods: Mods::default(),
            });
            rt.frame(2.0 / 60.0);
            assert_eq!(rt.state.editor_leaked_keys, vec!["j"]);
            rt.state.editor_leaked_keys.clear();

            // Clicking the textbox wrapper focuses the inner native Rune text_input.
            rt.click("deploy:search-box");
            rt.frame(3.0 / 60.0);
            assert!(
                element_info(&rt, "deploy:search-box:input").is_some_and(|el| el.focused),
                "native text_input must take focus (canvas={canvas})"
            );

            // Typing and IME commit edit the field and never leak to editor key capture.
            for ch in ["-", "v", "2"] {
                rt.key(KeyEvent {
                    key: Key::Text(ch.into()),
                    mods: Mods::default(),
                });
                rt.frame(4.0 / 60.0);
            }
            rt.ime(Ime::Commit("!".into()));
            rt.frame(5.0 / 60.0);
            assert!(
                rt.state.editor_leaked_keys.is_empty(),
                "typed keys must not leak to editor while TextInput is focused: {:?}",
                rt.state.editor_leaked_keys
            );
            assert_eq!(rt.state.inputs.text("deploy:search-box"), "api-v2!");

            // Backspace edits natively.
            rt.key(KeyEvent {
                key: Key::Backspace,
                mods: Mods::default(),
            });
            rt.frame(6.0 / 60.0);
            assert_eq!(rt.state.inputs.text("deploy:search-box"), "api-v2");

            // Enter submits the plugin action with `text_arg` set to the edited text while
            // preserving `name` and `int_arg`.
            rt.key(KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            });
            rt.frame(7.0 / 60.0);
            assert_eq!(
                rt.state.actions.last(),
                Some(&(
                    "deploy".into(),
                    Action {
                        name: "submit_filter".into(),
                        int_arg: 7,
                        text_arg: "api-v2".into(),
                    }
                )),
                "Enter must emit action with updated text_arg (canvas={canvas})"
            );

            // Escape blurs the text_input cleanly so subsequent keys return to the editor.
            rt.key(KeyEvent {
                key: Key::Escape,
                mods: Mods::default(),
            });
            rt.frame(8.0 / 60.0);
            assert!(
                !element_info(&rt, "deploy:search-box:input").is_some_and(|el| el.focused),
                "Escape must blur native text_input (canvas={canvas})"
            );
            rt.key(KeyEvent {
                key: Key::Text("k".into()),
                mods: Mods::default(),
            });
            rt.frame(9.0 / 60.0);
            assert_eq!(rt.state.editor_leaked_keys, vec!["k"]);
        }
    }

    #[test]
    fn slider_supports_keyboard_stepping_and_a11y_set_value() {
        let mut rt = interactive_runtime(false);
        let track = element_info(&rt, "deploy:workers-slider:track")
            .unwrap()
            .rect;
        // Drag from left to middle of track (range 2..=16, step 2 -> midpoint = 9 -> snaps to 8 or 10).
        let mid_x = track[0] + track[2] * 0.5;
        let mid_y = track[1] + track[3] * 0.5;
        rt.pointer_down(track[0] + 1.0, mid_y);
        rt.pointer_move(mid_x, mid_y);
        rt.pointer_up(mid_x, mid_y);
        rt.frame(2.0 / 60.0);

        let slider_vals: Vec<i64> = rt
            .state
            .actions
            .iter()
            .filter(|(_, a)| a.name == "set_workers")
            .map(|(_, a)| a.int_arg)
            .collect();
        assert!(
            slider_vals.len() >= 2,
            "drag emits down and move values: {slider_vals:?}"
        );
        assert_eq!(slider_vals[0], 2, "left edge snaps to min=2");
        assert!(
            (8..=10).contains(slider_vals.last().unwrap()),
            "midpoint snaps to stepped value near 9: {slider_vals:?}"
        );

        // Verify keyboard stepping (Right / End / Home) works on the focused slider.
        rt.update(|_, tx| tx.focus("deploy:workers-slider", true));
        rt.frame(3.0 / 60.0);
        rt.key(KeyEvent {
            key: Key::Right,
            mods: Mods::default(),
        });
        rt.frame(4.0 / 60.0);
        assert_eq!(
            rt.state.actions.last(),
            Some(&(
                "deploy".into(),
                Action::new("set_workers").with_int(6).with_text("pool")
            )),
            "Right arrow steps slider by +step (4 -> 6)"
        );
        rt.key(KeyEvent {
            key: Key::End,
            mods: Mods::default(),
        });
        rt.frame(5.0 / 60.0);
        assert_eq!(
            rt.state.actions.last(),
            Some(&(
                "deploy".into(),
                Action::new("set_workers").with_int(16).with_text("pool")
            )),
            "End jumps slider to max (16)"
        );
        rt.key(KeyEvent {
            key: Key::Home,
            mods: Mods::default(),
        });
        rt.frame(6.0 / 60.0);
        assert_eq!(
            rt.state.actions.last(),
            Some(&(
                "deploy".into(),
                Action::new("set_workers").with_int(2).with_text("pool")
            )),
            "Home jumps slider to min (2)"
        );

        // Verify accessibility roles are published on the rendered controls.
        let a11y_roles: Vec<_> = rt
            .elements()
            .into_iter()
            .filter_map(|e| e.key.map(|k| (k, e.role)))
            .collect();
        let role_of = |key: &str| a11y_roles.iter().find(|(k, _)| k == key).map(|(_, r)| *r);
        assert_eq!(role_of("deploy:toggle-watch"), Some("switch"));
        assert_eq!(role_of("deploy:search-box"), Some("textbox"));
        assert_eq!(role_of("deploy:tabs:list"), Some("tablist"));
        assert_eq!(role_of("deploy:tab-overview"), Some("tab"));
        assert_eq!(role_of("deploy:tab-overview:panel"), Some("tabpanel"));
        assert_eq!(role_of("deploy:svc-table"), Some("table"));
        assert_eq!(role_of("deploy:row-hdr"), Some("row"));
        assert_eq!(role_of("deploy:row-api"), Some("row"));
        assert_eq!(role_of("deploy:build-progress"), Some("progressbar"));
        assert_eq!(role_of("deploy:workers-slider"), Some("slider"));
    }

    /// A showcase document built only from public node kinds, shaped like Wrapped's.
    fn showcase_doc() -> UiDocument {
        let metric = |id: &str, label: &str, value: &str| {
            let mut m = UiNode::new(id, NodeKind::Metric);
            m.text = label.into();
            m.detail = value.into();
            m
        };
        let mut hdr = UiNode::new("hdr", NodeKind::Header);
        hdr.text = "Your stats".to_owned();
        hdr.detail = "this week".to_owned();
        let mut langs = UiNode::new("langs", NodeKind::Section);
        langs.text = "Top languages".to_owned();
        langs.children = vec![6, 7];
        UiDocument {
            roots: vec![0, 1, 2, 5, 8],
            nodes: vec![
                hdr,
                UiNode::hero_card("hero", "42h 15m", "Top language: Rust", Face::Accent),
                UiNode {
                    children: vec![3, 4],
                    ..UiNode::new("kpis", NodeKind::Row)
                },
                metric("m-lines", "Lines", "18.4k"),
                metric("m-streak", "Streak", "12d"),
                langs,
                UiNode::meter("rust", "Rust", 59, 100, "25h", Face::Accent),
                UiNode::meter("toml", "TOML", 3, 100, "1h", Face::Accent),
                UiNode::sparkline(
                    "spark",
                    "Last 7 days",
                    vec![2, 5, 9, 4],
                    "avg",
                    Face::Accent,
                ),
            ],
            layout: LAYOUT_CANVAS.to_owned(),
            ..UiDocument::default()
        }
    }

    fn showcase_keys(plugin: &str) -> Vec<String> {
        let harness = InteractivePanelHarness {
            theme: Theme::from_palette(&ThemePalette::dark()),
            plugin: plugin.to_owned(),
            doc: showcase_doc(),
            inputs: PanelInputs::default(),
            actions: Vec::new(),
            editor_leaked_keys: Vec::new(),
            canvas: true,
        };
        let spec = AppSpec::new(
            "showcase-test",
            (960.0, 720.0),
            || unreachable!(),
            harness_view,
        );
        let mut rt = App::new(spec)
            .init(move || harness)
            .headless_runtime((960.0, 720.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let mut keys: Vec<String> = rt
            .elements()
            .into_iter()
            .filter_map(|e| e.key)
            .map(|k| k.replace(plugin, "<plugin>"))
            .collect();
        keys.sort();
        keys
    }

    #[test]
    fn canvas_showcase_is_a_public_preset_independent_of_the_plugin_id() {
        let wrapped = showcase_keys("wrapped");
        let other = showcase_keys("weekly-stats");
        assert_eq!(
            wrapped, other,
            "the same document lays out the same under any plugin id"
        );
        for key in [
            "canvas",
            "canvas-<plugin>",
            "canvas-hero",
            "kpi-0",
            "kpi-1",
            "canvas-spark",
            "spark-peak",
        ] {
            assert!(
                other.iter().any(|k| k == key),
                "{key} missing from {other:?}"
            );
        }
        // Title actions are host-owned: without a chrome, no plugin (not even "wrapped") gets them.
        assert!(
            !wrapped
                .iter()
                .any(|k| k == "canvas-export" || k == "canvas-close")
        );
    }

    #[test]
    fn canvas_chrome_is_host_owned_and_optional() {
        let none = CanvasChrome::default();
        assert!(none.is_empty());
        let chrome = CanvasChrome {
            export: Some(UiCommand::RunCommand(CommandId::ExportWrappedPng)),
            close: Some(UiCommand::RunCommand(CommandId::ToggleWrappedCanvas)),
        };
        assert!(!chrome.is_empty());
        let t = Theme::from_palette(&ThemePalette::dark());
        let doc = showcase_doc();
        let _ = render_canvas_for(&t, "any", &doc, ui_state_bindings(None), &chrome);
        let headerless = UiDocument {
            roots: vec![1],
            ..doc
        };
        let _ = render_canvas_for(&t, "any", &headerless, ui_state_bindings(None), &chrome);
    }

    #[test]
    fn panel_inputs_sync_preserves_user_edits_until_plugin_changes_text() {
        let mut inputs = PanelInputs::default();
        let snap1 = inputs.sync_and_snapshot("p:q", "init");
        assert_eq!(snap1.text, "init");

        // User edits locally.
        inputs.edit_mut("p:q").unwrap().text = "init-edited".to_owned();
        // Same plugin text does NOT clobber user edits.
        let snap2 = inputs.sync_and_snapshot("p:q", "init");
        assert_eq!(snap2.text, "init-edited");

        // New plugin text (e.g. plugin clears after submit) resyncs cleanly.
        let snap3 = inputs.sync_and_snapshot("p:q", "");
        assert_eq!(snap3.text, "");

        inputs.clear_plugin("p");
        assert!(inputs.edit_mut("p:q").is_none());
    }
}
