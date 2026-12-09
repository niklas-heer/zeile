//! Panes: header bar, the virtualized row surface, rows, and islands.

use std::borrow::Cow;

use rune::tok::{TextStyle, motion};
use rune::{Color, El, GrowthSpec, ScrollSpec, Tx, col, el, row, text};
use zeile_core::{BufferKind, ByteOffset, LanguageId, LineIdx, Mode, PaneId, ProjectionKind};
use zeile_display::{IslandKind, RowKind, RowSpec, floor_char_boundary};

use crate::compose::{CaretStyle, ComposedMap, ComposedText, compose_row};
use crate::graph::{GRAPH_PLUGIN, graph_pane};
use crate::host::UiCommand;
use crate::metrics::{
    CHAR_W, CODE_FONT, GUTTER_W, LINE_H, MARK_W, MD_FONT, MD_LINE_H, MD_PAD_X, MERMAID_MAX_W,
    MERMAID_MIN_W, TEXT_GAP,
};
use crate::panel::render_document;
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

/// A text element carrying a composed row.
pub(crate) fn styled_text(c: ComposedText, font: TextStyle, color: Color) -> El {
    let mut t = text(c.text).font(font).color(color).spans(c.spans);
    if !c.conceal.is_empty() {
        t = t.conceal(c.conceal);
    }
    for (s, e) in c.strikes {
        t = t.strike(s, e, None);
    }
    t
}

fn language_name(lang: LanguageId) -> &'static str {
    lang.display_name()
}

fn segment(t: &Theme, key: String, label: &str, on: bool, cmd: UiCommand) -> El {
    el().key(key)
        .px(8.0)
        .py(2.0)
        .radius(5.0)
        .fill(if on { t.accent } else { Color::TRANSPARENT })
        .motion(motion::SNAPPY)
        .press_scale(0.96)
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(
            text(label)
                .font(TextStyle::new(11.0, if on { 650.0 } else { 500.0 }))
                .color(if on { t.on_accent } else { t.muted }),
        )
}

