//! The look of every popup, and popups a plugin draws.
//!
//! Styles are finished before the first frame that uses them ([`Theme::part`]), so the
//! helpers here only read them. A plugin's popup is a document inside the native card: the
//! card, its place, the keyboard and the text field stay with the editor.

use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rune::tok::TextStyle;
use rune::{Color, El, ScrollSpec, Span, Spring, Tx, col, el, row, text};
use zeile_core::{KeyInput, LogicalKey, PromptKind};
use zeile_protocol::{
    Action, MAX_POPUP_ITEMS, POPUP_DISMISS, POPUP_PICK, Part, PartState, PartStyle, PopupData,
    PopupItem, Rgba, UiDocument,
};

use crate::chrome::{keycap, keycaps};
use crate::host::{PickerOverlay, PickerRow, UiCommand, UiOverlay};
use crate::motion;
use crate::parts::{LetterTag, PartTag};
use crate::state::UiState;
use crate::style::{Dress, paint};
use crate::theme::Theme;

/// The key of the card a plugin's command line is drawn in.
pub(crate) const COMMAND_CARD: &str = "command-line-card";

/// Puts the style of a popup part over its built-in look. Call it after the built-in padding
/// and sizes, so the style has the last word.
pub(crate) trait Popup: Sized {
    /// A floating card that arrives on `spring`.
    fn card_look(self, t: &Theme, part: Part, spring: Spring) -> Self;
    /// A row, at rest or `selected`, and what the pointer does to it.
    fn row_look(self, t: &Theme, part: Part, selected: bool) -> Self;
}

impl Popup for El {
    fn card_look(self, t: &Theme, part: Part, spring: Spring) -> Self {
        let card = self.part_tag(part, None).dress(t.part(part));
        arriving(card, t.part(part), spring)
    }

    fn row_look(mut self, t: &Theme, part: Part, selected: bool) -> Self {
        self = self.part_tag(part, selected.then_some(PartState::Selected));
        let (base, hover) = (t.part(part), t.part_in(part, PartState::Hover));
        let rest = t.part_when(part, PartState::Selected, selected);
        let pressed = t.part_in(part, PartState::Pressed);
        if [base, hover, rest, pressed]
            .iter()
            .all(|s| **s == PartStyle::PLAIN)
        {
            return self;
        }
        // The chosen row looks the same under the pointer.
        let (this, rest) = if selected {
            (self, *rest)
        } else {
            crate::swell::swollen(self, rest, hover)
        };
        // A height is the least a row takes: larger text and borders make it grow.
        let free = PartStyle {
            height: None,
            ..rest
        };
        let mut row = this.dress(&free);
        if let Some(height) = rest.height {
            row = row.min_h(f32::from(height));
        }
        if rest.border_width.is_some_and(|w| w >= 1) && rest.border.is_some() {
            row = row.border_layout();
        }
        if selected {
            if let Some(bg) = rest.bg {
                row = row.hover_fill(paint(bg));
            }
        } else {
            row = over(row, base, hover);
        }
        if let Some(bg) = changed(base.bg, pressed.bg) {
            row = row.press_fill(paint(bg));
        }
        if let Some(border) = changed(base.border, pressed.border) {
            row = room_for_border(row, &rest, pressed).press_border(paint(border));
        }
        if let Some(fg) = changed(base.fg, pressed.fg) {
            row = row.press_color(paint(fg));
        }
        row
    }
}

/// `card` with the speed `style` asks for, where it moves on `spring` without one.
pub(crate) fn arriving(card: El, style: &PartStyle, spring: Spring) -> El {
    match style.motion_ms {
        Some(ms) => card.motion(motion::for_snap(lasting(spring, ms))),
        None => card,
    }
}

/// What `hover` changes about `base`, on a row or a text field.
fn over(mut e: El, base: &PartStyle, hover: &PartStyle) -> El {
    if let Some(bg) = changed(base.bg, hover.bg) {
        e = e.hover_fill(paint(bg));
    }
    if let Some(border) = changed(base.border, hover.border) {
        e = room_for_border(e, base, hover).hover_border(paint(border));
    }
    if let Some(radius) = changed(base.radius, hover.radius) {
        e = e.hover_radius(f32::from(radius));
    }
    if changed(base.fg, hover.fg).is_some() {
        e = e.hover_group();
    }
    e
}

