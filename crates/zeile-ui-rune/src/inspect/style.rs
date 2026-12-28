//! The Style view of inspect mode: point at a part of the editor, see what it looks like and
//! who decided that, and change it in place.
//!
//! A click opens a card for the part. Every property shows its finished value and the layer it
//! comes from, with the values it covers struck through. What the person changes goes to their
//! own layer above all sessions: moving a control only previews, letting go makes one change
//! in the timeline, and Escape takes the preview back.
//!
//! The card has two more pages: every part ([`list`]), for what nobody can point at, and the
//! named colours ([`tokens`]) that the theme and all rules use.

mod list;
mod sample;
mod tokens;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::tok::TextStyle;
use rune::{
    Color, Cursor, Cx, Drag, El, KeyEvent, Phase, Picked, ScrollSpec, TextEdit, Tx, col,
    edit_access, el, row, text, text_input,
};
use zeile_core::PaneId;
use zeile_protocol::{
    Part, PartState, PartStyle, Prop, Rgba, Shape, StyleRule, StyleSheet, THEME_TOKENS,
    rule_literal,
};

use super::Hit;
use crate::host::{StyleLayer, StyleOwner, UiCommand};
use crate::icons;
use crate::live::{LiveCmd, StyleEdit, pressable};
use crate::motion;
use crate::parts::{LetterMark, PartMark, Spot, part_of_key, spots};
use crate::state::UiState;
use crate::style::{Colours, paint};
use crate::theme::{Theme, from_hsl, to_hsl};

pub(super) use list::on_key;

/// The card with the values. Its key starts like everything inspect mode draws.
pub(super) const CARD: &str = "inspect-style-card";
const FIELD: &str = "inspect-style-field";
const EDITOR: &str = "inspect-style-editor";
const CARD_W: f32 = 320.0;
/// Theme colours on offer for one click.
const SWATCHES: &[&str] = &[
    "text",
    "muted",
    "dim",
    "accent",
    "success",
    "warning",
    "error",
    "info",
    "keyword",
    "type",
    "function",
    "string",
    "number",
    "comment",
    "bg",
    "surface",
    "raised",
    "border",
    "selection",
    "agent",
];

/// The part the card is about, with the parts around it.
#[derive(Debug, Clone, PartialEq)]
struct Pinned {
    /// Innermost first. Never empty.
    spots: Vec<Spot>,
    /// The chosen one.
    at: usize,
    state: Option<PartState>,
}

impl Pinned {
    fn new(spots: Vec<Spot>, at: usize) -> Self {
        let mark = spots[at].mark;
        Self {
            spots,
            at,
            state: mark.state.filter(|s| mark.part.states().contains(s)),
        }
    }

    fn part(&self) -> Part {
        self.spots[self.at].mark.part
    }
}

/// What the card shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Page {
    /// The values of the chosen part.
    #[default]
    Part,
    /// Every part there is.
    Parts,
    /// Every named colour.
    Colours,
}

/// What a control of the card changes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Slot {
    /// A property of the part in the card.
    Prop(Prop),
    /// A named colour.
    Token(Rc<str>),
}

impl Slot {
    /// How a person reads it.
    fn name(&self) -> String {
        match self {
            Self::Prop(prop) => prop.id().to_owned(),
            Self::Token(name) => format!("${name}"),
        }
    }
}

/// What [`bring_into_sight`] saw the last time.
#[derive(Debug, Default, PartialEq)]
struct Last {
    focus: Option<String>,
    open: Option<Slot>,
}

#[derive(Default)]
pub(crate) struct StyleView {
    on: Cell<bool>,
    page: Cell<Page>,
    /// What filters the list, and the row the arrow keys are on.
    search: TextEdit,
    pick: Cell<usize>,
    /// The parts under the pointer, innermost first.
    hover: RefCell<Vec<Spot>>,
    pinned: RefCell<Option<Pinned>>,
    /// The colour whose editor is open.
    open: RefCell<Option<Slot>>,
    /// What the person types for it, and the text it was last compared with.
    field: TextEdit,
    seen: String,
    /// What has a preview on screen.
    trying: RefCell<Option<Slot>>,
    /// Hue, saturation and lightness as last set with a slider: a grey has no hue to read
    /// back.
    hsl: Cell<[f32; 3]>,
    last: Last,
}

impl StyleView {
    pub(super) fn on(&self) -> bool {
        self.on.get()
    }

    pub(super) fn stop(&self) {
        self.on.set(false);
        self.close();
    }

    /// Puts the card away. A preview that is still up goes with the next [`poll`].
    fn close(&self) {
        self.hover.borrow_mut().clear();
        self.pinned.replace(None);
        self.open.replace(None);
        self.page.set(Page::Part);
    }

    /// The keyboard moved the highlight, or the pointer left.
    pub(super) fn step(&self) {
        self.hover.borrow_mut().clear();
    }

    /// Whether the card is on screen.
    pub(super) fn open(&self) -> bool {
        self.pinned.borrow().is_some() || self.page.get() != Page::Part
    }
}

/// Switches between the two views of inspect mode.
pub(super) fn switch(s: &mut UiState, on: bool) {
    take_back(s);
    s.inspect.style.close();
    s.inspect.style.on.set(on);
    s.inspect.set_hover(None);
}

/// Opens the card with every part to choose from.
pub(super) fn show_parts(s: &mut UiState, tx: &mut Tx) {
    // The list starts at the part in the card.
    let at = chosen(s).map_or(0, |(part, _)| list::line_of(part));
    turn_to(s, Page::Parts, tx);
    list::go_to(s, at, tx);
}

/// Opens the card with the named colours.
pub(super) fn show_colours(s: &mut UiState, tx: &mut Tx) {
    turn_to(s, Page::Colours, tx);
}

fn turn_to(s: &mut UiState, page: Page, tx: &mut Tx) {
    take_back(s);
    close_editor(s);
    let view = &mut s.inspect.style;
    view.page.set(page);
    view.search = TextEdit::new("");
    view.pick.set(0);
    let first = if page == Page::Part {
        CARD
    } else {
        list::SEARCH
    };
    tx.focus_when_shown(first, false);
}

fn close_editor(s: &UiState) {
    s.inspect.style.open.replace(None);
}

/// Looks for parts at a point of the window, and shows them or opens the card for them.
pub(super) fn point(x: f32, y: f32, choose: bool, tx: &mut Tx) {
    tx.elements_at(x, y, move |s: &mut UiState, stack, tx: &mut Tx| {
        let (found, row) = parts_at(&stack);
        let Some((pane, char_w)) = row.map(|pane| (pane, s.metrics().char_w)) else {
            return match letters_at(&stack) {
                Some((within, letters)) => letter(x, y, within, letters, found, choose, tx),
                None => settle(s, found, choose),
            };
        };
        // The letter under the pointer, not the gap nearest to it.
        let x = x - char_w / 2.0;
        let within = crate::pane::scroll_key(pane);
        tx.text_at_in(within, x, y, false, move |s: &mut UiState, hit, _| {
            let mut found = found;
            let letter = hit.and_then(|hit| crate::pointer::parts_of_letter(s, pane, &hit));
            if let Some(letter) = letter {
                let rich = !s.pane_meta(pane).fixed_height;
                let base = if rich { Part::Prose } else { Part::Text };
                // The caret and the guides lie in the text and stay in front of it.
                let at = found
                    .iter()
                    .position(|spot| !in_text(spot.mark.part))
                    .unwrap_or(found.len());
                let rect = found.get(at).map_or([0.0; 4], |spot| spot.rect);
                let base = PartMark {
                    part: base,
                    state: None,
                };
                for mark in std::iter::once(base).chain(letter) {
                    let key = None;
                    found.insert(at, Spot { mark, key, rect });
                }
            }
            settle(s, found, choose);
        });
    });
}

