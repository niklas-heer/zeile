//! Zeile's four motions, one place to tune them.
//!
//! * [`CARET`]: the caret gliding to its next cell. Short enough to never trail typing.
//! * [`POP`]: presses and confirmations (a tab opening, a toast arriving).
//! * [`REFLOW`]: layout moving out of the way (splits, the sidebar, the drawer).
//! * [`MORPH`]: one shape becoming another (the palette, the theme sheet, popups).
//!
//! Nothing here loops: the editor stays still while you think. Rune only plays motion in a
//! commit that input caused, so a headless `--snap` (and every first frame) lands at its final
//! layout. [`for_snap`] keeps a spring off when the process renders headlessly anyway.

use rune::tok::motion;
use rune::{Anim, El, Spring, Transition};

/// The caret's glide between cells.
pub(crate) const CARET: Spring = Spring::new(0.12, 0.0);
/// Presses and confirmations.
pub(crate) const POP: Spring = motion::POP;
/// Layout making room.
pub(crate) const REFLOW: Spring = motion::REFLOW;
/// One surface becoming another.
pub(crate) const MORPH: Spring = motion::MORPH;
/// Colour and hover changes on small controls.
pub(crate) const QUICK: Spring = motion::SNAP;

/// `spring`, or no spring at all while the process renders a headless snapshot.
#[must_use]
pub(crate) fn for_snap(spring: Spring) -> Spring {
    if crate::is_headless() {
        Spring::NONE
    } else {
        spring
    }
}

/// Small controls: hover and press colours on [`QUICK`].
pub(crate) fn quick(e: El) -> El {
    e.motion(for_snap(QUICK))
}

/// A surface that arrives: fades and lifts 6 points on [`MORPH`].
pub(crate) fn morph_in(e: El) -> El {
    e.motion(for_snap(MORPH)).transition(
        Transition::opacity()
            .combined(Transition::offset(0.0, 6.0))
            .combined(Transition::scale(0.985)),
    )
}

/// A sheet sliding in from the right edge on [`REFLOW`].
pub(crate) fn sheet_in(e: El) -> El {
    e.motion(for_snap(REFLOW))
        .transition(Transition::opacity().combined(Transition::offset(24.0, 0.0)))
}

/// A press or confirmation that pops in on [`POP`].
pub(crate) fn pop_in(e: El) -> El {
    e.motion(for_snap(POP))
        .transition(Transition::opacity().combined(Transition::scale(0.94)))
}

/// Layout that makes room on [`REFLOW`].
pub(crate) fn reflow(e: El) -> El {
    e.motion(for_snap(REFLOW))
}

/// The caret element: glides to its next cell when `glide` is on, jumps otherwise.
pub(crate) fn caret(e: El, id: &str, glide: bool) -> El {
    if glide {
        e.matched(id.to_owned())
            .matched_in_place()
            .matched_motion(Anim::from(for_snap(CARET)))
    } else {
        e
    }
}

// Checked at compile time: the caret is the quickest motion, and only POP and MORPH bounce.
const _: () = {
    assert!(CARET.duration < QUICK.duration);
    assert!(CARET.duration <= 0.15, "the caret must never trail typing");
    assert!(CARET.bounce.abs() < f32::EPSILON);
    assert!(REFLOW.bounce.abs() < f32::EPSILON);
    assert!(POP.bounce > 0.0 && MORPH.bounce > 0.0);
};
