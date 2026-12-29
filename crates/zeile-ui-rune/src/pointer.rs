//! Clicks and drags in a pane's text.
//!
//! The pane handles the mouse, not its rows: a selection crosses rows, and the row it started
//! on leaves the screen once the drag scrolls.

use std::time::Duration;

use rune::{Drag, DragAutoScroll, Phase, TextHit, Tx};
use zeile_core::{BufferKind, ByteOffset, Mode, PaneId};
use zeile_display::BgKind;
use zeile_protocol::{Part, PartState};

use crate::host::UiCommand;
use crate::pane::{metrics_offset, row_of_key, scroll_key, source_offset, text_key};
use crate::parts::{PartMark, face_part, severity_part};
use crate::state::UiState;

/// How far the pointer travels before a click becomes a drag, in points.
const DRAG_START: f32 = 4.0;

/// How close to the pane's edge a drag starts to scroll, in points.
const EDGE: f32 = 20.0;
/// How fast it scrolls at the edge and beyond, in points per second.
const EDGE_SPEED: f32 = 900.0;

pub(crate) struct TextDrag {
    clicks: u32,
    extend: bool,
    moved: bool,
    pane: PaneId,
    /// Where the button went down.
    pressed: Spot,
    at: Spot,
    /// When [`tick`] last scrolled.
    scrolled: Option<f64>,
}

/// The pointer in the window and in the pane's text.
#[derive(Clone, Copy)]
struct Spot {
    window: [f32; 2],
    local: [f32; 2],
    height: f32,
}

impl Spot {
    fn of(d: &Drag) -> Self {
        Self {
            window: d.window_point(),
            local: [d.x, d.y],
            height: d.h,
        }
    }
}

pub(crate) fn drag(s: &mut UiState, pane: PaneId, d: &mut Drag, tx: &mut Tx) {
    let at = Spot::of(d);
    match d.phase {
        Phase::Down => {
            let extend = d.press_mods().shift;
            s.text_drag = Some(TextDrag {
                clicks: d.clicks,
                extend,
                moved: false,
                pane,
                pressed: at,
                at,
                scrolled: None,
            });
            let clicks = d.clicks;
            locate(s, pane, at, extend, tx, move |s, offset| {
                let word = !generated(s, pane);
                s.host.command(match clicks {
                    _ if extend => UiCommand::DragSelectCell { pane, offset },
                    2 if word => UiCommand::DoubleClickCell { pane, offset },
                    3 if word => UiCommand::TripleClickLine { pane, offset },
                    _ => UiCommand::Click { pane, offset },
                });
            });
        }
        Phase::Move => {
            let Some(held) = &mut s.text_drag else {
                return;
            };
            held.at = at;
            let starts = !held.moved && d.dx.hypot(d.dy) >= DRAG_START;
            held.moved |= starts;
            if held.moved {
                let plain = held.clicks == 1 && !held.extend;
                let pressed = held.pressed;
                if starts && plain && s.host.workspace().mode() == Mode::Insert {
                    // The click went to the nearest gap. A selection starts at the character
                    // under the pointer.
                    locate(s, pane, pressed, true, tx, move |s, offset| {
                        s.host.command(UiCommand::Click { pane, offset });
                    });
                }
                extend_to(s, pane, at, tx);
                tx.wake_after(Duration::ZERO);
            }
        }
        Phase::Up => {
            let held = s.text_drag.take();
            let double = held.is_some_and(|h| h.clicks == 2 && !h.moved);
            if double && !d.cancelled() && generated(s, pane) {
                locate(s, pane, at, false, tx, move |s, offset| {
                    let ws = s.host.workspace();
                    let text = ws.pane(pane).and_then(|p| ws.buffer(p.buffer_id)?.text());
                    if let Some(line) = text.map(|t| t.byte_to_line(offset).0) {
                        s.host.command(UiCommand::ActivateLine { pane, line });
                    }
                });
            }
        }
    }
}

fn extend_to(s: &UiState, pane: PaneId, at: Spot, tx: &mut Tx) {
    locate(s, pane, at, true, tx, move |s, offset| {
        s.host.command(UiCommand::DragSelectCell { pane, offset });
    });
}

/// Scrolls while a drag is held at or past the pane's edge, also when the mouse rests. Returns
/// whether it did.
pub(crate) fn tick(s: &mut UiState, now: f64, tx: &mut Tx) -> bool {
    let Some(held) = s.text_drag.as_mut().filter(|held| held.moved) else {
        return false;
    };
    let speed = DragAutoScroll::new(EDGE, EDGE_SPEED).speed(held.at.local[1], 0.0, held.at.height);
    if speed == 0.0 {
        held.scrolled = None;
        return false;
    }
    let since = held.scrolled.replace(now).map_or(0.0, |last| now - last);
    let (pane, at) = (held.pane, held.at);
    let by = f64::from(speed) * since.clamp(0.0, 0.05);
    tx.scroll_by_f64(scroll_key(pane), None, Some(by));
    extend_to(s, pane, at, tx);
    tx.wake_after(Duration::from_millis(8));
    true
}