/// The topmost label with letters of a part of their own, and the key of what holds it.
fn letters_at(stack: &[Picked]) -> Option<(String, LetterMark)> {
    let shown = || stack.iter().filter(|p| !super::own(p));
    let top = shown().next()?;
    let letters = top.data::<LetterMark>()?;
    let holds = |p: &&Picked| super::within(top.path(), p.path());
    let key = shown().filter(holds).find_map(Picked::key)?;
    Some((key.to_owned(), letters.clone()))
}

/// Adds the part of the letter at a point of the label in `within`, if it has one.
fn letter(
    x: f32,
    y: f32,
    within: String,
    letters: LetterMark,
    mut found: Vec<Spot>,
    choose: bool,
    tx: &mut Tx,
) {
    // About half a letter of a list, so the letter under the pointer is found and not the gap
    // nearest to it.
    const HALF: f32 = 3.0;
    tx.text_at_in(
        within,
        x - HALF,
        y,
        false,
        move |s: &mut UiState, hit, _| {
            let hit = hit.filter(|hit| {
                let on = |&(start, end): &(usize, usize)| (start..end).contains(&hit.offset());
                letters.ranges.iter().any(on)
            });
            if let Some(hit) = hit {
                let spot = Spot {
                    mark: letters.mark,
                    key: None,
                    rect: hit.rect(),
                };
                found.insert(0, spot);
            }
            settle(s, found, choose);
        },
    );
}

/// Parts drawn between the letters rather than around them.
const fn in_text(part: Part) -> bool {
    matches!(part, Part::Caret | Part::IndentGuide)
}

fn settle(s: &mut UiState, mut found: Vec<Spot>, choose: bool) {
    if !s.inspect.active() || !s.inspect.style.on() {
        return;
    }
    // A block caret looks alike in Normal and Select mode.
    let mode = crate::parts::mode_state(s.host.workspace().mode());
    if let Some(caret) = found.first_mut().filter(|f| f.mark.part == Part::Caret)
        && caret.mark.state != Some(PartState::Inactive)
        && mode.is_some()
    {
        caret.mark.state = mode;
    }
    s.inspect.set_hover(found.first().map(hit_of));
    s.inspect.style.hover.replace(found);
    if choose {
        pin_hovered(s);
    }
}

/// What the highlight says about a part.
fn hit_of(spot: &Spot) -> Hit {
    Hit {
        target: spot.mark.part.id().to_owned(),
        node: spot.mark.state.map_or("", PartState::id).to_owned(),
        rect: spot.rect,
    }
}

/// Opens the card for what is highlighted.
pub(super) fn pin_hovered(s: &mut UiState) {
    let mut found = s.inspect.style.hover.borrow().clone();
    if found.is_empty() {
        // The keyboard steps through regions, which name themselves by their key.
        let hit = s.inspect.hover();
        found.extend(hit.and_then(|hit| {
            let part = part_of_key(&hit.node).or_else(|| Part::from_id(&hit.target))?;
            Some(Spot {
                mark: PartMark { part, state: None },
                key: Some(hit.node),
                rect: hit.rect,
            })
        }));
    }
    if found.is_empty() {
        return;
    }
    take_back(s);
    close_editor(s);
    s.inspect.style.page.set(Page::Part);
    s.inspect.style.pinned.replace(Some(Pinned::new(found, 0)));
}

/// The parts at a point, and the pane if it is over the text of one.
fn parts_at(stack: &[Picked]) -> (Vec<Spot>, Option<PaneId>) {
    let shown: Vec<&Picked> = stack.iter().filter(|p| !super::own(p)).collect();
    let Some(top) = shown.first() else {
        return (Vec::new(), None);
    };
    let around: Vec<&Picked> = shown
        .iter()
        .copied()
        .filter(|p| super::within(top.path(), p.path()))
        .collect();
    let pane = top.path().split('/').find_map(pane_of);
    let mut found = Vec::new();
    if pane.is_some() {
        // The caret lies beside the text it is in, so it is around nothing.
        let tagged = shown
            .iter()
            .filter_map(|p| Some((p, *p.data::<PartMark>()?)));
        found.extend(
            tagged
                .filter(|(_, mark)| in_text(mark.part))
                .map(|(p, mark)| Spot {
                    mark,
                    key: p.key().map(str::to_owned),
                    rect: p.rect(),
                }),
        );
        found.truncate(1);
    }
    let layered = found.first().map(|spot: &Spot| spot.mark.part);
    let rest = spots(&around);
    found.extend(
        rest.into_iter()
            .filter(|spot| Some(spot.mark.part) != layered),
    );
    (found, pane)
}

fn pane_of(key: &str) -> Option<PaneId> {
    Some(PaneId(key.strip_prefix("pane-scroll-")?.parse().ok()?))
}

/// Everything that sets `prop` for `part` in `state`, the winner first.
#[derive(Debug, Clone, PartialEq)]
struct Found {
    value: String,
    layer: usize,
    part: Part,
    state: Option<PartState>,
}

fn found(layers: &[StyleLayer], part: Part, state: Option<PartState>, prop: Prop) -> Vec<Found> {
    let parent = part.parent();
    // As the cascade of the style table: the more exact rule first, then the later layer.
    let targets = [
        state.map(|_| (part, state)),
        state.and(parent).map(|p| (p, state)),
        Some((part, None)),
        parent.map(|p| (p, None)),
    ];
    let mut all = Vec::new();
    for (part, state) in targets.into_iter().flatten() {
        let named = state.map_or("", PartState::id);
        for (layer, held) in layers.iter().enumerate().rev() {
            for rule in held.sheet.rules.iter().rev() {
                if rule.part == part.id()
                    && rule.state == named
                    && let Some(value) = rule.get(prop)
                {
                    all.push(Found {
                        value,
                        layer,
                        part,
                        state,
                    });
                }
            }
        }
    }
    all
}

/// A finished value as a rule writes it.
fn finished(style: &PartStyle, prop: Prop) -> Option<String> {
    let color = |c: Option<Rgba>| c.map(|c| c.to_string());
    let number = |n: Option<u16>| n.map(|n| n.to_string());
    let flag = |b: Option<bool>| b.map(|b| u8::from(b).to_string());
    match prop {
        Prop::Fg => color(style.fg),
        Prop::Bg => color(style.bg),
        Prop::Border => color(style.border),
        Prop::BorderWidth => number(style.border_width),
        Prop::Radius => number(style.radius),
        Prop::PadX => number(style.pad_x),
        Prop::PadY => number(style.pad_y),
        Prop::Gap => number(style.gap),
        Prop::Width => number(style.width),
        Prop::Height => number(style.height),
        Prop::Size => number(style.size),
        Prop::Weight => number(style.weight),
        Prop::Italic => flag(style.italic),
        Prop::Underline => flag(style.underline),
        Prop::Opacity => style.opacity.map(|n| n.to_string()),
        Prop::Spacing => number(style.spacing),
        Prop::Shape => style.shape.map(|s| s.id().to_owned()),
        Prop::MotionMs => number(style.motion_ms),
    }
}

/// Where a number starts when nobody set it.
#[allow(clippy::cast_possible_truncation)]
fn resting(prop: Prop, rect: [f32; 4]) -> i64 {
    let start = match prop {
        // A part that is not on screen has no size to start from.
        Prop::Width if rect[2] <= 0.0 => 320,
        Prop::Height if rect[3] <= 0.0 => 28,
        Prop::Width => rect[2].round() as i64,
        Prop::Height => rect[3].round() as i64,
        Prop::Size => 13,
        Prop::Weight => 400,
        Prop::Opacity => 100,
        Prop::Radius | Prop::PadX | Prop::PadY | Prop::Gap => 4,
        Prop::MotionMs => 120,
        _ => 0,
    };
    let (min, max) = prop.range().unwrap_or((0, 0));
    start.clamp(min, max)
}

