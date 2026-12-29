//! Third-party plugin contributions on the editor surfaces: status line, toolbar, tab
//! strip, gutter, inline line chips, and the editor context menu.
//!
//! Every contribution draws from its [`UiNode`] (`text`, `detail`, `icon`, `face`,
//! `action`), carries a tooltip naming the plugin and node it came from, and stays inside
//! fixed bounds however long its text is or however many a plugin sends. A press sends
//! [`UiCommand::PluginAction`]; a secondary press sends [`UiCommand::InspectPlugin`].

use std::collections::HashSet;

use rune::tok::TextStyle;
use rune::{Color, El, PointerPress, ScrollSpec, Tx, col, el, row, text};
use zeile_core::{BufferKind, PaneId};
use zeile_protocol::{Action, Face, Part, PartState, PopupItem, UiNode};

use crate::asked;
use crate::host::{SurfaceItem, UiCommand};
use crate::icons;
use crate::motion;
use crate::parts::PartTag as _;
use crate::popup::{Ink, NAME_H, Popup, Side, arriving, document, drawn, page};
use crate::state::UiState;
use crate::style::{Dress, Wear};
use crate::theme::Theme;

/// Most items drawn in the status line.
pub(crate) const MAX_STATUS: usize = 6;
/// Most items drawn in the command strip.
pub(crate) const MAX_TOOLBAR: usize = 6;
/// Most items drawn in the active tab strip.
pub(crate) const MAX_TAB: usize = 4;
/// Most inline chips drawn after one source line.
pub(crate) const MAX_INLINE: usize = 2;
/// Most rows in the editor context menu.
pub(crate) const MAX_CONTEXT: usize = 12;
/// Characters of `text` or `detail` kept before the layout truncates the rest.
const MAX_CHARS: usize = 80;
/// Widest a chip's label draws in the status line, toolbar, and tab strip.
const CHIP_TEXT_W: f32 = 160.0;
/// Widest an inline chip's label draws.
const INLINE_TEXT_W: f32 = 220.0;
/// Width of the context menu.
pub(crate) const MENU_W: f32 = 260.0;
const MENU_ROW_H: f32 = 26.0;
const MENU_PAD: f32 = 5.0;

/// The context menu the user opened with a secondary click in a source pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SurfaceMenu {
    pub pane: PaneId,
    /// Window point of the click.
    pub x: f32,
    pub y: f32,
}

/// The items of `slot`, first `max` distinct ones (by plugin and node id, and line for
/// line slots). Items without anything to show (no text, no known icon) are skipped.
pub(crate) fn slot_items<'a>(
    items: &'a [SurfaceItem],
    slot: &str,
    max: usize,
) -> Vec<&'a SurfaceItem> {
    let mut seen = HashSet::new();
    items
        .iter()
        .filter(|i| i.slot == slot && drawable(&i.node))
        .filter(|i| seen.insert((i.plugin.as_str(), i.node.id.as_str(), i.line)))
        .take(max)
        .collect()
}

/// Whether a node has a label or an icon Zeile can draw.
fn drawable(n: &UiNode) -> bool {
    !n.text.trim().is_empty() || icons::lookup(&n.icon).is_some()
}

/// `s` cut to [`MAX_CHARS`] characters, on one line.
fn bounded(s: &str) -> String {
    let one_line = s.split(['\n', '\r']).next().unwrap_or_default().trim();
    if one_line.chars().count() > MAX_CHARS {
        let mut out: String = one_line.chars().take(MAX_CHARS - 1).collect();
        out.push('…');
        out
    } else {
        one_line.to_owned()
    }
}

/// Tooltip text: what the item is for, in the plugin's words, then where it came from. The
/// label is on screen already. Inspecting the item shows its id.
pub(crate) fn provenance(item: &SurfaceItem) -> String {
    let n = &item.node;
    let mut lines = Vec::new();
    let detail = bounded(&n.detail);
    if !detail.is_empty() && detail != bounded(&n.text) {
        lines.push(detail);
    }
    lines.push(
        crate::live::origin(&item.plugin)
            .unwrap_or_else(|| format!("Plugin {}", bounded(&item.plugin))),
    );
    lines.push(if n.action.is_some() {
        "Click to run · right-click to inspect".to_owned()
    } else {
        "Right-click to inspect".to_owned()
    });
    lines.join("\n")
}

