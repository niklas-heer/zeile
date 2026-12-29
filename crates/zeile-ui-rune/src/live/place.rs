//! Where the bar and the Ask field float: at the bottom of the panes, or at their top while
//! the bottom would hide the line being edited.
//!
//! They change sides only when they are in the way and the other side is free, and then stay
//! there. A way back to the usual side would be one more move while someone types.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use rune::{Cx, El, Tx};

use super::{ask, bar};
use crate::pane::{body_key, row_key, scroll_key};
use crate::state::UiState;

/// How long what is edited has to rest under the bar before the bar moves. A line that only
/// scrolls past does not count.
const SETTLE_SECS: f64 = 0.08;
/// How soon to look again after an edit, once the scroll that follows it is under way.
const LOOK_AGAIN: Duration = Duration::from_millis(25);
/// Air kept between the bar and the line.
const CLEAR: f32 = 3.0;
pub(super) const GAP: f32 = 18.0;
/// The top has the breadcrumb right above it, so it needs less.
const TOP_GAP: f32 = 10.0;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum Place {
    #[default]
    Bottom,
    Top,
}

impl Place {
    fn other(self) -> Self {
        match self {
            Self::Bottom => Self::Top,
            Self::Top => Self::Bottom,
        }
    }
}

/// What the edited line runs into, and which line of the window it is on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Meets {
    bottom: bool,
    top: bool,
    line: i32,
}

impl Meets {
    fn at(self, place: Place) -> bool {
        match place {
            Place::Bottom => self.bottom,
            Place::Top => self.top,
        }
    }

    fn should_leave(self, place: Place) -> bool {
        self.at(place) && !self.at(place.other())
    }
}

/// Cells, because only the view knows where things are laid out, and only the poll knows
/// how long they have been there.
#[derive(Default)]
pub(super) struct Placement {
    place: Cell<Place>,
    up: Cell<bool>,
    ask_up: Cell<bool>,
    /// Something was just put up. It opens on the free side instead of moving there.
    opened_from: Cell<Option<Place>>,
    /// The line in the way, when moving would help.
    blocked: Cell<Option<i32>>,
    noted: Option<i32>,
    since: f64,
    version: u64,
    /// The focused text field, which is edited instead of the document.
    field: RefCell<Option<String>>,
    /// Where the question on screen sits. It must not move under a click.
    question: Cell<Option<Side>>,
}

/// The part of the window a question takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Top,
    Middle,
    Bottom,
}

impl Placement {
    pub(super) fn now(&self) -> Place {
        self.place.get()
    }

    pub(super) fn forget_question(&self) {
        self.question.set(None);
    }
}

/// Clear of the tabs above and the bar below.
const QUESTION_EDGE: f32 = 88.0;
/// From here on a window has the room for a card on one side of the edited line.
const QUESTION_MIN_H: f32 = 720.0;

/// How tall the card of a question may be in a window `h` tall.
pub(crate) fn question_room(h: f32) -> f32 {
    let edge = if h < QUESTION_MIN_H {
        12.0
    } else {
        QUESTION_EDGE
    };
    (h - edge - 12.0).max(0.0)
}

/// Puts the card in `scrim` where the edited line is not, if the window has the room.
pub(super) fn clear_of_line(s: &UiState, cx: &Cx<UiState>, scrim: El) -> El {
    let h = cx.window_size().1;
    // A window that became too low for a side has only its middle.
    let kept = s.live.place.question.get().filter(|_| h >= QUESTION_MIN_H);
    let side = kept.unwrap_or_else(|| {
        let middle =
            |[_, y, _, line_h]: [f32; 4], part: Option<f32>, _| y + line_h * part.unwrap_or(0.5);
        match edited(s, cx, middle).filter(|_| h >= QUESTION_MIN_H) {
            Some(y) if y < h * 0.5 => Side::Bottom,
            Some(_) => Side::Top,
            None => Side::Middle,
        }
    });
    s.live.place.question.set(Some(side));
    match side {
        Side::Top => scrim.justify_start().pt(QUESTION_EDGE),
        Side::Middle => scrim.justify_center(),
        Side::Bottom => scrim.justify_end().pb(QUESTION_EDGE),
    }
}