const fn step(prop: Prop) -> i64 {
    match prop {
        Prop::Weight => 100,
        Prop::MotionMs => 10,
        _ => 1,
    }
}

/// The value after dragging `dx` points along a control `width` wide. The whole range fits,
/// but a point never moves more than one step: sizes stay easy to hit.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn dragged(prop: Prop, start: f32, dx: f32, width: f32) -> i64 {
    let (min, max) = prop.range().unwrap_or((0, 0));
    let step = step(prop) as f32;
    let per_point = ((max - min) as f32 / width.max(1.0)).min(step);
    let value = ((start + dx * per_point) / step).round() * step;
    (value as i64).clamp(min, max)
}

/// What the person set for `part` in `state`, with a preview if one is up.
fn own_rule(s: &UiState, part: Part, state: Option<PartState>) -> StyleRule {
    let named = state.map_or("", PartState::id);
    let layers = s.host.style().layers;
    let own = layers.iter().find(|l| l.owner.is_person());
    own.and_then(|l| {
        let mut rules = l.sheet.rules.iter();
        rules.find(|r| r.part == part.id() && r.state == named)
    })
    .cloned()
    .unwrap_or_else(|| StyleRule {
        part: part.id().to_owned(),
        state: named.to_owned(),
        ..StyleRule::default()
    })
}

fn paused(s: &UiState) -> bool {
    s.host.live().is_some_and(|live| live.paused)
}

fn send(s: &mut UiState, edit: StyleEdit) {
    s.host
        .command(UiCommand::Live(LiveCmd::Style(Box::new(edit))));
}

/// Takes a preview back. Returns whether there was one.
fn take_back(s: &mut UiState) -> bool {
    let had = s.inspect.style.trying.take().is_some();
    if had {
        send(s, StyleEdit::Preview(None));
    }
    had
}

/// Whether `slot` has a preview on screen.
fn tries(s: &UiState, slot: &Slot) -> bool {
    s.inspect.style.trying.borrow().as_ref() == Some(slot)
}

/// Shows `value` for `slot`, or makes it a change. `None` takes away what the person set.
fn change(s: &mut UiState, slot: &Slot, value: Option<&str>, commit: bool) {
    if paused(s) {
        return;
    }
    // The preview of something else must not slip into this change.
    if !tries(s, slot) {
        take_back(s);
    }
    let edit = match slot {
        Slot::Prop(prop) => {
            let Some((part, state)) = chosen(s) else {
                return;
            };
            let mut rule = own_rule(s, part, state);
            if rule.set(*prop, value).is_err() || rule.validate().is_err() {
                return;
            }
            if commit {
                StyleEdit::Set(rule)
            } else {
                StyleEdit::Preview(Some(rule))
            }
        }
        Slot::Token(name) => {
            if value.is_some_and(|value| !tokens::fits(s, name, value)) {
                return;
            }
            let (name, value) = (name.to_string(), value.unwrap_or_default().to_owned());
            if commit {
                StyleEdit::SetToken { name, value }
            } else {
                StyleEdit::PreviewToken { name, value }
            }
        }
    };
    s.inspect
        .style
        .trying
        .replace((!commit).then(|| slot.clone()));
    send(s, edit);
}

fn chosen(s: &UiState) -> Option<(Part, Option<PartState>)> {
    let pinned = s.inspect.style.pinned.borrow();
    pinned.as_ref().map(|p| (p.part(), p.state))
}

/// The colour a control starts from: as a rule wrote it, and finished.
fn color_now(s: &UiState, slot: &Slot) -> (String, Option<Rgba>) {
    let prop = match slot {
        Slot::Prop(prop) => *prop,
        Slot::Token(name) => return tokens::now(s, name),
    };
    let Some((part, state)) = chosen(s) else {
        return (String::new(), None);
    };
    let stack = s.host.style();
    let written = found(stack.layers, part, state, prop).into_iter().next();
    let style = *s.theme().styles.get(part, state);
    let color = match prop {
        Prop::Fg => style.fg,
        Prop::Bg => style.bg,
        _ => style.border,
    };
    (written.map(|f| f.value).unwrap_or_default(), color)
}

/// Shows the value of the open colour in its text field.
fn fill_field(s: &mut UiState) {
    let Some(slot) = s.inspect.style.open.borrow().clone() else {
        return;
    };
    let (written, _) = color_now(s, &slot);
    let view = &mut s.inspect.style;
    if view.field.text != written {
        let focused = view.field.focused;
        view.field = TextEdit::new(&written);
        view.field.focused = focused;
    }
    view.seen = written;
}

/// Whether `value` is a colour that exists: `#rrggbb`, `$name` or `$name/40`.
fn is_color(s: &UiState, value: &str) -> bool {
    let Some(token) = value.strip_prefix('$') else {
        return Rgba::parse(value).is_some();
    };
    let (name, percent) = token.split_once('/').unwrap_or((token, "100"));
    let mut layers = s.host.style().layers.iter();
    percent.parse::<u8>().is_ok_and(|p| p <= 100)
        && (THEME_TOKENS.contains(&name) || layers.any(|l| l.sheet.tokens.contains_key(name)))
}

/// Whether `value` is a colour that `slot` can take.
fn fits(s: &UiState, slot: &Slot, value: &str) -> bool {
    is_color(s, value)
        && match slot {
            Slot::Prop(_) => true,
            Slot::Token(name) => tokens::fits(s, name, value),
        }
}

/// Scrolls the card to the control the keyboard reached, and to an editor that opened. Moving
/// the focus alone does not.
fn bring_into_sight(s: &mut UiState, tx: &mut Tx) {
    let now = Last {
        focus: tx.focused().map(str::to_owned),
        open: s.inspect.style.open.borrow().clone(),
    };
    let last = std::mem::replace(&mut s.inspect.style.last, now);
    let now = &s.inspect.style.last;
    if now.open.is_some() && now.open != last.open {
        tx.scroll_into_view(EDITOR);
    } else if now.focus != last.focus
        && tx.focus_within(CARD)
        && let Some(focus) = &now.focus
    {
        tx.scroll_into_view(focus.clone());
    }
}

/// Runs with the app's poll: previews what is typed, and drops a preview that nobody can see
/// or take back any more, as when a permission prompt ended the mode.
pub(crate) fn poll(s: &mut UiState, tx: &mut Tx) -> bool {
    if !s.inspect.active() || !s.inspect.style.open() {
        s.inspect.style.last = Last::default();
        return take_back(s);
    }
    bring_into_sight(s, tx);
    let Some(slot) = s.inspect.style.open.borrow().clone() else {
        return false;
    };
    let typed = s.inspect.style.field.text.trim().to_owned();
    if typed == s.inspect.style.seen {
        return false;
    }
    if fits(s, &slot, &typed) {
        change(s, &slot, Some(&typed), false);
    } else {
        take_back(s);
    }
    s.inspect.style.seen = typed;
    true
}

/// Makes what is typed a change, if it is a colour.
fn submit(s: &mut UiState) {
    let Some(slot) = s.inspect.style.open.borrow().clone() else {
        return;
    };
    let typed = s.inspect.style.field.text.trim().to_owned();
    if fits(s, &slot, &typed) && (color_now(s, &slot).0 != typed || tries(s, &slot)) {
        change(s, &slot, Some(&typed), true);
    }
}

