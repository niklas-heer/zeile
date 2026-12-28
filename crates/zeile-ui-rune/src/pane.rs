//! Panes: the tab strip, the breadcrumb, the virtualized row surface with its caret layer,
//! indent guides and gutter, the overview ruler, and islands.

use std::borrow::Cow;

use rune::tok::TextStyle;
use rune::{Color, Drag, El, GrowthSpec, ScrollPos, ScrollSpec, Tx, col, el, row, text};
use zeile_core::{BufferKind, ByteOffset, LanguageId, LineIdx, Mode, PaneId, ProjectionKind};
use zeile_display::{COMPACT_BLANK_SCALE, IslandKind, RowKind, RowSpec, floor_char_boundary};
use zeile_protocol::{PanelLayout, Part, PartState};

use crate::compose::{CaretStyle, ComposedMap, ComposedText, compose_row};
use crate::graph::{GRAPH_PLUGIN, graph_pane};
use crate::host::{BufferTab, ChromeInfo, CodeEmbedPreview, UiCommand};
use crate::icons;
use crate::metrics::{
    CRUMB_H, CodeMetrics, FOLD_W, MARK_W, MAX_GUIDES, MD_FONT, MD_LINE_H, MD_PAD_X, MERMAID_MAX_W,
    MERMAID_MIN_W, PROSE_MAX_W, TEXT_GAP, tab_h,
};
use crate::motion;
use crate::panel::{render_canvas_with_inputs, render_document_with_inputs, render_source_block};
use crate::parts::PartTag as _;
use crate::pointer;
use crate::ruler::{follow_scroll, overview_ruler};
use crate::state::UiState;
use crate::theme::Theme;

/// Width reserved at the right of generated rows for the action chevron.
const CHEVRON_W: f32 = 26.0;

pub(crate) fn scroll_key(pane: PaneId) -> String {
    format!("pane-scroll-{}", pane.0)
}

pub(crate) fn row_key(pane: PaneId, row: usize) -> String {
    format!("p{}r{}", pane.0, row)
}

/// The row index named by `key`, when it is one of `pane`'s [`row_key`]s.
pub(crate) fn row_of_key(pane: PaneId, key: &str) -> Option<usize> {
    key.strip_prefix(&format!("p{}r", pane.0))?.parse().ok()
}

/// The key of a pane's virtual row list (the element whose scroll anchor names its top row).
pub(crate) fn rows_key(pane: PaneId) -> String {
    format!("rows-{}", pane.0)
}

/// The key of a pane's primary caret, the anchor of hover and completion popups.
pub(crate) fn caret_key(pane: PaneId) -> String {
    format!("caret-{}", pane.0)
}

/// A text element carrying a composed row.
pub(crate) fn styled_text(c: ComposedText, font: TextStyle, color: Color) -> El {
    let mut t = text(c.text).font(font).color(color).spans(c.spans);
    if !c.conceal.is_empty() {
        t = t.conceal(c.conceal);
    }
    for (s, e) in c.strikes {
        t = t.strike(s, e, None);
    }
    if !c.boxes.is_empty() {
        t = t.span_boxes(c.boxes);
    }
    t
}

fn segment(t: &Theme, key: String, label: &str, on: bool, compact: bool, cmd: UiCommand) -> El {
    motion::quick(
        el().key(key)
            .h(if compact { 18.0 } else { 20.0 })
            .px(if compact { 6.0 } else { 8.0 })
            .radius(if compact { 4.0 } else { 5.0 })
            .center()
            .fill(if on { t.bg } else { Color::TRANSPARENT })
            .border(
                1.0,
                if on {
                    t.hairline_strong
                } else {
                    Color::TRANSPARENT
                },
            )
            .hover_fill(if on { t.bg } else { t.raised })
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(
                text(label)
                    .font(TextStyle::new(
                        if compact { 10.5 } else { 11.0 },
                        if on { 600.0 } else { 500.0 },
                    ))
                    .color(if on { t.text } else { t.muted }),
            ),
    )
}

/// Code | Rich | Raw, only for Markdown and Org buffers.
fn projection_switch(
    t: &Theme,
    pane_id: PaneId,
    lang: LanguageId,
    now: ProjectionKind,
    compact: bool,
) -> Option<El> {
    let rich = match lang {
        LanguageId::Markdown => ProjectionKind::MarkdownRich,
        LanguageId::Org => ProjectionKind::OrgRich,
        _ => return None,
    };
    let rich_key = if lang == LanguageId::Org { "org" } else { "md" };
    let set = |p: ProjectionKind| UiCommand::SetProjection {
        pane: pane_id,
        projection: p,
    };
    Some(
        row()
            .key(format!("proj-switch-{}", pane_id.0))
            .gap(1.0)
            .padding(if compact { 1.0 } else { 2.0 })
            .radius(if compact { 5.0 } else { 7.0 })
            .fill(t.raised)
            .shrink_by(0.0)
            .child(segment(
                t,
                format!("proj-code-{}", pane_id.0),
                "Code",
                now == ProjectionKind::Code,
                compact,
                set(ProjectionKind::Code),
            ))
            .child(segment(
                t,
                format!("proj-{rich_key}-{}", pane_id.0),
                "Rich",
                now == rich,
                compact,
                set(rich),
            ))
            .child(segment(
                t,
                format!("proj-raw-{}", pane_id.0),
                "Raw",
                now == ProjectionKind::RawSource,
                compact,
                set(ProjectionKind::RawSource),
            )),
    )
}

/// One tab: file icon, name, dirty dot (a close × under the pointer), 2pt accent
/// underline when active. Middle click closes.
fn tab(
    s: &UiState,
    t: &Theme,
    pane_id: PaneId,
    tab: &BufferTab,
    focused: bool,
    compact: bool,
) -> El {
    let buffer = tab.buffer;
    let hovered = s.hover_tab == Some((pane_id, buffer));
    let icon_name = icons::file_icon(if tab.path.is_empty() {
        &tab.title
    } else {
        &tab.path
    });
    let name_color = match (tab.active, focused) {
        (true, true) => t.text,
        (true, false) => t.muted,
        _ => t.text_inactive,
    };
    let close_sz = if compact { 14.0 } else { 16.0 };
    let dot_sz = if compact { 6.0 } else { 7.0 };
    let close = el()
        .key(format!("tab-close-{}-{}", pane_id.0, buffer.0))
        .size(close_sz, close_sz)
        .radius(4.0)
        .center()
        .hover_fill(t.raised)
        .label("Close tab")
        .on_press(move |s: &mut UiState| s.host.command(UiCommand::CloseBuffer(buffer)));
    let trailing = if hovered {
        close.child(icons::glyph(
            "x",
            if compact { 10.0 } else { 11.0 },
            t.muted,
        ))
    } else if tab.dirty {
        close.child(
            el().key(format!("tab-dirty-{}-{}", pane_id.0, buffer.0))
                .size(dot_sz, dot_sz)
                .radius(dot_sz * 0.5)
                .fill(t.warning),
        )
    } else {
        el().size(close_sz, close_sz)
    };
    let mut e = row()
        .key(format!("tab-{}-{}", pane_id.0, buffer.0))
        .part_tag(Part::Tab, tab.active.then_some(PartState::Selected))
        .h(tab_h(compact))
        .pl(if compact { 8.0 } else { 11.0 })
        .pr(if compact { 4.0 } else { 6.0 })
        .gap(if compact { 5.0 } else { 6.0 })
        .center_y()
        .shrink_by(0.0)
        .fill(if tab.active { t.bg } else { Color::TRANSPARENT })
        .hover_fill(if tab.active { t.bg } else { t.raised })
        .border_sides([0.0, 1.0, 0.0, 0.0], t.hairline)
        .label(tab.title.clone())
        .on_hover_change(move |s: &mut UiState, on: bool, _tx: &mut Tx| {
            if on {
                s.hover_tab = Some((pane_id, buffer));
            } else if s.hover_tab == Some((pane_id, buffer)) {
                s.hover_tab = None;
            }
        })
        .on_press(move |s: &mut UiState| {
            s.host.command(UiCommand::SwitchBuffer {
                pane: pane_id,
                buffer,
            });
        })
        .on_middle_press(move |s: &mut UiState| s.host.command(UiCommand::CloseBuffer(buffer)))
        .child(icons::glyph(
            icon_name,
            if compact { 12.0 } else { 13.0 },
            if tab.active {
                icons::file_tone(t, icon_name)
            } else {
                t.dim
            },
        ))
        .child(
            text(tab.title.clone())
                .font(TextStyle::new(
                    if compact { 11.5 } else { 12.0 },
                    if tab.active { 600.0 } else { 480.0 },
                ))
                .color(name_color)
                .max_w(if compact { 180.0 } else { 220.0 })
                .truncate_middle()
                .help_when_truncated(tab.title.clone()),
        )
        .child(trailing);
    if tab.active {
        let underline = el()
            .key(format!("tab-underline-{}", pane_id.0))
            .pin(Some(0.0), None, Some(0.0), Some(0.0))
            .h(2.0)
            .fill(if focused { t.accent } else { t.hairline_strong });
        e = e.child(motion::caret(
            underline,
            &format!("tab-underline-{}", pane_id.0),
            true,
        ));
    }
    motion::quick(e)
}