/// A border that only shows in one state needs its width at rest too.
fn room_for_border(e: El, rest: &PartStyle, state: &PartStyle) -> El {
    if rest.border.is_some() {
        return e;
    }
    let width = state.border_width.or(rest.border_width).unwrap_or(1);
    e.border(f32::from(width), Color::TRANSPARENT)
}

fn changed<T: PartialEq + Copy>(base: Option<T>, state: Option<T>) -> Option<T> {
    state.filter(|_| state != base)
}

/// `spring` over `ms` milliseconds; none at all for 0.
fn lasting(spring: Spring, ms: u16) -> Spring {
    if ms == 0 {
        Spring::NONE
    } else {
        Spring::new(f32::from(ms) / 1000.0, spring.bounce)
    }
}

/// How the text of a card or a row looks: the row's own style, then its card's, then the
/// built-in look.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ink {
    fg: Option<Rgba>,
    hover: Option<Rgba>,
    /// The styled size over the built-in one, so quieter text keeps its proportion.
    scale: Option<f32>,
    weight: Option<u16>,
    italic: bool,
}

impl Ink {
    /// For text right on a card whose main text is `size` points.
    pub(crate) fn card(t: &Theme, card: Part, size: f32) -> Self {
        Self::of(t.part(card), &PartStyle::PLAIN, size)
    }

    /// For a row, whose label is `size` points.
    pub(crate) fn row(t: &Theme, card: Part, part: Part, selected: bool, size: f32) -> Self {
        let style = t.part_when(part, PartState::Selected, selected);
        let hover = changed(t.part(part).fg, t.part_in(part, PartState::Hover).fg);
        Self {
            hover: hover.filter(|_| !selected),
            ..Self::of(t.part(card), style, size)
        }
    }

    fn of(card: &PartStyle, own: &PartStyle, size: f32) -> Self {
        Self {
            fg: own.fg.or(card.fg),
            hover: None,
            scale: own.size.or(card.size).map(|s| f32::from(s) / size),
            weight: own.weight,
            italic: own.italic == Some(true),
        }
    }

    /// The colour of an icon or a text that is `built` without a style.
    pub(crate) fn tint(self, built: Color) -> Color {
        self.fg.map_or(built, paint)
    }

    fn scaled(self, font: TextStyle) -> TextStyle {
        match self.scale {
            Some(scale) => TextStyle {
                size: font.size * scale,
                ..font
            },
            None => font,
        }
    }

    /// Main text.
    pub(crate) fn label(self, e: El, font: TextStyle, color: Color) -> El {
        let mut font = self.scaled(font);
        if let Some(weight) = self.weight {
            font.weight = f32::from(weight);
        }
        font.italic |= self.italic;
        self.icon(e.font(font), color)
    }

    /// An icon that follows the text, or the colour of a text.
    pub(crate) fn icon(self, e: El, built: Color) -> El {
        let e = e.color(self.tint(built));
        match self.hover {
            Some(fg) => e.group_color(paint(fg)),
            None => e,
        }
    }

    /// Quiet text beside or under the main text: `popup.detail`.
    pub(crate) fn detail(
        self,
        t: &Theme,
        content: String,
        font: TextStyle,
        built: Color,
        selected: bool,
    ) -> El {
        let style = t.part_when(Part::PopupDetail, PartState::Selected, selected);
        // On a restyled card the built-in grey may be unreadable; a paler main text is not.
        let color = style.fg.map_or_else(
            || {
                self.fg
                    .map_or(built, |fg| paint(fg).alpha(0.72 * f32::from(fg.a) / 255.0))
            },
            paint,
        );
        let whole =
            (*style != PartStyle::PLAIN).then(|| face(Span::new(0, content.len()), style, color));
        let e = text(content)
            .font(self.scaled(font))
            .color(color)
            .part_tag(Part::PopupDetail, selected.then_some(PartState::Selected));
        match whole {
            Some(span) => e.spans(vec![span]),
            None => e,
        }
    }
}