/// `Escape`, one step at a time: the preview, the open colour, the list, the card. `false`
/// when there is nothing left to close.
pub(super) fn escape(s: &mut UiState, tx: &mut Tx) -> bool {
    if take_back(s) {
        fill_field(s);
    } else if let Some(open) = s.inspect.style.open.take() {
        match open {
            // The field above the list goes on with the arrow keys.
            Slot::Token(_) => tx.focus_when_shown(list::SEARCH, false),
            // Back to the row it opened from, for `Tab`.
            Slot::Prop(prop) => tx.focus_when_shown(color_key(prop), false),
        }
    } else {
        let view = &s.inspect.style;
        if !view.open() {
            return false;
        }
        if view.page.get() != Page::Part && chosen(s).is_some() {
            turn_to(s, Page::Part, tx);
        } else {
            view.close();
            tx.blur();
        }
    }
    true
}

/// The rectangle of the part in the card, where it is drawn now. `None` for one that is not
/// on screen, as far as anybody knows.
fn pinned_rect(s: &UiState, spot: &Spot, cx: &Cx<UiState>) -> Option<[f32; 4]> {
    let now = spot.key.as_ref().and_then(|key| cx.window_layout(key));
    now.or_else(|| (spot.rect[2] > 0.0).then_some(spot.rect))
        .or_else(|| list::place(s, cx, spot.mark.part))
}

/// The outline of the chosen part and its card.
pub(super) fn draw(s: &UiState, mut root: El, cx: &Cx<UiState>) -> El {
    let view = &s.inspect.style;
    if !view.open() {
        return root;
    }
    // Its own look must not depend on what is being restyled.
    let t = s.plain_theme();
    let pinned = view.pinned.borrow();
    let held = pinned.as_ref();
    let rect = held.and_then(|p| pinned_rect(s, &p.spots[p.at], cx));
    if let Some([x, y, w, h]) = rect {
        let outline = el()
            .key("inspect-style-pin")
            .absolute(x, y)
            .size(w.max(1.0), h.max(1.0))
            .radius(3.0)
            .border(1.5, t.accent);
        root = root.child(outline);
    }
    if view.page.get() == Page::Parts
        && let Some(part) = list::pointed_at(s)
        && let Some(rect) = list::place(s, cx, part)
    {
        let hit = Hit {
            target: part.id().to_owned(),
            node: String::new(),
            rect,
        };
        root = root.child(super::highlight(&t, &hit));
    }
    root.child(card(s, &t, held, rect, cx.window_size()))
}

fn small(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight)
}

fn card(
    s: &UiState,
    t: &Theme,
    pinned: Option<&Pinned>,
    rect: Option<[f32; 4]>,
    window: (f32, f32),
) -> El {
    // Beside the part rather than over it.
    let right = rect.is_none_or(|r| r[0] + r[2] / 2.0 < window.0 / 2.0);
    let left = if right {
        (window.0 - CARD_W - 12.0).max(0.0)
    } else {
        12.0
    };
    let page = s.inspect.style.page.get();
    let (label, content) = match pinned {
        Some(pinned) if page == Page::Part => (
            format!("Style of {}", pinned.part().id()),
            values(s, t, pinned, rect),
        ),
        _ if page == Page::Colours => ("Named colours".to_owned(), tokens::page(s, t)),
        _ => ("Every part".to_owned(), list::page(s, t)),
    };
    col()
        .key(CARD)
        .absolute(left, 48.0)
        .w(CARD_W)
        .max_h((window.1 - 48.0 - 84.0).max(120.0))
        .padding(12.0)
        .gap(9.0)
        .radius(12.0)
        .fill(t.float)
        .border(1.0, t.hairline_strong)
        .shadow(18.0, 44.0, t.shadow)
        .cursor(Cursor::Default)
        .focusable(true)
        .no_focus_ring()
        .label(label)
        // A press beside a control is for the card, not for the editor under it.
        .on_background_press(|_: &mut UiState| {})
        .child(pages(t, page, pinned.is_some()))
        .children(content)
}

/// The pages of the card, and the way out of it.
fn pages(t: &Theme, page: Page, pinned: bool) -> El {
    row()
        .key("inspect-style-pages")
        .w_full()
        .gap(4.0)
        .center_y()
        .shrink_by(0.0)
        .children(pinned.then(|| {
            let key = "inspect-style-page-part".to_owned();
            chip(t, key, "This part", page == Page::Part, |s, tx| {
                turn_to(s, Page::Part, tx);
            })
        }))
        .child(chip(
            t,
            "inspect-style-page-parts".to_owned(),
            "All parts",
            page == Page::Parts,
            show_parts,
        ))
        .child(chip(
            t,
            "inspect-style-page-colours".to_owned(),
            "Colours",
            page == Page::Colours,
            show_colours,
        ))
        .child(el().grow(1.0))
        .child(
            pressable(el().key("inspect-style-close"), t)
                .size(20.0, 20.0)
                .radius(6.0)
                .center()
                .shrink_by(0.0)
                .hover_fill(t.raised)
                .label("Close")
                .on_press(|s: &mut UiState| {
                    take_back(s);
                    s.inspect.style.close();
                })
                .child(icons::glyph("x", 12.0, t.muted)),
        )
}

/// The page of one part: what it is, its states, and every value.
fn values(s: &UiState, t: &Theme, pinned: &Pinned, rect: Option<[f32; 4]>) -> Vec<El> {
    let part = pinned.part();
    let layers = s.host.style().layers;
    let theme = s.theme();
    let style = theme.styles.get(part, pinned.state);
    let locked = paused(s);
    let own = own_rule(s, part, pinned.state);
    let mut values = col()
        .key("inspect-style-values")
        .w_full()
        .min_h(0.0)
        .shrink()
        .gap(7.0)
        .scroll(ScrollSpec::default());
    for prop in part.props() {
        let sources = found(layers, part, pinned.state, *prop);
        values = values.child(property(
            s,
            t,
            &Property {
                prop: *prop,
                now: finished(style, *prop),
                sources: &sources,
                own: own.get(*prop).is_some(),
                at: (part, pinned.state),
                rect: rect.unwrap_or_default(),
                locked,
            },
        ));
    }
    // What the window shows needs no sample.
    let seen = rect.is_some() && pinned.spots[pinned.at].mark.state == pinned.state;
    let start = part.parent();
    let start = start.filter(|p| pinned.spots.iter().all(|spot| spot.mark.part != *p));
    let mut content = vec![heading(t, part)];
    content.extend((pinned.spots.len() > 1 || start.is_some()).then(|| around(t, pinned, start)));
    content.extend((!part.states().is_empty()).then(|| states(t, pinned)));
    content.extend((!seen).then(|| sample::draw(s, t, part, pinned.state)));
    content.extend(locked.then(|| paused_note(t)));
    content.push(values);
    let at = (part, pinned.state);
    let named = pinned.state.map_or("", PartState::id);
    let set = layers
        .iter()
        .filter(|l| l.owner == StyleOwner::Config)
        .flat_map(|l| &l.sheet.rules)
        .any(|r| r.part == part.id() && r.state == named);
    content.extend((set && !locked).then(|| {
        let label = "Remove this rule from config.mr";
        row()
            .w_full()
            .shrink_by(0.0)
            .child(remove_link(t, "rule", label, empty_rule(at).into()))
    }));
    content.push(actions(s, t, &own, locked));
    content
}

fn heading(t: &Theme, part: Part) -> El {
    col()
        .key("inspect-style-head")
        .w_full()
        .gap(2.0)
        .shrink_by(0.0)
        .child(
            text(part.id())
                .key("inspect-style-part")
                .font(small(13.0, 700.0).mono())
                .color(t.text),
        )
        .child(
            text(part.doc())
                .font(small(11.5, 450.0))
                .color(t.muted)
                .wrap(),
        )
}

