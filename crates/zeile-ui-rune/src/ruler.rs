//! The 10pt overview ruler beside each pane: a scroll thumb that follows the viewport
//! exactly (through live values) and 2pt ticks for the caret, diagnostics, git changes,
//! search hits, and agent edits. A click or drag jumps to the line under the pointer.

use rune::{Color, Cursor, Drag, El, Phase, ScrollPos, Tx, col, el};
use zeile_core::PaneId;
use zeile_display::{RulerMark, RulerMarkKind};

use crate::host::UiCommand;
use crate::metrics::RULER_W;
use crate::state::{RulerThumb, UiState};
use crate::theme::Theme;

/// Shortest scroll thumb, so a huge file still shows a grabbable one.
const MIN_THUMB: f32 = 14.0;
/// Height of a tick.
const TICK_H: f32 = 2.0;

/// The ruler for `pane`, `height` points tall.
pub(crate) fn overview_ruler(s: &UiState, t: &Theme, pane: PaneId, height: f32) -> El {
    let ws = s.host.workspace();
    let lines = ws
        .pane(pane)
        .and_then(|p| ws.buffer(p.buffer_id))
        .and_then(zeile_core::BufferKind::text)
        .map_or(1, |text| text.line_count().max(1));
    let height = height.max(1.0);
    let buckets = ((height / TICK_H) as usize).clamp(1, 1024);
    let thumb = s.ruler_thumb(pane);
    let mut ruler = col()
        .key(format!("ruler-{}", pane.0))
        .w(RULER_W)
        .h_full()
        .shrink_by(0.0)
        .fill(t.bg)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.hairline)
        .cursor(Cursor::Pointer)
        .label("Overview ruler")
        .on_drag(move |s: &mut UiState, d: &mut Drag, _tx: &mut Tx| {
            if d.cancelled() {
                return;
            }
            if d.phase == Phase::Down {
                d.data = -1.0;
            }
            let line = line_at(d.y, d.h, lines);
            #[allow(clippy::cast_precision_loss)]
            let marker = line as f32;
            if (marker - d.data).abs() >= 1.0 {
                d.data = marker;
                s.host.command(UiCommand::RulerJump { pane, line });
            }
        })
        // The thumb: a spacer as tall as the scroll offset, then the thumb itself.
        .child(el().w_full().live_height(&thumb.top))
        .child(
            el().key(format!("ruler-thumb-{}", pane.0))
                .w_full()
                .live_height(&thumb.height)
                .fill(t.hairline_strong.alpha(0.55)),
        );
    for mark in s.host.ruler_marks(pane, buckets) {
        ruler = ruler.child(tick(t, &mark, lines, height));
    }
    ruler
}

/// The zero-based line under `y` of a ruler `h` points tall over `lines` lines.
pub(crate) fn line_at(y: f32, h: f32, lines: usize) -> usize {
    if !(y.is_finite() && h.is_finite()) || h <= 0.0 || lines == 0 {
        return 0;
    }
    #[allow(clippy::cast_precision_loss, clippy::cast_sign_loss)]
    let line = ((y / h).clamp(0.0, 1.0) * lines as f32) as usize;
    line.min(lines - 1)
}

/// One tick: git changes hug the left edge, diagnostics the right, the caret spans it.
fn tick(t: &Theme, mark: &RulerMark, lines: usize, height: f32) -> El {
    #[allow(clippy::cast_precision_loss)]
    let y = (mark.line as f32 / lines.max(1) as f32 * height).min(height - TICK_H);
    let (x, w, color): (f32, f32, Color) = match mark.kind {
        RulerMarkKind::Caret => (1.0, RULER_W - 2.0, t.caret),
        RulerMarkKind::Error => (RULER_W - 5.0, 4.0, t.error),
        RulerMarkKind::Warning => (RULER_W - 5.0, 4.0, t.warning),
        RulerMarkKind::Search => (3.0, 4.0, t.accent),
        RulerMarkKind::AgentEdit => (1.0, RULER_W - 2.0, t.agent),
        RulerMarkKind::GitAdded => (1.0, 3.0, t.success),
        RulerMarkKind::GitModified => (1.0, 3.0, t.warning),
        RulerMarkKind::GitDeleted => (1.0, 3.0, t.error),
    };
    el().absolute(x, y.max(0.0))
        .size(w, TICK_H)
        .radius(1.0)
        .fill(color)
}

/// Moves `thumb` to show a viewport scrolled to `at`, on a ruler `track` points tall.
pub(crate) fn follow_scroll(thumb: &RulerThumb, at: &ScrollPos, track: f32) {
    let viewport = at.viewport[1].max(1.0);
    let content = (at.max[1] + viewport).max(viewport);
    let track = track.max(1.0);
    let h = (viewport / content * track).clamp(MIN_THUMB.min(track), track);
    let top = if at.max[1] > 0.0 {
        (at.offset[1] / at.max[1]).clamp(0.0, 1.0) * (track - h)
    } else {
        0.0
    };
    thumb.top.set(top);
    thumb.height.set(h);
}

#[cfg(test)]
mod tests {
    use super::line_at;

    #[test]
    fn ruler_points_map_to_lines_inside_the_buffer() {
        assert_eq!(line_at(0.0, 100.0, 50), 0);
        assert_eq!(line_at(50.0, 100.0, 50), 25);
        assert_eq!(line_at(100.0, 100.0, 50), 49);
        assert_eq!(line_at(-10.0, 100.0, 50), 0);
        assert_eq!(line_at(f32::NAN, 100.0, 50), 0);
        assert_eq!(line_at(10.0, 0.0, 50), 0);
        assert_eq!(line_at(10.0, 100.0, 0), 0);
    }
}
