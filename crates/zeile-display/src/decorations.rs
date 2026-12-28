//! Decorations that keep their place while the text around them changes. The workers that make
//! them answer later, which takes seconds in a very large file.

use std::collections::BTreeMap;

use zeile_core::{TreeSitterEdit, TreeSitterPoint};

use crate::projection::BufferDecorations;
use crate::scene::InlineDiagnostic;

/// Each of these moves every line below it. With more of them at once, it is cheaper to drop
/// what is below the first and to wait for the workers.
const MAX_LINE_EDITS: usize = 256;

/// The diagnostics of a buffer, by line.
pub type Diagnostics = BTreeMap<usize, Vec<InlineDiagnostic>>;

impl BufferDecorations {
    /// Moves colours, change marks and diagnostics along with `edits`, which were applied one
    /// after the other.
    pub fn follow(&mut self, edits: &[TreeSitterEdit]) {
        follow_diagnostics(&mut self.diagnostics_by_line, edits);
        if let Some(row) = first_of_too_many(edits) {
            self.syntax_runs_by_line.split_off(&row);
            self.gutter_by_line.split_off(&row);
            return;
        }
        for edit in edits {
            move_spans(
                &mut self.syntax_runs_by_line,
                edit,
                |run| (run.0, run.1),
                |run, start, end| (start, end, run.2),
            );
            move_marks(&mut self.gutter_by_line, edit);
        }
    }
}

/// Moves `lines` as [`BufferDecorations::follow`] does, for whoever keeps a copy of some.
pub fn follow_diagnostics(lines: &mut Diagnostics, edits: &[TreeSitterEdit]) {
    if let Some(row) = first_of_too_many(edits) {
        lines.split_off(&row);
        return;
    }
    for edit in edits {
        move_spans(
            lines,
            edit,
            |d| (d.start, d.end),
            |d, start, end| {
                let mut moved = d.clone();
                (moved.start, moved.end) = (start, end);
                moved
            },
        );
    }
}

/// The first line that `edits` touch, when there are too many to follow.
fn first_of_too_many(edits: &[TreeSitterEdit]) -> Option<usize> {
    let lines = |e: &&TreeSitterEdit| e.old_end_position.row != e.new_end_position.row;
    if edits.iter().filter(lines).count() <= MAX_LINE_EDITS {
        return None;
    }
    edits.iter().map(|e| e.start_position.row).min()
}

const fn at(row: usize, column: usize) -> TreeSitterPoint {
    TreeSitterPoint { row, column }
}

fn before(a: TreeSitterPoint, b: TreeSitterPoint) -> bool {
    (a.row, a.column) < (b.row, b.column)
}

/// Where `p`, which is not before the end of what `edit` replaced, is afterwards.
const fn after(p: TreeSitterPoint, edit: &TreeSitterEdit) -> TreeSitterPoint {
    let (old, new) = (edit.old_end_position, edit.new_end_position);
    if p.row == old.row {
        // An end can lie past the end of its line.
        let past = p.column.saturating_sub(old.column);
        at(new.row, new.column.saturating_add(past))
    } else {
        at(p.row - old.row + new.row, p.column)
    }
}

fn move_spans<T>(
    lines: &mut BTreeMap<usize, Vec<T>>,
    edit: &TreeSitterEdit,
    span: impl Fn(&T) -> (usize, usize),
    with: impl Fn(&T, usize, usize) -> T,
) {
    let (first, old_end) = (edit.start_position, edit.old_end_position);
    let rest = move_lines(lines, edit);
    for (row, spans) in rest {
        for item in &spans {
            let (start, end) = span(item);
            let (start, end) = (at(row, start), at(row, end));
            if start == end {
                // It marks a place between two letters.
                let place = if before(start, first) {
                    start
                } else if before(start, old_end) {
                    first
                } else {
                    after(start, edit)
                };
                let moved = with(item, place.column, place.column);
                lines.entry(place.row).or_default().push(moved);
                continue;
            }
            let from = if before(start, first) {
                start
            } else if before(start, old_end) {
                edit.new_end_position
            } else {
                after(start, edit)
            };
            let to = if !before(first, end) {
                end
            } else if before(end, old_end) {
                first
            } else {
                after(end, edit)
            };
            let mut put = |row: usize, start: usize, end: usize| {
                if start < end {
                    let line = lines.entry(row).or_default();
                    line.push(with(item, start, end));
                }
            };
            if from.row == to.row {
                put(from.row, from.column, to.column);
            } else if from.row < to.row {
                // A line break in the middle.
                put(from.row, from.column, first.column);
                put(to.row, 0, to.column);
            }
        }
    }
}