fn chip(
    t: &Theme,
    key: String,
    label: &str,
    on: bool,
    press: impl Fn(&mut UiState, &mut Tx) + 'static,
) -> El {
    motion::quick(
        pressable(el().key(key), t)
            .h(20.0)
            .px(7.0)
            .radius(6.0)
            .center()
            .shrink_by(0.0)
            .fill(if on { t.accent } else { t.raised })
            .a11y_selected(on)
            .label(label.to_owned())
            .on_press(press)
            .child(
                text(label.to_owned())
                    .font(small(11.0, 600.0))
                    .color(if on { t.on_accent } else { t.muted })
                    .nowrap(),
            ),
    )
}

/// The parts around the one that was pointed at, to go up to one of them, and the part that
/// its look starts from.
fn around(t: &Theme, pinned: &Pinned, start: Option<Part>) -> El {
    // One alone says no more than the heading.
    let several = if pinned.spots.len() > 1 {
        &pinned.spots[..]
    } else {
        &[]
    };
    let chips = several.iter().enumerate().map(|(i, spot)| {
        let id = spot.mark.part.id();
        chip(
            t,
            format!("inspect-style-at-{i}"),
            id,
            i == pinned.at,
            move |s, _| {
                take_back(s);
                close_editor(s);
                let mut pinned = s.inspect.style.pinned.borrow_mut();
                if let Some(held) = pinned.take() {
                    *pinned = Some(Pinned::new(held.spots, i));
                }
            },
        )
    });
    row()
        .key("inspect-style-around")
        .w_full()
        .gap(4.0)
        .center_y()
        .flex_wrap()
        .shrink_by(0.0)
        .children(chips)
        .children(start.into_iter().flat_map(|part| {
            let words = text("starts from")
                .font(small(11.0, 450.0))
                .color(t.muted)
                .px(2.0);
            let key = "inspect-style-start".to_owned();
            let up = chip(t, key, part.id(), false, move |s, _| {
                take_back(s);
                close_editor(s);
                let mut pinned = s.inspect.style.pinned.borrow_mut();
                if let Some(mut held) = pinned.take() {
                    let state = held.state.filter(|state| part.states().contains(state));
                    held.spots.push(list::unseen(part));
                    let at = held.spots.len() - 1;
                    *pinned = Some(Pinned {
                        state,
                        ..Pinned::new(held.spots, at)
                    });
                }
            });
            [words, up]
        }))
}

fn states(t: &Theme, pinned: &Pinned) -> El {
    let all = std::iter::once(None).chain(pinned.part().states().iter().copied().map(Some));
    let chips = all.map(|state| {
        let name = state.map_or("always", PartState::id);
        let key = format!("inspect-style-state-{name}");
        chip(t, key, name, state == pinned.state, move |s, _| {
            take_back(s);
            if let Some(pinned) = &mut *s.inspect.style.pinned.borrow_mut() {
                pinned.state = state;
            }
            fill_field(s);
        })
    });
    row()
        .key("inspect-style-states")
        .w_full()
        .gap(4.0)
        .flex_wrap()
        .shrink_by(0.0)
        .children(chips)
}

fn paused_note(t: &Theme) -> El {
    row()
        .key("inspect-style-paused")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text("Live changes are paused, so nothing here can change.")
                .font(small(11.5, 500.0))
                .color(t.warning)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
        .child(button(
            t,
            "inspect-style-resume",
            "Resume",
            "",
            true,
            |s, _| {
                s.host.command(UiCommand::Live(LiveCmd::Resume));
            },
        ))
}

/// What the row of one property shows.
struct Property<'a> {
    prop: Prop,
    now: Option<String>,
    /// The winner first.
    sources: &'a [Found],
    /// The person set it themselves.
    own: bool,
    at: (Part, Option<PartState>),
    rect: [f32; 4],
    locked: bool,
}

/// One property: its control, where the value comes from, and what that covers.
fn property(s: &UiState, t: &Theme, p: &Property) -> El {
    let prop = p.prop;
    let id = prop.id();
    let control = match prop {
        Prop::Fg | Prop::Bg | Prop::Border => color_button(s, t, p),
        Prop::Shape => {
            let shapes = Shape::ALL.iter().map(|shape| (shape.id(), shape.id()));
            choices(t, p, shapes)
        }
        Prop::Italic | Prop::Underline => choices(t, p, [("0", "off"), ("1", "on")]),
        _ => number(t, p),
    };
    let clear = p.own && !p.locked;
    let line = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(id)
                .font(small(11.5, 550.0).mono())
                .color(if p.now.is_some() { t.text } else { t.muted })
                .w(88.0)
                .shrink_by(0.0)
                .help(prop.doc()),
        )
        .child(el().grow(1.0).min_w(0.0).child(control))
        .child(if clear {
            clear_button(t, id, Slot::Prop(prop))
        } else {
            el().size(18.0, 18.0).shrink_by(0.0)
        });
    // Several rules for the same place go together, so one button is enough.
    let mut offered = p.locked;
    let sources = p.sources.iter().enumerate().map(|(i, source)| {
        let owner = &s.host.style().layers[source.layer].owner;
        let from = from_words(s, owner, source, p.at);
        let line = if i == 0 {
            source_line(t, format!("inspect-style-from-{id}"), None, &from)
        } else {
            let key = format!("inspect-style-over-{id}-{}", i - 1);
            source_line(t, key, Some(&source.value), &from)
        };
        let here = *owner == StyleOwner::Config && (source.part, source.state) == p.at;
        if !here || std::mem::replace(&mut offered, true) {
            return line.pl(96.0);
        }
        let mut rule = empty_rule(p.at);
        rule.clear.push(id.to_owned());
        row()
            .w_full()
            .pl(96.0)
            .gap(6.0)
            .center_y()
            .child(line.min_w(0.0))
            .child(remove_link(t, id, "Remove", rule.into()))
    });
    let slot = Slot::Prop(prop);
    let open = s.inspect.style.open.borrow().as_ref() == Some(&slot);
    col()
        .key(format!("inspect-style-prop-{id}"))
        .w_full()
        .shrink_by(0.0)
        .gap(1.0)
        .child(line)
        .children(sources)
        .children(open.then(|| {
            let now = p.now.as_deref().and_then(Rgba::parse);
            color_editor(s, t, &slot, now)
        }))
}

fn clear_button(t: &Theme, id: &str, slot: Slot) -> El {
    pressable(el().key(format!("inspect-style-clear-{id}")), t)
        .size(18.0, 18.0)
        .radius(5.0)
        .center()
        .shrink_by(0.0)
        .hover_fill(t.raised)
        .label(format!("Take back {}", slot.name()))
        .on_press(move |s: &mut UiState| {
            change(s, &slot, None, true);
            fill_field(s);
        })
        .child(icons::glyph("x", 10.0, t.muted))
}

fn empty_rule((part, state): (Part, Option<PartState>)) -> StyleRule {
    StyleRule {
        part: part.id().to_owned(),
        state: state.map_or("", PartState::id).to_owned(),
        ..StyleRule::default()
    }
}

/// What a button takes out of `config.mr`.
struct Gone(StyleSheet);

impl From<StyleRule> for Gone {
    fn from(rule: StyleRule) -> Self {
        Self(StyleSheet {
            rules: vec![rule],
            ..StyleSheet::default()
        })
    }
}

/// Takes `gone` out of the person's `config.mr`. Unlike the `x` beside a value it is about
/// the file, so it says so in words.
fn remove_link(t: &Theme, id: &str, label: &'static str, Gone(gone): Gone) -> El {
    let help = "Take this out of your config.mr. The file changes at once.";
    pressable(el().key(format!("inspect-style-unset-{id}")), t)
        .h(15.0)
        .px(4.0)
        .radius(4.0)
        .center()
        .shrink_by(0.0)
        .hover_fill(t.raised)
        .label(format!("Remove {id} from config.mr"))
        .help(help)
        .on_press(move |s: &mut UiState| {
            take_back(s);
            let gone = Box::new(gone.clone());
            s.host.command(UiCommand::Live(LiveCmd::Unset(gone)));
            fill_field(s);
        })
        .child(
            text(label)
                .font(small(10.5, 600.0))
                .color(t.accent)
                .nowrap(),
        )
}