/// Up to the last two directory segments of `path` beneath `project`.
fn breadcrumb_dirs<'a>(path: &'a str, project: &str) -> Vec<&'a str> {
    let comps: Vec<&str> = path.split(['/', '\\']).filter(|c| !c.is_empty()).collect();
    let dirs = &comps[..comps.len().saturating_sub(1)];
    let after_project = dirs
        .iter()
        .rposition(|d| *d == project)
        .map_or(dirs, |idx| &dirs[idx + 1..]);
    let start = after_project.len().saturating_sub(2);
    after_project[start..].to_vec()
}

/// Compact inline path and active-symbol trail folded into the right of the tab strip when
/// compact chrome collapses the dedicated breadcrumb row. Clicking opens the file picker.
fn compact_crumb(s: &UiState, t: &Theme, pane_id: PaneId, chrome: &ChromeInfo) -> Option<El> {
    let ws = s.host.workspace();
    let doc = ws
        .pane(pane_id)
        .and_then(|p| ws.buffer(p.buffer_id))
        .and_then(BufferKind::as_text_document)?;
    let focused = pane_id == ws.active_pane_id();
    let project = crate::view::project_label(&chrome.project).unwrap_or("zeile");
    let path = doc.path().map(|p| p.to_string_lossy().into_owned());
    let dirs = path
        .as_deref()
        .map(|p| breadcrumb_dirs(p, project))
        .unwrap_or_default();
    let dir_label = (!dirs.is_empty()).then(|| dirs.join("/"));
    let symbol =
        (focused && !chrome.active_symbol.is_empty()).then_some(chrome.active_symbol.as_str());
    let help = match (&path, symbol) {
        (Some(p), Some(sym)) => format!("{p} › {sym}"),
        (Some(p), None) => p.clone(),
        (None, Some(sym)) => sym.to_owned(),
        (None, None) => format!("Switch file ({project})"),
    };
    let mut r = row()
        .key(format!("compact-crumb-{}", pane_id.0))
        .h(18.0)
        .px(6.0)
        .gap(4.0)
        .radius(4.0)
        .max_w(260.0)
        .center_y()
        .hover_fill(t.raised)
        .clip_x()
        .clip_fade_x_edges(0.0, 12.0)
        .label("Switch file")
        .help(help)
        .on_press(move |s: &mut UiState| {
            s.host.command(UiCommand::FocusPane(pane_id));
            s.host.command(UiCommand::OpenFilePicker);
        });
    if let Some(dir) = &dir_label {
        r = r.child(
            text(dir.clone())
                .font(TextStyle::new(11.0, 450.0))
                .color(t.dim)
                .shrink_by(0.0)
                .nowrap(),
        );
    } else if symbol.is_none() {
        r = r.child(
            text(project.to_owned())
                .font(TextStyle::new(11.0, 450.0))
                .color(t.dim)
                .shrink_by(0.0)
                .nowrap(),
        );
    }
    if let Some(sym) = symbol {
        if dir_label.is_some() {
            r = r.child(icons::glyph("chevron-right", 9.0, t.dim));
        }
        r = r.child(icons::glyph("symbol", 10.0, t.dim)).child(
            text(sym.to_owned())
                .font(TextStyle::new(11.0, 550.0))
                .color(t.muted)
                .shrink_by(0.0)
                .nowrap(),
        );
    }
    Some(motion::quick(r))
}

/// The tab strip of a pane: its buffers on the left; compact inline context (in compact
/// mode) and the projection switch, or the plugin that generates the buffer, on the right.
fn tab_strip(s: &UiState, t: &Theme, pane_id: PaneId, chrome: &ChromeInfo) -> El {
    let ws = s.host.workspace();
    let Some(pane) = ws.pane(pane_id) else {
        return el();
    };
    let compact = chrome.compact_chrome;
    let focused = pane_id == ws.active_pane_id();
    let mut tabs = row()
        .key(format!("tabs-{}", pane_id.0))
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .clip_x()
        .clip_fade_x_edges(0.0, 18.0);
    if focused
        && let Some(plugin) = chrome.tabs_replacement.as_deref()
        && let Some(items) = crate::surface::replacement_items(s, t, "tab", plugin, 11.0, 20.0)
    {
        tabs = tabs
            .center_y()
            .child(items)
            .child(crate::surface::restore_default(t, "tabs", 20.0, plugin));
    } else {
        for b in s.host.tabs(pane_id) {
            tabs = tabs.child(tab(s, t, pane_id, &b, focused, compact));
        }
    }
    let mut right = row()
        .gap(if compact { 6.0 } else { 8.0 })
        .px(if compact { 6.0 } else { 8.0 })
        .center_y()
        .shrink_by(0.0);
    match ws.buffer(pane.buffer_id) {
        Some(BufferKind::Text(doc)) => {
            if compact && let Some(crumb) = compact_crumb(s, t, pane_id, chrome) {
                right = right.child(crumb);
            }
            if let Some(sw) =
                projection_switch(t, pane_id, doc.language(), pane.projection, compact)
            {
                right = right.child(sw);
            } else if pane.projection == ProjectionKind::RawSource
                || s.host
                    .decorations(pane.buffer_id)
                    .is_some_and(|d| d.plugin.is_some())
            {
                let raw = pane.projection == ProjectionKind::RawSource;
                right = right.child(segment(
                    t,
                    format!("proj-plugin-{}", pane_id.0),
                    if raw { "Show preview" } else { "Show source" },
                    false,
                    compact,
                    UiCommand::SetProjection {
                        pane: pane_id,
                        projection: if raw {
                            ProjectionKind::Code
                        } else {
                            ProjectionKind::RawSource
                        },
                    },
                ));
            }
        }
        Some(BufferKind::Generated(g)) => {
            right = right.child(
                row()
                    .gap(5.0)
                    .center_y()
                    .child(icons::glyph("sparkles", 12.0, t.dim))
                    .child(
                        text(format!("morrow · {}", g.plugin_id()))
                            .font(TextStyle::new(11.0, 500.0))
                            .color(t.dim),
                    ),
            );
        }
        Some(BufferKind::Panel(p)) => {
            right = right.child(
                text(format!("panel · {}", p.plugin_id))
                    .font(TextStyle::new(11.0, 500.0))
                    .color(t.dim),
            );
        }
        None => {}
    }
    row()
        .key(format!("pane-header-{}", pane_id.0))
        .w_full()
        .h(tab_h(compact))
        .shrink_by(0.0)
        .center_y()
        .fill(t.chrome)
        .border_sides(
            if chrome.layout.tabs.is_bottom() {
                [1.0, 0.0, 0.0, 0.0]
            } else {
                [0.0, 0.0, 1.0, 0.0]
            },
            t.hairline,
        )
        .on_press(move |s: &mut UiState| s.host.command(UiCommand::FocusPane(pane_id)))
        .child(tabs)
        .children(crate::surface::tab_items(s, t, pane_id, compact))
        .child(right)
}

