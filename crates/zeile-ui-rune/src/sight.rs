//! Whether the person can see something right now.
//!
//! A click or a key only counts for what is in sight: inside the window, with nothing over it.
//! The view finds out where things are, and [`look`] asks the last frame what lies on top.

use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, Picked, Tx};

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
    let [x, y, w, h] = rect;
    let (win_w, win_h) = cx.window_size();
    let within = x >= -0.5 && y >= -0.5 && x + w <= win_w + 0.5 && y + h <= win_h + 0.5;
    (within && w >= 1.0 && h >= 1.0).then_some(rect)
}

/// Calls `then` with whether nothing lies over any of `spots`. The answer comes after the
/// handler that asks, about the frame the person sees. Unless `then` says
/// [`live_only`](Tx::live_only), the window is drawn again after it.
pub(crate) fn look(
    tx: &mut Tx,
    spots: &[Spot],
    then: impl FnOnce(&mut UiState, bool, &mut Tx) + 'static,
) {
    let mut points = spots.iter().flat_map(|spot| {
        let points = points(spot.rect);
        points.into_iter().map(|at| (at, spot.key))
    });
    let clear = Rc::new(Cell::new(!spots.is_empty()));
    let Some(((x, y), key)) = points.next() else {
        return;
    };
    for ((x, y), key) in points {
        let clear = clear.clone();
        tx.elements_at(x, y, move |_: &mut UiState, stack, tx| {
            clear.set(clear.get() && is_top(&stack, key));
            tx.live_only();
        });
    }
    tx.elements_at(x, y, move |s: &mut UiState, stack, tx| {
        then(s, clear.get() && is_top(&stack, key), tx);
    });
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