/// The text colour of a palette row whose style also paints its background. Built-in colours
/// could vanish on that, so what the row holds takes this one.
pub(crate) fn row_ink(t: &Theme, selected: bool) -> Option<Color> {
    let row = t.part_when(Part::PaletteRow, PartState::Selected, selected);
    row.bg.and(row.fg).map(paint)
}

/// `label` with the letters that match what was typed: `popup.match`.
pub(crate) fn matched(
    e: El,
    t: &Theme,
    label: &str,
    ranges: &[(usize, usize)],
    selected: bool,
) -> El {
    let state = selected.then_some(PartState::Selected);
    e.spans(match_spans(t, label, ranges, selected))
        .letter_tag(Part::PopupMatch, state, ranges)
}

/// The letters `ranges` of `label` in a palette row that match what was typed: `popup.match`.
fn match_spans(t: &Theme, label: &str, ranges: &[(usize, usize)], selected: bool) -> Vec<Span> {
    let style = t.part_when(Part::PopupMatch, PartState::Selected, selected);
    let ink = row_ink(t, selected).unwrap_or(t.accent);
    ranges
        .iter()
        .filter(|(s, e)| s < e && *e <= label.len())
        .filter(|(s, e)| label.is_char_boundary(*s) && label.is_char_boundary(*e))
        .map(|&(s, e)| face(Span::new(s, e).color(ink).weight(700.0), style, ink))
        .collect()
}

/// `span` with a text style on top. `ink` is the colour the text has without it.
fn face(mut span: Span, style: &PartStyle, ink: Color) -> Span {
    if let Some(fg) = style.fg {
        span = span.color(paint(fg));
    }
    if let Some(bg) = style.bg {
        span = span.bg(paint(bg), 1.0);
    }
    if let Some(weight) = style.weight {
        span = span.weight(f32::from(weight));
    }
    if style.italic == Some(true) {
        span = span.italic();
    }
    if style.underline == Some(true) {
        span = span.underline(style.fg.map_or(ink, paint));
    }
    span
}

/// The field of the palette, the pickers and the prompts, which always has the keyboard.
pub(crate) fn field_look(e: El, t: &Theme) -> El {
    let style = t.part_in(Part::PaletteInput, PartState::Focused);
    let hover = t.part_in(Part::PaletteInput, PartState::Hover);
    let e = e
        .part_tag(Part::PaletteInput, Some(PartState::Focused))
        .dress(style);
    if *hover == PartStyle::PLAIN {
        return e;
    }
    over(e, t.part(Part::PaletteInput), hover)
}

/// How the text of that field looks.
pub(crate) fn field_ink(t: &Theme, size: f32) -> Ink {
    let base = t.part(Part::PaletteInput);
    let style = t.part_in(Part::PaletteInput, PartState::Focused);
    Ink {
        hover: changed(base.fg, t.part_in(Part::PaletteInput, PartState::Hover).fg),
        ..Ink::of(&PartStyle::PLAIN, style, size)
    }
}

/// The open `:` or `/` line, `size` points tall. `squeeze` cuts a long line to its place.
pub(crate) fn command_field(
    s: &UiState,
    t: &Theme,
    size: f32,
    prefix: Color,
    squeeze: bool,
) -> Option<El> {
    let line = s.host.workspace().command_line()?;
    let (sign, name) = match line.kind {
        PromptKind::Command => (":", "Command"),
        PromptKind::Search => ("/", "Search"),
    };
    let ink = Ink {
        weight: t.part(Part::CommandLine).weight,
        ..Ink::card(t, Part::CommandLine, size)
    };
    let typed = ink.label(
        text(format!("{}▏", line.input)).a11y_hidden(),
        TextStyle::new(size, 500.0).mono(),
        t.text,
    );
    let field = row()
        .child(crate::reader::prompt(name, &line.input, None))
        .gap(2.0)
        .center_y()
        .part_tag(Part::CommandLine, None)
        .dress(t.part(Part::CommandLine))
        .child(
            text(sign)
                .font(ink.scaled(TextStyle::new(size, 800.0).mono()))
                .color(prefix),
        );
    Some(if squeeze {
        field.min_w(0.0).child(typed.min_w(0.0).truncate())
    } else {
        field.child(typed.nowrap())
    })
}