/// Moves the bar when what is edited rests under it.
pub(super) fn poll(s: &mut UiState, now: f64, tx: &mut Tx) -> bool {
    let version = s.host.version();
    let p = &mut s.live.place;
    p.opened_from.set(None);
    if !p.up.get() {
        return false;
    }
    let field = tx
        .focused()
        .filter(|k| tx.text_focused() && *k != ask::FIELD);
    let mut changed = false;
    if p.field.borrow().as_deref() != field {
        p.field.replace(field.map(str::to_owned));
        changed = true;
    }
    if p.version != version {
        p.version = version;
        tx.wake_after(LOOK_AGAIN);
    }
    let blocked = p.blocked.get();
    if p.noted != blocked {
        p.noted = blocked;
        p.since = now;
    }
    // Whoever has focus in the bar is using it where it is.
    if blocked.is_none() || tx.focus_within(bar::BAR) || tx.focus_within(bar::CARD) {
        return changed;
    }
    let left = p.since + SETTLE_SECS - now;
    if left > 0.001 {
        tx.wake_after(Duration::from_secs_f64(left));
        return changed;
    }
    p.place.set(p.place.get().other());
    p.blocked.set(None);
    p.noted = None;
    true
}

/// Decides the side for this frame. Runs once per frame, before anything is placed.
pub(super) fn settle(s: &UiState, cx: &Cx<UiState>, a: &Anchor) {
    let p = &s.live.place;
    let ask_up = s.live.ask.open;
    if !(bar::shown(s) || ask_up) || a.top.is_none() {
        p.place.set(Place::Bottom);
        p.up.set(false);
        p.ask_up.set(false);
        p.blocked.set(None);
        return;
    }
    if !p.up.replace(true) || (ask_up && !p.ask_up.get()) {
        p.opened_from.set(Some(p.place.get()));
    }
    p.ask_up.set(ask_up);
    let meets = meets(s, cx, a);
    if let Some(from) = p.opened_from.get() {
        // Layout settles within the frame, so this may run again with better numbers.
        let leave = meets.is_some_and(|m| m.should_leave(from));
        p.place.set(if leave { from.other() } else { from });
        p.blocked.set(None);
        return;
    }
    // The Ask field stays put while someone types in it.
    p.blocked.set(
        meets
            .filter(|m| !ask_up && m.should_leave(p.place.get()))
            .map(|m| m.line),
    );
}

fn meets(s: &UiState, cx: &Cx<UiState>, a: &Anchor) -> Option<Meets> {
    let mut height = bar::height(s);
    let mut width = cx.layout_size(bar::BAR).map_or(a.width, |[w, _]| w);
    if s.live.ask.open {
        height += ask::height(s);
        width = width.max(ask::WIDTH.min(a.width));
    }
    let h = cx.window_size().1;
    let (left, right) = (a.center - width * 0.5, a.center + width * 0.5);
    let bottom = (h - a.bottom - height - CLEAR, h - a.bottom + CLEAR);
    let top = a.top?;
    let top = (top - CLEAR, top + height + CLEAR);
    let line_h = s.metrics().line_h.max(1.0);
    let look = move |[x, y, w, h]: [f32; 4], part: Option<f32>, view: Option<[f32; 4]>| {
        let (mut from, mut to) = (y, y + h);
        // Of a wrapped paragraph only the lines around the caret count.
        if let Some(part) = part.filter(|_| h > line_h * 2.5) {
            let at = y + h * part;
            (from, to) = ((at - line_h).max(from), (at + line_h).min(to));
        }
        if let Some([_, vy, _, vh]) = view {
            (from, to) = (from.max(vy), to.min(vy + vh));
        }
        let beside = x >= right || x + w <= left;
        let hits = |(a, b): (f32, f32)| !beside && from < to && from < b && to > a;
        let (bottom, top) = (hits(bottom), hits(top));
        #[allow(clippy::cast_possible_truncation)]
        (bottom || top).then(|| Meets {
            bottom,
            top,
            line: (from / line_h).round() as i32,
        })
    };
    edited(s, cx, look).flatten()
}

/// What `look` makes of the line being edited: its rectangle, how far along it the caret is
/// when it can wrap, and what is visible of the text around it.
fn edited<T: PartialEq + 'static>(
    s: &UiState,
    cx: &Cx<UiState>,
    look: impl Fn([f32; 4], Option<f32>, Option<[f32; 4]>) -> T + 'static,
) -> Option<T> {
    if let Some(field) = s.live.place.field.borrow().as_deref() {
        return cx.window_layout_with(field, move |r| look(r, None, None));
    }
    let pane = s.host.workspace().active_pane_id();
    let row = s.pane_meta(pane).active_row?;
    let view = cx.window_layout(&scroll_key(pane))?;
    let part = (!s.pane_meta(pane).fixed_height)
        .then(|| s.row_spec(pane, row))
        .flatten()
        .and_then(|spec| {
            let caret = spec.carets.iter().find(|c| c.is_primary)?;
            Some(caret.byte_offset as f32 / spec.text.len().max(1) as f32)
        });
    cx.window_layout_with(&row_key(pane, row), move |r| look(r, part, Some(view)))
}