/// The accessible name: the label, or what an icon is for. Its id is the last resort.
fn accessible(item: &SurfaceItem) -> String {
    let n = &item.node;
    let name = [&n.text, &n.detail, &n.id]
        .into_iter()
        .map(|s| bounded(s))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let owner = crate::live::origin(&item.plugin).unwrap_or_else(|| bounded(&item.plugin));
    format!("{name} ({owner})")
}

/// A layout key for `item` in `slot`, unique per plugin, node, and line.
pub(crate) fn item_key(slot: &str, item: &SurfaceItem) -> String {
    match item.line {
        Some(line) if matches!(slot, SurfaceItem::GUTTER | SurfaceItem::INLINE) => {
            format!("surface-{slot}-{}-{}-{line}", item.plugin, item.node.id)
        }
        _ => format!("surface-{slot}-{}-{}", item.plugin, item.node.id),
    }
}

/// The colour of `face`, with `fallback` for [`Face::Default`].
fn tone(t: &Theme, face: Face, fallback: Color) -> Color {
    if face == Face::Default {
        fallback
    } else {
        t.proto_face(face)
    }
}

/// Wires a press (the node's action) and a secondary press (inspect) onto `e`.
fn interactive(e: El, item: &SurfaceItem, t: &Theme) -> El {
    let plugin = item.plugin.clone();
    let node = item.node.id.clone();
    let e = e
        .data(crate::inspect::InspectNode {
            plugin: item.plugin.clone(),
            node: item.node.id.clone(),
        })
        .label(accessible(item))
        .help(provenance(item))
        .on_secondary_press(move |s: &mut UiState, _: PointerPress, _: &mut Tx| {
            s.surface_menu = None;
            s.host.command(UiCommand::InspectPlugin {
                plugin: plugin.clone(),
                node: node.clone(),
            });
        });
    match item.node.action {
        Some(_) => {
            let run = press(item);
            e.role("button")
                .focusable(true)
                .keyboard_focus_only()
                .press_on_return()
                .focus_ring(1.5, 0., t.accent)
                .on_press(move |s: &mut UiState| run(s))
        }
        // Presses on a passive item stop here rather than reaching the pane under it.
        None => e.on_background_press(|_: &mut UiState| {}),
    }
}

/// What a press on `item` does: closes the menu and runs the item's action.
fn press(item: &SurfaceItem) -> impl Fn(&mut UiState) + 'static {
    let (plugin, action) = (item.plugin.clone(), item.node.action.clone());
    move |s| {
        s.surface_menu = None;
        if let Some(action) = action.clone() {
            s.host.command(UiCommand::PluginAction {
                plugin: plugin.clone(),
                action,
            });
        }
    }
}

/// An icon and label chip for the status line, toolbar, or tab strip.
fn chip(t: &Theme, slot: &str, item: &SurfaceItem, size: f32, h: f32) -> El {
    let n = &item.node;
    let color = tone(t, n.face, t.muted);
    let look = match slot {
        SurfaceItem::STATUS => crate::status::item_look(t, n.active),
        SurfaceItem::TOOLBAR => t
            .look_on(Part::Button, n.active)
            .within(t.part(Part::Toolbar)),
        SurfaceItem::TAB => t.look_on(Part::Button, n.active).within(t.part(Part::Tabs)),
        _ => t
            .look_on(Part::Button, n.active)
            .within(t.part(Part::Breadcrumb)),
    };
    let mut r = row()
        .key(item_key(slot, item))
        .tall(h, &look)
        .px(5.0)
        .gap(4.0)
        .radius(5.0)
        .center_y()
        .min_w(0.0)
        .shrink();
    if n.action.is_some() {
        r = r.hover_fill(t.raised);
    }
    r = r.wear(&look);
    r = r.children(crate::live::mark(t, &item.plugin, size - 2.0));
    if icons::lookup(&n.icon).is_some() {
        r = r.child(icons::glyph(&n.icon, size + 1.0, color).ink_face(&look, n.face));
    }
    let label = bounded(&n.text);
    if !label.is_empty() {
        r = r.child(
            text(label)
                .font(look.font(TextStyle::new(size, if n.active { 600.0 } else { 500.0 })))
                .color(if n.active { t.text } else { color })
                .ink_face(&look, if n.active { Face::Default } else { n.face })
                .max_w(CHIP_TEXT_W)
                .min_w(0.0)
                .truncate(),
        );
    }
    motion::quick(interactive(r, item, t))
}