fn pane_header(s: &UiState, t: &Theme, pane_id: PaneId) -> El {
    let ws = s.host.workspace();
    let Some(pane) = ws.pane(pane_id) else {
        return el();
    };
    let focused = pane_id == ws.active_pane_id();
    let buffer = ws.buffer(pane.buffer_id);
    let title = buffer.map_or_else(|| "[closed]".to_owned(), BufferKind::title);
    let mut left = row().center_y().gap(8.0).child(
        text(title)
            .font(TextStyle::new(12.5, 600.0))
            .color(if focused { t.text } else { t.muted }),
    );
    let mut right = row().center_y().gap(8.0);
    match buffer {
        Some(BufferKind::Text(doc)) => {
            if doc.is_modified() {
                left = left.child(el().size(7.0, 7.0).radius(3.5).fill(t.warning));
            }
            left = left.child(
                el().px(6.0).py(1.0).radius(4.0).fill(t.surface_alt).child(
                    text(language_name(doc.language()))
                        .font(TextStyle::new(10.5, 500.0))
                        .color(t.muted),
                ),
            );
            let mut seg = row()
                .gap(2.0)
                .padding(2.0)
                .radius(7.0)
                .fill(t.surface_alt)
                .child(segment(
                    t,
                    format!("proj-code-{}", pane_id.0),
                    "Code",
                    pane.projection == ProjectionKind::Code,
                    UiCommand::SetProjection {
                        pane: pane_id,
                        projection: ProjectionKind::Code,
                    },
                ));
            if doc.language() == LanguageId::Org {
                seg = seg
                    .child(segment(
                        t,
                        format!("proj-org-{}", pane_id.0),
                        "Rich Org",
                        pane.projection == ProjectionKind::OrgRich,
                        UiCommand::SetProjection {
                            pane: pane_id,
                            projection: ProjectionKind::OrgRich,
                        },
                    ))
                    .child(segment(
                        t,
                        format!("proj-raw-{}", pane_id.0),
                        "Raw",
                        pane.projection == ProjectionKind::RawSource,
                        UiCommand::SetProjection {
                            pane: pane_id,
                            projection: ProjectionKind::RawSource,
                        },
                    ));
            }
            if doc.language() == LanguageId::Markdown {
                seg = seg
                    .child(segment(
                        t,
                        format!("proj-md-{}", pane_id.0),
                        "Rich MD",
                        pane.projection == ProjectionKind::MarkdownRich,
                        UiCommand::SetProjection {
                            pane: pane_id,
                            projection: ProjectionKind::MarkdownRich,
                        },
                    ))
                    .child(segment(
                        t,
                        format!("proj-raw-{}", pane_id.0),
                        "Raw",
                        pane.projection == ProjectionKind::RawSource,
                        UiCommand::SetProjection {
                            pane: pane_id,
                            projection: ProjectionKind::RawSource,
                        },
                    ));
            }
            right = right.child(seg);
        }
        Some(BufferKind::Generated(g)) => {
            left = left.child(
                el().px(6.0)
                    .py(1.0)
                    .radius(4.0)
                    .fill(t.accent.alpha(0.18))
                    .child(
                        text(format!("morrow · {}", g.plugin_id()))
                            .font(TextStyle::new(10.5, 600.0))
                            .color(t.accent),
                    ),
            );
        }
        Some(BufferKind::Panel(p)) => {
            left = left.child(
                text(format!("panel · {}", p.plugin_id))
                    .font(TextStyle::new(10.5, 500.0))
                    .color(t.muted),
            );
        }
        None => {}
    }
    if let Some(text_ref) = buffer.and_then(BufferKind::text) {
        let sel = pane.selections.primary();
        let cursor = if focused && ws.mode() == Mode::Insert {
            sel.head
        } else {
            sel.cursor(text_ref)
        };
        let (line, col) = text_ref.line_col_bytes(cursor);
        right = right.child(
            text(format!("Ln {}, Col {}", line.0 + 1, col + 1))
                .font(TextStyle::new(11.0, 500.0).mono())
                .color(t.muted),
        );
    }
    row()
        .key(format!("pane-header-{}", pane_id.0))
        .w_full()
        .h(32.0)
        .px(12.0)
        .center_y()
        .justify_between()
        .fill(if focused { t.surface_alt } else { t.surface })
        .on_press(move |s: &mut UiState| s.host.command(UiCommand::FocusPane(pane_id)))
        .child(left)
        .child(right)
}

/// One pane: header plus its body (rows or a panel document).
pub(crate) fn render_pane(s: &UiState, t: &Theme, pane_id: PaneId) -> El {
    let ws = s.host.workspace();
    let Some(pane) = ws.pane(pane_id) else {
        return el();
    };
    let focused = pane_id == ws.active_pane_id();
    let mut graph = false;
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
        Some(BufferKind::Panel(p)) => {
            let doc = s.host.panel_document(pane.buffer_id);
            let plugin = p.plugin_id.clone();
            let inner = doc.map_or_else(
                || {
                    text("No panel view yet")
                        .font(TextStyle::new(12.0, 400.0))
                        .color(t.muted)
                },
                |d| render_document(t, &plugin, d),
            );
            col()
                .key(scroll_key(pane_id))
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .padding(14.0)
                .fill(t.surface)
                .scroll(ScrollSpec::default())
                .child(inner)
        }
        Some(_) => row_surface(s, t, pane_id),
        None => el().grow(1.0),
    };
    if s.zen.get() {
        // Zen: no header, border, or card; just the text on the canvas.
        return col()
            .key(format!("pane-{}", pane_id.0))
            .w_full()
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .fill(t.bg)
            .child(body);
    }
    let card = col()
        .key(format!("pane-{}", pane_id.0))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .radius(8.0)
        .border(
            if focused { 1.5 } else { 1.0 },
            if focused { t.accent } else { t.border },
        )
        .clip_rounded(8.0)
        .fill(t.bg)
        .motion(motion::SNAPPY);
    // The graph draws its own richer header; a second generic one would repeat it.
    if graph {
        return card.child(body);
    }
    card.child(pane_header(s, t, pane_id))
        .child(el().w_full().h(1.0).fill(t.border))
        .child(body)
}