/// What the plugin that draws `surface` makes of `data`, or `None` for the native popup.
/// Nothing is gathered while nobody draws it. While a question of the editor or the `:live`
/// field is up every popup is native, so nothing can pose as part of it.
pub(crate) fn drawn(
    s: &UiState,
    surface: &str,
    data: impl FnOnce() -> PopupData,
) -> Option<Rc<UiDocument>> {
    if s.trusted_prompt() || s.live.is_asking() || !s.host.draws_popup(surface) {
        return None;
    }
    s.host.draw_popup(&PopupData {
        surface: surface.into(),
        ..data()
    })
}

/// The `shown` rows of a list of `total`, as a popup gets them.
pub(crate) fn page(
    shown: std::ops::Range<usize>,
    total: usize,
    selected: usize,
    item: impl Fn(usize) -> PopupItem,
) -> PopupData {
    let first = shown.start;
    let shown = shown.take(MAX_POPUP_ITEMS);
    let at = selected.checked_sub(first).filter(|i| *i < shown.len());
    PopupData {
        items: shown.map(item).collect(),
        selected: at.and_then(|i| i64::try_from(i).ok()).unwrap_or(-1),
        first,
        total,
        ..PopupData::default()
    }
}

/// A row of the palette, as a popup gets it.
pub(crate) fn palette_item(r: &PickerRow) -> PopupItem {
    let letters = r.matched.iter().flat_map(|&(start, end)| {
        let part = r.label.get(start..end).unwrap_or_default();
        part.char_indices().map(move |(at, _)| start + at)
    });
    PopupItem {
        label: r.label.clone(),
        detail: r.detail.clone(),
        hint: r.hint.clone(),
        kind: r.category.to_lowercase(),
        matches: letters.collect(),
    }
}

/// A plugin's `doc` for `surface`, scrolling beyond `max_h`. `first` is the place of its
/// first item in the whole list, or the number of the notice it draws.
pub(crate) fn document(
    s: &UiState,
    t: &Theme,
    surface: &str,
    first: usize,
    doc: &UiDocument,
    max_h: f32,
) -> El {
    let t = &t.in_popup(surface);
    let scope = format!("{}{first}:{surface}", crate::panel::POPUP_SCOPE);
    let chosen = doc.nodes.iter().position(|n| n.active);
    if let Some(at) = chosen {
        let row = crate::panel::node_key(&scope, &doc.nodes[at].id, at);
        s.popup_row.replace(Some(row));
    }
    col()
        .key(format!("popup-{surface}-{first}"))
        .w_full()
        .min_w(0.0)
        .max_h(max_h.max(40.0))
        .scroll(ScrollSpec::default())
        // Room for the ring around a focused row, which the scroll area would cut.
        .padding(2.0)
        .child(crate::panel::render_popup(t, &scope, doc, act))
}

/// Keeps the chosen row in sight. A plugin's rows may be taller than the native ones, so the
/// page can be longer than the card.
pub(crate) fn follow_row(s: &mut UiState, tx: &mut Tx) {
    // The frame after this poll draws the row, so look once more when it has. Only a change
    // asks for that, and a still window stays still.
    let version = s.host.version();
    if s.popup_look != version {
        s.popup_look = version;
        let drawn = |surface: &&str| s.host.draws_popup(surface);
        if s.host.overlay().is_some() && ["completion", "command_palette"].iter().any(drawn) {
            tx.wake_after(std::time::Duration::ZERO);
        }
    }
    let row = s.popup_row.borrow();
    if *row != s.followed_popup_row {
        if let Some(row) = &*row {
            tx.scroll_into_view(row.clone());
        }
        s.followed_popup_row.clone_from(&row);
    }
}

/// How long a real name has to stand there before a click counts. The second half of a
/// double click comes sooner.
const READ: Duration = Duration::from_millis(500);

/// A row of a plugin's popup that Zeile shows by its real name.
pub(crate) struct Named {
    surface: &'static str,
    row: u64,
    name: String,
    since: Instant,
}