/// Who a value is from, or a `covered` value, struck through, with who it is from.
fn source_line(t: &Theme, key: String, covered: Option<&str>, from: &str) -> El {
    let label = covered.map_or_else(|| from.to_owned(), |value| format!("{value}  {from}"));
    let line = text(label)
        .key(key)
        .font(small(10.5, 500.0))
        .color(if covered.is_some() { t.dim } else { t.muted })
        .truncate();
    match covered {
        Some(value) => line.strike(0, value.len(), None),
        None => line,
    }
}

/// Who a value comes from, and through which part and state if it was not set right here.
fn from_words(
    s: &UiState,
    owner: &StyleOwner,
    source: &Found,
    (part, state): (Part, Option<PartState>),
) -> String {
    let who = owner_words(s, owner);
    if (source.part, source.state) == (part, state) {
        return who;
    }
    let state = source.state.map(|s| format!(":{}", s.id()));
    format!("{who} · {}{}", source.part.id(), state.unwrap_or_default())
}

fn owner_words(s: &UiState, owner: &StyleOwner) -> String {
    match owner {
        StyleOwner::Theme(name) => format!("theme {name}"),
        StyleOwner::Config => "config.mr".to_owned(),
        StyleOwner::Plugin(name) => format!("plugin {name}"),
        owner if owner.is_person() => "you".to_owned(),
        StyleOwner::Live(id) => {
            let clients = s.host.live().map(|live| live.clients.as_slice());
            let mut clients = clients.unwrap_or_default().iter();
            let client = clients.find(|c| c.session == *id);
            client.map_or_else(|| "a live session".to_owned(), |c| c.name.clone())
        }
    }
}

fn value_text(t: &Theme, now: Option<&str>) -> El {
    text(now.unwrap_or("built in").to_owned())
        .font(small(11.5, 550.0).mono())
        .color(if now.is_some() { t.text } else { t.dim })
        .nowrap()
}

/// A number to drag sideways, or to step with the arrow keys and the two buttons.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn number(t: &Theme, p: &Property) -> El {
    let prop = p.prop;
    let id = prop.id();
    let slot = Slot::Prop(prop);
    let (min, max) = prop.range().unwrap_or((0, 0));
    let now = p.now.as_ref().and_then(|n| n.parse::<i64>().ok());
    let start = now.unwrap_or_else(|| resting(prop, p.rect));
    let share = now.map_or(0.0, |n| (n - min) as f32 / (max - min).max(1) as f32);
    let mut track = el()
        .key(format!("inspect-style-number-{id}"))
        .grow(1.0)
        .min_w(0.0)
        .h(22.0)
        .radius(5.0)
        .clip_rounded(5.0)
        .fill(t.surface_alt)
        .role("slider")
        .label(id)
        .range_value(start as f64, min as f64, max as f64)
        .range_step(step(prop) as f64)
        .child(
            el().absolute(0.0, 0.0)
                .h_full()
                .w_frac(share.clamp(0.0, 1.0))
                .fill(t.accent.alpha(0.28)),
        )
        .child(
            row()
                .pin(Some(8.0), Some(0.0), Some(0.0), Some(0.0))
                .center_y()
                .child(value_text(t, p.now.as_deref())),
        );
    let by = move |s: &mut UiState, steps: i64| {
        let next = (start + steps * step(prop)).clamp(min, max);
        if Some(next) != now {
            change(s, &Slot::Prop(prop), Some(&next.to_string()), true);
        }
    };
    if !p.locked {
        track = track
            .cursor(Cursor::ResizeEw)
            .focusable(true)
            .keyboard_focus_only()
            .focus_ring(1.5, 0.0, t.accent)
            .on_step(move |s: &mut UiState, steps: i32, _: &mut Tx| by(s, i64::from(steps)))
            .on_step_limit(move |s: &mut UiState, to_max: bool, _: &mut Tx| {
                let next = if to_max { max } else { min };
                change(s, &Slot::Prop(prop), Some(&next.to_string()), true);
            })
            .on_drag(move |s: &mut UiState, d: &mut Drag, _: &mut Tx| {
                if d.phase == Phase::Down {
                    take_back(s);
                    d.data = start as f32;
                    return;
                }
                if d.cancelled() {
                    take_back(s);
                    return;
                }
                let next = dragged(prop, d.data, d.dx, d.w).to_string();
                match d.phase {
                    // A press that goes nowhere changes nothing.
                    Phase::Move => change(s, &slot, Some(&next), false),
                    _ if tries(s, &slot) => {
                        change(s, &slot, Some(&next), true);
                    }
                    _ => {}
                }
            });
    }
    let nudge = |name: &str, sign: &str, steps: i64| {
        let e = pressable(el().key(format!("inspect-style-{name}-{id}")), t)
            .size(20.0, 22.0)
            .radius(5.0)
            .center()
            .shrink_by(0.0)
            .fill(t.raised)
            .label(format!("{name} {id}"))
            .child(
                text(sign.to_owned())
                    .font(small(12.0, 600.0))
                    .color(t.muted),
            );
        if p.locked {
            e
        } else {
            e.on_press(move |s: &mut UiState| by(s, steps))
        }
    };
    row()
        .w_full()
        .gap(4.0)
        .center_y()
        .child(track)
        .child(nudge("less", "−", -1))
        .child(nudge("more", "+", 1))
}

/// One of a few values.
fn choices(
    t: &Theme,
    p: &Property,
    all: impl IntoIterator<Item = (&'static str, &'static str)>,
) -> El {
    let (prop, locked) = (p.prop, p.locked);
    let chips = all.into_iter().map(|(value, name)| {
        let key = format!("inspect-style-pick-{}-{value}", prop.id());
        let on = p.now.as_deref() == Some(value);
        chip(t, key, name, on, move |s, _| {
            if !locked {
                change(s, &Slot::Prop(prop), Some(value), true);
            }
        })
    });
    row().w_full().gap(4.0).flex_wrap().children(chips)
}

fn color_key(prop: Prop) -> String {
    format!("inspect-style-color-{}", prop.id())
}

/// The colour as it is, which opens its editor.
fn color_button(s: &UiState, t: &Theme, p: &Property) -> El {
    let prop = p.prop;
    let color = p.now.as_deref().and_then(Rgba::parse);
    let slot = Slot::Prop(prop);
    let open = s.inspect.style.open.borrow().as_ref() == Some(&slot);
    // Reads as it was written: a name says more than its colour.
    let written = p.sources.first().map(|f| f.value.as_str());
    let shown = written.filter(|_| p.now.is_some()).or(p.now.as_deref());
    let mut button = pressable(row().key(color_key(prop)), t)
        .w_full()
        .h(22.0)
        .px(4.0)
        .gap(7.0)
        .radius(5.0)
        .center_y()
        .fill(if open { t.raised } else { t.surface_alt })
        .label(format!("{} {}", prop.id(), shown.unwrap_or("built in")))
        .child(swatch(t, color, 14.0))
        .child(value_text(t, shown));
    if !p.locked {
        button = button.on_press(move |s: &mut UiState, tx: &mut Tx| {
            // A colour can be typed or pasted right away.
            if toggle_editor(s, &slot) {
                tx.focus_when_shown(FIELD, false);
            }
        });
    }
    button
}

