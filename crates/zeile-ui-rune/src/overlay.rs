//! Floating and modal overlays: the palette, global search, caret-anchored hover and
//! completion, the theme sheet, the keymap picker, the which-key sheet, and the capability
//! and quit modals.

use rune::tok::TextStyle;
use rune::{Align, Color, Cx, El, ScrollSpec, Side, Span, Transition, Tx, col, el, row, text};
use zeile_protocol::{MAX_POPUP_ITEMS, Part, PartState, PartStyle, PopupData, PopupItem};

use crate::chrome::{keycap, keycaps};
use crate::consent::Kind;
use crate::fit::card_w;
use crate::host::ThemeFilter;
use crate::host::{
    CapabilityAsk, CapabilityPrompt, CompletionOverlay, EnvironmentChooserOverlay,
    EnvironmentImportOverlay, EnvironmentPreview, HoverCard, KeymapPickerOverlay, PalettePreview,
    PickerKind, PickerOverlay, PromptOverlay, QuitConfirm, SearchOverlay, ThemePickerOverlay,
    ThemeRow, UiCommand, UiOverlay,
};
use crate::icons;
use crate::metrics::{Bars, PREVIEW_MIN_WINDOW_W, THEME_SHEET_W};
use crate::motion;
use crate::pane::caret_key;
use crate::parts::{PartTag as _, part_of_key};
use crate::popup::{Ink, Popup, document, drawn, field_ink, field_look, matched, page};
use crate::state::UiState;
use crate::style::{Dress, Wear};
use crate::theme::{Theme, ThemePalette, lin};

/// Rows shown at once in a list overlay.
const VISIBLE_ROWS: usize = 14;

pub(crate) fn scrim(t: &Theme, key: &str, dismiss: bool) -> El {
    let mut s = col()
        .key(key.to_owned())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .items_center()
        .fill(t.scrim)
        .transition(Transition::opacity());
    if dismiss {
        s = s.on_background_press(|s: &mut UiState| s.host.command(UiCommand::OverlayClose));
    }
    s
}

/// A frosted floating card: the editor shows through, blurred, under a mostly opaque tint.
pub(crate) fn panel_card(t: &Theme, key: &str, width: f32) -> El {
    motion::morph_in(
        col()
            .key(key.to_owned())
            .w(width)
            .padding(10.0)
            .gap(6.0)
            .radius(12.0)
            .fill(t.float.alpha(0.9))
            .backdrop_blur(22.0)
            .border(1.0, t.hairline_strong)
            .shadow(18.0, 44.0, t.shadow)
            .shadow(1.0, 3.0, t.shadow)
            .animate_layout()
            // Presses inside the card must not reach the scrim.
            .on_background_press(|_: &mut UiState| {}),
    )
}

/// The space a list or its card keeps above the bottom of the window.
const FLOOR: f32 = 12.0;
/// The scroll area of the rows of a native list. One overlay is open at a time.
const LIST: &str = "list-rows";

/// How far below the top of a window `height` points tall a card hangs that has `built`
/// points of room there. A low window needs that room for the card.
pub(crate) fn drop_of(built: f32, height: f32) -> f32 {
    built * (height / 480.0).min(1.0)
}

/// Lets `card` give way so that it ends inside the window. What it holds does not shrink but
/// for its [`rows`].
fn bounded(card: El) -> El {
    card.shrink_by(1.0).min_h(0.0)
}

/// Where the rows of a list go. They scroll when the window has no room for all of them, and
/// the row with key `chosen` stays in sight ([`follow_choice`]).
fn rows(gap: f32, chosen: Option<String>) -> El {
    let area = col()
        .key(LIST)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .shrink_by(1.0)
        .gap(gap)
        .scroll(ScrollSpec::default());
    match chosen {
        // The room changed: the window, the field above or the text got another size.
        Some(row) => area.on_layout_tx(move |_: &mut UiState, _, tx: &mut Tx| {
            tx.scroll_into_view_in(LIST, row.clone());
            tx.live_only();
        }),
        None => area,
    }
}

/// The chosen row of a native list, and what decides where it lies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Choice {
    row: String,
    query: String,
    /// The style the rows wear, by its revision.
    style: u64,
}

impl Choice {
    fn of(s: &UiState) -> Option<Self> {
        let (list, at, query) = match s.host.overlay()? {
            UiOverlay::Picker(p) => ("picker", p.selected, p.query.as_str()),
            UiOverlay::Search(p) => ("search", p.selected, p.query.as_str()),
            UiOverlay::Completion(p) => ("completion", p.selected, ""),
            UiOverlay::ThemePicker(p) => ("theme", p.selected, p.query.as_str()),
            UiOverlay::KeymapPicker(p) => ("keymap", p.selected, ""),
            _ => return None,
        };
        Some(Self {
            row: format!("{list}-row-{at}"),
            query: query.to_owned(),
            style: s.host.style().rev,
        })
    }
}

/// Scrolls the chosen row of a native list into view when the keys or the query moved it.
pub(crate) fn follow_choice(s: &mut UiState, tx: &mut Tx) {
    let choice = Choice::of(s);
    if choice == s.followed_choice {
        return;
    }
    if let Some(choice) = &choice {
        tx.scroll_into_view_in(LIST, choice.row.clone());
    }
    s.followed_choice = choice;
}

/// The window of `len` rows that keeps `selected` visible.
fn window_of(len: usize, selected: usize, visible: usize) -> std::ops::Range<usize> {
    let start = selected
        .saturating_sub(visible / 2)
        .min(len.saturating_sub(visible));
    start..(start + visible).min(len)
}

/// `label` says to a screen reader what the field is for, `chosen` is the key of the row below
/// that Enter would take.
fn query_line(
    t: &Theme,
    prompt: &str,
    query: &str,
    status: &str,
    label: &str,
    chosen: Option<String>,
) -> El {
    let ink = field_ink(t, 13.5);
    let field = row()
        .child(crate::reader::prompt(label, query, chosen))
        .w_full()
        .tall(34.0, &t.look(Part::PaletteInput, Some(PartState::Focused)))
        .px(10.0)
        .radius(8.0)
        .gap(8.0)
        .center_y()
        .fill(t.raised)
        .border(1.0, t.hairline);
    field_look(field, t)
        .child(
            el().px(6.0)
                .h(20.0)
                .radius(5.0)
                .center()
                .fill(t.accent_soft)
                .child(
                    text(prompt)
                        .max_w(220.0)
                        .truncate()
                        .font(TextStyle::new(12.0, 700.0).mono())
                        .color(t.accent),
                ),
        )
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .center_y()
                .gap(1.0)
                .clip_x()
                .children((!query.is_empty()).then(|| {
                    ink.label(
                        text(query.to_owned()).a11y_hidden(),
                        TextStyle::new(13.5, 450.0),
                        t.text,
                    )
                    .nowrap()
                }))
                .child(el().w(1.5).h(15.0).radius(0.75).fill(t.caret)),
        )
        .child(text(status).font(TextStyle::new(11.0, 500.0)).color(t.dim))
}