/// Width of the fade at the end of a full group.
const GROUP_FADE: f32 = 10.0;

/// A clipped group of chips that gives way first when its bar runs short of room.
fn group(key: &str, max_w: f32, chips: Vec<El>) -> Option<El> {
    if chips.is_empty() {
        return None;
    }
    Some(
        row()
            .key(key.to_owned())
            .gap(2.0)
            .center_y()
            .min_w(0.0)
            .max_w(max_w)
            .shrink()
            // The fade starts after the last chip, so it only shows on chips that do not fit.
            .pr(GROUP_FADE)
            .clip_x()
            .clip_fade_x_edges(0.0, GROUP_FADE)
            .children(chips),
    )
}

/// Status line contributions of every plugin but `except`, the one replacing the line.
pub(crate) fn status_items(s: &UiState, t: &Theme, except: Option<&str>) -> Option<El> {
    let items = others(s.host.surface_items(), except);
    let selected = slot_items(&items, SurfaceItem::STATUS, MAX_STATUS);
    if selected.iter().any(|i| i.node.action.is_some()) {
        s.focus_zones.borrow_mut().push("surface-status".into());
    }
    let chips = selected
        .into_iter()
        .map(|i| chip(t, SurfaceItem::STATUS, i, 11.0, 18.0))
        .collect();
    group("surface-status", 420.0, chips)
}

/// Command strip contributions of every plugin but `except`, the one replacing the strip.
pub(crate) fn toolbar_items(
    s: &UiState,
    t: &Theme,
    compact: bool,
    except: Option<&str>,
) -> Option<El> {
    let h = if compact { 22.0 } else { 26.0 };
    let size = if compact { 11.0 } else { 12.0 };
    let items = others(s.host.surface_items(), except);
    let selected = slot_items(&items, SurfaceItem::TOOLBAR, MAX_TOOLBAR);
    if selected.iter().any(|i| i.node.action.is_some()) {
        s.focus_zones.borrow_mut().push("surface-toolbar".into());
    }
    let chips = selected
        .into_iter()
        .map(|i| chip(t, SurfaceItem::TOOLBAR, i, size, h))
        .collect();
    group("surface-toolbar", 360.0, chips)
}

/// Every item of `slot` in its group, for a picture of one module.
pub(crate) fn slot_group(s: &UiState, t: &Theme, slot: &str, size: f32, h: f32) -> Option<El> {
    let chips = slot_items(s.host.surface_items(), slot, MAX_STATUS)
        .into_iter()
        .map(|i| chip(t, slot, i, size, h))
        .collect();
    group(&format!("surface-{slot}"), 420.0, chips)
}

fn others(items: &[SurfaceItem], except: Option<&str>) -> Vec<SurfaceItem> {
    items
        .iter()
        .filter(|i| Some(i.plugin.as_str()) != except)
        .cloned()
        .collect()
}

/// Most items a plugin standing in for the status line or toolbar draws.
pub(crate) const MAX_REPLACEMENT: usize = 12;
/// Narrowest a replacement group shrinks to, so a crowded bar never clips it to nothing.
const REPLACEMENT_MIN_W: f32 = 48.0;