fn generated(s: &UiState, pane: PaneId) -> bool {
    let ws = s.host.workspace();
    ws.pane(pane)
        .and_then(|p| ws.buffer(p.buffer_id))
        .is_some_and(|b| matches!(b, BufferKind::Generated(_)))
}

/// Runs `f` with the buffer offset under the pointer, or the nearest one on screen.
fn locate(
    s: &UiState,
    pane: PaneId,
    at: Spot,
    extend: bool,
    tx: &mut Tx,
    f: impl FnOnce(&mut UiState, ByteOffset) + 'static,
) {
    let [mut x, y] = at.window;
    let left = x - at.local[0];
    let ws = s.host.workspace();
    // A block caret sits on the character under the pointer, a bar goes to the nearest gap. A
    // selection includes that character even when it starts in Insert mode.
    if ws.resting_mode() != Mode::Insert && (extend || ws.mode() != Mode::Insert) {
        x -= s.metrics().char_w / 2.0;
    }
    if s.pane_meta(pane).fixed_height {
        // Off the line numbers, which are text too.
        x = x.max(left + s.code_text_x());
    }
    tx.text_at_in(
        scroll_key(pane),
        x,
        y,
        true,
        move |s: &mut UiState, hit: Option<TextHit>, _: &mut Tx| match hit
            .and_then(|hit| offset_of(s, pane, &hit, x - left))
        {
            Some(offset) => f(s, offset),
            None => s.host.command(UiCommand::FocusPane(pane)),
        },
    );
}

/// What colours the letter at `hit`, the outermost first, `None` beside the text. Only the
/// inspector asks, and the row it asks about is drawn already.
pub(crate) fn parts_of_letter(s: &UiState, pane: PaneId, hit: &TextHit) -> Option<Vec<PartMark>> {
    let row = hit
        .path()
        .split('/')
        .find_map(|part| row_of_key(pane, part))?;
    if hit.key() != Some(text_key(pane, row).as_str()) {
        return None;
    }
    let spec = &s.hit_row(pane, row)?.spec;
    let at = offset_of(s, pane, hit, 0.0)?
        .0
        .checked_sub(spec.source_byte_start)?;
    let mut runs = spec.runs.iter();
    let run = runs.find(|run| (run.start..run.end).contains(&at));
    let mut found = Vec::new();
    let mut add = |part, state| found.push(PartMark { part, state });
    if let Some(part) = run.and_then(|run| face_part(run.face)) {
        add(part, None);
    }
    for problem in &spec.diagnostics {
        // An empty range marks the letter after it.
        if (problem.start..problem.end.max(problem.start + 1)).contains(&at) {
            add(severity_part(problem.severity), None);
        }
    }
    let focused = s.host.workspace().active_pane_id() == pane;
    if spec
        .selections
        .iter()
        .any(|sel| (sel.start..sel.end).contains(&at))
    {
        let state = if focused {
            PartState::Focused
        } else {
            PartState::Inactive
        };
        add(Part::Selection, Some(state));
    }
    match run.and_then(|run| Some((run, run.bg?))) {
        Some((run, BgKind::SearchMatch)) => {
            let chosen = spec
                .carets
                .iter()
                .any(|caret| caret.is_primary && (run.start..run.end).contains(&caret.byte_offset));
            let state = (focused && chosen).then_some(PartState::Selected);
            add(Part::SearchMatch, state);
        }
        Some((_, BgKind::DiffAdd)) => add(Part::DiffAdded, None),
        Some((_, BgKind::DiffDel)) => add(Part::DiffRemoved, None),
        Some((_, BgKind::DiffMod)) => add(Part::DiffChanged, None),
        Some((_, BgKind::Highlight)) | None => {}
    }
    if spec.bracket_marks.iter().any(|mark| mark.contains(&at)) {
        add(Part::Bracket, None);
    }
    Some(found)
}

fn offset_of(s: &UiState, pane: PaneId, hit: &TextHit, x: f32) -> Option<ByteOffset> {
    let row = hit
        .path()
        .split('/')
        .find_map(|part| row_of_key(pane, part))?;
    let Some(drawn) = s.hit_row(pane, row) else {
        return s
            .row_spec(pane, row)
            .map(|spec| ByteOffset(spec.source_byte_start));
    };
    Some(if hit.key() == Some(text_key(pane, row).as_str()) {
        source_offset(&drawn.spec, drawn.map.hit(hit.offset()))
    } else {
        // Beside the text: on a mark, a diagnostic, or a chip.
        metrics_offset(&drawn.spec, x - drawn.origin.x, drawn.origin.advance)
    })
}