/// The page of a palette that stays while the row clicked on it is chosen, so that the next
/// click hits the same row.
pub(crate) struct Page {
    first: usize,
    chosen: usize,
    query: String,
}

/// Names shown before this frame count only if it shows them again.
pub(crate) fn begin_frame(s: &UiState) {
    let mut named = s.named_rows.borrow_mut();
    named.swap(0, 1);
    named[0].clear();
}

/// Zeile shows in this frame that `row` of a plugin's popup is really `name`.
fn show_name(s: &UiState, surface: &'static str, row: u64, name: String) {
    let mut named = s.named_rows.borrow_mut();
    let before = named[1]
        .iter()
        .find(|n| (n.surface, n.row, &n.name) == (surface, row, &name));
    let since = before.map_or_else(Instant::now, |n| n.since);
    named[0].push(Named {
        surface,
        row,
        name,
        since,
    });
}

/// Whether a click may run `row`, because its real `name` stood there long enough to be read.
/// What a plugin writes on a row may be anything.
fn was_named(s: &UiState, surface: &str, row: u64, name: &str) -> bool {
    s.named_rows.borrow()[0].iter().any(|n| {
        (n.surface, n.row, n.name.as_str()) == (surface, row, name) && n.since.elapsed() >= READ
    })
}

/// The first row of the palette's page, while a click keeps it in place.
pub(crate) fn held_page(s: &UiState, p: &PickerOverlay, visible: usize) -> Option<Range<usize>> {
    let page = s.popup_page.as_ref()?;
    let same = page.chosen == p.selected && page.query == p.query;
    let rows = page.first..(page.first + visible).min(p.rows.len());
    (same && rows.contains(&p.selected)).then_some(rows)
}

fn pick_command(s: &mut UiState, first: usize, index: usize) {
    let Some(UiOverlay::Picker(p)) = s.host.overlay() else {
        return;
    };
    let Some(row) = p.rows.get(index) else {
        return;
    };
    if p.selected != index {
        s.popup_page = Some(Page {
            first,
            chosen: index,
            query: p.query.clone(),
        });
        s.host.command(UiCommand::OverlaySelect(index));
    } else if was_named(s, "command_palette", index as u64, &row.label) {
        s.host.command(UiCommand::OverlayPick(index));
    }
}

fn pick_in_menu(s: &mut UiState, index: usize) {
    let Some(name) = crate::surface::menu_name(s, index) else {
        return;
    };
    if was_named(s, "context_menu", index as u64, &name) {
        crate::surface::pick_menu(s, index);
    } else if let Some(menu) = &mut s.surface_menu {
        menu.chosen = Some(index);
    }
}

fn pick_toast(s: &mut UiState, index: usize) {
    let Some(name) = crate::toast::action_name(s, index) else {
        return;
    };
    let id = s.host.toast_button(index).id;
    if was_named(s, "toasts", id, &name) {
        s.host.command(UiCommand::ToastAction(id));
    } else {
        s.chosen_toast = Some(id);
    }
}

/// The real `name` of row `row` of a plugin's popup, for a click that is about to run it. It
/// stands outside of whatever the plugin draws, and a click on it does the same as another one
/// on the row.
pub(crate) fn real_name(
    s: &UiState,
    surface: &'static str,
    index: usize,
    row_id: u64,
    name: String,
) -> El {
    let t = &s.plain_theme();
    show_name(s, surface, row_id, name.clone());
    let press = move |s: &mut UiState| match surface {
        "context_menu" => pick_in_menu(s, index),
        _ => pick_toast(s, index),
    };
    let line = row()
        .key(format!("popup-real-name-{surface}-{index}"))
        .w_full()
        .h(NAME_H)
        .px(10.0)
        .gap(8.0)
        .radius(7.0)
        .center_y()
        .fill(t.accent_soft)
        .border(1.0, t.hairline_strong)
        .label(name.clone())
        .on_press(press)
        .child(
            text(name)
                .font(TextStyle::new(12.0, 600.0))
                .color(t.text)
                .min_w(0.0)
                .truncate(),
        );
    el().shrink_by(0.0).radius(7.0).fill(t.float).child(line)
}