fn row_surface(s: &UiState, t: &Theme, pane_id: PaneId) -> El {
    s.follow_caret_x(pane_id);
    let meta = s.pane_meta(pane_id);
    let estimate = if meta.fixed_height { LINE_H } else { MD_LINE_H };
    let mut list = col()
        .key(format!("rows-{}", pane_id.0))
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
        list.virtual_row_heights(|_: &UiState, _| LINE_H)
            .virtual_row_heights_version(meta.row_count)
    } else {
        list.virtual_row_estimates(move |s: &UiState, i| s.row_estimate(pane_id, i))
            .virtual_row_estimates_version(s.host.version())
    };
    let viewport = col()
        .key(scroll_key(pane_id))
        .w_full()
        .fill(t.bg)
        .scroll(ScrollSpec::default());
    // Uniform rows get a viewport exactly a whole number of rows tall, so every reveal (and
    // the end of the buffer) rests on a row top and the first visible line is never sliced
    // under the pane header. The leftover sliver below is plain canvas.
    let viewport = match s.pane_height(pane_id).filter(|_| meta.fixed_height) {
        Some(h) => viewport.h(row_aligned_height(h)),
        None => viewport.grow(1.0).min_h(0.0),
    };
    col()
        .key(body_key(pane_id))
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .fill(t.bg)
        .child(viewport.child(list))
}

/// The key of a pane's body, measured for its height.
pub(crate) fn body_key(pane: PaneId) -> String {
    format!("pane-body-{}", pane.0)
}

/// The tallest height of whole `LINE_H` rows that fits in `available` points (at least one row).
pub(crate) fn row_aligned_height(available: f32) -> f32 {
    ((available / LINE_H).floor() * LINE_H).max(LINE_H)
}

/// The authored offset of row offset `row_offset`, normalized across concealed markers the
/// way the display maps them, as an absolute buffer offset.
fn source_offset(spec: &RowSpec, row_offset: usize) -> ByteOffset {
    let map = spec.display_map();
    let local = map.display_to_source(map.source_to_display(row_offset.min(spec.text.len())));
    let local = floor_char_boundary(&spec.text, local.min(spec.text.len()));
    ByteOffset(spec.source_byte_start + local)
}