/// `project › dir › file › symbol`.
fn breadcrumb(s: &UiState, t: &Theme, pane_id: PaneId) -> El {
    let ws = s.host.workspace();
    let chrome = s.host.chrome();
    let focused = pane_id == ws.active_pane_id();
    let mut parts: Vec<(String, Option<&'static str>)> = Vec::new();
    let project = crate::view::project_label(&chrome.project).unwrap_or("zeile");
    parts.push((project.to_owned(), None));
    let buffer = ws.pane(pane_id).and_then(|p| ws.buffer(p.buffer_id));
    let path = buffer
        .and_then(BufferKind::as_text_document)
        .and_then(|d| d.path())
        .map(|p| p.to_string_lossy().into_owned());
    if let Some(path) = &path {
        for d in breadcrumb_dirs(path, project) {
            parts.push((d.to_owned(), None));
        }
    }
    let title = buffer.map_or_else(|| "[closed]".to_owned(), BufferKind::title);
    let file_icon = icons::file_icon(path.as_deref().unwrap_or(&title));
    parts.push((title, Some(file_icon)));
    if focused && !chrome.active_symbol.is_empty() {
        parts.push((chrome.active_symbol.clone(), Some("symbol")));
    }
    let last = parts.len() - 1;
    let mut r = row()
        .key(format!("crumb-{}", pane_id.0))
        .w_full()
        .h(CRUMB_H)
        .shrink_by(0.0)
        .px(12.0)
        .gap(5.0)
        .center_y()
        .fill(t.bg)
        .clip_x()
        .clip_fade_x_edges(0.0, 18.0);
    if focused
        && let Some(plugin) = chrome.breadcrumb_replacement.as_deref()
        && let Some(items) =
            crate::surface::replacement_items(s, t, "breadcrumb", plugin, 11.0, 18.0)
    {
        return r.child(items).child(crate::surface::restore_default(
            t,
            "breadcrumb",
            18.0,
            plugin,
        ));
    }
    for (i, (label, icon_name)) in parts.into_iter().enumerate() {
        if i > 0 {
            r = r.child(icons::glyph("chevron-right", 10.0, t.dim));
        }
        if let Some(name) = icon_name {
            r = r.child(icons::glyph(name, 11.0, t.dim));
        }
        r = r.child(
            text(label)
                .font(TextStyle::new(11.5, if i == last { 550.0 } else { 450.0 }))
                .color(if i == last { t.muted } else { t.dim })
                .shrink_by(0.0)
                .nowrap(),
        );
    }
    r
}

/// One pane: tab strip, breadcrumb, then its body (rows, a panel, or the graph) beside the
/// overview ruler. Flush on the canvas: no card, no border, no focus ring.
pub(crate) fn render_pane(s: &UiState, t: &Theme, pane_id: PaneId) -> El {
    let ws = s.host.workspace();
    let Some(pane) = ws.pane(pane_id) else {
        return el();
    };
    let focused = pane_id == ws.active_pane_id();
    let has_actions = s
        .host
        .panel_document(pane.buffer_id)
        .is_some_and(|doc| doc.nodes.iter().any(|n| n.action.is_some()));
    let has_blocks = focused
        && s.host
            .decorations(pane.buffer_id)
            .and_then(|d| d.plugin.as_ref())
            .is_some_and(|p| {
                p.blocks.iter().any(|block| {
                    let IslandKind::PluginBlock { plugin, id, .. } = block else {
                        return false;
                    };
                    s.host
                        .source_panel(pane.buffer_id, plugin, id)
                        .is_some_and(|doc| doc.nodes.iter().any(|n| n.action.is_some()))
                })
            });
    if has_actions
        || has_blocks
        || (focused
            && s.host
                .surface_items()
                .iter()
                .any(|i| i.node.action.is_some() && i.line.is_some()))
    {
        s.focus_zones.borrow_mut().push(scroll_key(pane_id));
    }
    let mut graph = false;
    let mut text_body = false;
    let body = match ws.buffer(pane.buffer_id) {
        Some(BufferKind::Panel(p))
            if p.plugin_id == GRAPH_PLUGIN
                && s.host
                    .panel_document(pane.buffer_id)
                    .is_some_and(zeile_protocol::UiDocument::has_graph) =>
        {
            let doc = s
                .host
                .panel_document(pane.buffer_id)
                .cloned()
                .unwrap_or_default();
            graph = true;
            col()
                .key(body_key(pane_id))
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .fill(t.bg)
                .child(graph_pane(
                    s,
                    t,
                    &doc,
                    s.pane_body(pane_id),
                    focused,
                    move |s: &mut UiState| s.host.command(UiCommand::FocusPane(pane_id)),
                ))
        }
        Some(BufferKind::Panel(p))
            if s.host
                .panel_document(pane.buffer_id)
                .is_some_and(|d| d.panel_layout() == PanelLayout::Canvas) =>
        {
            let plugin = p.plugin_id.clone();
            let doc = s
                .host
                .panel_document(pane.buffer_id)
                .cloned()
                .unwrap_or_default();
            col()
                .key(scroll_key(pane_id))
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .children(crate::live::byline(s, t, &plugin).map(|b| b.px(18.0).mt(8.0)))
                .child(render_canvas_with_inputs(t, &plugin, &doc, &s.panel_inputs))
        }
        Some(BufferKind::Panel(p)) => {
            let doc = s.host.panel_document(pane.buffer_id);
            let plugin = p.plugin_id.clone();
            let inner = doc.map_or_else(
                || {
                    text("No panel view yet")
                        .font(TextStyle::new(12.0, 400.0))
                        .color(t.muted)
                },
                |d| {
                    let panel = render_document_with_inputs(t, &plugin, d, &s.panel_inputs);
                    crate::live::attributed(s, t, &plugin, panel)
                },
            );
            col()
                .key(scroll_key(pane_id))
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .padding(14.0)
                .fill(t.bg)
                .scroll(ScrollSpec::default())
                .child(inner)
        }
        Some(_) => {
            text_body = true;
            row_surface(s, t, pane_id)
        }
        None => el().grow(1.0),
    };
    if s.zen.get() {
        // Zen: no tabs, ruler, or chrome; just the text on the canvas.
        return col()
            .key(format!("pane-{}", pane_id.0))
            .w_full()
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .fill(t.bg)
            .child(body);
    }
    let pane_el = col()
        .key(format!("pane-{}", pane_id.0))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg)
        .on_press(move |s: &mut UiState| s.host.command(UiCommand::FocusPane(pane_id)));
    // The graph draws its own richer header; a second generic one would repeat it.
    if graph {
        return pane_el.child(body);
    }
    let chrome = s.host.chrome();
    // The layout places the tab strip above the text, below it, or nowhere; the breadcrumb
    // stays directly above the text either way.
    let tabs = chrome.layout.tabs;
    let mut pane_el = pane_el;
    if tabs.is_top() {
        pane_el = pane_el.child(tab_strip(s, t, pane_id, &chrome));
    }
    if chrome.layout.breadcrumb && !chrome.minimal_mode && !chrome.compact_chrome {
        pane_el = pane_el.child(breadcrumb(s, t, pane_id));
    }
    let content = if text_body {
        let h = s.pane_height(pane_id).unwrap_or(400.0);
        row()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(body.h_full())
            .child(overview_ruler(s, t, pane_id, h))
    } else {
        row().w_full().grow(1.0).min_h(0.0).child(body.h_full())
    };
    let pane_el = pane_el.child(content);
    if tabs.is_bottom() {
        pane_el.child(tab_strip(s, t, pane_id, &chrome))
    } else {
        pane_el
    }
}