/// Opens the editor of a colour, or closes it. Returns whether it is open now.
fn toggle_editor(s: &mut UiState, slot: &Slot) -> bool {
    take_back(s);
    let shut = s.inspect.style.open.borrow().as_ref() != Some(slot);
    let view = &s.inspect.style;
    view.open.replace(shut.then(|| slot.clone()));
    fill_field(s);
    shut
}

fn swatch(t: &Theme, color: Option<Rgba>, size: f32) -> El {
    el().size(size, size)
        .radius(4.0)
        .shrink_by(0.0)
        .border(1.0, t.hairline_strong)
        .fill(color.map_or(Color::TRANSPARENT, paint))
}

/// Everything to choose a colour with: its text, the colours of the theme, and sliders.
fn color_editor(s: &UiState, t: &Theme, slot: &Slot, now: Option<Rgba>) -> El {
    let view = &s.inspect.style;
    let typed = view.field.text.trim();
    let wrong = !typed.is_empty() && !fits(s, slot, typed);
    let field = text_input(&view.field, small(12.0, 500.0).mono())
        .key(FIELD)
        .single_line()
        .w_full()
        .min_w(0.0)
        .color(t.text)
        .caret(t.accent, t.selection)
        .placeholder("#rrggbb, $accent or $accent/40", t.dim)
        .label(format!("{} as text", slot.name()))
        .max_len(64)
        .no_focus_ring()
        .on_edit(edit_access(|s: &mut UiState| &mut s.inspect.style.field))
        .on_submit(|s: &mut UiState, _: &mut Tx| submit(s))
        .on_input_key(|_: &mut UiState, _: &KeyEvent, _: &mut Tx| false);
    let field = row()
        .w_full()
        .h(26.0)
        .px(8.0)
        .radius(6.0)
        .center_y()
        .fill(t.surface_alt)
        .border(1.0, if wrong { t.error } else { t.hairline_strong })
        .child(el().grow(1.0).min_w(0.0).child(field));
    let colours = colours(s);
    // The colours of the theme, then those the layers named themselves.
    let own = tokens::added(s);
    let names = SWATCHES.iter().copied().chain(own.iter().map(|n| &**n));
    let names = names.filter(|name| !matches!(slot, Slot::Token(own) if **own == **name));
    let tokens = names.filter_map(|name| {
        let color = colours.get(name)?;
        let (slot, value) = (slot.clone(), format!("${name}"));
        Some(
            pressable(el().key(format!("inspect-style-token-{name}")), t)
                .size(20.0, 20.0)
                .center()
                .radius(5.0)
                .label(value.clone())
                .help(value.clone())
                .on_press(move |s: &mut UiState| {
                    change(s, &slot, Some(&value), true);
                    fill_field(s);
                })
                .child(swatch(t, Some(color), 18.0)),
        )
    });
    let now = now.unwrap_or_else(|| colours.get("accent").unwrap_or(Rgba::from_rgb(0)));
    col()
        .key(EDITOR)
        .w_full()
        .mt(5.0)
        .gap(7.0)
        .child(field)
        .child(row().w_full().gap(4.0).flex_wrap().children(tokens))
        .children(
            [Tone::Hue, Tone::Saturation, Tone::Lightness, Tone::Opacity]
                .map(|tone| tone_slider(s, t, slot, now, tone)),
        )
}

/// The colours as rules get them, with every `$name` a layer gave another value.
fn colours(s: &UiState) -> Colours {
    Colours::of(&s.host.theme(), s.host.style())
}

/// How far an arrow key moves a tone.
const TONE_STEP: f32 = 0.02;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Hue,
    Saturation,
    Lightness,
    Opacity,
}

impl Tone {
    const fn name(self) -> &'static str {
        match self {
            Self::Hue => "hue",
            Self::Saturation => "saturation",
            Self::Lightness => "lightness",
            Self::Opacity => "opacity",
        }
    }

    /// Where `color` lies on the slider, from 0 to 1.
    fn of(self, [h, s, l]: [f32; 3], alpha: u8) -> f32 {
        match self {
            Self::Hue => h / 360.0,
            Self::Saturation => s,
            Self::Lightness => l,
            Self::Opacity => f32::from(alpha) / 255.0,
        }
    }

    /// The colour with this tone moved to `at`.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn put(self, [h, s, l]: [f32; 3], alpha: u8, at: f32) -> ([f32; 3], u8) {
        match self {
            // The end of the circle is its start.
            Self::Hue => ([(at * 360.0).min(359.0), s, l], alpha),
            Self::Saturation => ([h, at, l], alpha),
            Self::Lightness => ([h, s, at], alpha),
            Self::Opacity => ([h, s, l], (at * 255.0).round() as u8),
        }
    }
}

fn color_of([h, s, l]: [f32; 3], a: u8) -> Rgba {
    Rgba {
        a,
        ..Rgba::from_rgb(from_hsl(h, s, l))
    }
}

/// `value` with another opacity. A named colour keeps its name.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn faded(written: &str, color: Rgba, at: f32) -> String {
    match written.strip_prefix('$') {
        Some(token) => {
            let name = token.split('/').next().unwrap_or(token);
            match (at * 100.0).round() as u8 {
                100.. => format!("${name}"),
                percent => format!("${name}/{percent}"),
            }
        }
        None => color.to_string(),
    }
}

/// The value of `slot` with `tone` moved to `at`.
fn toned(s: &UiState, slot: &Slot, now: Rgba, tone: Tone, at: f32) -> ([f32; 3], String) {
    let (hsl, a) = tone.put(s.inspect.style.hsl.get(), now.a, at.clamp(0.0, 1.0));
    let color = color_of(hsl, a);
    let value = if tone == Tone::Opacity {
        faded(&color_now(s, slot).0, color, at.clamp(0.0, 1.0))
    } else {
        color.to_string()
    };
    (hsl, value)
}

fn tone_slider(s: &UiState, t: &Theme, slot: &Slot, now: Rgba, tone: Tone) -> El {
    const STOPS: u8 = 24;
    let (h, sat, l) = to_hsl(now.rgb());
    let held = s.inspect.style.hsl.get();
    let same = color_of(held, now.a) == now;
    let hsl = if same { held } else { [h, sat, l] };
    let at = tone.of(hsl, now.a).clamp(0.0, 1.0);
    let stops = (0..STOPS).map(|i| {
        let (hsl, a) = tone.put(hsl, now.a, (f32::from(i) + 0.5) / f32::from(STOPS));
        // The other sliders show the colour without its opacity.
        let a = if tone == Tone::Opacity { a } else { 255 };
        el().grow(1.0).h_full().fill(paint(color_of(hsl, a)))
    });
    let thumb = row()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center_y()
        .child(el().grow(at).min_w(0.0))
        .child(
            el().size(8.0, 16.0)
                .radius(3.0)
                .shrink_by(0.0)
                .fill(t.text)
                .border(1.0, t.bg),
        )
        .child(el().grow(1.0 - at).min_w(0.0));
    row()
        .key(format!("inspect-style-tone-{}", tone.name()))
        .w_full()
        .h(18.0)
        .center_y()
        .cursor(Cursor::ResizeEw)
        .role("slider")
        .label(tone.name())
        .range_value(f64::from(at), 0.0, 1.0)
        .range_step(f64::from(TONE_STEP))
        .focusable(true)
        .keyboard_focus_only()
        .focus_ring(1.5, 0.0, t.accent)
        .on_step({
            let slot = slot.clone();
            move |s: &mut UiState, steps: i32, _: &mut Tx| {
                s.inspect.style.hsl.set(hsl);
                let to = at + steps as f32 * TONE_STEP;
                let (hsl, value) = toned(s, &slot, now, tone, to);
                change(s, &slot, Some(&value), true);
                s.inspect.style.hsl.set(hsl);
                fill_field(s);
            }
        })
        .on_drag({
            let slot = slot.clone();
            move |s: &mut UiState, d: &mut Drag, _: &mut Tx| {
                if d.phase == Phase::Down {
                    take_back(s);
                    s.inspect.style.hsl.set(hsl);
                }
                if d.cancelled() {
                    take_back(s);
                    fill_field(s);
                    return;
                }
                let (hsl, value) = toned(s, &slot, now, tone, d.x / d.w.max(1.0));
                change(s, &slot, Some(&value), d.phase == Phase::Up);
                s.inspect.style.hsl.set(hsl);
                fill_field(s);
            }
        })
        .child(
            row()
                .w_full()
                .h(8.0)
                .radius(4.0)
                .clip_rounded(4.0)
                .border(1.0, t.hairline)
                .children(stops),
        )
        .child(thumb)
}