fn list_row(t: &Theme, key: String, selected: bool, index: usize) -> El {
    motion::quick(
        row()
            .part_tag(
                part_of_key(&key),
                selected.then_some(zeile_protocol::PartState::Selected),
            )
            .key(key)
            .w_full()
            // Large key caps and badges make a row taller.
            .min_h(30.0)
            .px(8.0)
            .radius(7.0)
            .gap(9.0)
            .center_y()
            .fill(if selected {
                t.accent_soft
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(if selected { t.accent_soft } else { t.raised })
            .role("option")
            .a11y_selected(selected)
            .on_press(move |s: &mut UiState| s.host.command(UiCommand::OverlayPick(index))),
    )
}

/// The prefix hints under the palette's query: one keystroke switches what it searches.
const PREFIXES: [(&str, &str); 6] = [
    (">", "commands"),
    ("@", "symbols"),
    ("#", "grep"),
    (":", "line"),
    ("?", "keys"),
    (",", "settings"),
];

/// Gone where they would take the room of the rows: in a small window, or when a rule makes
/// the keys large.
fn prefix_hints(t: &Theme, window: (f32, f32)) -> Option<El> {
    let key = t.look(Part::Key, None);
    if window.0 < 520.0 || window.1 < 360.0 || key.room(13.0) > window.1 / 16.0 + 4.0 {
        return None;
    }
    let mut r = row()
        .key("palette-prefixes")
        .w_full()
        .gap(10.0)
        .px(4.0)
        .center_y()
        .wrap_for(&key);
    for (p, what) in PREFIXES {
        r = r.child(
            row()
                .gap(4.0)
                .center_y()
                .child(keycap(t, p))
                .child(text(what).font(TextStyle::new(11.0, 450.0)).color(t.dim)),
        );
    }
    Some(r)
}

/// The width of the palette without a preview.
const BUILT_LIST_W: f32 = 640.0;
const PREVIEW_W: f32 = 420.0;
const PREVIEW_GAP: f32 = 10.0;

/// The unified palette: files, commands, and buffers behind one query, with a live
/// preview beside the list in wide windows.
fn picker(
    s: &UiState,
    t: &Theme,
    p: &PickerOverlay,
    window: (f32, f32),
    features: CodeFeatures,
) -> El {
    let prompt = match p.kind {
        PickerKind::Files => "files",
        PickerKind::Commands => ">",
        PickerKind::Buffers | PickerKind::Choices => p.title.as_str(),
    };
    let preview = p
        .preview
        .as_ref()
        .filter(|_| window.0 >= PREVIEW_MIN_WINDOW_W);
    // A styled width is that of the whole card; the list gives way, the preview does not.
    let beside = if preview.is_some() {
        PREVIEW_W + PREVIEW_GAP
    } else {
        0.0
    };
    let look = t.part(Part::Palette);
    let pad = look.pad_x.map_or(10.0, f32::from);
    let border = look.border_width.map_or(1.0, f32::from);
    let edges = 2.0 * (pad.max(border));
    let card_w = look.width.map_or(
        if preview.is_some() {
            1060.0
        } else {
            BUILT_LIST_W
        },
        f32::from,
    );
    let card_w = crate::fit::card_w(card_w, window.0);
    let list_w = (card_w - edges - beside).max(120.0);
    let page_of = crate::popup::held_page(s, p, VISIBLE_ROWS)
        .unwrap_or_else(|| window_of(p.rows.len(), p.selected, VISIBLE_ROWS));
    let doc = matches!(p.kind, PickerKind::Commands)
        .then(|| {
            drawn(s, "command_palette", || PopupData {
                title: p.title.clone(),
                query: p.query.clone(),
                text: p.status.clone(),
                ..page(page_of.clone(), p.rows.len(), p.selected, |i| {
                    crate::popup::palette_item(&p.rows[i])
                })
            })
        })
        .flatten();
    let chosen = (!p.rows.is_empty()).then(|| format!("picker-row-{}", p.selected));
    let mut list = match doc {
        Some(_) => col().gap(1.0),
        None => rows(1.0, chosen.clone()).shrink_by(0.0),
    }
    .w(list_w)
    .min_w(0.0);
    if let Some(doc) = &doc {
        list = list.child(document(
            s,
            t,
            "command_palette",
            page_of.start,
            doc,
            (window.1 - 230.0).min(VISIBLE_ROWS as f32 * 31.0),
        ));
    } else if p.rows.is_empty() {
        list = list.child(row().w_full().py(18.0).justify_center().child(
            Ink::card(t, Part::Palette, 13.0).label(
                text("No matches"),
                TextStyle::new(12.5, 450.0),
                t.muted,
            ),
        ));
    }
    // Where the card is narrower than built, the label takes the place of the detail.
    let narrow = window.0 < BUILT_LIST_W + 24.0;
    for i in page_of.filter(|_| doc.is_none()) {
        let r = &p.rows[i];
        let sel = i == p.selected;
        let ink = Ink::row(t, Part::Palette, Part::PaletteRow, sel, 13.0);
        let icon_name = match p.kind {
            PickerKind::Commands => "sparkles",
            PickerKind::Choices => "layers",
            _ => icons::file_icon(if r.detail.is_empty() {
                &r.label
            } else {
                &r.detail
            }),
        };
        let tone = icons::file_tone(t, icon_name);
        let squeeze = |e: El| {
            if narrow {
                e.grow(1.0).shrink_by(1.0).min_w(0.0).truncate()
            } else {
                e
            }
        };
        let mut line = list_row(t, format!("picker-row-{i}"), sel, i)
            .row_look(t, Part::PaletteRow, sel)
            .child(ink.icon(icons::glyph(icon_name, 14.0, tone), tone))
            .child(squeeze(
                matched(
                    ink.label(
                        text(r.label.clone()),
                        TextStyle::new(13.0, if sel { 600.0 } else { 450.0 }),
                        t.text,
                    ),
                    t,
                    &r.label,
                    &r.matched,
                    sel,
                )
                .shrink_by(0.0)
                .nowrap(),
            ));
        if !narrow {
            line = line.child(
                ink.detail(t, r.detail.clone(), TextStyle::new(11.5, 400.0), t.dim, sel)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate_head(),
            );
        } else if let Some(place) = place_in_file(&r.detail) {
            // Symbols of the same name differ only in that.
            line = line.child(
                ink.detail(t, place, TextStyle::new(11.5, 400.0), t.dim, sel)
                    .shrink_by(0.0),
            );
        }
        if !r.category.is_empty() {
            line = line.child(category_pill(t, &r.category, crate::popup::row_ink(t, sel)));
        }
        if !r.hint.is_empty() {
            line = line.child(keycaps(t, &r.hint, &format!("picker-keys-{i}")));
        }
        list = list.child(line);
    }
    let header = col()
        .w_full()
        .gap(8.0)
        .child(query_line(t, prompt, &p.query, &p.status, &p.title, chosen))
        .children(
            matches!(p.kind, PickerKind::Commands | PickerKind::Files)
                .then(|| prefix_hints(t, window))
                .flatten(),
        );
    let mut card = bounded(panel_card(t, "picker-card", list_w + beside + edges))
        .card_look(t, Part::Palette, motion::MORPH)
        .child(header);
    // Whatever a rule or a plugin does to the card, the name of what Enter runs is above it
    // and not in it. It is drawn over everything else, and here is only its place.
    s.palette_drawn.set(doc.is_some());
    let named = doc.is_some() && p.selected < p.rows.len();
    let named = named.then(|| el().h(crate::popup::NAME_H).shrink_by(0.0));
    let top = if named.is_some() {
        crate::popup::NAME_TOP
    } else {
        84.0
    };
    // As tall as the taller of the two, and both give way together.
    let body = bounded(row().w_full().gap(PREVIEW_GAP)).child(list);
    card = card.child(match preview {
        Some(pv) => body.child(preview_pane(t, pv, features)),
        None => body,
    });
    scrim(t, "overlay-picker", true)
        .gap(8.0)
        .pt(drop_of(top, window.1))
        .pb(FLOOR)
        .children(named)
        .child(card)
}

/// The line in the `detail` of a symbol: `line 12` of `line 12 · main.rs`.
fn place_in_file(detail: &str) -> Option<String> {
    let place = detail.split(" · ").next()?;
    let number = place.strip_prefix("line ")?;
    number.parse::<usize>().ok()?;
    Some(place.to_owned())
}

/// The OpenType features of code text ([`crate::metrics::code_font_features`]).
type CodeFeatures = [([u8; 4], u16); 2];

/// The live, syntax-highlighted preview of the selected palette row, in the code font with
/// its ligatures.
fn preview_pane(t: &Theme, pv: &PalettePreview, features: CodeFeatures) -> El {
    // The page is as tall as a full list, also when the file is short.
    let tall = VISIBLE_ROWS as f32 * 31.0;
    let mut lines = col().w_full().min_w(0.0).min_h(tall).gap(0.0);
    for (i, l) in pv.lines.iter().take(28).enumerate() {
        let focus = pv.focus == Some(i);
        let spans: Vec<Span> = l
            .runs
            .iter()
            .filter(|r| r.start < r.end && r.end <= l.text.len())
            .filter(|r| l.text.is_char_boundary(r.start) && l.text.is_char_boundary(r.end))
            .filter_map(|r| t.face_span(r.face, r.start, r.end, 12.0))
            .collect();
        lines = lines.child(
            row()
                .w_full()
                .h(19.0)
                .gap(10.0)
                .center_y()
                .fill(if focus {
                    t.accent_soft
                } else {
                    Color::TRANSPARENT
                })
                .child(
                    text((pv.first_line + i).to_string())
                        .font(TextStyle::new(11.0, 450.0).mono())
                        .color(if focus { t.accent } else { t.dim })
                        .w(34.0)
                        .align(rune::Align::End),
                )
                .child(
                    crate::metrics::apply_code_ligatures(
                        text(l.text.clone()).font(TextStyle::new(12.0, 400.0).mono()),
                        l.text.len(),
                        features[0].1 != 0,
                    )
                    .color(t.text)
                    .spans(spans)
                    .grow(1.0)
                    .min_w(0.0)
                    .nowrap(),
                ),
        );
    }
    col()
        .key("palette-preview")
        .w(PREVIEW_W)
        .max_h(tall)
        .min_h(0.0)
        .min_w(0.0)
        .radius(8.0)
        .fill(t.bg)
        .border(1.0, t.hairline)
        .clip_rounded(8.0)
        .child(
            row()
                .w_full()
                .px(10.0)
                .h(28.0)
                .gap(6.0)
                .center_y()
                .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
                .child(icons::glyph(icons::file_icon(&pv.title), 13.0, t.muted))
                .child(
                    text(pv.title.clone())
                        .font(TextStyle::new(11.5, 600.0))
                        .color(t.muted)
                        .min_w(0.0)
                        .truncate_head(),
                ),
        )
        .child(lines.py(6.0).clip_fade_x_edges(0.0, 24.0))
}

fn search(t: &Theme, s: &SearchOverlay, window: (f32, f32)) -> El {
    let chosen = (!s.rows.is_empty()).then(|| format!("search-row-{}", s.selected));
    let card = bounded(panel_card(t, "search-card", card_w(760.0, window.0)))
        .card_look(t, Part::Palette, motion::MORPH)
        .child(query_line(
            t,
            "#",
            &s.query,
            &s.status,
            "Search in files",
            chosen.clone(),
        ));
    let gap = t.part(Part::Palette).gap.map_or(6.0, f32::from);
    let mut list = rows(gap, chosen);
    for i in window_of(s.rows.len(), s.selected, VISIBLE_ROWS) {
        let r = &s.rows[i];
        let sel = i == s.selected;
        let (ms, me) = r.match_range;
        let spans = if ms < me
            && me <= r.snippet.len()
            && r.snippet.is_char_boundary(ms)
            && r.snippet.is_char_boundary(me)
        {
            vec![Span::new(ms, me).color(t.on_warning).bg(t.warning, 1.0)]
        } else {
            Vec::new()
        };
        let icon_name = icons::file_icon(&r.path);
        let tone = icons::file_tone(t, icon_name);
        let ink = Ink::row(t, Part::Palette, Part::PaletteRow, sel, 12.5);
        let place = format!("{}:{}", r.path, r.line);
        list = list.child(
            list_row(t, format!("search-row-{i}"), sel, i)
                .row_look(t, Part::PaletteRow, sel)
                .child(ink.icon(icons::glyph(icon_name, 14.0, tone), tone))
                .child(
                    ink.detail(t, place, TextStyle::new(11.5, 550.0).mono(), t.muted, sel)
                        .w(230.0)
                        .truncate_head(),
                )
                .child(
                    ink.label(
                        text(r.snippet.trim_end().to_owned()),
                        TextStyle::new(12.5, 400.0).mono(),
                        t.text,
                    )
                    .spans(spans)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
                ),
        );
    }
    scrim(t, "overlay-search", true)
        .pt(drop_of(84.0, window.1))
        .pb(FLOOR)
        .child(card.children((!s.rows.is_empty()).then_some(list)))
}

/// Where a caret popup hangs: below the active caret when it was drawn last frame, else
/// pinned to the editor's top right.
fn at_caret(s: &UiState, card: El, key: &str, cx: &mut Cx<UiState>, top: f32) -> El {
    let anchor = caret_key(s.host.workspace().active_pane_id());
    if cx.layout_size(&anchor).is_some() {
        card.key(key.to_owned())
            .anchored_fit(anchor, Side::Bottom, Align::Start, 6.0)
    } else {
        el().key(key.to_owned())
            .absolute(0.0, 0.0)
            .pin(None, Some(top), Some(28.0), None)
            .child(card.max_h((cx.window_size().1 - top - FLOOR).max(0.0)))
    }
}

fn hover(s: &UiState, t: &Theme, h: &HoverCard, cx: &mut Cx<UiState>) -> El {
    let ink = Ink::card(t, Part::Hover, 13.0);
    let mut card = panel_card(t, "hover-card", card_w(520.0, cx.window_size().0))
        .gap(3.0)
        .card_look(t, Part::Hover, motion::MORPH);
    let doc = drawn(s, "hover", || PopupData {
        title: h.title.clone(),
        text: h.markdown.clone(),
        selected: -1,
        ..PopupData::default()
    });
    if let Some(doc) = doc {
        let card = card.child(document(s, t, "hover", 0, &doc, cx.window_size().1 * 0.6));
        return at_caret(s, card, "overlay-hover", cx, 84.0);
    }
    card = card.child(
        row()
            .w_full()
            .justify_between()
            .pb(3.0)
            .child(ink.label(text(h.title.clone()), TextStyle::new(12.5, 650.0), t.text))
            .child(keycap(t, "esc")),
    );
    let mut in_code = false;
    // A long text scrolls where the window has no room for it.
    let mut says = rows(t.part(Part::Hover).gap.map_or(3.0, f32::from), None);
    for line in h.markdown.lines().take(40) {
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        let style = if in_code {
            TextStyle::new(12.5, 400.0).mono()
        } else {
            TextStyle::new(13.0, 400.0)
        };
        says = says.child(
            ink.label(
                text(if line.is_empty() { " " } else { line }),
                style,
                if in_code { t.code_fg } else { t.text },
            )
            .wrap()
            .shrink_by(0.0),
        );
    }
    at_caret(s, bounded(card.child(says)), "overlay-hover", cx, 84.0)
}

fn completion(s: &UiState, t: &Theme, c: &CompletionOverlay, cx: &mut Cx<UiState>) -> El {
    let window = cx.window_size();
    let card = panel_card(t, "completion-card", card_w(420.0, window.0))
        .gap(1.0)
        .padding(5.0)
        .card_look(t, Part::Completion, motion::MORPH);
    let shown = window_of(c.rows.len(), c.selected, VISIBLE_ROWS);
    let doc = drawn(s, "completion", || {
        page(shown.clone(), c.rows.len(), c.selected, |i| PopupItem {
            label: c.rows[i].label.clone(),
            detail: c.rows[i].detail.clone(),
            kind: c.rows[i].kind.to_lowercase(),
            ..PopupItem::default()
        })
    });
    if let Some(doc) = doc {
        // A plugin's rows may be taller than the native ones. Where the window has less room at
        // the caret, the card and with it this area give way.
        let tall = (window.1 * 0.65).max(VISIBLE_ROWS as f32 * 27.0);
        let card = card.child(document(s, t, "completion", shown.start, &doc, tall));
        return at_caret(s, bounded(card), "overlay-completion", cx, 120.0);
    }
    let gap = t.part(Part::Completion).gap.map_or(1.0, f32::from);
    let mut list = rows(gap, Some(format!("completion-row-{}", c.selected)));
    for i in shown {
        let r = &c.rows[i];
        let sel = i == c.selected;
        let ink = Ink::row(t, Part::Completion, Part::CompletionRow, sel, 12.5);
        let icon = icons::glyph(completion_icon(&r.kind), 13.0, t.keyword);
        list = list.child(
            list_row(t, format!("completion-row-{i}"), sel, i)
                .min_h(26.0)
                .row_look(t, Part::CompletionRow, sel)
                .child(ink.icon(icon, t.keyword))
                .child(
                    ink.label(
                        text(r.label.clone()),
                        TextStyle::new(12.5, 500.0).mono(),
                        t.text,
                    )
                    .nowrap(),
                )
                .child(
                    ink.detail(t, r.detail.clone(), TextStyle::new(11.0, 400.0), t.dim, sel)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    at_caret(s, card.child(list), "overlay-completion", cx, 120.0)
}

/// The icon for an LSP completion kind (`Function`, `Struct`, `Module`, ...).
fn completion_icon(kind: &str) -> &'static str {
    match kind.to_ascii_lowercase().as_str() {
        "function" | "method" | "constructor" => "function",
        "struct" | "class" | "object" => "struct",
        "enum" | "enummember" => "enum",
        "interface" | "trait" => "trait",
        "module" | "namespace" | "package" => "module",
        "constant" => "constant",
        "keyword" => "type",
        "typeparameter" | "type" => "type",
        "file" | "folder" => "file",
        _ => "symbol",
    }
}

fn prompt(s: &UiState, t: &Theme, p: &PromptOverlay, window: (f32, f32)) -> El {
    let ink = Ink::card(t, Part::Prompt, 13.5);
    let field = query_line(t, &p.label, &p.input, "", &p.label, None);
    let doc = drawn(s, "prompt", || PopupData {
        title: p.title.clone(),
        query: p.input.clone(),
        text: p.hint.clone(),
        selected: -1,
        ..PopupData::default()
    });
    let card = panel_card(t, "prompt-card", card_w(560.0, window.0)).card_look(
        t,
        Part::Prompt,
        motion::MORPH,
    );
    if let Some(doc) = doc {
        let card = card
            .child(field)
            .child(document(s, t, "prompt", 0, &doc, window.1 * 0.5));
        return scrim(t, "overlay-prompt", true).pt(84.0).child(card);
    }
    let card = card
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(ink.label(
                    text(p.title.clone()).shrink().min_w(0.0).truncate(),
                    TextStyle::new(13.5, 650.0),
                    t.text,
                ))
                .child(
                    ink.detail(t, p.hint.clone(), TextStyle::new(11.0, 400.0), t.dim, false)
                        .shrink_by(0.0),
                ),
        )
        .child(field);
    scrim(t, "overlay-prompt", true)
        .pt(drop_of(84.0, window.1))
        .child(card)
}

/// The tone of a command-palette category pill.
fn category_tone(t: &Theme, category: &str) -> Color {
    match category {
        "Theme" => t.keyword,
        "Keymap" => t.warning,
        "Search" => t.info,
        "LSP" => t.function,
        "Debug" => t.error,
        "Window" | "View" => t.operator,
        "Editing" => t.success,
        "Plugin" => t.macro_,
        "Environment" => t.accent,
        "File" => t.accent,
        _ => t.muted,
    }
}

/// A small tonal pill naming a command's category.
fn category_pill(t: &Theme, category: &str, ink: Option<Color>) -> El {
    let tone = ink.unwrap_or_else(|| category_tone(t, category));
    let look = t.look(Part::Badge, None);
    el().px(6.0)
        .tall(17.0, &look)
        .radius(5.0)
        .center()
        .shrink_by(0.0)
        .fill(tone.alpha(if t.dark { 0.13 } else { 0.11 }))
        .wear(&look)
        .child(
            text(category.to_owned())
                .font(look.font(TextStyle::new(10.0, 600.0)))
                .color(tone)
                .ink(&look)
                .nowrap(),
        )
}

/// A crisp color dot for theme swatches.
fn swatch(t: &Theme, color: u32, size: f32) -> El {
    el().size(size, size)
        .min_w(size)
        .radius(size / 2.0)
        .fill(lin(color))
        .border(1.0, t.text.alpha(0.18))
}

/// The theme picker: a sheet on the right with no scrim, so the editor behind it shows each
/// theme live. Light / Dark / All pills filter it; themes group by family, and every row
/// previews three lines of code on the theme's own background.
fn theme_picker(t: &Theme, p: &ThemePickerOverlay, (width, height): (f32, f32)) -> El {
    let filter = p.filter;
    let shown: Vec<usize> = (0..p.rows.len()).filter(|&i| p.visible(i)).collect();
    let selected_pos = shown.iter().position(|&i| i == p.selected).unwrap_or(0);
    let pill = |key: &str, label: &str, f: ThemeFilter| {
        let on = filter == f;
        motion::quick(
            el().key(key.to_owned())
                .h(22.0)
                .px(10.0)
                .radius(11.0)
                .center()
                .fill(if on { t.raised } else { Color::TRANSPARENT })
                .border(1.0, if on { t.hairline_strong } else { t.hairline })
                .hover_fill(t.raised)
                .on_press(move |s: &mut UiState| s.host.command(UiCommand::FilterThemes(f)))
                .child(
                    text(label.to_owned())
                        .font(TextStyle::new(11.0, 600.0))
                        .color(if on { t.text } else { t.muted }),
                ),
        )
    };
    let look = t.part(Part::Palette);
    let ink = Ink::card(t, Part::Palette, 14.0);
    let mut sheet = col()
        .key("theme-picker-card")
        .w(THEME_SHEET_W.min(width))
        .h_full()
        .px(12.0)
        .py(12.0)
        .gap(8.0)
        .fill(t.float.alpha(0.94))
        .backdrop_blur(24.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.hairline_strong)
        .shadow(0.0, 40.0, t.shadow)
        // It stands at the edge of the window, so only its colours change.
        .dress(&PartStyle {
            fg: look.fg,
            bg: look.bg,
            ..PartStyle::PLAIN
        })
        .on_background_press(|_: &mut UiState| {})
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    ink.label(text("Theme"), TextStyle::new(14.0, 650.0), t.text)
                        .grow(1.0),
                )
                .child(
                    el().key("theme-sheet-close")
                        .size(24.0, 24.0)
                        .radius(6.0)
                        .center()
                        .hover_fill(t.raised)
                        .label("Close")
                        .on_press(|s: &mut UiState| s.host.command(UiCommand::OverlayClose))
                        .child(icons::glyph("x", 13.0, t.dim)),
                ),
        )
        .child(query_line(
            t,
            "theme",
            &p.query,
            &p.status,
            "Theme",
            shown
                .contains(&p.selected)
                .then(|| format!("theme-row-{}", p.selected)),
        ))
        .child(
            row()
                .gap(6.0)
                .child(pill("theme-filter-all", "All", ThemeFilter::All))
                .child(pill("theme-filter-dark", "Dark", ThemeFilter::Dark))
                .child(pill("theme-filter-light", "Light", ThemeFilter::Light)),
        );
    if shown.is_empty() {
        sheet = sheet.child(
            text("No matching themes")
                .font(TextStyle::new(12.5, 400.0))
                .color(t.muted)
                .py(10.0),
        );
    }
    // Reserve room for the header, search, filters and keyboard hints.
    // Count family headings too so the last preview stays on screen.
    let family_of = |i: usize| {
        let r = &p.rows[shown[i]];
        if r.is_custom {
            "Custom"
        } else {
            r.family.as_str()
        }
    };
    let mut count = shown.len().min(7);
    while count > 1 {
        let window = window_of(shown.len(), selected_pos, count);
        let headings = window
            .clone()
            .filter(|&i| i == window.start || family_of(i) != family_of(i - 1))
            .count();
        if 152. + 102. * count as f32 + 26. * headings as f32 <= height {
            break;
        }
        count -= 1;
    }
    let chosen = shown
        .contains(&p.selected)
        .then(|| format!("theme-row-{}", p.selected));
    let mut list = rows(8.0, chosen);
    let mut family = "";
    for pos in window_of(shown.len(), selected_pos, count) {
        let i = shown[pos];
        let r = &p.rows[i];
        let fam = family_of(pos);
        if fam != family {
            family = fam;
            list = list.child(
                text(fam.to_owned())
                    .truncate()
                    .font(TextStyle::new(10.5, 650.0))
                    .color(t.dim)
                    .pt(4.0),
            );
        }
        list = list.child(theme_row(t, r, i, i == p.selected));
    }
    sheet = sheet.children((!shown.is_empty()).then_some(list));
    // A low window needs the room for the rows.
    let hint = (height >= 320.0).then(|| {
        text(if p.sandbox {
            "Sandbox · esc return to draft"
        } else {
            "↑↓ live preview · ⏎ apply · esc revert"
        })
        .font(TextStyle::new(10.5, 450.0))
        .color(t.dim)
        .pt(4.0)
    });
    sheet = sheet.children(hint);
    motion::sheet_in(
        row()
            .key("overlay-theme-picker")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .justify_end()
            .child(sheet),
    )
}

fn theme_row(t: &Theme, r: &ThemeRow, i: usize, sel: bool) -> El {
    let own = Theme::from_palette(&r.palette.unwrap_or_else(|| ThemePalette::named(&r.id)));
    let code = |parts: &[(&str, Color)]| {
        let mut line = row().gap(0.0);
        for (s, c) in parts {
            line = line.child(
                text((*s).to_owned())
                    .font(TextStyle::new(11.0, 450.0).mono())
                    .color(*c)
                    .nowrap(),
            );
        }
        line
    };
    let preview = col()
        .w_full()
        .px(10.0)
        .py(7.0)
        .gap(1.0)
        .radius(7.0)
        .fill(own.bg)
        .border(1.0, own.hairline)
        .child(code(&[
            ("fn ", own.keyword),
            ("greet", own.function),
            ("(name: ", own.text),
            ("&str", own.type_),
            (") {", own.text),
        ]))
        .child(code(&[
            ("    println!(", own.macro_),
            ("\"hi {name}\"", own.string),
            (");", own.text),
            ("  // ", own.comment),
            ("42", own.number),
        ]))
        .child(code(&[("}", own.text)]));
    let dots = row()
        .gap(3.0)
        .center_y()
        .children(r.swatches.iter().map(|c| swatch(t, *c, 8.0)));
    motion::quick(
        col()
            .key(format!("theme-row-{i}"))
            .role("option")
            .a11y_selected(sel)
            .w_full()
            .padding(6.0)
            .gap(6.0)
            .radius(10.0)
            .fill(if sel {
                t.accent_soft
            } else {
                Color::TRANSPARENT
            })
            .border(1.0, if sel { t.accent } else { Color::TRANSPARENT })
            .hover_fill(if sel { t.accent_soft } else { t.raised })
            .on_press(move |s: &mut UiState| s.host.command(UiCommand::OverlayPick(i)))
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        matched(
                            Ink::row(t, Part::Palette, Part::PaletteRow, sel, 12.5).label(
                                text(r.name.clone()),
                                TextStyle::new(12.5, if sel { 650.0 } else { 550.0 }),
                                t.text,
                            ),
                            t,
                            &r.name,
                            &r.matched,
                            sel,
                        )
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                    )
                    .child(dots)
                    .children(r.active.then(|| icons::glyph("check", 13.0, t.success))),
            )
            .child(preview),
    )
}