fn row_surface(s: &UiState, t: &Theme, pane_id: PaneId) -> El {
    s.follow_caret_x(pane_id);
    let meta = s.pane_meta(pane_id);
    let line_h = s.metrics().line_h;
    let estimate = if meta.fixed_height { line_h } else { MD_LINE_H };
    let mut list = col()
        .key(rows_key(pane_id))
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            meta.row_count,
            estimate,
            move |_: &UiState, i| Cow::Owned(row_key(pane_id, i)),
            move |s: &UiState, i| render_row(s, pane_id, i),
        )
        .virtual_rows_version(pane_id.0);
    list = if meta.fixed_height {
        list.virtual_row_heights(move |_: &UiState, _| line_h)
            .virtual_row_heights_version((meta.row_count, line_h.to_bits()))
    } else {
        list.virtual_row_estimates(move |s: &UiState, i| s.row_estimate(pane_id, i))
            .virtual_row_estimates_version(s.host.version())
    };
    let thumb = s.ruler_thumb(pane_id);
    // Each offset change wakes `sync_pane_scroll`, which hands the top row's source line back
    // to the host (by offset for uniform rows, by the list's laid-out anchor for rich rows), so
    // the pane's saved scroll follows what is really on screen.
    let probe = s.scroll_probe(pane_id);
    let viewport = col()
        .key(scroll_key(pane_id))
        .w_full()
        .fill(t.bg)
        .scroll(ScrollSpec::default())
        .on_scroll_offset(move |at: ScrollPos| {
            follow_scroll(&thumb, &at, at.viewport[1]);
            probe.set(Some(at.offset[1]));
        });
    // Uniform rows get a viewport exactly a whole number of rows tall, so every reveal (and
    // the end of the buffer) rests on a row top and the first visible line is never sliced
    // under the pane header. The leftover sliver below is plain canvas.
    let viewport = match s.pane_height(pane_id).filter(|_| meta.fixed_height) {
        Some(h) => viewport.h(row_aligned_height(h, line_h)),
        None => viewport.grow(1.0).min_h(0.0),
    };
    let mut body = col()
        .key(body_key(pane_id))
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.bg);
    if s.reader.on() {
        // The reader's field is as tall as its text.
        body = body.clip_rounded(0.0);
        if pane_id == s.host.workspace().active_pane_id() {
            body = body.drawn_rect_into(&s.body_at);
        }
    }
    body.on_secondary_press(move |s: &mut UiState, p: rune::PointerPress, _: &mut Tx| {
        crate::surface::open_menu(s, pane_id, p);
    })
    .on_drag(move |s: &mut UiState, d: &mut Drag, tx: &mut Tx| pointer::drag(s, pane_id, d, tx))
    .child(viewport.child(list))
    .children(crate::reader::document(s, pane_id))
}

/// The key of a pane's body, measured for its height.
pub(crate) fn body_key(pane: PaneId) -> String {
    format!("pane-body-{}", pane.0)
}

/// The tallest height of whole `line_h` rows that fits in `available` points (at least one
/// row).
pub(crate) fn row_aligned_height(available: f32, line_h: f32) -> f32 {
    let line_h = line_h.max(1.0);
    ((available / line_h).floor() * line_h).max(line_h)
}

/// The authored offset of row offset `row_offset`, normalized across concealed markers the
/// way the display maps them, as an absolute buffer offset.
pub(crate) fn source_offset(spec: &RowSpec, row_offset: usize) -> ByteOffset {
    let map = spec.display_map();
    let local = map.display_to_source(map.source_to_display(row_offset.min(spec.text.len())));
    let local = floor_char_boundary(&spec.text, local.min(spec.text.len()));
    ByteOffset(spec.source_byte_start + local)
}

/// The metrics fallback when Rune cannot hit-test the text: `x` is the pointer's distance
/// from the text's left edge, `advance` the approximate width of one column.
pub(crate) fn metrics_offset(spec: &RowSpec, x: f32, advance: f32) -> ByteOffset {
    if spec.is_island() || !x.is_finite() {
        return ByteOffset(spec.source_byte_start);
    }
    let col = (x / advance).round().max(0.0) as usize;
    let visible = spec.visible_text();
    let display_byte = visible
        .char_indices()
        .nth(col)
        .map_or(visible.len(), |(b, _)| b);
    let source = spec.display_map().display_to_source(display_byte);
    ByteOffset(spec.source_byte_start + source.min(spec.text.len()))
}

/// Where a row's text starts and how wide a column is, for the metrics fallback.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TextOrigin {
    /// Row-local x of the first column (after horizontal scroll).
    pub(crate) x: f32,
    pub(crate) advance: f32,
}

/// Leaves `text` out of what a screen reader hears: it reads the whole text elsewhere
/// ([`crate::reader`]).
fn unread(s: &UiState, text: El) -> El {
    if s.reader.on() {
        text.a11y_hidden()
    } else {
        text
    }
}

/// What a row on screen drew, to turn a place in its text back into a buffer offset.
pub(crate) struct HitRow {
    pub(crate) spec: RowSpec,
    pub(crate) map: ComposedMap,
    pub(crate) origin: TextOrigin,
}

/// Visible columns before the primary caret of `spec`, when the row has it.
fn caret_column(spec: &RowSpec) -> Option<usize> {
    let caret = spec.carets.iter().find(|c| c.is_primary)?;
    let display = spec
        .display_map()
        .source_to_display(caret.byte_offset.min(spec.text.len()));
    let visible = spec.visible_text();
    let display = floor_char_boundary(&visible, display.min(visible.len()));
    Some(visible[..display].chars().count())
}

/// A zero-ink marker at the caret that owns the input method, so candidate windows open at
/// the caret rather than at the start of the row.
fn ime_marker(s: &UiState, x: f32, y: f32, h: f32) -> El {
    el().absolute(x.max(0.0), y)
        .size(2.0, h)
        .ime_cursor()
        .drawn_rect_into(&s.caret_at)
}

fn render_row(s: &UiState, pane_id: PaneId, row_idx: usize) -> El {
    let t = s.theme();
    let line_h = s.metrics().line_h;
    let Some(spec) = s.row_spec(pane_id, row_idx) else {
        return el().w_full().h(line_h);
    };
    s.note_visible(pane_id, spec.source_line);
    let ws = s.host.workspace();
    let focused = pane_id == ws.active_pane_id();
    let Some(pane) = ws.pane(pane_id) else {
        return el().w_full().h(line_h);
    };
    let fixed = !pane.projection.is_rich()
        || matches!(ws.buffer(pane.buffer_id), Some(BufferKind::Generated(_)));
    match &spec.kind {
        RowKind::Island(kind) => render_island(s, &t, pane_id, &spec, kind, fixed),
        RowKind::GeneratedLine { depth } => {
            let chevron = match ws.buffer(pane.buffer_id) {
                Some(BufferKind::Generated(g)) => g
                    .line(LineIdx(spec.source_line))
                    .is_some_and(|l| l.action.is_some() && !(l.section == "diff" && l.depth > 0)),
                _ => false,
            };
            generated_row(s, &t, pane_id, spec.clone(), *depth, focused, chevron)
        }
        _ if fixed => code_row(s, &t, pane_id, spec.clone(), focused),
        _ => markdown_row(s, &t, pane_id, spec.clone(), focused),
    }
}

/// The key of a row's text element (for hit testing).
pub(crate) fn text_key(pane: PaneId, row: usize) -> String {
    format!("row-txt-{}-{}", pane.0, row)
}

/// A clip box for monospace text scrolled `sx` points to the left. Long lines fade out at
/// the right edge, and at the left once scrolled. `under` paints beneath the text (indent
/// guides and a block caret) and `over` on top (a bar caret, which a selection would cover),
/// both already shifted by `sx`.
fn hscrolled(body: El, sx: f32, under: Vec<El>, over: Option<El>) -> El {
    row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .center_y()
        .clip_x()
        .clip_fade_x_edges(if sx > 0.0 { 14.0 } else { 0.0 }, 22.0)
        .children(under)
        .child(body.ml(-sx))
        .children(over)
}

/// The caret's shape on a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaretShape {
    Block,
    Bar,
    Underline,
}

/// The caret layer: an amber block, bar, or underline, glowing softly, that glides between
/// cells when `glide` is on. The glyph inside a block caret takes `on_caret` from the composer.
fn caret_layer(
    t: &Theme,
    m: CodeMetrics,
    pane: PaneId,
    x: f32,
    shape: CaretShape,
    focused: bool,
    glide: bool,
) -> El {
    let color = if focused { t.caret } else { t.caret.alpha(0.4) };
    let (w, h, y) = caret_rect(m, shape);
    let key = caret_key(pane);
    let mut e = el()
        .key(key.clone())
        .part_tag(Part::Caret, caret_state(shape, focused))
        .absolute(x, y)
        .size(w, h)
        .radius(if shape == CaretShape::Block { 2.5 } else { 1.0 })
        .fill(color);
    if focused {
        e = e.shadow(0.0, 10.0, t.caret.alpha(if t.dark { 0.45 } else { 0.3 }));
    }
    motion::caret(e, &key, glide)
}

/// The state a caret of this shape is drawn in, for the style inspector.
const fn caret_state(shape: CaretShape, focused: bool) -> Option<PartState> {
    match shape {
        _ if !focused => Some(PartState::Inactive),
        CaretShape::Bar => Some(PartState::Insert),
        _ => Some(PartState::Normal),
    }
}