fn button(
    t: &Theme,
    key: &'static str,
    label: &'static str,
    help: &'static str,
    on: bool,
    press: impl Fn(&mut UiState, &mut Tx) + 'static,
) -> El {
    let e = pressable(el().key(key), t)
        .h(24.0)
        .px(10.0)
        .radius(7.0)
        .center()
        .shrink_by(0.0)
        .fill(t.raised)
        .border(1.0, t.hairline_strong)
        .label(label)
        .disabled(!on)
        .child(
            text(label)
                .font(small(11.5, 600.0))
                .color(if on { t.text } else { t.dim })
                .nowrap(),
        );
    let e = if help.is_empty() { e } else { e.help(help) };
    if on { e.on_press(press) } else { e }
}

/// The buttons that are about every change in the card.
fn keep_and_undo(s: &UiState, t: &Theme, locked: bool) -> [El; 2] {
    let mut layers = s.host.style().layers.iter();
    let restyled = layers.any(|l| matches!(l.owner, StyleOwner::Live(_)));
    [
        button(
            t,
            "inspect-style-keep",
            "Keep",
            "Write the live look to config.mr",
            restyled && !locked,
            |s, _| {
                take_back(s);
                let module = Some(String::new());
                s.host.command(UiCommand::Live(LiveCmd::Keep { module }));
            },
        ),
        button(
            t,
            "inspect-style-undo",
            "Undo",
            "Take your latest change back",
            can_undo(s) && !locked,
            |s, _| undo(s),
        ),
    ]
}

/// Whether the latest change is one of the person's own. What an agent did is undone where
/// its changes are listed.
fn can_undo(s: &UiState) -> bool {
    match s.host.live() {
        Some(live) => live.changes.last().is_some_and(|c| c.yours),
        // Nobody else changes anything then.
        None => s.host.style().layers.iter().any(|l| l.owner.is_person()),
    }
}

fn undo(s: &mut UiState) {
    if !take_back(s) {
        s.host.command(UiCommand::Live(LiveCmd::Undo { to: None }));
    }
    fill_field(s);
}

/// `Keep`, `Undo`, `Reset` and `Copy as Morrow`.
fn actions(s: &UiState, t: &Theme, own: &StyleRule, locked: bool) -> El {
    let shown = chosen(s).is_some_and(|(part, state)| {
        let style = s.theme();
        let style = style.styles.get(part, state);
        *style != PartStyle::PLAIN
    });
    row()
        .key("inspect-style-actions")
        .w_full()
        .gap(6.0)
        .shrink_by(0.0)
        .children(keep_and_undo(s, t, locked))
        .child(button(
            t,
            "inspect-style-reset",
            "Reset",
            "Take back what you changed for this part",
            !own.is_empty() && !locked,
            |s, _| {
                take_back(s);
                if let Some((part, state)) = chosen(s) {
                    send(s, StyleEdit::Set(empty_rule((part, state))));
                    fill_field(s);
                }
            },
        ))
        .child(button(
            t,
            "inspect-style-copy",
            "Copy as Morrow",
            "Copy these values as a rule for config.mr or a plugin",
            shown,
            |s, tx| tx.copy(morrow(s)),
        ))
}

/// Every value the card shows, as one rule.
fn morrow(s: &UiState) -> String {
    let Some((part, state)) = chosen(s) else {
        return String::new();
    };
    let mut rule = StyleRule {
        part: part.id().to_owned(),
        state: state.map_or("", PartState::id).to_owned(),
        ..StyleRule::default()
    };
    let layers = s.host.style().layers;
    for prop in part.props() {
        if let Some(source) = found(layers, part, state, *prop).first() {
            // The value comes from a rule, so it fits.
            let _ = rule.set(*prop, Some(&source.value));
        }
    }
    rule_literal(&rule)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zeile_protocol::{StyleSheet, StyleTable};

    use super::*;

    fn rule(part: &str, state: &str, prop: Prop, value: &str) -> StyleRule {
        let mut rule = StyleRule {
            part: part.to_owned(),
            state: state.to_owned(),
            ..StyleRule::default()
        };
        rule.set(prop, Some(value)).unwrap();
        rule
    }

    fn layer(owner: StyleOwner, rules: Vec<StyleRule>) -> StyleLayer {
        StyleLayer {
            owner,
            sheet: Arc::new(StyleSheet {
                rules,
                ..StyleSheet::default()
            }),
        }
    }

    #[test]
    fn the_first_source_is_the_one_the_table_uses() {
        let layers = [
            layer(
                StyleOwner::Config,
                vec![
                    rule("popup.row", "selected", Prop::Bg, "#111111"),
                    rule("completion.row", "", Prop::Bg, "#222222"),
                    rule("completion.row", "", Prop::Radius, "5"),
                    rule("completion.row", "", Prop::Radius, "6"),
                ],
            ),
            layer(
                StyleOwner::Plugin("p".into()),
                vec![
                    rule("popup.row", "", Prop::Bg, "#333333"),
                    rule("popup.row", "selected", Prop::Bg, "#444444"),
                ],
            ),
        ];
        let sheets: Vec<&StyleSheet> = layers.iter().map(|l| &*l.sheet).collect();
        let part = Part::CompletionRow;
        for state in [None, Some(PartState::Selected)] {
            let won = StyleTable::explain(&sheets, part, state);
            for prop in part.props() {
                let first = found(&layers, part, state, *prop).into_iter().next();
                let won = won.iter().find(|w| w.prop == *prop);
                assert_eq!(
                    first.map(|f| (f.value, f.layer, f.part, f.state)),
                    won.map(|w| (w.value.clone(), w.layer, w.part, w.state)),
                    "{prop:?} {state:?}"
                );
            }
        }
        let bg = found(&layers, part, Some(PartState::Selected), Prop::Bg);
        let values: Vec<&str> = bg.iter().map(|f| f.value.as_str()).collect();
        assert_eq!(values, ["#444444", "#111111", "#222222", "#333333"]);
    }

    #[test]
    fn a_drag_covers_the_range_and_never_skips_a_step() {
        assert_eq!(dragged(Prop::Radius, 0.0, 160.0, 160.0), 32);
        assert_eq!(dragged(Prop::Height, 30.0, 7.0, 160.0), 37);
        assert_eq!(dragged(Prop::Weight, 400.0, 40.0, 160.0), 600);
        assert_eq!(dragged(Prop::Opacity, 100.0, 50.0, 160.0), 100);
        assert_eq!(dragged(Prop::Width, 5.0, -90.0, 160.0), 1);
    }

    #[test]
    fn a_named_colour_keeps_its_name_when_it_fades() {
        let color = Rgba::from_rgb(0x00ff_8800);
        assert_eq!(faded("$accent", color, 0.4), "$accent/40");
        assert_eq!(faded("$accent/40", color, 1.0), "$accent");
        assert_eq!(faded("#ff8800", color.faded(50), 0.5), "#ff88007f");
    }
}