fn keymap_picker(t: &Theme, p: &KeymapPickerOverlay, window: (f32, f32)) -> El {
    let ink = Ink::card(t, Part::Palette, 13.5);
    let card = bounded(panel_card(t, "keymap-picker-card", card_w(640.0, window.0)))
        .gap(6.0)
        .card_look(t, Part::Palette, motion::MORPH)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .pb(4.0)
                .child(ink.label(
                    text(if p.sandbox {
                        "Keymap home · Sandbox"
                    } else {
                        "Keymap home"
                    }),
                    TextStyle::new(13.5, 650.0),
                    t.text,
                ))
                .child(
                    ink.detail(
                        t,
                        if p.sandbox {
                            "↑↓ select · esc return to draft"
                        } else {
                            "↑↓ select · ⏎ switch · esc close"
                        }
                        .into(),
                        TextStyle::new(11.0, 400.0),
                        t.dim,
                        false,
                    ),
                ),
        );
    let gap = t.part(Part::Palette).gap.map_or(6.0, f32::from);
    let mut list = rows(gap, Some(format!("keymap-row-{}", p.selected)));
    for (i, r) in p.rows.iter().enumerate() {
        let sel = i == p.selected;
        let ink = Ink::row(t, Part::Palette, Part::PaletteRow, sel, 13.5);
        let badge = el()
            .w(56.0)
            .min_w(56.0)
            .h(22.0)
            .radius(6.0)
            .center()
            .fill(if r.active { t.accent_soft } else { t.raised })
            .border(
                1.0,
                if r.active {
                    t.accent
                } else {
                    t.hairline_strong
                },
            )
            .child(
                text(r.badge.clone())
                    .font(TextStyle::new(10.5, 750.0).mono())
                    .color(if r.active { t.accent } else { t.muted })
                    .nowrap(),
            );
        let mut chords = row().gap(5.0).center_y();
        for (j, c) in r.chords.iter().enumerate() {
            chords = chords.child(keycaps(t, c, &format!("keymap-{i}-chord-{j}")));
        }
        let body = col()
            .grow(1.0)
            .min_w(0.0)
            .gap(4.0)
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        ink.label(text(r.label.clone()), TextStyle::new(13.5, 650.0), t.text)
                            .nowrap(),
                    )
                    .children(r.active.then(|| icons::glyph("check", 13.0, t.success))),
            )
            .child(
                ink.detail(
                    t,
                    r.description.clone(),
                    TextStyle::new(11.5, 400.0),
                    t.muted,
                    sel,
                )
                .w_full()
                .min_w(0.0)
                .truncate(),
            )
            .child(chords);
        list = list.child(
            list_row(t, format!("keymap-row-{i}"), sel, i)
                .gap(12.0)
                .row_look(t, Part::PaletteRow, sel)
                // Three lines need their height whatever a one-line row has.
                .min_h(76.0)
                .child(badge)
                .child(body),
        );
    }
    scrim(t, "overlay-keymap-picker", true)
        .pt(drop_of(110.0, window.1))
        .pb(FLOOR)
        .child(card.child(list))
}