/// How tall [`real_name`] is.
pub(crate) const NAME_H: f32 = 28.0;

/// Does what a click on the native row does. The document only says which row it was, and
/// may have shown it as something else. So a row that runs a command first gets its real name
/// from Zeile, and runs when it is clicked again. A completion only inserts text.
fn act(s: &mut UiState, scope: String, action: Action) {
    let Some((first, surface)) = scope
        .strip_prefix(crate::panel::POPUP_SCOPE)
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(first, surface)| Some((first.parse::<usize>().ok()?, surface)))
    else {
        return;
    };
    let picked = match action.name.as_str() {
        POPUP_PICK => usize::try_from(action.int_arg).ok(),
        POPUP_DISMISS => None,
        _ => return,
    };
    match (surface, picked) {
        ("completion", Some(i)) => s.host.command(UiCommand::OverlayPick(first + i)),
        ("command_palette", Some(i)) => pick_command(s, first, first + i),
        ("completion" | "command_palette" | "hover" | "prompt", None) => {
            s.host.command(UiCommand::OverlayClose);
        }
        ("context_menu", Some(i)) => pick_in_menu(s, i),
        ("context_menu", None) => s.surface_menu = None,
        ("toasts", Some(_)) => pick_toast(s, first),
        ("toasts", None) => s.host.command(UiCommand::DismissToast(first)),
        ("which_key" | "command_line", None) => {
            s.host.handle_key(KeyInput::new(LogicalKey::Escape));
        }
        // The native key hints and the `:` line have nothing to click.
        _ => {}
    }
}