/// Where floating live controls sit: the horizontal centre and the gaps above and below.
pub(super) struct Anchor {
    center: f32,
    bottom: f32,
    /// Where they start at the top, or `None` where only the bottom will do.
    top: Option<f32>,
    /// Room for a control centred there.
    pub width: f32,
}

pub(super) fn anchor(s: &UiState, cx: &Cx<UiState>) -> Anchor {
    /// Panes narrower than this leave the middle of the window as the better place.
    const MIN_PANES_W: f32 = 560.0;
    let (w, h) = cx.window_size();
    let whole = |bottom: f32, top: Option<f32>| Anchor {
        center: w * 0.5,
        bottom,
        top,
        width: w - 24.0,
    };
    if s.host.agent_studio().is_some() {
        return match cx.window_layout("agent-composer-dock") {
            Some([x, y, cw, _]) if cw > 0.0 => {
                let mut top = y;
                if let Some([_, ay, aw, _]) = cx.window_layout("agent-approval")
                    && aw > 0.0
                {
                    top = top.min(ay);
                }
                let bottom = h - top + 10.0;
                if cw >= MIN_PANES_W {
                    Anchor {
                        center: x + cw * 0.5,
                        bottom,
                        top: None,
                        width: cw - 24.0,
                    }
                } else {
                    whole(bottom, None)
                }
            }
            _ => whole(
                crate::metrics::Bars::of(&s.theme(), false).status + GAP,
                None,
            ),
        };
    }
    let canvas = s.host.git_workbench().is_some() || s.host.settings_view().is_some();
    if s.zen.get() {
        // Clear of the pill that shows the `:` line.
        return whole(56.0, (!canvas).then_some(GAP));
    }
    if canvas {
        return match cx.window_layout("body") {
            Some([_, y, _, ah]) if ah > 0.0 => whole((h - (y + ah)).max(0.0) + GAP, None),
            _ => whole(
                crate::metrics::Bars::of(&s.theme(), false).status + GAP,
                None,
            ),
        };
    }
    let area = cx
        .window_layout("panes")
        .filter(|r| r[2] > 0.0 && r[3] > 0.0)
        .or_else(|| cx.window_layout("body"));
    match area {
        Some([x, y, aw, ah]) if ah > 0.0 => {
            let bottom = (h - (y + ah)).max(0.0) + GAP;
            let top = Some(text_top(s, cx, y) + TOP_GAP);
            if aw >= MIN_PANES_W {
                Anchor {
                    center: x + aw * 0.5,
                    bottom,
                    top,
                    width: aw - 24.0,
                }
            } else {
                whole(bottom, top)
            }
        }
        _ => whole(
            crate::metrics::Bars::of(&s.theme(), false).status + GAP,
            None,
        ),
    }
}

/// Where the text starts under the tabs and breadcrumbs of the panes that begin at `y`.
fn text_top(s: &UiState, cx: &Cx<UiState>, y: f32) -> f32 {
    let ws = s.host.workspace();
    let panes = match ws.maximized_pane() {
        Some(p) => vec![p],
        None => ws.layout().panes(),
    };
    panes
        .into_iter()
        .filter(|p| {
            cx.window_layout(&format!("pane-{}", p.0))
                .is_some_and(|r| r[1] < y + 1.0)
        })
        .filter_map(|p| {
            cx.window_layout(&scroll_key(p))
                .or_else(|| cx.window_layout(&body_key(p)))
        })
        .fold(y, |top, r| top.max(r[1]))
}

/// A full-width strip that centres `child` on the anchor and lets presses beside it through.
/// `lift` moves it on, away from its edge.
pub(super) fn floating(
    key: &str,
    a: &Anchor,
    place: Place,
    lift: f32,
    window_w: f32,
    child: El,
) -> El {
    // The strip is as wide as twice the nearer edge distance, so its middle is the anchor.
    let half = a.center.min(window_w - a.center).max(0.0);
    // Each side has a key of its own: the bar fades out here and in there, instead of
    // sweeping across the text.
    let (key, top, bottom) = match (place, a.top) {
        (Place::Top, Some(top)) => (format!("{key}-top"), Some(top + lift), None),
        _ => (key.to_owned(), None, Some(a.bottom + lift)),
    };
    rune::row()
        .key(key)
        .pin(
            Some(a.center - half),
            top,
            Some(window_w - a.center - half),
            bottom,
        )
        .justify_center()
        .child(child)
}