/// Width, height, and top of the caret in a code row: a block one column wide, a 2pt bar,
/// or a 2pt underline, inset 2pt from the row edges at every font size.
fn caret_rect(m: CodeMetrics, shape: CaretShape) -> (f32, f32, f32) {
    let h = (m.line_h - 4.0).max(2.0);
    match shape {
        CaretShape::Block => (m.char_w.ceil(), h, 2.0),
        CaretShape::Bar => (2.0, h, 2.0),
        CaretShape::Underline => (m.char_w.ceil(), 2.0, (m.line_h - 4.0).max(0.0)),
    }
}

/// 1pt indent guides at each indent stop; the caret's block draws in `guide_active`.
fn indent_guides(
    t: &Theme,
    m: CodeMetrics,
    spec: &RowSpec,
    indent_width: usize,
    sx: f32,
) -> Vec<El> {
    let levels = spec.indent_levels.min(MAX_GUIDES);
    let step = indent_width.max(1) as f32 * m.char_w;
    (0..levels)
        .map(|l| {
            let active = spec.active_indent_level == Some(l);
            el().absolute((f32::from(l) * step - sx).round() + 0.5, 0.0)
                .part_tag(Part::IndentGuide, active.then_some(PartState::Selected))
                .w(1.0)
                .h(m.line_h)
                .fill(if active { t.guide_active } else { t.guide })
        })
        .collect()
}

/// The gutter number: absolute on the caret line, distance from it elsewhere when relative
/// numbers are on.
fn line_number(spec: &RowSpec, relative: bool, caret_line: usize) -> String {
    if relative && !spec.is_active {
        spec.source_line.abs_diff(caret_line).to_string()
    } else {
        (spec.source_line + 1).to_string()
    }
}

fn code_row(s: &UiState, t: &Theme, pane_id: PaneId, spec: RowSpec, focused: bool) -> El {
    let ws = s.host.workspace();
    let prefs = s.host.view_prefs();
    let m = s.metrics();
    let meta = s.pane_meta(pane_id);
    let caret = spec.carets.iter().find(|c| c.is_primary).copied();
    let diag = spec.diagnostics.first().cloned();
    let composed = compose_row(
        &spec,
        t,
        m.font,
        CaretStyle {
            focused,
            proportional: false,
            layer: true,
            badges: false,
        },
    );
    let map = composed.map.clone();
    let key = text_key(pane_id, spec.row_idx);
    let sx = s.hscroll(pane_id);
    let base = if focused { t.text } else { t.text_inactive };
    let text_len = composed.text.len();
    let body = crate::metrics::apply_code_ligatures(
        styled_text(composed, TextStyle::new(m.font, 400.0).mono(), base),
        text_len,
        m.ligatures,
    )
    .key(key.clone())
    .nowrap()
    .shrink_by(0.0);
    let body = unread(s, body);
    // A line the followed agent just edited: a violet wash and a glowing left edge.
    let agent_edit = s.host.agent_follow().is_some_and(|b| {
        ws.pane(pane_id)
            .is_some_and(|p| b.highlights(p.buffer_id, spec.source_line))
    });
    let bg = if agent_edit {
        t.agent.alpha(if t.dark { 0.13 } else { 0.1 })
    } else if spec.is_active && focused {
        t.accent_soft
    } else {
        t.bg
    };
    let text_x = s.code_text_x();
    let mut under = Vec::new();
    if prefs.indent_guides && !s.zen.get() {
        under.extend(indent_guides(t, m, &spec, meta.indent_width, sx));
    }
    let mut over = None;
    let caret_col = caret.and_then(|_| caret_column(&spec));
    if let (Some(c), Some(col)) = (caret, caret_col) {
        let shape = if c.is_insert {
            CaretShape::Bar
        } else if focused && ws.mode() == Mode::Normal && ws.keymap().is_pending() {
            CaretShape::Underline
        } else {
            CaretShape::Block
        };
        let layer = caret_layer(
            t,
            m,
            pane_id,
            col as f32 * m.char_w - sx,
            shape,
            focused,
            prefs.caret_glide,
        );
        if shape == CaretShape::Bar {
            over = Some(layer);
        } else {
            under.push(layer);
        }
    }
    let mut r = row().w_full().h(m.line_h).center_y().fill(bg).clip_x();
    r = r.part_tag(spec.is_active.then_some(Part::CurrentLine), None);
    // Plugin gutter marks and inline chips show on the active source pane only.
    let plugin_lines = crate::surface::shows_line_items(s, pane_id);
    if s.zen.get() {
        r = r.child(el().w(text_x).shrink_by(0.0));
    } else {
        r = r.child(gutter(
            s,
            t,
            m,
            pane_id,
            &spec,
            focused,
            agent_edit,
            prefs.relative_numbers,
            meta.caret_line,
            plugin_lines,
        ));
    }
    r = r.child(hscrolled(body, sx, under, over));
    if let Some(d) = diag {
        let tone = t.severity_color(d.severity);
        r = r.child(
            row()
                .ml(18.0)
                .mr(8.0)
                .px(7.0)
                .h(17.0)
                .gap(5.0)
                .radius(5.0)
                .center_y()
                .shrink_by(0.0)
                .fill(tone.alpha(0.12))
                .child(el().size(5.0, 5.0).radius(2.5).fill(tone))
                .child(
                    text(d.message)
                        .font(TextStyle::new(11.0, 500.0))
                        .color(tone)
                        .max_w(420.0)
                        .truncate(),
                ),
        );
    }
    if plugin_lines {
        r = r.children(crate::surface::inline_chips(s, t, spec.source_line));
    }
    if focused && let Some(col) = caret_col {
        let x = text_x + col as f32 * m.char_w - sx;
        r = r.child(ime_marker(s, x, 3.0, (m.line_h - 6.0).max(2.0)));
    }
    let origin = TextOrigin {
        x: text_x - sx,
        advance: m.char_w,
    };
    s.note_hit_row(pane_id, HitRow { spec, map, origin });
    r
}

/// The gutter: a 3pt rounded git hunk bar, the line number, then the fold chevron or a
/// diagnostic dot.
#[allow(clippy::too_many_arguments)]
fn gutter(
    s: &UiState,
    t: &Theme,
    m: CodeMetrics,
    pane_id: PaneId,
    spec: &RowSpec,
    focused: bool,
    agent_edit: bool,
    relative: bool,
    caret_line: usize,
    plugin_lines: bool,
) -> El {
    let line_h = m.line_h;
    let mark = if agent_edit {
        el().w(3.0)
            .h(line_h)
            .radius(1.5)
            .fill(t.agent)
            .shadow(0.0, 10.0, t.agent.alpha(0.75))
    } else {
        el().w(3.0)
            .h((line_h - 6.0).max(2.0))
            .radius(1.5)
            .fill(t.gutter_color(spec.gutter).unwrap_or(Color::TRANSPARENT))
    };
    let number = text(line_number(spec, relative, caret_line))
        .font(TextStyle::new(m.font, if spec.is_active { 600.0 } else { 400.0 }).mono())
        .font_features([(*b"tnum", 1)])
        .color(match (spec.is_active, focused) {
            (true, true) => t.accent,
            (true, false) => t.muted,
            _ => t.dim,
        });
    let folded = s
        .host
        .workspace()
        .pane(pane_id)
        .is_some_and(|p| p.folds.iter().any(|&(start, _)| start == spec.source_line));
    let line = spec.source_line;
    let fold_col: El = if folded {
        el().key(format!("fold-chevron-{}-{}", pane_id.0, line))
            .size(FOLD_W, line_h)
            .center()
            .label("Unfold")
            .on_press(move |s: &mut UiState| {
                s.host.command(UiCommand::ToggleFold {
                    pane: pane_id,
                    start_line: line,
                });
            })
            .child(icons::glyph("chevron-right", 10.0, t.muted))
    } else if let Some(item) = plugin_lines
        .then(|| crate::surface::gutter_item(s, line))
        .flatten()
    {
        crate::surface::gutter_mark(t, item, FOLD_W, line_h)
    } else if let Some(d) = spec.diagnostics.first() {
        el().size(FOLD_W, line_h).center().child(
            el().size(6.0, 6.0)
                .radius(3.0)
                .fill(t.severity_color(d.severity)),
        )
    } else {
        el().size(FOLD_W, line_h)
    };
    row()
        .part_tag(Part::Gutter, spec.is_active.then_some(PartState::Selected))
        .h(line_h)
        .shrink_by(0.0)
        .center_y()
        .child(el().w(4.0))
        .child(mark)
        .child(el().w(MARK_W - 7.0))
        .child(row().w(m.gutter_w()).justify_end().child(unread(s, number)))
        .child(el().w(TEXT_GAP - FOLD_W))
        .child(fold_col)
}