/// `plugin`'s `slot` items standing in for the built-in status line or toolbar, in a
/// bounded group that grows into the room the built-in sections leave. `None` when the
/// plugin has nothing drawable there, so the caller draws the built-in instead.
pub(crate) fn replacement_items(
    s: &UiState,
    t: &Theme,
    slot: &str,
    plugin: &str,
    size: f32,
    h: f32,
) -> Option<El> {
    let own: Vec<SurfaceItem> = if plugin == "inspector" {
        s.host.preview_chips(slot)
    } else {
        s.host
            .surface_items()
            .iter()
            .filter(|i| i.plugin == plugin)
            .cloned()
            .collect()
    };
    let selected = slot_items(&own, slot, MAX_REPLACEMENT);
    if selected.iter().any(|i| i.node.action.is_some()) {
        s.focus_zones
            .borrow_mut()
            .push(format!("replacement-{slot}"));
    }
    let chips: Vec<El> = selected
        .into_iter()
        .map(|i| chip(t, slot, i, size, h))
        .collect();
    if chips.is_empty() {
        return None;
    }
    Some(
        row()
            .key(format!("replacement-{slot}"))
            .gap(4.0)
            .center_y()
            .grow(1.0)
            .w(0.0)
            .min_w(REPLACEMENT_MIN_W)
            // The fade starts after the last chip, so it only shows on chips that do not fit.
            .pr(GROUP_FADE)
            .clip_x()
            .clip_fade_x_edges(0.0, GROUP_FADE)
            .children(chips),
    )
}

/// The host-owned button that puts the built-in `surface` (`status_line` or `toolbar`)
/// back. It sits outside the plugin's group, so the plugin cannot hide or restyle it.
pub(crate) fn restore_default(t: &Theme, surface: &str, h: f32, plugin: &str) -> El {
    let preview = plugin == "inspector";
    let action = zeile_protocol::Action::new(if preview {
        "inspector:workshop:back".to_owned()
    } else {
        format!("inspector:restore_tool:{surface}")
    });
    row()
        .key(format!("restore-{surface}"))
        .role("button")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .focus_ring(1.5, 0., t.accent)
        .h(h)
        .px(5.0)
        .radius(5.0)
        .center_y()
        .shrink_by(0.0)
        .hover_fill(t.raised)
        .label(if preview {
            "Stop sandbox preview".into()
        } else {
            format!("Restore the default {}", surface.replace('_', " "))
        })
        .help(if preview {
            "Sandbox · Stop preview"
        } else {
            "Restore the default"
        })
        .child(
            text(if preview { "Stop preview" } else { "Default" })
                .font(TextStyle::new(10.5, 600.0))
                .color(t.muted)
                .nowrap(),
        )
        .on_press(move |s: &mut UiState| {
            s.host.command(UiCommand::PluginAction {
                plugin: "inspector".into(),
                action: action.clone(),
            });
        })
}

/// Tab strip contributions, drawn on the active pane's strip only.
pub(crate) fn tab_items(s: &UiState, t: &Theme, pane: PaneId, compact: bool) -> Option<El> {
    if pane != s.host.workspace().active_pane_id() {
        return None;
    }
    let size = if compact { 10.5 } else { 11.0 };
    let items = others(
        s.host.surface_items(),
        s.host.chrome().tabs_replacement.as_deref(),
    );
    let selected = slot_items(&items, SurfaceItem::TAB, MAX_TAB);
    if selected.iter().any(|i| i.node.action.is_some()) {
        s.focus_zones
            .borrow_mut()
            .push(format!("surface-tab-{}", pane.0));
    }
    let chips = selected
        .into_iter()
        .map(|i| {
            chip(
                t,
                SurfaceItem::TAB,
                i,
                size,
                if compact { 18.0 } else { 20.0 },
            )
        })
        .collect();
    group(&format!("surface-tab-{}", pane.0), 280.0, chips)
}

/// Whether `pane` shows line contributions: it is the active pane, outside zen, on a text
/// buffer.
pub(crate) fn shows_line_items(s: &UiState, pane: PaneId) -> bool {
    let ws = s.host.workspace();
    pane == ws.active_pane_id()
        && !s.zen.get()
        && ws
            .pane(pane)
            .is_some_and(|p| matches!(ws.buffer(p.buffer_id), Some(BufferKind::Text(_))))
}

