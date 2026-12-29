//! Whether the person can see something right now.
//!
//! A click or a key only counts for what is in sight: inside the window, with nothing over it.
//! The view finds out where things are, and [`look`] asks the last frame what lies on top.

use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, ElementInfo, Picked, Tx};

use crate::state::UiState;

/// A place in the window, and the key of what has to be on top there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Spot {
    pub rect: [f32; 4],
    pub key: &'static str,
}

/// How far apart the points are that [`look`] tests. Nothing Zeile draws is smaller and still
/// hides a word.
const STEP: (f32, f32) = (20.0, 8.0);
/// Points in one direction. A text that needs more is looked at in wider steps.
const MOST: f32 = 64.0;

/// Where the last frame drew the element `key`, when that is whole inside the window.
pub(crate) fn inside(cx: &Cx<UiState>, key: &str) -> Option<[f32; 4]> {
    let rect = cx.window_layout(key)?;
    within(rect, cx.window_size()).then_some(rect)
}

/// Whether something can be seen at `rect`, and all of it is inside the `window`.
pub(crate) fn within([x, y, w, h]: [f32; 4], window: (f32, f32)) -> bool {
    let inside = x >= -0.5 && y >= -0.5 && x + w <= window.0 + 0.5 && y + h <= window.1 + 0.5;
    inside && w >= 1.0 && h >= 1.0
}

/// The part that two places have in common.
pub(crate) fn common([x, y, w, h]: [f32; 4], [ox, oy, ow, oh]: [f32; 4]) -> [f32; 4] {
    let (left, top) = (x.max(ox), y.max(oy));
    let (right, end) = ((x + w).min(ox + ow), (y + h).min(oy + oh));
    [left, top, (right - left).max(0.0), (end - top).max(0.0)]
}

/// From where to where `text` is in sight in the `place` it scrolls in.
pub(crate) fn part([_, y, w, h]: [f32; 4], [_, top, _, all]: [f32; 4]) -> Option<(f32, f32)> {
    let (from, to) = (y.max(top), (y + h).min(top + all));
    // Room for less than a line shows nothing.
    let enough = w > 80.0 && to - from >= all.min(12.0);
    enough.then_some((from - top, to - top))
}

/// What [`look`] found at the places it was asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    /// The person sees all of them.
    Clear,
    /// Something that is gone still fades out over one of them.
    Fading,
    /// Something lies over one of them.
    Covered,
}

/// Calls `then` with whether something lies over any of `spots`. The answer comes after the
/// handler that asks, about the frame the person sees. Unless `then` says
/// [`live_only`](Tx::live_only), the window is drawn again after it.
pub(crate) fn look(
    tx: &mut Tx,
    spots: &[Spot],
    then: impl FnOnce(&mut UiState, Seen, &mut Tx) + 'static,
) {
    let mut points = spots.iter().flat_map(|spot| {
        let points = points(spot.rect);
        points.into_iter().map(|at| (at, spot.key))
    });
    let Some(((x, y), key)) = points.next() else {
        return;
    };
    let seen = Rc::new(Cell::new(Seen::Clear));
    let rects: Vec<_> = spots.iter().map(|spot| spot.rect).collect();
    let found = seen.clone();
    // Nothing that fades out is on top anywhere, although it is still drawn.
    tx.read_elements(move |_: &mut UiState, all, tx| {
        if all
            .iter()
            .any(|e| rects.iter().any(|at| fades_over(e, *at)))
        {
            found.set(Seen::Fading);
        }
        tx.live_only();
    });
    for ((x, y), key) in points {
        let seen = seen.clone();
        tx.elements_at(x, y, move |_: &mut UiState, stack, tx| {
            if !is_top(&stack, key) {
                seen.set(Seen::Covered);
            }
            tx.live_only();
        });
    }
    tx.elements_at(x, y, move |s: &mut UiState, stack, tx| {
        let last = is_top(&stack, key);
        then(s, if last { seen.get() } else { Seen::Covered }, tx);
    });
}

fn fades_over(e: &ElementInfo, [x, y, w, h]: [f32; 4]) -> bool {
    let [ex, ey, ew, eh] = e.rect;
    e.exiting
        && e.opacity * e.layer_opacity > 0.02
        && ex < x + w
        && x < ex + ew
        && ey < y + h
        && y < ey + eh
}

fn is_top(stack: &[Picked], key: &str) -> bool {
    let top = stack.first();
    top.is_some_and(|top| top.path().split('/').any(|part| part == key))
}

/// Points all over `rect`, its edges included.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn points([x, y, w, h]: [f32; 4]) -> Vec<(f32, f32)> {
    let along = |from: f32, len: f32, step: f32| {
        let (from, len) = (from + 1.0, (len - 2.0).max(0.0));
        let n = (len / step).ceil().clamp(1.0, MOST);
        (0..=n as usize).map(move |i| from + len * i as f32 / n)
    };
    along(y, h, STEP.1)
        .flat_map(|y| along(x, w, STEP.0).map(move |x| (x, y)))
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn points_leave_no_gap_and_stay_inside() {
        for rect in [[10.0, 20.0, 300.0, 28.0], [0.0, 0.0, 3.0, 2.0]] {
            let [x, y, w, h] = rect;
            let all = super::points(rect);
            let inside = |(px, py): (f32, f32)| px > x && px < x + w && py > y && py < y + h;
            assert!(all.iter().all(|at| inside(*at)), "{all:?}");
            for cover in [[150.0, 30.0, 20.0, 9.0], [290.0, 19.0, 40.0, 12.0]] {
                let [cx, cy, cw, ch] = cover;
                let hit =
                    |&(px, py): &(f32, f32)| px >= cx && px <= cx + cw && py >= cy && py <= cy + ch;
                assert!(w < 10.0 || all.iter().any(hit), "{cover:?}");
            }
        }
    }
}