fn generated_row(
    s: &UiState,
    t: &Theme,
    pane_id: PaneId,
    spec: RowSpec,
    depth: u16,
    focused: bool,
    chevron: bool,
) -> El {
    let caret_row = spec.carets.iter().any(|c| c.is_primary);
    let heading = depth == 0 && !spec.runs.is_empty() && spec.runs[0].start == 0;
    let m = s.metrics();
    let composed = compose_row(
        &spec,
        t,
        m.font,
        CaretStyle {
            focused,
            proportional: false,
            ..CaretStyle::default()
        },
    );
    let map = composed.map.clone();
    let key = text_key(pane_id, spec.row_idx);
    let sx = s.hscroll(pane_id);
    let weight = if heading { 650.0 } else { 400.0 };
    let text_len = composed.text.len();
    let body = crate::metrics::apply_code_ligatures(
        styled_text(composed, TextStyle::new(m.font, weight).mono(), t.text),
        text_len,
        m.ligatures,
    )
    .key(key.clone())
    .nowrap()
    .shrink_by(0.0);
    let body = unread(s, body);
    let indent = 14.0 + f32::from(depth) * 16.0;
    let bg = if spec.is_active && focused {
        t.accent_soft
    } else {
        t.bg
    };
    // The chevron column is always reserved, so text never runs under it.
    let chevron_el = row()
        .w(CHEVRON_W)
        .shrink_by(0.0)
        .h_full()
        .center_y()
        .justify_center()
        .children(chevron.then(|| {
            text("›")
                .font(TextStyle::new(13.0, 600.0))
                .color(if spec.is_active { t.accent } else { t.dim })
        }));
    let mut r = row()
        .w_full()
        .h(m.line_h)
        .center_y()
        .fill(bg)
        .clip_x()
        .child(el().w(indent).shrink_by(0.0))
        .child(hscrolled(body, sx, Vec::new(), None))
        .child(chevron_el);
    if caret_row
        && focused
        && let Some(col) = caret_column(&spec)
    {
        r = r.child(ime_marker(
            s,
            indent + col as f32 * m.char_w - sx,
            3.0,
            (m.line_h - 6.0).max(2.0),
        ));
    }
    let origin = TextOrigin {
        x: indent - sx,
        advance: m.char_w,
    };
    s.note_hit_row(pane_id, HitRow { spec, map, origin });
    r
}

fn markdown_row(s: &UiState, t: &Theme, pane_id: PaneId, spec: RowSpec, focused: bool) -> El {
    let m = s.metrics();
    // A run of blank lines collapses to a sliver; it still takes clicks for its line.
    if spec.compact_blank {
        return el()
            .w_full()
            .h(MD_LINE_H * COMPACT_BLANK_SCALE)
            .clip_x()
            .child(text("").key(text_key(pane_id, spec.row_idx)));
    }
    let caret_row = spec.carets.iter().any(|c| c.is_primary);
    let (size, weight, mono, pt, pb) = match &spec.kind {
        RowKind::MarkdownHeading(level) => {
            let (pt, pb) = match level {
                1 => (18.0, 8.0),
                2 => (14.0, 6.0),
                _ => (10.0, 4.0),
            };
            (MD_FONT * spec.font_scale, 700.0, false, pt, pb)
        }
        RowKind::MarkdownCodeFence | RowKind::MarkdownCodeLine => (m.font, 400.0, true, 2.0, 2.0),
        RowKind::MarkdownTableRow => (m.font, 400.0, true, 3.0, 3.0),
        _ => (MD_FONT, 400.0, false, 4.0, 4.0),
    };
    let composed = compose_row(
        &spec,
        t,
        size,
        CaretStyle {
            focused,
            proportional: !mono,
            layer: false,
            badges: !mono,
        },
    );
    let map = composed.map.clone();
    let key = text_key(pane_id, spec.row_idx);
    let font = if mono {
        TextStyle::new(size, weight).mono()
    } else {
        TextStyle::new(size, weight).lh(size * 1.55)
    };
    let base_color = match &spec.kind {
        RowKind::MarkdownHeading(_) => t.heading,
        RowKind::MarkdownQuote { .. } => t.muted,
        _ => t.text,
    };
    let text_len = composed.text.len();
    let mut body = styled_text(composed, font, base_color)
        .key(key.clone())
        .wrap()
        .grow(1.0)
        .min_w(0.0);
    if mono {
        body = crate::metrics::apply_code_ligatures(body, text_len, m.ligatures);
    }
    if spec.hanging_indent_px > 0.0 {
        body = body.hanging_indent(spec.hanging_indent_px);
    }
    let body = unread(s, body);
    let mut content = row().w_full().gap(10.0).items_start();
    let mut lead = 0.0;
    match &spec.kind {
        RowKind::MarkdownQuote { depth } => {
            for _ in 0..(*depth).max(1) {
                content = content.child(
                    el().w(3.0)
                        .h(size * 1.5)
                        .radius(1.5)
                        .fill(t.hairline_strong),
                );
                lead += 13.0;
            }
        }
        RowKind::MarkdownTask { checked } if !spec.conceal.is_empty() => {
            let checked = *checked;
            let mut b = el()
                .mt(4.0)
                .size(15.0, 15.0)
                .radius(4.0)
                .center()
                .border(1.5, if checked { t.success } else { t.muted })
                .fill(if checked {
                    t.success
                } else {
                    Color::TRANSPARENT
                });
            if checked {
                b = b.child(
                    text("✓")
                        .font(TextStyle::new(11.0, 800.0))
                        .color(t.on_success),
                );
            }
            content = content.child(b);
            lead += 25.0;
        }
        _ => {}
    }
    content = content.child(body);
    let plugin_lines = crate::surface::shows_line_items(s, pane_id);
    if plugin_lines {
        content = content.children(crate::surface::inline_chips(s, t, spec.source_line));
    }
    let code_like = matches!(
        spec.kind,
        RowKind::MarkdownCodeFence | RowKind::MarkdownCodeLine
    );
    // Prose reads best near 72 characters; code and tables may use the full width.
    if !mono {
        content = content.max_w(PROSE_MAX_W + lead);
    }
    let bg = if spec.is_active && focused {
        t.accent_soft
    } else if code_like {
        t.raised
    } else {
        t.bg
    };
    let mut r = row()
        .w_full()
        .pl(MD_PAD_X)
        .pr(MD_PAD_X)
        .pt(pt)
        .pb(pb)
        .fill(bg)
        .child(content);
    if plugin_lines && let Some(item) = crate::surface::gutter_item(s, spec.source_line) {
        r = r.child(
            crate::surface::gutter_mark(t, item, FOLD_W, MD_LINE_H)
                .absolute(MD_PAD_X - FOLD_W - 6.0, pt),
        );
    }
    if spec.is_active && focused {
        r = r.child(
            el().absolute(10.0, pt + 3.0)
                .w(3.0)
                .h(size * 1.2)
                .radius(1.5)
                .fill(t.accent),
        );
    }
    let advance = if mono { m.char_w } else { size * 0.5 };
    if caret_row
        && focused
        && let Some(col) = caret_column(&spec)
    {
        // Proportional rows only know an estimate; the candidate window still opens on the
        // caret's line instead of the row's left edge.
        let x = MD_PAD_X + lead + col as f32 * advance;
        r = r.child(ime_marker(s, x, pt, size * 1.3));
    }
    let origin = TextOrigin {
        x: MD_PAD_X + lead,
        advance,
    };
    s.note_hit_row(pane_id, HitRow { spec, map, origin });
    r
}

fn card(t: &Theme) -> El {
    col()
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
}

fn badge(t: &Theme, label: &str) -> El {
    el().px(7.0)
        .h(18.0)
        .radius(5.0)
        .center()
        .fill(t.float)
        .border(1.0, t.hairline)
        .child(text(label).font(TextStyle::new(10.5, 600.0)).color(t.muted))
}