/// The first gutter contribution for source `line`.
pub(crate) fn gutter_item(s: &UiState, line: usize) -> Option<&SurfaceItem> {
    s.host
        .surface_items()
        .iter()
        .find(|i| i.slot == SurfaceItem::GUTTER && i.line == Some(line) && drawable(&i.node))
}

/// A gutter mark `w` × `h`: the node's icon, or the first letter of its text.
pub(crate) fn gutter_mark(t: &Theme, item: &SurfaceItem, w: f32, h: f32) -> El {
    let n = &item.node;
    let color = tone(t, n.face, t.accent);
    let size = (w - 1.0).clamp(6.0, 12.0);
    let inner = if icons::lookup(&n.icon).is_some() {
        icons::glyph(&n.icon, size, color)
    } else {
        let letter: String = n.text.trim().chars().take(1).collect();
        text(letter)
            .font(TextStyle::new(size, 700.0))
            .color(color)
            .nowrap()
    };
    let mut e = el()
        .key(item_key(SurfaceItem::GUTTER, item))
        .size(w, h)
        .shrink_by(0.0)
        .center()
        .radius(3.0)
        .child(inner)
        // Too narrow for the bolt: a live mark carries a corner dot instead.
        .children(crate::live::origin(&item.plugin).map(|_| {
            el().absolute(0.0, 1.0)
                .size(3.0, 3.0)
                .radius(1.5)
                .fill(t.agent)
        }));
    if n.action.is_some() {
        e = e.hover_fill(t.raised);
    }
    interactive(e, item, t)
}

/// Inline chips after source `line`.
pub(crate) fn inline_chips(s: &UiState, t: &Theme, line: usize) -> Vec<El> {
    let items = s.host.surface_items();
    let mut seen = HashSet::new();
    items
        .iter()
        .filter(|i| i.slot == SurfaceItem::INLINE && i.line == Some(line) && drawable(&i.node))
        .filter(|i| seen.insert((i.plugin.as_str(), i.node.id.as_str())))
        .take(MAX_INLINE)
        .map(|i| {
            let n = &i.node;
            let color = tone(t, n.face, t.muted);
            let mut r = row()
                .key(item_key(SurfaceItem::INLINE, i))
                .ml(10.0)
                .px(6.0)
                .h(17.0)
                .gap(4.0)
                .radius(5.0)
                .center_y()
                .min_w(0.0)
                .shrink()
                .fill(color.alpha(0.1));
            if n.action.is_some() {
                r = r.hover_fill(color.alpha(0.18));
            }
            r = r.children(crate::live::mark(t, &i.plugin, 9.0));
            if icons::lookup(&n.icon).is_some() {
                r = r.child(icons::glyph(&n.icon, 11.0, color));
            }
            let label = bounded(&n.text);
            if !label.is_empty() {
                r = r.child(
                    text(label)
                        .font(TextStyle::new(11.0, 500.0))
                        .color(color)
                        .max_w(INLINE_TEXT_W)
                        .min_w(0.0)
                        .truncate(),
                );
            }
            interactive(r, i, t)
        })
        .collect()
}

/// Opens the context menu at window point `p` over `pane`, when any plugin contributes to
/// it there.
pub(crate) fn open_menu(s: &mut UiState, pane: PaneId, p: PointerPress) {
    let any = !slot_items(s.host.surface_items(), SurfaceItem::CONTEXT, 1).is_empty();
    s.surface_menu = (any && shows_line_items(s, pane)).then_some(SurfaceMenu {
        pane,
        x: p.x,
        y: p.y,
    });
}

pub(crate) fn keyboard_menu(s: &mut UiState, tx: &mut Tx) -> bool {
    let pane = s.host.workspace().active_pane_id();
    if !shows_line_items(s, pane)
        || !slot_items(s.host.surface_items(), SurfaceItem::CONTEXT, MAX_CONTEXT)
            .iter()
            .any(|i| i.node.action.is_some())
    {
        return false;
    }
    s.surface_menu = Some(SurfaceMenu {
        pane,
        x: 42.,
        y: 100.,
    });
    tx.focus("surface-context-menu", true);
    true
}