/// The open overlay.
pub(crate) fn render_overlay(
    s: &UiState,
    t: &Theme,
    overlay: &UiOverlay,
    cx: &mut Cx<UiState>,
) -> El {
    match overlay {
        UiOverlay::Picker(p) => picker(s, t, p, cx.window_size(), s.metrics().features()),
        UiOverlay::Search(q) => search(t, q, cx.window_size()),
        UiOverlay::Hover(h) => hover(s, t, h, cx),
        UiOverlay::Completion(c) => completion(s, t, c, cx),
        UiOverlay::Prompt(p) => prompt(s, t, p, cx.window_size()),
        UiOverlay::ThemePicker(p) => theme_picker(t, p, cx.window_size()),
        UiOverlay::KeymapPicker(p) => keymap_picker(t, p, cx.window_size()),
        UiOverlay::EnvironmentChooser(p) => environment_chooser(t, p, cx.window_size().0),
        // It says what a file from somewhere else may do.
        UiOverlay::EnvironmentImport(p) => {
            environment_import(&s.plain_theme(), p, cx.window_size().0)
        }
    }
}

/// Small tonal badge used in environment rows and permission summaries.
fn env_badge(t: &Theme, label: &str, tone: Color) -> El {
    el().px(6.0)
        .h(18.0)
        .radius(5.0)
        .center()
        .shrink_by(0.0)
        .fill(tone.alpha(if t.dark { 0.15 } else { 0.12 }))
        .child(
            text(label.to_owned())
                .font(TextStyle::new(10.0, 650.0))
                .color(tone)
                .nowrap(),
        )
}