fn code_card(t: &Theme, m: CodeMetrics, lang: &str, source: &str, note: Option<&str>) -> El {
    let mut c = card(t).child(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .child(badge(t, if lang.is_empty() { "code" } else { lang }))
            .children(note.map(|n| text(n).font(TextStyle::new(10.5, 400.0)).color(t.muted))),
    );
    for line in source.lines().take(200) {
        let rendered = if line.is_empty() { " " } else { line };
        c = c.child(
            crate::metrics::apply_code_ligatures(
                text(rendered).font(TextStyle::new(m.font - 0.5, 400.0).mono()),
                rendered.len(),
                m.ligatures,
            )
            .color(t.code_fg)
            .nowrap(),
        );
    }
    c.gap(1.0)
}

/// Mermaid width for a pane `pane_w` points wide.
pub(crate) fn mermaid_width(pane_w: Option<f32>) -> f32 {
    pane_w.map_or(MERMAID_MAX_W, |w| {
        (w - 2.0 * MD_PAD_X - 56.0).clamp(MERMAID_MIN_W, MERMAID_MAX_W)
    })
}

/// A Mermaid diagram as one raised card: the diagram draws without a surface of its own.
fn mermaid_card(t: &Theme, m: CodeMetrics, source: &str, max_width: f32) -> El {
    let mut style = rune_mermaid::DiagramStyle::neutral(t.dark);
    style.text = t.text;
    style.muted = t.muted;
    style.surface = Color::TRANSPARENT;
    style.surface_border = Color::TRANSPARENT;
    style.node_fill = t.float;
    style.node_border = t.hairline_strong;
    style.line = t.muted;
    style.max_width = max_width;
    match rune_mermaid::try_render(source, &style) {
        Ok(diagram) => card(t)
            .key("mermaid-card")
            .items_center()
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .child(badge(t, "mermaid"))
                    .child(
                        text("click to edit source")
                            .font(TextStyle::new(10.5, 400.0))
                            .color(t.dim),
                    ),
            )
            .child(diagram),
        Err(e) => code_card(
            t,
            m,
            "mermaid",
            source,
            Some(&format!("could not render: {e}")),
        ),
    }
}

fn table_card(t: &Theme, headers: &[String], rows: &[Vec<String>]) -> El {
    let cols = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0))
        .max(1);
    let cell = |s: &str, header: bool| {
        el().grow(1.0).min_w(0.0).px(12.0).py(7.0).child(
            text(s)
                .font(TextStyle::new(13.0, if header { 650.0 } else { 400.0 }))
                .color(if header { t.heading } else { t.text })
                .wrap(),
        )
    };
    let mut grid = col()
        .w_full()
        .radius(8.0)
        .border(1.0, t.hairline)
        .clip_rounded(8.0)
        .fill(t.bg);
    let mut head = row().w_full().fill(t.raised);
    for c in 0..cols {
        head = head.child(cell(headers.get(c).map_or("", String::as_str), true));
    }
    grid = grid
        .child(head)
        .child(el().w_full().h(1.0).fill(t.hairline));
    for (i, r) in rows.iter().enumerate() {
        let mut line = row()
            .w_full()
            .fill(if i % 2 == 1 { t.chrome } else { t.bg });
        for c in 0..cols {
            line = line.child(cell(r.get(c).map_or("", String::as_str), false));
        }
        grid = grid.child(line);
        if i + 1 < rows.len() {
            grid = grid.child(el().w_full().h(1.0).fill(t.hairline));
        }
    }
    grid
}

/// Most source lines a code embed card draws; the rest stay behind "Open".
const EMBED_MAX_LINES: usize = 40;

/// A pressable, compact header action of a code embed card: an icon with an optional label.
fn embed_action(
    key: String,
    icon: &'static str,
    label: Option<&'static str>,
    help: &'static str,
    tone: Color,
    on_press: impl Fn(&mut UiState) + 'static,
) -> El {
    let mut b = row()
        .key(key)
        .h(22.0)
        .px(if label.is_some() { 8.0 } else { 5.0 })
        .gap(5.0)
        .radius(6.0)
        .center_y()
        .shrink_by(0.0)
        .hover_fill(tone.alpha(0.14))
        .press_scale(0.95)
        .label(help)
        .help(help)
        .on_press(on_press)
        .child(icons::glyph(icon, 12.0, tone));
    if let Some(l) = label {
        b = b
            .fill(tone.alpha(0.08))
            .border(1.0, tone.alpha(0.28))
            .child(text(l).font(TextStyle::new(11.0, 600.0)).color(tone));
    }
    motion::quick(b)
}

/// The syntax spans of one embedded line, dropping ranges that would split a character.
fn embed_spans(t: &Theme, line: &crate::host::PreviewLine, size: f32) -> Vec<rune::Span> {
    line.runs
        .iter()
        .filter(|r| r.start < r.end && r.end <= line.text.len())
        .filter(|r| line.text.is_char_boundary(r.start) && line.text.is_char_boundary(r.end))
        .filter_map(|r| t.face_span(r.face, r.start, r.end, size))
        .collect()
}

/// The body of a code embed card: numbered, highlighted lines, or the loading or error state.
fn embed_body(t: &Theme, m: CodeMetrics, key: &str, preview: Option<&CodeEmbedPreview>) -> El {
    let size = (m.font - 1.0).max(11.0);
    let line_h = (size * 1.6).round();
    let Some(pv) = preview else {
        // Loading: three quiet bars the height of code lines.
        let mut bars = col().w_full().gap(0.0).py(2.0);
        for (i, frac) in [0.42_f32, 0.68, 0.30].into_iter().enumerate() {
            bars = bars.child(
                row()
                    .key(format!("{key}-skel-{i}"))
                    .w_full()
                    .h(line_h)
                    .center_y()
                    .gap(10.0)
                    .child(el().w(26.0).h(6.0).radius(3.0).fill(t.hairline))
                    .child(
                        el().grow(frac)
                            .h(7.0)
                            .radius(3.5)
                            .fill(t.hairline_strong.alpha(0.6)),
                    )
                    .child(el().grow(1.0 - frac)),
            );
        }
        return bars;
    };
    if let Some(err) = &pv.error {
        return row()
            .key(format!("{key}-error"))
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(8.0)
            .items_start()
            .radius(7.0)
            .fill(t.error.alpha(0.08))
            .border(1.0, t.error.alpha(0.25))
            .child(icons::glyph("alert", 13.0, t.error))
            .child(
                text(err.clone())
                    .font(TextStyle::new(12.0, 450.0))
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            );
    }
    if pv.lines.is_empty() {
        return text("No source lines")
            .font(TextStyle::new(12.0, 450.0))
            .color(t.dim);
    }
    let shown = pv.lines.len().min(EMBED_MAX_LINES);
    let last = pv.first_line + shown.saturating_sub(1);
    let digits = last.max(1).to_string().len().max(2);
    let gutter_w = digits as f32 * size * 0.62 + 4.0;
    let mut lines = col()
        .key(format!("{key}-code"))
        .w_full()
        .min_w(0.0)
        .clip_x();
    for (i, l) in pv.lines.iter().take(shown).enumerate() {
        let rendered = if l.text.is_empty() {
            " "
        } else {
            l.text.as_str()
        };
        lines = lines.child(
            row()
                .w_full()
                .h(line_h)
                .gap(12.0)
                .center_y()
                .child(
                    text((pv.first_line + i).to_string())
                        .font(TextStyle::new(size - 1.5, 450.0).mono())
                        .color(t.dim)
                        .w(gutter_w)
                        .shrink_by(0.0)
                        .align(rune::Align::End),
                )
                .child(
                    crate::metrics::apply_code_ligatures(
                        text(rendered.to_owned()).font(TextStyle::new(size, 400.0).mono()),
                        rendered.len(),
                        m.ligatures,
                    )
                    .color(t.code_fg)
                    .spans(embed_spans(t, l, size))
                    .grow(1.0)
                    .min_w(0.0)
                    .nowrap(),
                ),
        );
    }
    let hidden = pv.total_lines.saturating_sub(shown);
    if hidden > 0 {
        lines = lines.child(
            row()
                .w_full()
                .h(line_h)
                .gap(12.0)
                .center_y()
                .child(
                    text("⋯")
                        .font(TextStyle::new(size, 500.0).mono())
                        .color(t.dim)
                        .w(gutter_w)
                        .shrink_by(0.0)
                        .align(rune::Align::End),
                )
                .child(
                    text(format!(
                        "{hidden} more line{} · open to read the whole symbol",
                        if hidden == 1 { "" } else { "s" }
                    ))
                    .font(TextStyle::new(11.5, 500.0))
                    .color(t.muted)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
                ),
        );
    }
    lines
}