/// Moves the lines below `edit`, and takes out those it touched.
fn move_lines<T>(lines: &mut BTreeMap<usize, T>, edit: &TreeSitterEdit) -> BTreeMap<usize, T> {
    let (old, new) = (edit.old_end_position.row, edit.new_end_position.row);
    let mut touched = if old == new {
        BTreeMap::new()
    } else {
        lines.split_off(&edit.start_position.row)
    };
    if old == new {
        for row in edit.start_position.row..=old {
            touched.extend(lines.remove_entry(&row));
        }
    } else {
        let below = touched.split_off(&(old + 1));
        lines.extend(below.into_iter().map(|(row, v)| (row - old + new, v)));
    }
    touched
}

fn move_marks<T: Copy>(marks: &mut BTreeMap<usize, T>, edit: &TreeSitterEdit) {
    let (first, old_end) = (edit.start_position, edit.old_end_position);
    for (row, mark) in move_lines(marks, edit) {
        // The mark of a line goes with the text at its start.
        let start = at(row, 0);
        let row = if row > first.row || !before(start, first) {
            if before(start, old_end) {
                continue;
            }
            after(start, edit).row
        } else {
            row
        };
        marks.entry(row).or_insert(mark);
    }
}

#[cfg(test)]
mod tests {
    use zeile_core::{
        ByteOffset, ChangeSet, DocumentText, Edit, SelectionSet, TextDocument, Transaction,
    };

    use super::*;
    use crate::scene::{DiagSeverity, DisplayFace, GutterMark};

    /// Every word of `text` as a run, so that the text under a run can be checked.
    fn words(text: &str) -> BufferDecorations {
        let mut deco = BufferDecorations::default();
        for (row, line) in text.lines().enumerate() {
            let mut runs = Vec::new();
            let mut start = 0;
            for word in line.split(' ') {
                if !word.is_empty() {
                    runs.push((start, start + word.len(), DisplayFace::Keyword));
                }
                start += word.len() + 1;
            }
            if !runs.is_empty() {
                deco.syntax_runs_by_line.insert(row, runs);
            }
        }
        deco
    }

    fn covered(deco: &BufferDecorations, text: &str) -> Vec<String> {
        let lines: Vec<&str> = text.lines().collect();
        let runs = deco.syntax_runs_by_line.iter();
        runs.flat_map(|(row, runs)| {
            let line = lines[*row];
            runs.iter().map(move |r| line[r.0..r.1].to_owned())
        })
        .collect()
    }

    fn document(text: &str) -> TextDocument {
        TextDocument::new(DocumentText::from(text))
    }

    fn apply(doc: &mut TextDocument, deco: &mut BufferDecorations, edit: Edit) {
        let changes = ChangeSet::new(vec![edit]).expect("one edit");
        let caret = SelectionSet::single(ByteOffset(0));
        doc.apply_transaction(&Transaction::new(changes), &caret)
            .expect("fits");
        deco.follow(&doc.take_syntax_edits());
    }

    /// Replaces `range` of `text` and returns the text and what the runs then cover.
    fn edited(text: &str, range: std::ops::Range<usize>, new: &str) -> (String, Vec<String>) {
        let mut doc = document(text);
        let mut deco = words(text);
        let edit = Edit::new(ByteOffset(range.start), ByteOffset(range.end), new);
        apply(&mut doc, &mut deco, edit);
        let text = doc.text().to_string();
        let covered = covered(&deco, &text);
        (text, covered)
    }