/// One labeled metadata line inside an environment preview.
fn env_meta_row(t: &Theme, label: &str, value: String) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .items_start()
        .child(
            text(label.to_owned())
                .w(68.0)
                .shrink_by(0.0)
                .font(TextStyle::new(11.0, 600.0).mono())
                .color(t.dim)
                .nowrap(),
        )
        .child(
            text(value)
                .grow(1.0)
                .min_w(0.0)
                .font(TextStyle::new(11.5, 450.0))
                .color(t.text)
                .wrap(),
        )
}

/// Shared static preview card: settings summary + statically proved Morrow plugin permissions.
fn environment_preview_body(t: &Theme, pv: &EnvironmentPreview, key_prefix: &str) -> El {
    let mut body = col()
        .key(format!("{key_prefix}-preview"))
        .w_full()
        .min_w(0.0)
        .gap(8.0);
    if let Some(err) = &pv.error {
        return body.child(
            row()
                .key(format!("{key_prefix}-error"))
                .w_full()
                .min_w(0.0)
                .padding(10.0)
                .gap(8.0)
                .radius(8.0)
                .fill(t.error.alpha(if t.dark { 0.14 } else { 0.10 }))
                .border(1.0, t.error.alpha(0.45))
                .items_start()
                .child(icons::glyph("alert", 14.0, t.error))
                .child(
                    text(err.clone())
                        .grow(1.0)
                        .min_w(0.0)
                        .font(TextStyle::new(12.0, 450.0))
                        .color(t.text)
                        .wrap(),
                ),
        );
    }
    let title_row = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(pv.title.clone())
                .font(TextStyle::new(14.0, 700.0))
                .color(t.text)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(pv.name.clone())
                .font(TextStyle::new(11.5, 500.0).mono())
                .color(t.dim)
                .nowrap(),
        )
        .children((!pv.origin.is_empty()).then(|| env_badge(t, &pv.origin, t.muted)));
    body = body.child(title_row);
    if !pv.description.is_empty() {
        body = body.child(
            text(pv.description.clone())
                .font(TextStyle::new(12.0, 450.0))
                .color(t.muted)
                .min_w(0.0)
                .wrap(),
        );
    }
    let keymap_val = if pv.extra_keybindings > 0 {
        format!("{} (+{} bindings)", pv.keymap, pv.extra_keybindings)
    } else {
        pv.keymap.clone()
    };
    let theme_val = if pv.bundled_themes.is_empty() {
        pv.theme.clone()
    } else {
        format!("{} (bundles: {})", pv.theme, pv.bundled_themes.join(", "))
    };
    let mut meta = col()
        .w_full()
        .min_w(0.0)
        .padding(9.0)
        .gap(4.0)
        .radius(8.0)
        .fill(t.bg)
        .border(1.0, t.hairline)
        .child(env_meta_row(t, "theme", theme_val))
        .child(env_meta_row(t, "keymap", keymap_val))
        .child(env_meta_row(
            t,
            "type",
            format!("{} pt · {}% line height", pv.font_size, pv.line_height_pct),
        ))
        .child(env_meta_row(t, "layout", pv.layout.clone()));
    if !pv.shared_modules.is_empty() {
        meta = meta.child(env_meta_row(
            t,
            "modules",
            pv.shared_modules
                .iter()
                .map(|m| format!("shared.{m}"))
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !pv.enabled_plugins.is_empty() {
        meta = meta.child(env_meta_row(t, "plugins", pv.enabled_plugins.join(", ")));
    }
    body = body.child(meta);

    let mut perms = col()
        .key(format!("{key_prefix}-permissions"))
        .w_full()
        .min_w(0.0)
        .padding(9.0)
        .gap(6.0)
        .radius(8.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .justify_between()
                .center_y()
                .child(
                    text("Plugin permissions")
                        .font(TextStyle::new(11.5, 700.0))
                        .color(t.text),
                )
                .child(
                    text("static Morrow check")
                        .font(TextStyle::new(10.5, 500.0))
                        .color(t.dim),
                ),
        );
    if pv.plugins.is_empty() {
        perms = perms.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icons::glyph("circle-check", 13.0, t.success))
                .child(
                    text("No bundled plugins — pure configuration only")
                        .font(TextStyle::new(11.5, 500.0))
                        .color(t.success)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    } else {
        for plugin in &pv.plugins {
            let approval_tone = match plugin.approval.as_str() {
                "approved" => t.success,
                "changed code: asks again" => t.warning,
                _ => t.info,
            };
            let mut block = col().w_full().min_w(0.0).gap(3.0).child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(6.0)
                    .center_y()
                    .child(
                        text(plugin.name.clone())
                            .font(TextStyle::new(12.0, 650.0).mono())
                            .color(t.text)
                            .nowrap(),
                    )
                    .child(env_badge(t, &plugin.approval, approval_tone)),
            );
            if plugin.capabilities.is_empty() {
                block = block.child(
                    text("• Pure plugin (no editor access)")
                        .font(TextStyle::new(11.5, 450.0))
                        .color(t.success)
                        .min_w(0.0)
                        .wrap(),
                );
            } else {
                for cap in &plugin.capabilities {
                    block = block.child(
                        text(format!("• {cap}"))
                            .font(TextStyle::new(11.5, 450.0))
                            .color(t.muted)
                            .min_w(0.0)
                            .wrap(),
                    );
                }
            }
            perms = perms.child(block);
        }
    }
    body.child(perms)
}

/// Native environments chooser: 5 presets + saved profiles, live permission summary, and
/// launch in an isolated window without touching the user's own config.
fn environment_chooser(t: &Theme, p: &EnvironmentChooserOverlay, window_w: f32) -> El {
    let wide = window_w >= 900.0;
    let width = if wide {
        (window_w - 48.0).clamp(620.0, 860.0)
    } else {
        (window_w - 32.0).clamp(320.0, 620.0)
    };
    let selected = p.selected.min(p.rows.len().saturating_sub(1));
    let selected_row = p.rows.get(selected);
    let gallery = selected_row.is_some_and(|r| r.preview.origin == "gallery");
    let can_launch = !p.gallery_pending && selected_row.is_some_and(|r| r.preview.error.is_none());

    let header = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .pb(4.0)
        .child(icons::glyph("layers", 15.0, t.accent))
        .child(
            text("Environments")
                .font(TextStyle::new(14.5, 700.0))
                .color(t.text)
                .nowrap(),
        )
        .children((!p.status.is_empty()).then(|| env_badge(t, &p.status, t.muted)))
        .child(el().grow(1.0).min_w(0.0))
        .child(
            text(if wide {
                "↑↓ preview · Enter choose · Esc close"
            } else {
                ""
            })
            .font(TextStyle::new(10.5, 450.0))
            .color(t.dim)
            .nowrap(),
        )
        .child(
            el().key("environment-chooser-close")
                .size(24.0, 24.0)
                .radius(6.0)
                .center()
                .hover_fill(t.raised)
                .label("Close")
                .on_press(|s: &mut UiState| s.host.command(UiCommand::OverlayClose))
                .child(icons::glyph("x", 13.0, t.dim)),
        );

    let mut list = col()
        .key("environment-list")
        .min_w(0.0)
        .gap(3.0)
        .scroll(ScrollSpec::default());
    if wide {
        list = list.w(290.0).max_h(440.0);
    } else {
        list = list.w_full().max_h(190.0);
    }
    for (i, r) in p.rows.iter().enumerate() {
        let sel = i == selected;
        let badge_tone = if r.running_here {
            t.success
        } else if r.has_profile {
            t.accent
        } else {
            t.muted
        };
        let mut head = row()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .center_y()
            .child(
                text(r.title.clone())
                    .font(TextStyle::new(13.0, if sel { 700.0 } else { 550.0 }))
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(env_badge(t, &r.badge, badge_tone));
        if r.running_here {
            head = head.child(env_badge(t, "running", t.success));
        } else if r.current_setup {
            head = head.child(env_badge(t, "active", t.info));
        }
        list = list.child(motion::quick(
            col()
                .key(format!("environment-row-{i}"))
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .gap(3.0)
                .radius(8.0)
                .fill(if sel { t.accent_soft } else { t.raised })
                .border(1.0, if sel { t.accent } else { t.hairline })
                .hover_border(if sel { t.accent } else { t.hairline_strong })
                .on_press(move |s: &mut UiState| {
                    s.host.command(UiCommand::EnvironmentSelect(i));
                })
                .child(head)
                .child(
                    text(r.description.clone())
                        .font(TextStyle::new(11.0, 450.0))
                        .color(t.muted)
                        .w_full()
                        .min_w(0.0)
                        .truncate(),
                ),
        ));
    }

    let mut detail = col()
        .min_w(0.0)
        .gap(8.0)
        .max_h(440.0)
        .scroll(ScrollSpec::default());
    if wide {
        detail = detail.grow(1.0);
    } else {
        detail = detail.w_full();
    }
    if let Some(r) = selected_row {
        detail = detail.child(environment_preview_body(t, &r.preview, "environment"));
    }

    let body = if wide {
        row()
            .w_full()
            .min_w(0.0)
            .gap(12.0)
            .items_start()
            .child(list)
            .child(detail)
    } else {
        col()
            .w_full()
            .min_w(0.0)
            .gap(10.0)
            .child(list)
            .child(detail)
    };

    let launch_btn = if can_launch {
        modal_button(
            t,
            "environment-launch",
            if gallery {
                if selected_row.is_some_and(|r| r.has_profile) {
                    "Save as…"
                } else {
                    "Install profile  ⏎"
                }
            } else if wide {
                "Launch in isolated window  ⏎"
            } else {
                "Launch isolated"
            },
            Some(t.success),
            match selected_row {
                Some(r) if gallery => UiCommand::InstallGalleryProfile(r.name.clone()),
                _ => UiCommand::EnvironmentLaunch(selected),
            },
        )
    } else {
        el().key("environment-launch")
            .px(14.0)
            .py(7.0)
            .radius(8.0)
            .fill(t.raised)
            .border(1.0, t.hairline)
            .child(
                text(if p.gallery_pending {
                    "Checking…"
                } else {
                    "Launch in isolated window"
                })
                .font(TextStyle::new(12.5, 600.0))
                .color(t.dim),
            )
    };

    let footer = row()
        .w_full()
        .min_w(0.0)
        .pt(6.0)
        .gap(10.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline)
        .child(
            text(if gallery {
                "Review permissions above. Installing only saves a profile."
            } else {
                "Your own config stays untouched."
            })
            .grow(1.0)
            .min_w(0.0)
            .font(TextStyle::new(11.0, 450.0))
            .color(t.dim)
            .wrap(),
        )
        .child(modal_button(
            t,
            "environment-gallery",
            if gallery { "Presets  G" } else { "Gallery  G" },
            None,
            UiCommand::BrowseEnvironments,
        ))
        .child(launch_btn);

    let card = panel_card(t, "environment-chooser-card", width)
        .padding(14.0)
        .gap(10.0)
        .child(header)
        .child(body)
        .child(footer);

    scrim(t, "overlay-environment-chooser", true)
        .pt(56.0)
        .child(card)
}

/// Confirmation screen when opening a local `.zeile-env.json` bundle: shows the profile
/// name and static permission summary without running any code, and lets the user launch
/// in an isolated window, import as a profile, or open the raw JSON file.
fn environment_import(t: &Theme, p: &EnvironmentImportOverlay, window_w: f32) -> El {
    let width = (window_w - 40.0).clamp(340.0, 640.0);
    let can_confirm =
        p.error.is_none() && p.preview.is_some() && !p.name_exists && p.name_error.is_none();

    let header = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(icons::glyph("file-json", 16.0, t.accent))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text("Import environment bundle")
                        .font(TextStyle::new(15.0, 700.0))
                        .color(t.text),
                )
                .child(
                    text(p.source_path.clone())
                        .font(TextStyle::new(11.0, 450.0).mono())
                        .color(t.dim)
                        .min_w(0.0)
                        .truncate_head(),
                ),
        )
        .child(env_badge(t, "nothing ran", t.success))
        .child(
            el().key("environment-import-close")
                .size(24.0, 24.0)
                .radius(6.0)
                .center()
                .hover_fill(t.raised)
                .label("Close")
                .on_press(|s: &mut UiState| s.host.command(UiCommand::OverlayClose))
                .child(icons::glyph("x", 13.0, t.dim)),
        );

    let name_status = if p.name_exists {
        "name taken"
    } else if p.name_error.is_some() {
        "invalid"
    } else {
        "isolated profile"
    };
    let mut name_section = col()
        .key("environment-import-name")
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(query_line(
            t,
            "Profile",
            &p.profile_name,
            name_status,
            "Profile",
            None,
        ));
    if p.name_exists {
        name_section = name_section.child(
            row()
                .key("environment-import-conflict")
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .gap(6.0)
                .radius(6.0)
                .fill(t.warning.alpha(if t.dark { 0.14 } else { 0.12 }))
                .border(1.0, t.warning.alpha(0.45))
                .center_y()
                .child(icons::glyph("alert", 13.0, t.warning))
                .child(
                    text(format!(
                        "Profile “{}” already exists. Type a different name so existing profiles are not overwritten.",
                        p.profile_name
                    ))
                    .grow(1.0)
                    .min_w(0.0)
                    .font(TextStyle::new(11.5, 500.0))
                    .color(t.text)
                    .wrap(),
                ),
        );
    } else if let Some(err) = &p.name_error {
        name_section = name_section.child(
            text(err.clone())
                .font(TextStyle::new(11.5, 500.0))
                .color(t.warning)
                .wrap(),
        );
    } else if p.error.is_none() {
        name_section = name_section.child(
            text(format!(
                "Saves into isolated profile “{}”. Your own config is never overwritten.",
                p.profile_name
            ))
            .font(TextStyle::new(11.0, 450.0))
            .color(t.dim)
            .wrap(),
        );
    }

    let mut content = col()
        .w_full()
        .min_w(0.0)
        .max_h(360.0)
        .gap(8.0)
        .scroll(ScrollSpec::default());
    if let Some(err) = &p.error {
        content = content.child(
            col()
                .key("environment-import-error")
                .w_full()
                .min_w(0.0)
                .padding(10.0)
                .gap(6.0)
                .radius(8.0)
                .fill(t.error.alpha(if t.dark { 0.14 } else { 0.10 }))
                .border(1.0, t.error.alpha(0.45))
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .items_start()
                        .child(icons::glyph("alert", 14.0, t.error))
                        .child(
                            text(err.clone())
                                .grow(1.0)
                                .min_w(0.0)
                                .font(TextStyle::new(12.0, 500.0))
                                .color(t.text)
                                .wrap(),
                        ),
                )
                .child(
                    text("No code from this file ran. You can still open it as raw JSON to inspect or edit it.")
                        .font(TextStyle::new(11.0, 450.0))
                        .color(t.muted)
                        .wrap(),
                ),
        );
    } else if let Some(pv) = &p.preview {
        content = content.child(environment_preview_body(t, pv, "environment-import"));
    }

    let save_btn = if can_confirm {
        modal_button(
            t,
            "environment-import-save",
            "Import profile",
            None,
            UiCommand::EnvironmentImportSave,
        )
    } else {
        el().key("environment-import-save")
            .px(12.0)
            .py(7.0)
            .radius(8.0)
            .fill(t.raised)
            .border(1.0, t.hairline)
            .child(
                text("Import profile")
                    .font(TextStyle::new(12.0, 600.0))
                    .color(t.dim),
            )
    };
    let launch_btn = if can_confirm {
        modal_button(
            t,
            "environment-import-launch",
            "Launch isolated  ⏎",
            Some(t.success),
            UiCommand::EnvironmentImportLaunch,
        )
    } else {
        el().key("environment-import-launch")
            .px(14.0)
            .py(7.0)
            .radius(8.0)
            .fill(t.raised)
            .border(1.0, t.hairline)
            .child(
                text("Launch isolated")
                    .font(TextStyle::new(12.5, 600.0))
                    .color(t.dim),
            )
    };

    let footer = row()
        .w_full()
        .min_w(0.0)
        .pt(6.0)
        .gap(8.0)
        .flex_wrap()
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline)
        .child(modal_button(
            t,
            "environment-import-open-raw",
            "Open raw JSON",
            None,
            UiCommand::EnvironmentImportOpenRaw,
        ))
        .child(el().grow(1.0).min_w(0.0))
        .child(modal_button(
            t,
            "environment-import-cancel",
            "Cancel",
            None,
            UiCommand::OverlayClose,
        ))
        .child(save_btn)
        .child(launch_btn);

    let card = panel_card(t, "environment-import-card", width)
        .padding(16.0)
        .gap(10.0)
        .child(header)
        .children(p.error.is_none().then_some(name_section))
        .child(content)
        .child(footer);

    scrim(t, "overlay-environment-import", true)
        .justify_center()
        .child(card)
}

