//! Line and word diffs against a baseline, built on `similar`.

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Duration;

use similar::{DiffOp, TextDiff};

use crate::scene::GutterMark;

/// How a word range differs from the baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WordDiffKind {
    /// Words inserted where the baseline had none.
    Added,
    /// Words that replace different baseline words.
    Modified,
}

/// A changed word range on one line of the current text (line-local bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WordDiffChange {
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub kind: WordDiffKind,
}

fn strip_newline(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

/// Word-level changes in `new` relative to `old`, as byte ranges of `new`.
#[must_use]
pub fn word_diff_line(old: &str, new: &str) -> Vec<(usize, usize, WordDiffKind)> {
    let diff = TextDiff::from_words(old, new);
    let mut offsets = Vec::with_capacity(diff.new_slices().len() + 1);
    let mut at = 0;
    offsets.push(0);
    for token in diff.new_slices() {
        at += token.len();
        offsets.push(at);
    }
    let mut out: Vec<(usize, usize, WordDiffKind)> = Vec::new();
    for op in diff.ops() {
        let (index, len, kind) = match *op {
            DiffOp::Insert {
                new_index, new_len, ..
            } => (new_index, new_len, WordDiffKind::Added),
            DiffOp::Replace {
                new_index, new_len, ..
            } => (new_index, new_len, WordDiffKind::Modified),
            DiffOp::Equal { .. } | DiffOp::Delete { .. } => continue,
        };
        let (start, end) = (offsets[index], offsets[index + len]);
        if start < end {
            out.push((start, end, kind));
        }
    }
    out
}

/// Word-level changes for every line of `current` that replaces a line of
/// `baseline`. Wholly inserted lines are left to the gutter.
#[must_use]
pub fn word_diff_changes(baseline: &str, current: &str) -> Vec<WordDiffChange> {
    let diff = TextDiff::from_lines(baseline, current);
    let (old, new) = (diff.old_slices(), diff.new_slices());
    let mut out = Vec::new();
    for op in diff.ops() {
        if let DiffOp::Replace {
            old_index,
            old_len,
            new_index,
            new_len,
        } = *op
        {
            for i in 0..old_len.min(new_len) {
                let line = new_index + i;
                let changes =
                    word_diff_line(strip_newline(old[old_index + i]), strip_newline(new[line]));
                out.extend(
                    changes
                        .into_iter()
                        .map(|(start, end, kind)| WordDiffChange {
                            line,
                            start,
                            end,
                            kind,
                        }),
                );
            }
        }
    }
    out
}

/// What turns `old` into `new`: the byte range of `old` each changed run of lines takes,
/// and the text that replaces it. Texts too different to compare quickly give coarser runs.
#[must_use]
pub fn line_edits<'a>(old: &str, new: &'a str) -> Vec<(Range<usize>, &'a str)> {
    let diff = TextDiff::configure()
        .timeout(Duration::from_millis(5))
        .diff_lines(old, new);
    let starts = |lines: &[&str]| {
        let ends = lines.iter().scan(0, |at, line| {
            *at += line.len();
            Some(*at)
        });
        std::iter::once(0).chain(ends).collect::<Vec<usize>>()
    };
    let (from, to) = (starts(diff.old_slices()), starts(diff.new_slices()));
    diff.ops()
        .iter()
        .filter(|op| !matches!(op, DiffOp::Equal { .. }))
        .map(|op| {
            let (a, b) = (op.old_range(), op.new_range());
            (from[a.start]..from[a.end], &new[to[b.start]..to[b.end]])
        })
        .collect()
}

/// Gutter marks for `current` relative to `baseline`, keyed by line.
#[must_use]
pub fn gutter_marks(baseline: &str, current: &str) -> BTreeMap<usize, GutterMark> {
    let diff = TextDiff::from_lines(baseline, current);
    let new_lines = diff.new_slices().len();
    let mut out = BTreeMap::new();
    for op in diff.ops() {
        match *op {
            DiffOp::Insert {
                new_index, new_len, ..
            } => {
                for line in new_index..new_index + new_len {
                    out.insert(line, GutterMark::Added);
                }
            }
            DiffOp::Replace {
                old_len,
                new_index,
                new_len,
                ..
            } => {
                for i in 0..new_len {
                    let mark = if i < old_len {
                        GutterMark::Modified
                    } else {
                        GutterMark::Added
                    };
                    out.insert(new_index + i, mark);
                }
            }
            DiffOp::Delete { new_index, .. } => {
                let line = new_index.min(new_lines.saturating_sub(1));
                out.entry(line).or_insert(GutterMark::Deleted);
            }
            DiffOp::Equal { .. } => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_edits_leave_what_is_the_same_alone() {
        let (old, new) = ("a\nb\nc\nd", "a\nB\nc\nd\ne\n");
        let edits = line_edits(old, new);
        assert_eq!(edits, [(2..4, "B\n"), (6..7, "d\ne\n")]);
        let mut text = old.to_owned();
        for (range, insert) in edits.into_iter().rev() {
            text.replace_range(range, insert);
        }
        assert_eq!(text, new);
        assert!(line_edits(old, old).is_empty());
    }

    #[test]
    fn word_diff_marks_changed_words() {
        assert_eq!(
            word_diff_line("let x = 1;", "let y = 1;"),
            vec![(4, 5, WordDiffKind::Modified)]
        );
        let new = "fn main() { run fast }";
        let changes = word_diff_line("fn main() { run }", new);
        assert!(
            changes
                .iter()
                .any(|&(s, e, k)| k == WordDiffKind::Added && new[s..e].contains("fast")),
            "{changes:?}"
        );
    }

    #[test]
    fn document_word_diff_and_gutter() {
        let base = "alpha beta\ngamma\ndelta\nomega\n";
        let cur = "alpha BETA\ngamma\nnew line\ndelta\n";
        let changes = word_diff_changes(base, cur);
        assert_eq!(
            changes,
            vec![WordDiffChange {
                line: 0,
                start: 6,
                end: 10,
                kind: WordDiffKind::Modified
            }]
        );
        let marks = gutter_marks(base, cur);
        assert_eq!(marks.get(&0), Some(&GutterMark::Modified));
        assert_eq!(marks.get(&1), None);
        assert_eq!(marks.get(&2), Some(&GutterMark::Added));
        assert_eq!(marks.get(&3), Some(&GutterMark::Deleted));
    }
}
