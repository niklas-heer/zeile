//! Overview ruler markers: one thin lane beside the scrollbar that shows
//! where diagnostics, VCS changes, search hits, agent edits, and the caret
//! sit in the whole buffer.
//!
//! [`collect_ruler_marks`] buckets lines into at most `buckets` slots (one
//! per ruler pixel row, say) and keeps one mark per kind per slot, so the
//! result stays small however long the file is. Build it once per buffer
//! revision or decoration change, not per scroll frame.

use std::collections::BTreeMap;

use crate::projection::BufferDecorations;
use crate::scene::{DiagSeverity, GutterMark};

/// What a ruler mark stands for. The order is the drawing priority: earlier
/// kinds draw on top.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RulerMarkKind {
    Caret,
    Error,
    Warning,
    Search,
    AgentEdit,
    GitDeleted,
    GitModified,
    GitAdded,
}

/// A mark on the overview ruler at a zero-based source line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RulerMark {
    pub line: usize,
    pub kind: RulerMarkKind,
}

/// Inputs for [`collect_ruler_marks`]. Line lists need not be sorted or
/// unique.
#[derive(Debug, Clone, Copy, Default)]
pub struct RulerSources<'a> {
    /// Diagnostics (errors and warnings) and VCS gutter marks.
    pub decorations: Option<&'a BufferDecorations>,
    /// Lines with search matches.
    pub search_lines: &'a [usize],
    /// Lines an agent edited recently.
    pub agent_edit_lines: &'a [usize],
    /// Lines with carets (the primary one is enough).
    pub caret_lines: &'a [usize],
}

/// Collects deduplicated ruler marks for a buffer of `line_count` lines,
/// keeping at most one mark per kind in each of `buckets` equal slices of
/// the buffer (the first line of the slice that has that kind). Marks are
/// sorted by line, then by [`RulerMarkKind`] priority. `buckets == 0`
/// means one bucket per line.
#[must_use]
pub fn collect_ruler_marks(
    sources: &RulerSources<'_>,
    line_count: usize,
    buckets: usize,
) -> Vec<RulerMark> {
    if line_count == 0 {
        return Vec::new();
    }
    let buckets = if buckets == 0 {
        line_count
    } else {
        buckets.min(line_count)
    };
    let bucket_of = |line: usize| line.min(line_count - 1) * buckets / line_count;
    // (bucket, kind) -> first line seen.
    let mut slots: BTreeMap<(usize, RulerMarkKind), usize> = BTreeMap::new();
    let mut add = |line: usize, kind: RulerMarkKind| {
        if line >= line_count {
            return;
        }
        slots
            .entry((bucket_of(line), kind))
            .and_modify(|l| *l = (*l).min(line))
            .or_insert(line);
    };
    if let Some(deco) = sources.decorations {
        for (&line, diags) in &deco.diagnostics_by_line {
            if diags.iter().any(|d| d.severity == DiagSeverity::Error) {
                add(line, RulerMarkKind::Error);
            } else if diags.iter().any(|d| d.severity == DiagSeverity::Warning) {
                add(line, RulerMarkKind::Warning);
            }
        }
        for (&line, &mark) in &deco.gutter_by_line {
            match mark {
                GutterMark::Added => add(line, RulerMarkKind::GitAdded),
                GutterMark::Modified => add(line, RulerMarkKind::GitModified),
                GutterMark::Deleted => add(line, RulerMarkKind::GitDeleted),
                GutterMark::None => {}
            }
        }
    }
    for &line in sources.search_lines {
        add(line, RulerMarkKind::Search);
    }
    for &line in sources.agent_edit_lines {
        add(line, RulerMarkKind::AgentEdit);
    }
    for &line in sources.caret_lines {
        add(line, RulerMarkKind::Caret);
    }
    let mut out: Vec<RulerMark> = slots
        .into_iter()
        .map(|((_, kind), line)| RulerMark { line, kind })
        .collect();
    out.sort_unstable_by_key(|m| (m.line, m.kind));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::InlineDiagnostic;

    fn diag(severity: DiagSeverity) -> InlineDiagnostic {
        InlineDiagnostic {
            start: 0,
            end: 1,
            severity,
            message: String::new(),
        }
    }

    #[test]
    fn marks_cover_every_kind_sorted_by_line_and_priority() {
        let mut deco = BufferDecorations::default();
        deco.diagnostics_by_line.insert(
            3,
            vec![diag(DiagSeverity::Warning), diag(DiagSeverity::Error)],
        );
        deco.diagnostics_by_line
            .insert(5, vec![diag(DiagSeverity::Warning)]);
        deco.diagnostics_by_line
            .insert(6, vec![diag(DiagSeverity::Hint)]);
        deco.gutter_by_line.insert(1, GutterMark::Added);
        deco.gutter_by_line.insert(2, GutterMark::Modified);
        deco.gutter_by_line.insert(4, GutterMark::Deleted);
        deco.gutter_by_line.insert(7, GutterMark::None);
        let marks = collect_ruler_marks(
            &RulerSources {
                decorations: Some(&deco),
                search_lines: &[8, 8, 3],
                agent_edit_lines: &[9],
                caret_lines: &[3],
            },
            10,
            0,
        );
        use RulerMarkKind as K;
        let got: Vec<(usize, K)> = marks.iter().map(|m| (m.line, m.kind)).collect();
        assert_eq!(
            got,
            vec![
                (1, K::GitAdded),
                (2, K::GitModified),
                (3, K::Caret),
                (3, K::Error),
                (3, K::Search),
                (4, K::GitDeleted),
                (5, K::Warning),
                (8, K::Search),
                (9, K::AgentEdit),
            ]
        );
    }

    #[test]
    fn large_buffers_stay_bounded_per_bucket() {
        let lines: Vec<usize> = (0..1_000_000).step_by(3).collect();
        let marks = collect_ruler_marks(
            &RulerSources {
                search_lines: &lines,
                caret_lines: &[999_999, 5_000_000],
                ..RulerSources::default()
            },
            1_000_000,
            200,
        );
        let search = marks
            .iter()
            .filter(|m| m.kind == RulerMarkKind::Search)
            .count();
        assert_eq!(search, 200, "one search mark per bucket");
        assert!(
            marks
                .iter()
                .any(|m| m.kind == RulerMarkKind::Caret && m.line == 999_999)
        );
        assert_eq!(marks.len(), 201, "out-of-range lines are dropped");
        assert!(marks.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn empty_buffers_have_no_marks() {
        assert!(
            collect_ruler_marks(
                &RulerSources {
                    caret_lines: &[0],
                    ..RulerSources::default()
                },
                0,
                10
            )
            .is_empty()
        );
    }
}