fn modal_button(t: &Theme, key: &str, label: &str, tone: Option<Color>, cmd: UiCommand) -> El {
    el().key(key.to_owned())
        .px(14.0)
        .py(7.0)
        .radius(8.0)
        .fill(tone.unwrap_or(t.raised))
        .border(1.0, tone.unwrap_or(t.hairline_strong))
        .press_scale(0.96)
        .on_press(move |s: &mut UiState, tx: &mut Tx| {
            let cmd = cmd.clone();
            answer(s, tx, cmd);
        })
        .child(
            text(label)
                .font(TextStyle::new(
                    12.5,
                    if tone.is_some() { 700.0 } else { 600.0 },
                ))
                .color(match tone {
                    Some(c) if c == t.success => t.on_success,
                    Some(_) => t.on_warning,
                    None => t.text,
                }),
        )
}

/// Runs what a button stands for. A yes to a question only counts while the person sees it.
fn answer(s: &mut UiState, tx: &mut Tx, cmd: UiCommand) {
    let kind = match cmd {
        UiCommand::QuitDecision { discard: true } => Kind::Quit,
        UiCommand::CapabilityDecision { approve: true, .. } => Kind::Permission,
        _ => return s.host.command(cmd),
    };
    crate::consent::click(s, tx, kind, move |s, tx| {
        s.host.command(cmd);
        if s.host.quit_requested() {
            tx.quit();
        }
    });
}