/// Runs row `i` of the open context menu, as a press on it does.
pub(crate) fn pick_menu(s: &mut UiState, i: usize) {
    let items = slot_items(s.host.surface_items(), SurfaceItem::CONTEXT, MAX_CONTEXT);
    let row = items.get(i).filter(|item| item.node.action.is_some());
    if let Some(run) = row
        .map(|item| press(item))
        .filter(|_| s.surface_menu.is_some())
    {
        run(s);
    }
}

/// Whose action row `i` of the context menu runs, and which one.
pub(crate) fn menu_action(s: &UiState, i: usize) -> Option<(String, Action)> {
    let items = slot_items(s.host.surface_items(), SurfaceItem::CONTEXT, MAX_CONTEXT);
    let item = items.get(i)?;
    Some((item.plugin.clone(), item.node.action.clone()?))
}

/// What row `i` of the context menu really is: whose, and what its owner calls it. `None` for
/// a row that does nothing.
pub(crate) fn menu_name(s: &UiState, i: usize) -> Option<String> {
    let items = slot_items(s.host.surface_items(), SurfaceItem::CONTEXT, MAX_CONTEXT);
    let item = items.get(i).filter(|item| item.node.action.is_some())?;
    // Its end may be what matters. A name too long for the window cannot be agreed to.
    let plain = |text: &str| crate::live::plain(text, usize::MAX);
    Some(format!(
        "{}: {}",
        plain(&item.plugin),
        plain(&item.node.text)
    ))
}

/// Width and height of a menu with `rows` rows, as styled.
fn menu_size(t: &Theme, rows: usize) -> (f32, f32) {
    let (card, line) = (t.part(Part::ContextMenu), t.part(Part::ContextMenuRow));
    let or = |set: Option<u16>, built: f32| set.map_or(built, f32::from);
    let gaps = rows.saturating_sub(1) as f32 * or(card.gap, 0.0);
    let text = t.look(Part::ContextMenuRow, None).fit(0.0) + 2.0 * or(line.border_width, 0.0);
    let tall = or(line.height, MENU_ROW_H).max(text);
    // One row at a time grows under the pointer.
    let hover = t.part_in(Part::ContextMenuRow, PartState::Hover);
    let grown = (or(hover.height, tall) - tall).max(0.0);
    let lines = rows as f32 * tall + grown;
    (
        or(card.width, MENU_W),
        lines + gaps + or(card.pad_y, MENU_PAD) * 2.0,
    )
}

/// The top-left corner of a menu of `size` opened at `(x, y)`, kept inside the window.
fn menu_origin(x: f32, y: f32, size: (f32, f32), window: (f32, f32)) -> (f32, f32) {
    let ((mw, mh), (w, h)) = (size, window);
    let x = x.min(w - mw - 6.0).max(6.0);
    // Flip above the pointer when it would run off the bottom.
    let y = if y + mh + 6.0 > h { y - mh } else { y };
    (x, y.min(h - mh - 6.0).max(6.0))
}