/// A live, read-only code excerpt embedded in rich Markdown: the symbol and its file in a
/// header with Edit (reveal the directive's source) and Open (jump to the symbol) actions,
/// then its highlighted lines under their real line numbers. Pressing the code opens it too.
#[allow(clippy::too_many_arguments)]
fn code_embed_card(
    t: &Theme,
    m: CodeMetrics,
    pane_id: PaneId,
    path: &str,
    symbol: &str,
    start_line: usize,
    preview: Option<&CodeEmbedPreview>,
    enter: impl Fn(&mut UiState) + Copy + 'static,
) -> El {
    let key = format!("code-embed-{}-{start_line}", pane_id.0);
    let open = move |s: &mut UiState| {
        s.host.command(UiCommand::OpenCodeEmbed {
            pane: pane_id,
            line: start_line,
        });
    };
    let failed = preview.is_some_and(|p| p.error.is_some());
    let symbol_label = if symbol.is_empty() { "symbol" } else { symbol };
    let location = match preview {
        Some(p) if p.error.is_none() && p.total_lines > 0 => {
            let end = p.first_line + p.total_lines - 1;
            if p.total_lines == 1 {
                format!("{path}:{end}")
            } else {
                format!("{path}:{}–{end}", p.first_line)
            }
        }
        _ => path.to_owned(),
    };
    let names = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(1.0)
        .child(
            text(symbol_label.to_owned())
                .font(TextStyle::new(13.0, 650.0).mono())
                .color(if failed { t.muted } else { t.function })
                .truncate()
                .help_when_truncated(symbol_label.to_owned()),
        )
        .child(
            text(location.clone())
                .font(TextStyle::new(11.0, 450.0))
                .color(t.muted)
                .truncate_middle()
                .help_when_truncated(location),
        );
    let mut header = row()
        .key(format!("{key}-head"))
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            el().size(24.0, 24.0)
                .radius(6.0)
                .center()
                .shrink_by(0.0)
                .fill(t.float)
                .border(1.0, t.hairline)
                .child(icons::glyph(
                    icons::file_icon(path),
                    13.0,
                    icons::file_tone(t, icons::file_icon(path)),
                )),
        )
        .child(names);
    if preview.is_some_and(|p| p.unsaved) {
        header = header.child(
            row()
                .key(format!("{key}-unsaved"))
                .h(18.0)
                .px(7.0)
                .gap(5.0)
                .radius(9.0)
                .center_y()
                .shrink_by(0.0)
                .fill(t.warning.alpha(0.12))
                .help("Shows edits not yet saved to disk")
                .child(el().size(6.0, 6.0).radius(3.0).fill(t.warning))
                .child(
                    text("unsaved")
                        .font(TextStyle::new(10.5, 600.0))
                        .color(t.warning),
                ),
        );
    }
    header = header
        .child(embed_action(
            format!("{key}-edit"),
            "pencil",
            None,
            "Edit embed source",
            t.muted,
            enter,
        ))
        .child(embed_action(
            format!("{key}-open"),
            "arrow-up-right",
            Some("Open"),
            "Open source",
            t.accent,
            open,
        ));
    let body = el()
        .key(format!("{key}-body"))
        .w_full()
        .min_w(0.0)
        .label("Open source")
        .on_press(open)
        .child(embed_body(t, m, &key, preview));
    card(t)
        .key(key)
        .padding(10.0)
        .gap(8.0)
        .min_w(0.0)
        .hover_border(t.hairline_strong)
        .child(header)
        .child(el().w_full().h(1.0).fill(t.hairline))
        .child(body)
}

fn render_island(
    s: &UiState,
    t: &Theme,
    pane_id: PaneId,
    spec: &RowSpec,
    kind: &IslandKind,
    fixed: bool,
) -> El {
    let offset = ByteOffset(spec.source_byte_start);
    let enter = move |s: &mut UiState| {
        s.host.command(UiCommand::Click {
            pane: pane_id,
            offset,
        });
    };
    match kind {
        IslandKind::FoldPlaceholder {
            hidden_lines,
            start_line,
            ..
        } => {
            let start_line = *start_line;
            let pill = row()
                .key(format!("fold-{}-{}", pane_id.0, start_line))
                .px(10.0)
                .py(1.0)
                .radius(9.0)
                .gap(6.0)
                .center_y()
                .fill(t.accent_soft)
                .border(1.0, t.hairline_strong)
                .press_scale(0.97)
                .on_press(move |s: &mut UiState| {
                    s.host.command(UiCommand::ToggleFold {
                        pane: pane_id,
                        start_line,
                    });
                })
                .child(
                    text(if fixed {
                        format!("⋯ {hidden_lines} hidden lines")
                    } else {
                        format!("… ({hidden_lines} lines)")
                    })
                    .font(TextStyle::new(11.0, 600.0))
                    .color(t.accent),
                );
            let left = if fixed {
                s.code_text_x() + 4.0
            } else {
                MD_PAD_X
            };
            row()
                .w_full()
                .h(s.metrics().line_h)
                .center_y()
                .pl(left)
                .fill(t.bg)
                .child(pill)
        }
        IslandKind::PluginBlock {
            plugin,
            id,
            start_line,
            end_line,
        } => {
            let ws = s.host.workspace();
            let origin = crate::live::origin(plugin);
            let owner = origin.as_ref().unwrap_or(plugin);
            let label = if start_line == end_line {
                format!("{owner} · line {}", start_line + 1)
            } else {
                format!("{owner} · lines {}–{}", start_line + 1, end_line + 1)
            };
            let header = row()
                .w_full()
                .center_y()
                .justify_between()
                .child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .children(crate::live::mark(t, plugin, 11.0))
                        .child(text(label).font(TextStyle::new(11.0, 550.0)).color(t.muted)),
                )
                .child(
                    row()
                        .key(format!("source-{}-{start_line}", pane_id.0))
                        .gap(4.0)
                        .center_y()
                        .px(7.0)
                        .py(3.0)
                        .radius(5.0)
                        .hover_fill(t.accent_soft)
                        .on_press(enter)
                        .child(icons::glyph("pencil", 12.0, t.accent))
                        .child(
                            text("Edit source")
                                .font(TextStyle::new(11.0, 600.0))
                                .color(t.accent),
                        ),
                );
            let mut body = card(t).gap(8.0).px(14.0).py(10.0).child(header);
            if ws.active_pane_id() == pane_id
                && let Some(panel) = s.host.source_panel(ws.active_buffer_id(), plugin, id)
            {
                body = body.child(render_source_block(t, s, plugin, id, panel));
            } else {
                body = body
                    .on_press(move |s: &mut UiState| s.host.command(UiCommand::FocusPane(pane_id)))
                    .child(text("Focus this pane to interact").color(t.muted));
            }
            row().w_full().px(MD_PAD_X).py(6.0).child(body)
        }
        IslandKind::Mermaid { source, .. } => row()
            .w_full()
            .px(MD_PAD_X)
            .py(8.0)
            .on_press(enter)
            .child(mermaid_card(
                t,
                s.metrics(),
                source,
                mermaid_width(s.pane_width(pane_id)),
            )),
        IslandKind::Table { headers, rows, .. } => row()
            .w_full()
            .px(MD_PAD_X)
            .py(8.0)
            .on_press(enter)
            .child(table_card(t, headers, rows)),
        IslandKind::CodeEmbed {
            path,
            symbol,
            start_line,
            ..
        } => row().w_full().px(MD_PAD_X).py(6.0).child(code_embed_card(
            t,
            s.metrics(),
            pane_id,
            path,
            symbol,
            *start_line,
            s.host.code_embed(pane_id, *start_line),
            enter,
        )),
        IslandKind::CodeBlock { lang, source, .. } => row()
            .w_full()
            .px(MD_PAD_X)
            .py(6.0)
            .on_press(enter)
            .child(code_card(t, s.metrics(), lang, source, None)),
    }
}