/// Confirmation after a vetoed window close while buffers have unsaved changes.
pub(crate) fn quit_modal(t: &Theme, q: &QuitConfirm, window: (f32, f32), more: bool) -> El {
    let card = panel_card(t, "quit-card", 520.0_f32.min(window.0 - 24.0))
        .max_h((window.1 - 24.0).max(0.0))
        .padding(18.0)
        .gap(10.0)
        .border(1.0, t.warning.alpha(0.7))
        .child(
            text(q.title())
                .font(TextStyle::new(16.0, 700.0))
                .color(t.text)
                .shrink_by(0.0),
        )
        .child(
            reading(10.0).key(QUIT_LINES).child(
                text(q.message())
                    .key(QUIT_TEXT)
                    .font(TextStyle::new(12.5, 400.0))
                    .color(t.muted)
                    .wrap_anywhere(),
            ),
        )
        .children(read_on(t, more, "quit"))
        .child(
            row()
                .w_full()
                .shrink_by(0.0)
                .gap(10.0)
                .justify_end()
                .child(modal_button(
                    t,
                    "quit-cancel",
                    "Cancel  esc",
                    None,
                    UiCommand::QuitDecision { discard: false },
                ))
                .child(modal_button(
                    t,
                    "quit-discard",
                    "Discard & Quit  q",
                    Some(t.warning),
                    UiCommand::QuitDecision { discard: true },
                )),
        );
    scrim(t, "overlay-quit", false).justify_center().child(card)
}

/// How wide a column of key hints is as built: a key cap, a gap and its label.
const HINT_W: f32 = 212.0;

/// How wide a column of key hints is in a window `window_w` points wide. It grows with the
/// text, the key caps and the padding, so a rule never leaves only dots of a label.
fn hint_column(t: &Theme, window_w: f32) -> f32 {
    let row = t.look(Part::WhichKeyRow, None);
    let card = t.look(Part::WhichKey, None);
    let key = t.look(Part::Key, None);
    if row.is_plain() && card.is_plain() && key.is_plain() {
        return HINT_W;
    }
    // The room inside the card, whose own width and padding a rule may set too.
    let (style, set) = (card.now(), row.now());
    let edges = style
        .pad_x
        .map_or(16.0, f32::from)
        .max(style.border_width.map_or(1.0, f32::from));
    let sheet = style
        .width
        .map_or(window_w - 32.0, f32::from)
        .min(window_w - 32.0);
    let most = (sheet - 2.0 * edges).max(80.0);
    let points = |v: Option<u16>| v.map_or(0.0, f32::from);
    let wide = set.width.map_or_else(
        || {
            const CAP_W: f32 = 25.0;
            let size = set.size.or(style.size).map_or(12.0, f32::from);
            (HINT_W - CAP_W) * (size / 12.0).max(1.0)
                + CAP_W
                + key.wider(1, 10.5, 5.0, 0, 0.0)
                + 2.0 * (points(set.pad_x) + points(set.border_width))
        },
        f32::from,
    );
    wide.min(most)
}

/// The which-key bottom sheet: the chord typed so far as a breadcrumb (`space › g`), then
/// every key that continues it in columns, groups marked `+label`.
pub(crate) fn whichkey_sheet(s: &UiState, t: &Theme, window: (f32, f32)) -> El {
    let ws = s.host.workspace();
    let km = ws.keymap();
    let typed = km.format_keys(km.pending_keys());
    let hints = ws.pending_hints();
    let groups = group_keys(ws, &typed);
    let is_group = |key: &String| groups.contains(key);
    let doc = drawn(s, "which_key", || PopupData {
        title: km.pending_label().unwrap_or_default().to_owned(),
        query: typed.clone(),
        selected: -1,
        ..page(0..hints.len(), hints.len(), 0, |i| {
            let (key, desc) = &hints[i];
            PopupItem {
                label: desc.clone(),
                hint: key.clone(),
                kind: if is_group(key) { "group" } else { "command" }.into(),
                ..PopupItem::default()
            }
        })
    });
    let ink = Ink::card(t, Part::WhichKey, 12.0);
    let mut crumb = row().key("whichkey-crumb").gap(5.0).center_y();
    for (i, k) in typed.split(' ').filter(|k| !k.is_empty()).enumerate() {
        if i > 0 {
            crumb = crumb.child(text("›").font(TextStyle::new(12.0, 500.0)).color(t.dim));
        }
        crumb = crumb.child(keycap(t, k));
    }
    if let Some(label) = km.pending_label().filter(|l| !l.is_empty()) {
        crumb = crumb.child(
            ink.label(text(label), TextStyle::new(12.0, 600.0), t.text)
                .pl(6.0),
        );
    }
    let mut grid = row()
        .key("whichkey-grid")
        .w_full()
        .flex_wrap()
        .gaps(18.0, 4.0);
    let native = if doc.is_none() { 60 } else { 0 };
    let column = hint_column(t, window.0);
    let grown = [Part::WhichKey, Part::WhichKeyRow, Part::Key]
        .iter()
        .any(|&part| !t.look(part, None).is_plain());
    for (key, desc) in hints.iter().take(native) {
        let group = is_group(key);
        let ink = Ink::row(t, Part::WhichKey, Part::WhichKeyRow, false, 12.0);
        grid = grid.child(
            row()
                .key(format!("whichkey-row-{key}"))
                .gap(8.0)
                .center_y()
                .row_look(t, Part::WhichKeyRow, false)
                .w(column)
                .child(keycap(t, key))
                .child(
                    ink.label(
                        text(if group {
                            format!("+{desc}")
                        } else {
                            desc.clone()
                        }),
                        TextStyle::new(12.0, if group { 600.0 } else { 450.0 }),
                        if group { t.accent } else { t.text },
                    )
                    .min_w(0.0)
                    .truncate(),
                ),
        );
    }
    let above = Bars::of(t, false).status + 10.0;
    let most = if grown {
        (window.1 * 0.7).max(120.0)
    } else {
        window.1 - above - FLOOR
    };
    let sheet = col()
        .key("pending-infobox")
        .w_full()
        .max_w(980.0 * (column / HINT_W).max(1.0))
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.float.alpha(0.92))
        .backdrop_blur(22.0)
        .border(1.0, t.hairline_strong)
        .shadow(-6.0, 30.0, t.shadow)
        .dress(t.part(Part::WhichKey))
        .child(crumb);
    let sheet = match doc {
        Some(doc) => {
            let left_out = hints.len().saturating_sub(MAX_POPUP_ITEMS);
            sheet
                .child(document(s, t, "which_key", 0, &doc, window.1 * 0.5))
                .children((left_out > 0).then(|| {
                    let more = format!("{left_out} more keys");
                    ink.detail(t, more, TextStyle::new(11.0, 450.0), t.dim, false)
                }))
        }
        // Hints that do not fit the window scroll.
        None => sheet.max_h(most).child(
            reading(0.0)
                .key("whichkey-hints")
                .child(grid.shrink_by(0.0)),
        ),
    };
    let anchor = motion::morph_in(
        row()
            .key("pending-anchor")
            .pin(Some(16.0), None, Some(16.0), Some(above))
            .justify_center()
            .child(sheet),
    );
    crate::popup::arriving(anchor, t.part(Part::WhichKey), motion::MORPH)
}

/// Keys that continue the chord `typed` into a further group rather than a command.
fn group_keys(ws: &zeile_core::Workspace, typed: &str) -> Vec<String> {
    let km = ws.keymap();
    let prefix = if typed.is_empty() {
        String::new()
    } else {
        format!("{typed} ")
    };
    let mut out: Vec<String> = Vec::new();
    for (keys, _) in km.bindings(ws.mode()) {
        let text = km.format_keys(&keys);
        let Some(rest) = text.strip_prefix(&prefix) else {
            continue;
        };
        let mut parts = rest.split(' ');
        if let (Some(first), Some(_)) = (parts.next(), parts.next())
            && !out.iter().any(|k| k == first)
        {
            out.push(first.to_owned());
        }
    }
    out
}

/// The key of what a question says when it is too long for its card.
pub(crate) const PROMPT_LINES: &str = "capability-lines";
/// All of the text that scrolls there.
pub(crate) const PROMPT_TEXT: &str = "capability-text";
/// The same for the question before Zeile closes.
pub(crate) const QUIT_LINES: &str = "quit-lines";
pub(crate) const QUIT_TEXT: &str = "quit-message";