/// The open context menu, over a transparent scrim that closes it.
pub(crate) fn context_menu(s: &UiState, t: &Theme, window: (f32, f32)) -> Option<El> {
    let menu = s.surface_menu?;
    if !shows_line_items(s, menu.pane) {
        return None;
    }
    let items = slot_items(s.host.surface_items(), SurfaceItem::CONTEXT, MAX_CONTEXT);
    if items.is_empty() {
        return None;
    }
    let size = menu_size(t, items.len());
    let (x, y) = menu_origin(menu.x, menu.y, size, window);
    let doc = drawn(s, "context_menu", || {
        page(0..items.len(), items.len(), usize::MAX, |i| {
            let n = &items[i].node;
            PopupItem {
                label: bounded(&n.text),
                detail: bounded(&n.detail),
                kind: if n.action.is_some() {
                    "command"
                } else {
                    "note"
                }
                .into(),
                ..PopupItem::default()
            }
        })
    });
    let mut card = col()
        .key("surface-context-menu")
        .w(MENU_W)
        .padding(MENU_PAD)
        .radius(8.0)
        .fill(t.float.alpha(0.96))
        .backdrop_blur(18.0)
        .border(1.0, t.hairline_strong)
        .shadow(12.0, 30.0, t.shadow)
        .on_background_press(|_: &mut UiState| {})
        .dress(t.part(Part::ContextMenu));
    s.menu_drawn.set(doc.is_some());
    let styled = t.styles.touches(Part::ContextMenu) || t.styles.touches(Part::ContextMenuRow);
    card = if doc.is_some() || styled {
        // How tall a plugin's rows and restyled ones are is known after layout only, so the
        // menu hangs from the pointer on the side with room and scrolls there. A plugin's one
        // leaves room for the real name of a row.
        let hangs = if doc.is_some() {
            drawn_side(menu, size.1, window)
        } else {
            side(menu, size.1, window, 0.0)
        };
        let (card, room) = match hangs {
            Side::Below(y) => (card.absolute(x, y), window.1 - y - 6.0),
            Side::Above(y) => (card.pin(Some(x), None, None, Some(window.1 - y)), y - 6.0),
        };
        match &doc {
            Some(doc) => {
                let room = room - 2.0 * MENU_PAD;
                card.child(document(s, t, "context_menu", 0, doc, room))
            }
            None => card.max_h(room).scroll(ScrollSpec::default()),
        }
    } else {
        card.absolute(x, y)
    };
    for item in items.into_iter().filter(|_| doc.is_none()) {
        let n = &item.node;
        let ink = Ink::row(t, Part::ContextMenu, Part::ContextMenuRow, false, 12.0);
        let color = tone(t, n.face, t.text);
        let enabled = n.action.is_some();
        let mut r = row()
            .key(item_key(SurfaceItem::CONTEXT, item))
            .w_full()
            .tall(MENU_ROW_H, &t.look(Part::ContextMenuRow, None))
            .shrink_by(0.0)
            .px(7.0)
            .gap(7.0)
            .radius(5.0)
            .center_y()
            .min_w(0.0);
        if enabled {
            r = r
                .hover_fill(t.raised)
                .row_look(t, Part::ContextMenuRow, false);
        } else {
            r = r
                .part_tag(Part::ContextMenuRow, None)
                .least(t.part(Part::ContextMenuRow));
        }
        // An entry that cannot run stays grey, whatever the style.
        let label = |e: El| {
            let font = TextStyle::new(12.0, 500.0);
            if enabled {
                ink.label(e, font, color)
            } else {
                e.font(font).color(t.dim)
            }
        };
        let icon = icons::glyph(&n.icon, 13.0, if enabled { color } else { t.dim });
        r = r.child(if enabled { ink.icon(icon, color) } else { icon });
        r = r.child(
            label(text(bounded(&n.text)))
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
        let detail = bounded(&n.detail);
        if !detail.is_empty() {
            r = r.child(
                ink.detail(t, detail, TextStyle::new(11.0, 450.0), t.dim, false)
                    .max_w(size.0 * 0.4)
                    .min_w(0.0)
                    .truncate(),
            );
        }
        r = r.children(crate::live::mark(t, &item.plugin, 10.0));
        card = card.child(interactive(r, item, t));
    }
    Some(
        el().key("surface-context-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .on_background_press(|s: &mut UiState| s.surface_menu = None)
            .on_secondary_press(|s: &mut UiState, _: PointerPress, _: &mut Tx| {
                s.surface_menu = None;
            })
            .child(arriving(
                motion::quick(card),
                t.part(Part::ContextMenu),
                motion::QUICK,
            )),
    )
}

/// Where a menu `tall` points high hangs that a plugin draws. The other side of the pointer
/// has room for the real name of a row.
fn drawn_side(menu: SurfaceMenu, tall: f32, window: (f32, f32)) -> Side {
    side(menu, tall, window, NAME_H + 10.0)
}

/// The side of the pointer with room for a menu `tall` points high, with `keep` points free on
/// the other one.
fn side(menu: SurfaceMenu, tall: f32, window: (f32, f32), keep: f32) -> Side {
    let (below, above) = (window.1 - menu.y - 6.0, menu.y - 6.0);
    if tall <= below || below >= above {
        Side::Below(menu.y.max(keep))
    } else {
        Side::Above(menu.y.min(window.1 - keep))
    }
}

/// The row of the open menu, drawn by a plugin, that the person clicked once, and where its
/// real name goes.
pub(crate) fn asked_entry(
    s: &UiState,
    t: &Theme,
    window: (f32, f32),
) -> Option<(usize, asked::Deed, f32, Side)> {
    let menu = s.surface_menu.filter(|_| s.menu_drawn.get())?;
    let rows = slot_items(s.host.surface_items(), SurfaceItem::CONTEXT, MAX_CONTEXT).len();
    let (index, deed) = (0..rows)
        .filter_map(|i| Some((i, asked::deed(s, asked::MENU, i)?)))
        .find(|(_, deed)| asked::is_asked(s, deed))?;
    let side = match drawn_side(menu, menu_size(t, rows).1, window) {
        Side::Below(y) => Side::Above(y - 4.0),
        Side::Above(y) => Side::Below(y + 4.0),
    };
    Some((index, deed, menu.x, side))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(slot: &str, id: &str, text: &str) -> SurfaceItem {
        SurfaceItem {
            plugin: "acme".into(),
            slot: slot.into(),
            node: UiNode::list_item(id, text, ""),
            line: None,
        }
    }

    #[test]
    fn slots_are_bounded_deduplicated_and_skip_blank_nodes() {
        let mut items: Vec<_> = (0..20)
            .map(|i| item(SurfaceItem::STATUS, &format!("n{i}"), "x"))
            .collect();
        items.push(item(SurfaceItem::STATUS, "n0", "dup"));
        items.insert(0, item(SurfaceItem::STATUS, "blank", "  "));
        items.push(item("nowhere", "other", "x"));
        let got = slot_items(&items, SurfaceItem::STATUS, MAX_STATUS);
        assert_eq!(got.len(), MAX_STATUS);
        assert_eq!(got[0].node.id, "n0");
        assert!(got.iter().all(|i| i.node.id != "blank"));
    }

    #[test]
    fn a_tooltip_says_what_the_item_is_for_and_whose_it_is() {
        let mut i = item(SurfaceItem::GUTTER, "mark.4", "Done?");
        assert_eq!(provenance(&i), "Plugin acme\nRight-click to inspect");
        i.node.action = Some(zeile_protocol::Action::new("done"));
        i.node.detail = "Marks this task as done".into();
        assert_eq!(
            provenance(&i),
            "Marks this task as done\nPlugin acme\nClick to run · right-click to inspect"
        );
        assert_eq!(accessible(&i), "Done? (acme)");
        i.node.text.clear();
        assert_eq!(accessible(&i), "Marks this task as done (acme)");
        i.node.detail = "y".repeat(500);
        let tip = provenance(&i);
        assert!(tip.lines().next().unwrap().chars().count() <= MAX_CHARS);
        assert_eq!(bounded("one\ntwo"), "one");
    }

    #[test]
    fn menu_stays_inside_the_window() {
        let win = (800.0, 600.0);
        let size = |rows| {
            menu_size(
                &Theme::from_palette(&crate::theme::ThemePalette::dark()),
                rows,
            )
        };
        assert_eq!(menu_origin(100.0, 100.0, size(3), win), (100.0, 100.0));
        let (x, y) = menu_origin(790.0, 590.0, size(3), win);
        assert!(x + MENU_W <= 800.0 && y + size(3).1 <= 600.0, "{x} {y}");
        let (x, y) = menu_origin(10.0, 10.0, size(40), (300.0, 200.0));
        assert!(x >= 6.0 && y >= 6.0, "{x} {y}");
    }
}