    #[test]
    fn a_new_line_moves_the_colours_below_it() {
        let (text, covered) = edited("fn one\nfn two\nfn three\n", 6..6, "\nlet x");
        assert_eq!(text, "fn one\nlet x\nfn two\nfn three\n");
        assert_eq!(covered, ["fn", "one", "fn", "two", "fn", "three"]);
    }

    #[test]
    fn typing_in_a_word_keeps_its_colour() {
        let (_, covered) = edited("fn main now", 5..5, "xy");
        assert_eq!(covered, ["fn", "maxyin", "now"]);
        let (_, covered) = edited("fn main now", 3..3, "é ");
        assert_eq!(covered, ["fn", "main", "now"]);
    }

    #[test]
    fn deleted_text_takes_its_colours_with_it() {
        let (_, covered) = edited("fn main now", 3..8, "");
        assert_eq!(covered, ["fn", "now"]);
        // From the middle of one word to the middle of another, two lines further.
        let (text, covered) = edited("one two\nthree\nfour five\nsix", 5..16, "");
        assert_eq!(text, "one tur five\nsix");
        assert_eq!(covered, ["one", "t", "ur", "five", "six"]);
    }

    #[test]
    fn a_line_break_splits_a_colour() {
        let (_, covered) = edited("one twothree four", 7..7, "\n  ");
        assert_eq!(covered, ["one", "two", "  three", "four"]);
    }

    #[test]
    fn many_cursors_leave_no_colour_in_a_wrong_place() {
        let text = "a é\n".repeat(300);
        for (new, below) in [("💡", true), ("\n", false)] {
            let mut doc = document(&text);
            let mut deco = words(&text);
            let starts = (0..300).map(|line| ByteOffset(line * 5));
            let edits = starts.map(|at| Edit::new(at, at, new)).collect();
            let caret = SelectionSet::single(ByteOffset(0));
            let changes = ChangeSet::new(edits).expect("apart");
            doc.apply_transaction(&Transaction::new(changes), &caret)
                .expect("fits");
            deco.follow(&doc.take_syntax_edits());
            let covered = covered(&deco, &doc.text().to_string());
            assert_eq!(!covered.is_empty(), below, "{new:?}");
            assert!(covered.iter().all(|word| word == "a" || word == "é"));
        }
    }

    #[test]
    fn a_problem_between_two_letters_stays_there() {
        let mut deco = BufferDecorations::default();
        let problem = |at| InlineDiagnostic {
            start: at,
            end: at,
            severity: DiagSeverity::Error,
            message: "expected `;`".into(),
        };
        deco.diagnostics_by_line.insert(0, vec![problem(1)]);
        let mut doc = document("abc");
        let insert = |at, new: &str| Edit::new(ByteOffset(at), ByteOffset(at), new);
        apply(&mut doc, &mut deco, insert(3, "é"));
        assert_eq!(deco.diagnostics_by_line[&0], [problem(1)]);
        apply(&mut doc, &mut deco, insert(0, "\nx"));
        assert_eq!(deco.diagnostics_by_line[&1], [problem(2)]);
        let line = Edit::new(ByteOffset(1), ByteOffset(5), "");
        apply(&mut doc, &mut deco, line);
        assert_eq!(deco.diagnostics_by_line[&1], [problem(0)]);
    }

    #[test]
    fn change_marks_stay_with_their_lines() {
        let mut deco = BufferDecorations::default();
        deco.gutter_by_line.insert(0, GutterMark::Added);
        deco.gutter_by_line.insert(2, GutterMark::Modified);
        let mut doc = document("a\nb\nc\n");
        // A line above the first, then the line `b` goes.
        for (range, new) in [(0..0, "new\n"), (6..8, "")] {
            let edit = Edit::new(ByteOffset(range.start), ByteOffset(range.end), new);
            apply(&mut doc, &mut deco, edit);
        }
        assert_eq!(doc.text().to_string(), "new\na\nc\n");
        let marks: Vec<_> = deco.gutter_by_line.into_iter().collect();
        assert_eq!(marks, [(1, GutterMark::Added), (2, GutterMark::Modified)]);
    }
}