/// Text of a question that scrolls when its card is full, so the answers stay in view.
pub(crate) fn reading(gap: f32) -> El {
    col()
        .key(PROMPT_LINES)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .shrink_by(1.0)
        .gap(gap)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(20.0)
        // Another part of it is in sight, so [`crate::consent::watch`] has to see that.
        .on_scroll_offset_state(|_: &mut UiState, _, _| ())
}

/// Under a question whose text was not in sight up to its end.
pub(crate) fn read_on(t: &Theme, more: bool, to: &str) -> Option<El> {
    more.then(|| {
        text(format!("Scroll through all of it to {to}."))
            .key("prompt-more")
            .shrink_by(0.0)
            .font(TextStyle::new(11.5, 600.0))
            .color(t.text)
            .min_w(0.0)
            .wrap()
    })
}

/// What a question says, and the `list` of what a yes allows. In a low window all of it
/// scrolls, in others only the list.
fn prompt_body(window: (f32, f32), gap: f32, says: Vec<El>, list: Vec<El>, t: &Theme) -> El {
    let low = window.1 < 480.0;
    let all = |gap| {
        let all = col().w_full().min_w(0.0).shrink_by(0.0).gap(gap);
        all.key(PROMPT_TEXT)
    };
    let list = (!list.is_empty()).then(|| {
        let area = if low {
            let lines = col().w_full().min_w(0.0).gap(5.0);
            lines.children(list)
        } else {
            let place = reading(0.0).max_h(window.1 * 0.5);
            place.child(all(5.0).children(list))
        };
        area.border(1.0, t.hairline)
            .padding(10.0)
            .radius(8.0)
            .fill(t.raised)
    });
    let says = says.into_iter().map(|e| e.shrink_by(0.0));
    if low {
        return reading(0.0).child(all(gap).children(says).children(list));
    }
    let body = col().w_full().min_w(0.0).min_h(0.0).shrink_by(1.0).gap(gap);
    body.children(says).children(list)
}

/// The question about something an agent made, in the style of the connection prompt.
fn ask_modal(
    t: &Theme,
    p: &CapabilityPrompt,
    ask: &CapabilityAsk,
    window: (f32, f32),
    more: bool,
) -> El {
    let quiet = |line: &str| {
        text(line.to_owned())
            .font(TextStyle::new(12.5, 400.0))
            .color(t.muted)
            .min_w(0.0)
            .wrap_anywhere()
    };
    let head = row()
        .w_full()
        .gap(12.0)
        .items_start()
        .child(
            el().size(36.0, 36.0)
                .radius(10.0)
                .center()
                .shrink_by(0.0)
                .fill(t.agent.alpha(0.16))
                .child(rune::icon(&crate::live::SHIELD, 20.0).color(t.agent)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(ask.title.clone())
                        .key("capability-title")
                        .font(TextStyle::new(16.0, 700.0))
                        .color(t.text)
                        .live_region(rune::LiveRegion::Polite)
                        .min_w(0.0)
                        .wrap_anywhere(),
                )
                .child(quiet(&ask.detail)),
        );
    let line = |line: &String| {
        text(format!("• {line}"))
            .font(TextStyle::new(12.5, 450.0))
            .color(t.text)
            .min_w(0.0)
            .wrap_anywhere()
    };
    let list = p.lines.iter().map(line).collect();
    let button = |key: &'static str, label: &str, approve: bool| {
        let cmd = UiCommand::CapabilityDecision {
            plugin: p.plugin.clone(),
            approve,
        };
        // The choice moves with the keys, so it is drawn here and not by focus.
        let chosen = ask.on_yes == approve && !ask.is_uninvited();
        row()
            .key(key)
            .h(32.0)
            .px(16.0)
            .gap(8.0)
            .radius(8.0)
            .center_y()
            .shrink_by(0.0)
            .fill(if chosen { t.surface_alt } else { t.raised })
            .border(
                if chosen { 2.0 } else { 1.0 },
                if chosen { t.accent } else { t.hairline_strong },
            )
            .hover_fill(t.surface_alt)
            .role("button")
            .label(label.to_owned())
            .on_press(move |s: &mut UiState, tx: &mut Tx| answer(s, tx, cmd.clone()))
            .child(
                text(label.to_owned())
                    .font(TextStyle::new(13.0, 650.0))
                    .color(t.text)
                    .nowrap(),
            )
    };
    let hint = row()
        .key("capability-hint")
        .min_w(0.0)
        .gap(4.0)
        .center_y()
        .child(keycap(t, "tab"))
        .child(quiet("to choose,").pl(3.0).pr(3.0))
        .child(keycap(t, "enter"))
        .child(quiet("to answer.").pl(3.0));
    // In a narrow window the hint has a line of its own above the buttons.
    let (above, beside) = if ask.can_wait {
        (Some(crate::live::question_hint(t, ask.entered, None)), None)
    } else if window.0 < 484.0 {
        (Some(hint), None)
    } else {
        (None, Some(hint.grow(1.0)))
    };
    let deny = button("capability-deny", "Deny", false);
    let foot = row()
        .w_full()
        .shrink_by(0.0)
        .gap(10.0)
        .justify_end()
        .center_y()
        .children(beside)
        .child(if ask.can_wait {
            deny
        } else {
            deny.child(keycap(t, "esc"))
        })
        .child(button("capability-approve", &ask.yes, true))
        // Dim until it takes an answer, so an early key or click is no surprise.
        .opacity(if ask.ready { 1.0 } else { 0.55 });
    let card = panel_card(t, "capability-card", 460.0_f32.min(window.0 - 24.0))
        .max_h(crate::live::question_room(window.1))
        .padding(18.0)
        .gap(14.0)
        .child(prompt_body(window, 14.0, vec![head], list, t))
        .children(read_on(t, more, "approve"))
        .children(above.map(|e| e.shrink_by(0.0)))
        .child(foot);
    let scrim = scrim(t, "overlay-capability", false);
    let scrim = if ask.can_wait {
        scrim
    } else {
        scrim.justify_center()
    };
    let scrim = if ask.is_uninvited() {
        scrim
    } else {
        // Nothing behind it takes a key or a composed word.
        scrim.modal_trap()
    };
    scrim
        .role("alertdialog")
        .label(ask.title.clone())
        .child(card)
}

/// Modal asking the user to approve a plugin's capabilities.
pub(crate) fn capability_modal(
    t: &Theme,
    p: &CapabilityPrompt,
    window: (f32, f32),
    more: bool,
) -> El {
    if let Some(ask) = &p.ask {
        return ask_modal(t, p, ask, window, more);
    }
    let plugin = p.plugin.clone();
    let deny_plugin = p.plugin.clone();
    let says = vec![
        text(if p.expanded {
            format!("“{}” wants more access", p.plugin)
        } else {
            format!("Allow plugin “{}”?", p.plugin)
        })
        .font(TextStyle::new(16.0, 700.0))
        .color(t.text)
        .min_w(0.0)
        .wrap_anywhere(),
        text("Morrow proves statically which editor functions this plugin can reach:")
            .font(TextStyle::new(12.5, 400.0))
            .color(t.muted)
            .wrap_anywhere(),
    ];
    let line = |line: &str, color| {
        text(format!("• {line}"))
            .font(TextStyle::new(12.5, 400.0))
            .color(color)
            .wrap_anywhere()
    };
    let list = if p.lines.is_empty() {
        vec![line("nothing: the plugin is pure", t.success)]
    } else {
        p.lines.iter().map(|l| line(l, t.text)).collect()
    };
    let deny = UiCommand::CapabilityDecision {
        plugin: deny_plugin,
        approve: false,
    };
    let approve = UiCommand::CapabilityDecision {
        plugin,
        approve: true,
    };
    let card = panel_card(t, "capability-card", 520.0_f32.min(window.0 - 24.0))
        .max_h((window.1 - 24.0).max(0.0))
        .padding(18.0)
        .gap(10.0)
        .child(prompt_body(window, 10.0, says, list, t))
        .children(read_on(t, more, "approve"))
        .child(
            text("[a] Approve   [Enter / Esc] Deny (keep previous)")
                .key("capability-keys")
                .shrink_by(0.0)
                .font(TextStyle::new(11.5, 600.0).mono())
                .color(t.dim),
        )
        .child(
            row()
                .w_full()
                .shrink_by(0.0)
                .gap(10.0)
                .justify_end()
                .child(modal_button(t, "capability-deny", "Deny", None, deny))
                .child(modal_button(
                    t,
                    "capability-approve",
                    "Approve",
                    Some(t.success),
                    approve,
                )),
        );
    scrim(t, "overlay-capability", false)
        .justify_center()
        .modal_trap()
        .child(card)
}

#[cfg(test)]
mod tests {
    use super::{VISIBLE_ROWS, completion_icon, window_of};

    #[test]
    fn completion_kinds_map_to_known_icons() {
        for k in ["Function", "struct", "Module", "weird", ""] {
            assert!(crate::icons::lookup(completion_icon(k)).is_some(), "{k}");
        }
    }

    #[test]
    fn list_window_keeps_selection_visible() {
        assert_eq!(window_of(5, 3, VISIBLE_ROWS), 0..5);
        assert_eq!(window_of(100, 0, VISIBLE_ROWS), 0..14);
        assert_eq!(window_of(100, 50, VISIBLE_ROWS), 43..57);
        assert_eq!(window_of(100, 99, VISIBLE_ROWS), 86..100);
    }
}
