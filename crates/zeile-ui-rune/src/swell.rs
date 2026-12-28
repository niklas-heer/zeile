//! Controls that grow under the pointer.
//!
//! Rune paints hover without a new layout. A `hover` rule that sets a size needs one, so a
//! control with such a rule tells [`Swell`] when the pointer enters and leaves it, and the next
//! view draws it in its hover size. Three things keep the layout from jumping back and forth:
//!
//! - A control only grows. It never gets smaller than it was when the pointer entered, so the
//!   pointer stays inside it.
//! - A control that still slips away from the pointer, such as a button that wraps to the next
//!   line, keeps its resting size until the pointer has been away for a moment.
//! - A press changes no size, so a click lands where it began.
//!
//! Without such a rule no control has a handler and no frame does any of this.

use std::cell::{Cell, RefCell};
use std::time::{Duration, SystemTime};

use rune::{Cx, El, Tx};
use zeile_protocol::PartStyle;

use crate::state::UiState;

/// A control that comes back under the pointer sooner than this after it grew and left moved
/// there by itself.
const SLIPPED: f64 = 0.25;
/// How many controls that slipped away are remembered.
const SLIPPERY: usize = 8;

thread_local! {
    /// Whether the window's view is being built. The rows of a long list are built later, and
    /// their heights are known before that, so nothing in them grows.
    static BUILDING: Cell<bool> = const { Cell::new(false) };
    /// The controls the pointer is in, for the view being built.
    static INSIDE: RefCell<Vec<Grown>> = const { RefCell::new(Vec::new()) };
}

/// When something happened. The clock of the frames stands still while nothing moves, so it
/// cannot tell a long wait alone, and a test steps only that one.
#[derive(Debug, Clone, Copy)]
struct Moment {
    clock: f64,
    wall: SystemTime,
}

impl Moment {
    fn of(tx: &Tx) -> Self {
        Self {
            clock: tx.clock(),
            wall: tx.wall_time(),
        }
    }

    /// Whether `later` came right after this.
    fn just_before(self, later: Self) -> bool {
        let wall = later.wall.duration_since(self.wall).unwrap_or_default();
        later.clock - self.clock < SLIPPED && wall < Duration::from_secs_f64(SLIPPED)
    }
}

#[derive(Debug, Clone)]
struct Grown {
    key: String,
    /// Its size before it grew.
    rest: Option<[f32; 2]>,
    since: Moment,
    /// It slipped away from the pointer before, so it stays as it is.
    calm: bool,
    /// Whether the view still draws it.
    seen: bool,
}

/// What the pointer is in, among the controls with a size of their own for that.
#[derive(Debug, Default)]
pub(crate) struct Swell {
    inside: Vec<Grown>,
    slipped: Vec<(String, Moment)>,
}

impl Swell {
    fn change(&mut self, key: &str, on: bool, at: Moment) {
        let known = self.inside.iter().position(|g| g.key == key);
        let left = known.map(|i| self.inside.remove(i));
        self.slipped.retain(|(_, when)| when.just_before(at));
        if on {
            self.inside.push(Grown {
                key: key.to_owned(),
                rest: None,
                since: at,
                calm: self.slipped.iter().any(|(k, _)| k == key),
                seen: true,
            });
        } else if left.is_some_and(|g| g.calm || g.since.just_before(at)) {
            self.slipped.retain(|(k, _)| k != key);
            self.slipped.truncate(SLIPPERY - 1);
            self.slipped.insert(0, (key.to_owned(), at));
        }
    }
}

/// The pointer entered or left the control `key`.
pub(crate) fn changed(s: &mut UiState, key: &str, on: bool, tx: &Tx) {
    s.swell.get_mut().change(key, on, Moment::of(tx));
}

/// Before the window's view is built.
pub(crate) fn begin(s: &UiState, cx: &Cx<UiState>) {
    BUILDING.set(true);
    let mut swell = s.swell.borrow_mut();
    for grown in &mut swell.inside {
        grown.rest = grown.rest.or_else(|| cx.layout_size(&grown.key));
        grown.seen = false;
    }
    INSIDE.with_borrow_mut(|inside| std::mem::swap(inside, &mut swell.inside));
}

/// After it. A control that is gone is told of no pointer leaving it.
pub(crate) fn end(s: &UiState) {
    BUILDING.set(false);
    let mut inside = INSIDE.take();
    inside.retain(|grown| grown.seen);
    s.swell.borrow_mut().inside = inside;
}

/// How `e` looks now: like `now`, and with the sizes of `hover` while the pointer is in it.
pub(crate) fn swollen(e: El, now: &PartStyle, hover: &PartStyle) -> (El, PartStyle) {
    let Some(grown) = larger(now, hover).filter(|_| BUILDING.get()) else {
        return (e, *now);
    };
    let Some(key) = e.key_ref().map(str::to_owned) else {
        return (e, *now);
    };
    let rest = INSIDE.with_borrow_mut(|inside| {
        let here = inside.iter_mut().find(|g| g.key == key)?;
        here.seen = true;
        (!here.calm).then_some(here.rest.unwrap_or_default())
    });
    let e = e.on_hover_change(move |s: &mut UiState, on, tx: &mut Tx| changed(s, &key, on, tx));
    match rest {
        Some([w, h]) => {
            let height = grown.height.map_or(h, |set| h.max(f32::from(set)));
            // The caller takes the height from the style, so the floor goes in there.
            let style = PartStyle {
                height: Some(height.ceil() as u16),
                ..grown
            };
            (e.min_w(w), style)
        }
        None => (e, *now),
    }
}

/// `now` with the sizes `hover` changes, if it changes one.
pub(crate) fn larger(now: &PartStyle, hover: &PartStyle) -> Option<PartStyle> {
    let mut grown = *now;
    let mut any = false;
    // A border that only shows under the pointer has its room at rest already.
    let border = hover.border.is_none() || now.border.is_some() || now.border_width.is_some();
    for (slot, set) in [
        (&mut grown.height, hover.height),
        (&mut grown.width, hover.width),
        (&mut grown.pad_x, hover.pad_x),
        (&mut grown.pad_y, hover.pad_y),
        (&mut grown.gap, hover.gap),
        (
            &mut grown.border_width,
            hover.border_width.filter(|_| border),
        ),
    ] {
        if set.is_some_and(|set| slot.is_none_or(|now| set > now)) {
            (*slot, any) = (set, true);
        }
    }
    any.then_some(grown)
}