/// The metrics fallback when Rune cannot hit-test the text: `x` is the pointer's distance
/// from the text's left edge, `advance` the approximate width of one column.
fn metrics_offset(spec: &RowSpec, x: f32, advance: f32) -> ByteOffset {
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
struct TextOrigin {
    /// Row-local x of the first column (after horizontal scroll).
    x: f32,
    advance: f32,
}

/// A press handler that puts the caret where the pointer hit the row's text. Rune hit-tests
/// the laid-out text named `key` at the press point (so wrapped lines, proportional glyphs,
/// and concealed markers land exactly); the column metrics are only a fallback.
fn click_to_caret(
    pane_id: PaneId,
    key: String,
    spec: RowSpec,
    map: ComposedMap,
    origin: TextOrigin,
) -> impl Fn(&mut UiState, &mut Tx) + 'static {
    move |s: &mut UiState, tx: &mut Tx| {
        let Some(p) = tx.press_point() else {
            s.host.command(UiCommand::Click {
                pane: pane_id,
                offset: ByteOffset(spec.source_byte_start),
            });
            return;
        };
        let fallback = metrics_offset(&spec, p.x - origin.x, origin.advance);
        let spec = spec.clone();
        let map = map.clone();
        tx.text_offset_at(
            key.clone(),
            p.window_x,
            p.window_y,
            move |s: &mut UiState, at: Option<usize>, _tx: &mut Tx| {
                let offset = at.map_or(fallback, |c| source_offset(&spec, map.row_offset(c)));
                s.host.command(UiCommand::Click {
                    pane: pane_id,
                    offset,
                });
            },
        );
    }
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
fn ime_marker(x: f32, y: f32, h: f32) -> El {
    el().absolute(x.max(0.0), y).size(2.0, h).ime_cursor()
}

fn render_row(s: &UiState, pane_id: PaneId, row_idx: usize) -> El {
    let t = s.theme();
    let Some(spec) = s.row_spec(pane_id, row_idx) else {
        return el().w_full().h(LINE_H);
    };
    s.note_visible(pane_id, spec.source_line);
    let ws = s.host.workspace();
    let focused = pane_id == ws.active_pane_id();
    let Some(pane) = ws.pane(pane_id) else {
        return el().w_full().h(LINE_H);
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

/// A clip box for monospace text scrolled `sx` points to the left.
fn hscrolled(body: El, sx: f32) -> El {
    row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .center_y()
        .clip_x()
        .child(body.ml(-sx))
}

fn code_row(s: &UiState, t: &Theme, pane_id: PaneId, spec: RowSpec, focused: bool) -> El {
    let caret_row = spec.carets.iter().any(|c| c.is_primary);
    let diag = spec.diagnostics.first().cloned();
    let composed = compose_row(
        &spec,
        t,
        CODE_FONT,
        CaretStyle {
            focused,
            proportional: false,
        },
    );
    let map = composed.map.clone();
    let key = text_key(pane_id, spec.row_idx);
    let sx = s.hscroll(pane_id);
    let body = styled_text(composed, TextStyle::new(CODE_FONT, 400.0).mono(), t.text)
        .key(key.clone())
        .nowrap()
        .shrink_by(0.0);
    let mark_color = t.gutter_color(spec.gutter).unwrap_or(Color::TRANSPARENT);
    let number = text(format!("{}", spec.source_line + 1))
        .font(TextStyle::new(11.5, if spec.is_active { 600.0 } else { 400.0 }).mono())
        .color(if spec.is_active && focused {
            t.accent
        } else {
            t.dim
        });
    // A line the followed agent just edited: a soft accent wash and a glowing left edge.
    let agent_edit = s.host.agent_follow().is_some_and(|b| {
        s.host
            .workspace()
            .pane(pane_id)
            .is_some_and(|p| b.highlights(p.buffer_id, spec.source_line))
    });
    let bg = if agent_edit {
        t.accent.alpha(if t.dark { 0.13 } else { 0.10 })
    } else if spec.is_active && focused {
        t.active_row
    } else {
        t.bg
    };
    let text_x = s.code_text_x();
    let mut r = row().w_full().h(LINE_H).center_y().fill(bg).clip_x();
    let mark = if agent_edit {
        el().w(3.0)
            .h(LINE_H)
            .radius(1.5)
            .fill(t.accent)
            .shadow(0.0, 10.0, t.accent.alpha(0.75))
    } else {
        el().w(3.0).h(LINE_H - 6.0).radius(1.5).fill(mark_color)
    };
    r = if s.zen.get() {
        r.child(el().w(text_x).shrink_by(0.0))
    } else {
        r.child(el().w(4.0))
            .child(mark)
            .child(el().w(MARK_W - 7.0))
            .child(row().w(GUTTER_W).justify_end().child(number))
            .child(el().w(TEXT_GAP))
    };
    r = r.child(hscrolled(body, sx));
    if let Some(d) = diag {
        r = r.child(
            row()
                .ml(18.0)
                .mr(8.0)
                .px(7.0)
                .py(1.0)
                .radius(4.0)
                .shrink_by(0.0)
                .fill(t.severity_color(d.severity).alpha(0.14))
                .child(
                    text(format!("● {}", d.message))
                        .font(TextStyle::new(11.0, 500.0))
                        .color(t.severity_color(d.severity))
                        .nowrap(),
                ),
        );
    }
    if caret_row
        && focused
        && let Some(col) = caret_column(&spec)
    {
        let x = text_x + col as f32 * CHAR_W - sx;
        r = r.child(ime_marker(x, 3.0, LINE_H - 6.0));
    }
    let origin = TextOrigin {
        x: text_x - sx,
        advance: CHAR_W,
    };
    r.on_press(click_to_caret(pane_id, key, spec, map, origin))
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
    let composed = compose_row(
        &spec,
        t,
        CODE_FONT,
        CaretStyle {
            focused,
            proportional: false,
        },
    );
    let map = composed.map.clone();
    let key = text_key(pane_id, spec.row_idx);
    let sx = s.hscroll(pane_id);
    let weight = if heading { 650.0 } else { 400.0 };
    let body = styled_text(composed, TextStyle::new(CODE_FONT, weight).mono(), t.text)
        .key(key.clone())
        .nowrap()
        .shrink_by(0.0);
    let indent = 14.0 + f32::from(depth) * 16.0;
    let bg = if spec.is_active && focused {
        t.active_row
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
        .h(LINE_H)
        .center_y()
        .fill(bg)
        .clip_x()
        .child(el().w(indent).shrink_by(0.0))
        .child(hscrolled(body, sx))
        .child(chevron_el);
    if caret_row
        && focused
        && let Some(col) = caret_column(&spec)
    {
        r = r.child(ime_marker(
            indent + col as f32 * CHAR_W - sx,
            3.0,
            LINE_H - 6.0,
        ));
    }
    let line = spec.source_line;
    let origin = TextOrigin {
        x: indent - sx,
        advance: CHAR_W,
    };
    r.on_press(click_to_caret(pane_id, key, spec, map, origin))
        .on_double_press(move |s: &mut UiState| {
            s.host.command(UiCommand::ActivateLine {
                pane: pane_id,
                line,
            });
        })
}

fn markdown_row(_s: &UiState, t: &Theme, pane_id: PaneId, spec: RowSpec, focused: bool) -> El {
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
        RowKind::MarkdownCodeFence | RowKind::MarkdownCodeLine => {
            (CODE_FONT, 400.0, true, 2.0, 2.0)
        }
        RowKind::MarkdownTableRow => (CODE_FONT, 400.0, true, 3.0, 3.0),
        _ => (MD_FONT, 400.0, false, 4.0, 4.0),
    };
    let composed = compose_row(
        &spec,
        t,
        size,
        CaretStyle {
            focused,
            proportional: !mono,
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
    let mut body = styled_text(composed, font, base_color)
        .key(key.clone())
        .wrap()
        .grow(1.0)
        .min_w(0.0);
    if spec.hanging_indent_px > 0.0 {
        body = body.hanging_indent(spec.hanging_indent_px);
    }
    let mut content = row().w_full().gap(10.0).items_start();
    let mut lead = 0.0;
    match &spec.kind {
        RowKind::MarkdownQuote { depth } => {
            for _ in 0..(*depth).max(1) {
                content = content.child(
                    el().w(3.0)
                        .h(size * 1.5)
                        .radius(1.5)
                        .fill(t.accent.alpha(0.7)),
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
    let code_like = matches!(
        spec.kind,
        RowKind::MarkdownCodeFence | RowKind::MarkdownCodeLine
    );
    let bg = if spec.is_active && focused {
        t.active_row
    } else if code_like {
        t.surface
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
    if spec.is_active && focused {
        r = r.child(
            el().absolute(10.0, pt + 3.0)
                .w(3.0)
                .h(size * 1.2)
                .radius(1.5)
                .fill(t.accent),
        );
    }
    let advance = if mono { CHAR_W } else { size * 0.5 };
    if caret_row
        && focused
        && let Some(col) = caret_column(&spec)
    {
        // Proportional rows only know an estimate; the candidate window still opens on the
        // caret's line instead of the row's left edge.
        let x = MD_PAD_X + lead + col as f32 * advance;
        r = r.child(ime_marker(x, pt, size * 1.3));
    }
    let origin = TextOrigin {
        x: MD_PAD_X + lead,
        advance,
    };
    r.on_press(click_to_caret(pane_id, key, spec, map, origin))
}

fn card(t: &Theme) -> El {
    col()
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.surface)
        .border(1.0, t.border)
}

fn badge(label: &str, color: Color) -> El {
    el().px(7.0)
        .py(2.0)
        .radius(5.0)
        .fill(color.alpha(0.16))
        .child(text(label).font(TextStyle::new(10.5, 650.0)).color(color))
}

fn code_card(t: &Theme, lang: &str, source: &str, note: Option<&str>) -> El {
    let mut c = card(t).fill(t.surface_alt).child(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .child(badge(if lang.is_empty() { "code" } else { lang }, t.accent))
            .children(note.map(|n| text(n).font(TextStyle::new(10.5, 400.0)).color(t.muted))),
    );
    for line in source.lines().take(200) {
        c = c.child(
            text(if line.is_empty() { " " } else { line })
                .font(TextStyle::new(CODE_FONT - 0.5, 400.0).mono())
                .color(t.text)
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

fn mermaid_card(t: &Theme, source: &str, max_width: f32) -> El {
    let mut style = rune_mermaid::DiagramStyle::neutral(t.dark);
    style.text = t.text;
    style.muted = t.muted;
    style.surface = t.surface;
    style.surface_border = t.border;
    style.node_fill = t.surface_alt;
    style.node_border = t.accent.alpha(0.55);
    style.line = t.muted;
    style.max_width = max_width;
    match rune_mermaid::try_render(source, &style) {
        Ok(diagram) => card(t)
            .items_center()
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .child(badge("mermaid", t.accent))
                    .child(
                        text("click to edit source")
                            .font(TextStyle::new(10.5, 400.0))
                            .color(t.dim),
                    ),
            )
            .child(diagram),
        Err(e) => code_card(
            t,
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
        .border(1.0, t.border)
        .clip_rounded(8.0)
        .fill(t.bg);
    let mut head = row().w_full().fill(t.surface_alt);
    for c in 0..cols {
        head = head.child(cell(headers.get(c).map_or("", String::as_str), true));
    }
    grid = grid.child(head).child(el().w_full().h(1.0).fill(t.border));
    for (i, r) in rows.iter().enumerate() {
        let mut line = row()
            .w_full()
            .fill(if i % 2 == 1 { t.surface } else { t.bg });
        for c in 0..cols {
            line = line.child(cell(r.get(c).map_or("", String::as_str), false));
        }
        grid = grid.child(line);
        if i + 1 < rows.len() {
            grid = grid.child(el().w_full().h(1.0).fill(t.border.alpha(0.6)));
        }
    }
    grid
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
                .fill(t.accent.alpha(0.14))
                .border(1.0, t.accent.alpha(0.4))
                .motion(motion::SNAPPY)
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
                .h(LINE_H)
                .center_y()
                .pl(left)
                .fill(t.bg)
                .child(pill)
        }
        IslandKind::Mermaid { source, .. } => row()
            .w_full()
            .px(MD_PAD_X)
            .py(8.0)
            .on_press(enter)
            .child(mermaid_card(
                t,
                source,
                mermaid_width(s.pane_width(pane_id)),
            )),
        IslandKind::Table { headers, rows, .. } => row()
            .w_full()
            .px(MD_PAD_X)
            .py(8.0)
            .on_press(enter)
            .child(table_card(t, headers, rows)),
        IslandKind::CodeBlock { lang, source, .. } => row()
            .w_full()
            .px(MD_PAD_X)
            .py(6.0)
            .on_press(enter)
            .child(code_card(t, lang, source, None)),
    }
}