/// The real name and shortcut of the chosen command, above a palette a plugin draws. What
/// Enter runs is never up to the plugin to say, so it has the theme without styles, and stands
/// outside the card, where no size of anything can move it.
pub(crate) fn chosen_command(s: &UiState, index: usize, r: &PickerRow) -> El {
    let t = &s.plain_theme();
    show_name(s, "command_palette", index as u64, r.label.clone());
    let line = row()
        .key(format!("picker-row-{index}"))
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(9.0)
        .radius(7.0)
        .center_y()
        .fill(t.accent_soft)
        .role("option")
        .a11y_selected(true)
        .on_press(move |s: &mut UiState| s.host.command(UiCommand::OverlayPick(index)))
        .child(keycap(t, "enter"))
        .child(
            text(r.label.clone())
                .font(TextStyle::new(12.5, 600.0))
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    let keys = (!r.hint.is_empty()).then(|| keycaps(t, &r.hint, "picker-chosen-keys"));
    // The card behind it may have any colour.
    col()
        .w_full()
        .radius(7.0)
        .fill(t.float)
        .child(line.children(keys))
}

/// What a plugin draws for the open `:` or `/` line. The field itself is always native.
pub(crate) fn drawn_command_line(s: &UiState) -> Option<Rc<UiDocument>> {
    let line = s.host.workspace().command_line()?;
    drawn(s, "command_line", || PopupData {
        title: match line.kind {
            PromptKind::Command => "Command",
            PromptKind::Search => "Search",
        }
        .into(),
        query: line.input.clone(),
        selected: -1,
        ..PopupData::default()
    })
}

/// The `:` line in a card over the status line, while a plugin draws it.
pub(crate) fn command_card(s: &UiState, t: &Theme, window: (f32, f32)) -> Option<El> {
    let doc = drawn_command_line(s)?;
    let field = command_field(s, t, 13.0, t.caret, true)?.w_full();
    let card = crate::overlay::panel_card(t, COMMAND_CARD, 560.0_f32.min(window.0 - 24.0))
        .card_look(t, Part::Popup, motion::MORPH)
        .child(field.key("command-line"))
        .child(document(s, t, "command_line", 0, &doc, window.1 * 0.5));
    Some(
        el().key("command-line-anchor")
            .pin(
                Some(12.0),
                None,
                Some(12.0),
                Some(crate::metrics::Bars::of(t, false).status + 10.0),
            )
            .child(row().w_full().justify_center().child(card)),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zeile_protocol::{StyleRule, StyleSheet};

    use super::*;
    use crate::host::{StyleLayer, StyleOwner, StyleStack};
    use crate::style::themed;
    use crate::theme::ThemePalette;

    fn theme(rules: Vec<StyleRule>) -> Theme {
        let sheet = StyleSheet {
            rules,
            ..StyleSheet::default()
        };
        let layers = [StyleLayer {
            owner: StyleOwner::Config,
            sheet: Arc::new(sheet),
        }];
        let stack = StyleStack {
            rev: 1,
            layers: &layers,
        };
        themed(&ThemePalette::dark(), stack)
    }

    #[test]
    fn matching_letters_take_every_property_and_the_chosen_row_its_own() {
        let t = theme(vec![
            StyleRule {
                part: "popup.match".into(),
                fg: "#ff0000".into(),
                bg: "#00ff00".into(),
                weight: 300,
                italic: 1,
                underline: 1,
                ..StyleRule::default()
            },
            StyleRule {
                part: "popup.match".into(),
                state: "selected".into(),
                fg: "#0000ff".into(),
                ..StyleRule::default()
            },
        ]);
        let red = Color::srgb_u8(255, 0, 0);
        let spans = match_spans(&t, "save", &[(0, 2), (9, 12)], false);
        let wanted = Span::new(0, 2)
            .color(red)
            .weight(300.0)
            .italic()
            .underline(red)
            .bg(Color::srgb_u8(0, 255, 0), 1.0);
        assert_eq!(spans, [wanted]);
        let chosen = match_spans(&t, "save", &[(0, 2)], true);
        assert_eq!(chosen[0].color, Some(Color::srgb_u8(0, 0, 255)));

        let plain = Theme::from_palette(&ThemePalette::dark());
        let built = Span::new(0, 2).color(plain.accent).weight(700.0);
        assert_eq!(match_spans(&plain, "save", &[(0, 2)], true), [built]);
    }

    #[test]
    fn matching_letters_stay_readable_on_a_painted_row() {
        let t = theme(vec![StyleRule {
            part: "popup.row".into(),
            state: "selected".into(),
            bg: "$accent".into(),
            fg: "#ffffff".into(),
            ..StyleRule::default()
        }]);
        let color = |selected| match_spans(&t, "save", &[(0, 2)], selected)[0].color;
        assert_eq!(color(true), Some(Color::srgb_u8(255, 255, 255)));
        assert_eq!(color(false), Some(t.accent));
    }

    #[test]
    fn a_row_gets_what_its_card_says_unless_it_says_otherwise() {
        let size = |part: &str, size| StyleRule {
            part: part.into(),
            size,
            fg: "#ff0000".into(),
            ..StyleRule::default()
        };
        let font = TextStyle::new(10.0, 400.0);
        let of = |rules| {
            let t = theme(rules);
            let ink = Ink::row(&t, Part::Completion, Part::CompletionRow, false, 10.0);
            (ink.scaled(font).size, ink.tint(Color::WHITE))
        };
        let red = Color::srgb_u8(255, 0, 0);
        assert_eq!(of(vec![size("completion", 20)]), (20.0, red));
        let both = vec![size("completion", 20), size("completion.row", 15)];
        assert_eq!(of(both), (15.0, red));
        assert_eq!(of(Vec::new()), (10.0, Color::WHITE));
    }

    #[test]
    fn letters_that_match_are_given_as_byte_offsets() {
        let row = PickerRow {
            label: "größe".into(),
            matched: vec![(1, 4), (4, 6)],
            ..PickerRow::default()
        };
        assert_eq!(palette_item(&row).matches, [1, 2, 4]);
    }

    #[test]
    fn a_page_says_where_it_is_and_never_holds_too_much() {
        let item = |i: usize| PopupItem {
            label: i.to_string(),
            ..PopupItem::default()
        };
        let data = page(10..24, 40, 12, item);
        assert_eq!((data.first, data.total, data.selected), (10, 40, 2));
        assert_eq!(data.items[2].label, "12");
        let many = page(0..60, 60, 50, item);
        assert_eq!((many.items.len(), many.selected), (MAX_POPUP_ITEMS, -1));
    }
}
