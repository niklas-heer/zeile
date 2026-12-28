//! Edits, change sets, transactions, and undo history.
//!
//! A [`ChangeSet`] is a sorted list of non-overlapping [`Edit`]s, all expressed
//! in the coordinates of the document *before* the change. Applying it returns
//! the [`TreeSitterEdit`]s an incremental parser needs, and every change set
//! can produce its exact inverse for undo.

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use similar::{DiffOp, TextDiff};

use crate::document::DocumentText;
use crate::pos::{Affinity, Anchor, ByteOffset, LineIdx, Revision, SelectionRange, SelectionSet};

/// Replace the bytes `start..end` with `insert`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Edit {
    pub start: ByteOffset,
    pub end: ByteOffset,
    pub insert: String,
}

impl Edit {
    #[must_use]
    pub fn new(start: ByteOffset, end: ByteOffset, insert: impl Into<String>) -> Self {
        Self {
            start,
            end,
            insert: insert.into(),
        }
    }

    /// Insert `text` at `at`.
    #[must_use]
    pub fn insert(at: ByteOffset, text: impl Into<String>) -> Self {
        Self::new(at, at, text)
    }

    /// Delete `start..end`.
    #[must_use]
    pub fn delete(start: ByteOffset, end: ByteOffset) -> Self {
        Self::new(start, end, String::new())
    }

    /// Number of bytes removed.
    #[must_use]
    pub fn deleted_len(&self) -> usize {
        self.end.0.saturating_sub(self.start.0)
    }
}

/// Why a change set is invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeSetError {
    /// An edit's end is before its start.
    InvertedRange { start: ByteOffset, end: ByteOffset },
    /// Two edits overlap.
    Overlap { first: usize, second: usize },
    /// An edit reaches past the end of the document.
    OutOfBounds { offset: ByteOffset, len: usize },
    /// An edit boundary splits a UTF-8 character.
    NotCharBoundary(ByteOffset),
}

impl fmt::Display for ChangeSetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvertedRange { start, end } => {
                write!(f, "edit range {}..{} is inverted", start.0, end.0)
            }
            Self::Overlap { first, second } => write!(f, "edits {first} and {second} overlap"),
            Self::OutOfBounds { offset, len } => {
                write!(f, "offset {} is past the document end ({len})", offset.0)
            }
            Self::NotCharBoundary(o) => write!(f, "offset {} is not a char boundary", o.0),
        }
    }
}

impl std::error::Error for ChangeSetError {}

/// A row/column point as used by `tree_sitter::Point`. The row is the rope line
/// index and the column is a byte offset within that line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TreeSitterPoint {
    pub row: usize,
    pub column: usize,
}

/// Everything needed to build a `tree_sitter::InputEdit`. Apply a returned
/// `Vec<TreeSitterEdit>` to a tree in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TreeSitterEdit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start_position: TreeSitterPoint,
    pub old_end_position: TreeSitterPoint,
    pub new_end_position: TreeSitterPoint,
}

/// A validated, sorted set of non-overlapping edits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChangeSet {
    edits: Vec<Edit>,
    /// `prefix_added[i]` is the number of bytes inserted by `edits[..i]`.
    prefix_added: Vec<usize>,
    /// `prefix_removed[i]` is the number of bytes removed by `edits[..i]`.
    prefix_removed: Vec<usize>,
}

impl ChangeSet {
    /// What turns `old` into `new`, line by line, so that whatever is the same stays alone.
    /// Texts too different to compare quickly give coarser edits.
    #[must_use]
    pub fn between(old: &str, new: &str) -> Self {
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
        let edits = diff
            .ops()
            .iter()
            .filter(|op| !matches!(op, DiffOp::Equal { .. }))
            .map(|op| {
                let (a, b) = (op.old_range(), op.new_range());
                Edit::new(
                    ByteOffset(from[a.start]),
                    ByteOffset(from[a.end]),
                    &new[to[b.start]..to[b.end]],
                )
            })
            .collect();
        let whole = || Edit::new(ByteOffset(0), ByteOffset(old.len()), new);
        Self::new(edits)
            .or_else(|_| Self::new(vec![whole()]))
            .unwrap_or_default()
    }

    /// Maps `range` like [`SelectionRange::map_through`]. When its text was replaced, only
    /// the cursor stays, in the same line and column of the replacement if there is one.
    #[must_use]
    pub fn carry(
        &self,
        range: SelectionRange,
        before: &DocumentText,
        after: &DocumentText,
    ) -> SelectionRange {
        let (start, end) = (range.start().0, range.end().0.max(range.start().0 + 1));
        let mut replaced = self.edits.iter().filter(|e| e.start != e.end);
        if !replaced.any(|e| e.start.0 < end && start < e.end.0) {
            return range.map_through(self);
        }
        let cursor = range.cursor(before);
        let edit = self
            .edits
            .iter()
            .find(|e| e.start <= cursor && cursor < e.end);
        let at = edit.map_or_else(
            || self.map_offset(cursor, Affinity::After),
            |e| {
                let line = before.byte_to_line(cursor);
                let column = cursor.0 - before.line_start_byte(line).0;
                let first = self.map_offset(e.start, Affinity::Before);
                let last = ByteOffset(first.0 + e.insert.trim_end_matches(['\n', '\r']).len());
                let down = line.0 - before.byte_to_line(e.start).0;
                let line = (after.byte_to_line(first).0 + down).min(after.byte_to_line(last).0);
                let start = after.line_start_byte(LineIdx(line));
                let end = start.0 + after.line_text_without_newline(LineIdx(line)).len();
                let at = after.snap(ByteOffset((start.0 + column).min(end)));
                // A block cursor stands on a character, not behind the last one.
                if at.0 == end && end > start.0 && !range.is_empty() {
                    after.prev_grapheme(at)
                } else {
                    at
                }
            },
        );
        let point = SelectionRange::point(at);
        if range.is_empty() {
            point
        } else {
            point.min_width_1(after)
        }
    }

    /// A change set that changes nothing.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            edits: Vec::new(),
            prefix_added: vec![0],
            prefix_removed: vec![0],
        }
    }

    /// Sorts `edits` by position and checks they do not overlap. Several pure
    /// insertions at one position keep their given order. An edit may start
    /// exactly where the previous one ends.
    pub fn new(mut edits: Vec<Edit>) -> Result<Self, ChangeSetError> {
        for e in &edits {
            if e.end < e.start {
                return Err(ChangeSetError::InvertedRange {
                    start: e.start,
                    end: e.end,
                });
            }
        }
        edits.sort_by_key(|e| (e.start, e.end));
        for (i, pair) in edits.windows(2).enumerate() {
            if pair[1].start < pair[0].end {
                return Err(ChangeSetError::Overlap {
                    first: i,
                    second: i + 1,
                });
            }
        }
        let mut prefix_added = Vec::with_capacity(edits.len() + 1);
        let mut prefix_removed = Vec::with_capacity(edits.len() + 1);
        let (mut added, mut removed) = (0, 0);
        prefix_added.push(0);
        prefix_removed.push(0);
        for e in &edits {
            added += e.insert.len();
            removed += e.deleted_len();
            prefix_added.push(added);
            prefix_removed.push(removed);
        }
        Ok(Self {
            edits,
            prefix_added,
            prefix_removed,
        })
    }

    /// Like [`ChangeSet::new`], but silently drops edits that overlap an
    /// earlier one. Useful for multi-cursor commands where two cursors can
    /// target the same text.
    #[must_use]
    pub fn new_dedup(mut edits: Vec<Edit>) -> Self {
        edits.retain(|e| e.start <= e.end);
        edits.sort_by_key(|e| (e.start, e.end));
        let mut kept: Vec<Edit> = Vec::with_capacity(edits.len());
        for e in edits {
            if kept.last().is_none_or(|last| e.start >= last.end) {
                kept.push(e);
            }
        }
        Self::new(kept).unwrap_or_else(|_| Self::empty())
    }

    #[must_use]
    pub fn edits(&self) -> &[Edit] {
        &self.edits
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    /// Document length after applying this change set to a document of
    /// `old_len` bytes.
    #[must_use]
    pub fn new_len(&self, old_len: usize) -> usize {
        let added = self.prefix_added.last().copied().unwrap_or(0);
        let removed = self.prefix_removed.last().copied().unwrap_or(0);
        (old_len + added).saturating_sub(removed)
    }

    /// Checks that every edit lies inside `text` on char boundaries.
    pub fn validate(&self, text: &DocumentText) -> Result<(), ChangeSetError> {
        let len = text.len_bytes();
        for e in &self.edits {
            for o in [e.start, e.end] {
                if o.0 > len {
                    return Err(ChangeSetError::OutOfBounds { offset: o, len });
                }
                if !text.is_char_boundary(o) {
                    return Err(ChangeSetError::NotCharBoundary(o));
                }
                if e.start == e.end {
                    break;
                }
            }
        }
        Ok(())
    }

    /// The change set that undoes this one. `original` must be the document
    /// this change set applies to, before applying it.
    pub fn invert(&self, original: &DocumentText) -> Result<Self, ChangeSetError> {
        self.validate(original)?;
        let mut inverse = Vec::with_capacity(self.edits.len());
        for (i, e) in self.edits.iter().enumerate() {
            let new_start = e.start.0 + self.prefix_added[i] - self.prefix_removed[i];
            inverse.push(Edit::new(
                ByteOffset(new_start),
                ByteOffset(new_start + e.insert.len()),
                if e.start == e.end {
                    String::new()
                } else {
                    original.slice_str(e.start, e.end).into_owned()
                },
            ));
        }
        Self::new(inverse)
    }

    /// Applies the change set and returns the matching tree-sitter edits.
    pub fn apply(&self, text: &mut DocumentText) -> Result<Vec<TreeSitterEdit>, ChangeSetError> {
        self.validate(text)?;
        Ok(self.apply_validated(text))
    }

    /// Build the inverse and apply to the same snapshot with a single validation.
    pub(crate) fn apply_with_inverse(
        &self,
        text: &mut DocumentText,
    ) -> Result<(Self, Vec<TreeSitterEdit>), ChangeSetError> {
        let inverse = self.invert(text)?;
        Ok((inverse, self.apply_validated(text)))
    }

    fn apply_validated(&self, text: &mut DocumentText) -> Vec<TreeSitterEdit> {
        let point = |t: &DocumentText, b: usize| {
            let (line, col) = t.line_col_bytes(ByteOffset(b));
            TreeSitterPoint {
                row: line.0,
                column: col,
            }
        };
        let mut out = Vec::with_capacity(self.edits.len());
        // Apply back to front so earlier offsets stay valid; each tree-sitter
        // edit is then expressed in the document as it is at that moment.
        for e in self.edits.iter().rev() {
            let start_position = point(text, e.start.0);
            let inline = text.edit_stays_on_line(e.start.0, e.end.0, &e.insert);
            let same_row = |bytes| TreeSitterPoint {
                row: start_position.row,
                column: start_position.column + bytes,
            };
            let old_end_position = if inline || e.start == e.end {
                same_row(e.deleted_len())
            } else {
                point(text, e.end.0)
            };
            text.replace_range(e.start.0, e.end.0, &e.insert);
            let new_end_byte = e.start.0 + e.insert.len();
            out.push(TreeSitterEdit {
                start_byte: e.start.0,
                old_end_byte: e.end.0,
                new_end_byte,
                start_position,
                old_end_position,
                new_end_position: if inline {
                    same_row(e.insert.len())
                } else {
                    point(text, new_end_byte)
                },
            });
        }
        out
    }

    /// Maps a pre-change offset to the post-change document.
    ///
    /// Offsets inside deleted text land at the start (`Before`) or end
    /// (`After`) of the replacement. At a pure insertion point, `Before`
    /// stays in front of the inserted text and `After` moves past it.
    #[must_use]
    pub fn map_offset(&self, offset: ByteOffset, affinity: Affinity) -> ByteOffset {
        let o = offset.0;
        let idx = self.edits.partition_point(|e| e.end.0 < o);
        let mut added = self.prefix_added[idx];
        let mut removed = self.prefix_removed[idx];
        for e in &self.edits[idx..] {
            if o < e.start.0 {
                break;
            }
            let ins = e.insert.len();
            if e.start == e.end {
                // Pure insertion exactly at `o`.
                match affinity {
                    Affinity::Before => break,
                    Affinity::After => {
                        added += ins;
                        continue;
                    }
                }
            }
            if o < e.end.0 || o == e.start.0 {
                let base = e.start.0 + added - removed;
                return ByteOffset(match affinity {
                    Affinity::Before => base,
                    Affinity::After => base + ins,
                });
            }
            // `o` sits exactly at the end of a deletion.
            added += ins;
            removed += e.deleted_len();
        }
        ByteOffset((o + added).saturating_sub(removed))
    }

    /// Maps an anchor, keeping its affinity.
    #[must_use]
    pub fn map_anchor(&self, anchor: Anchor) -> Anchor {
        Anchor::new(
            self.map_offset(anchor.offset, anchor.affinity),
            anchor.affinity,
        )
    }
}

/// A change set bound to a document revision, with an optional selection to
/// install afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    /// When set, the transaction is rejected unless the document is at this
    /// revision.
    pub expected_revision: Option<Revision>,
    pub changes: ChangeSet,
    /// The selection after the change. When `None`, the current selection is
    /// mapped through the changes.
    pub next_selection: Option<SelectionSet>,
}

impl Transaction {
    #[must_use]
    pub fn new(changes: ChangeSet) -> Self {
        Self {
            expected_revision: None,
            changes,
            next_selection: None,
        }
    }

    #[must_use]
    pub fn with_expected_revision(mut self, revision: Revision) -> Self {
        self.expected_revision = Some(revision);
        self
    }

    #[must_use]
    pub fn with_selection(mut self, selection: SelectionSet) -> Self {
        self.next_selection = Some(selection);
        self
    }
}

/// Why a transaction was rejected. A rejected transaction changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransactionError {
    StaleRevision {
        expected: Revision,
        actual: Revision,
    },
    InvalidChanges(ChangeSetError),
    ReadOnly,
}

impl fmt::Display for TransactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleRevision { expected, actual } => write!(
                f,
                "transaction expected revision {} but the document is at {}",
                expected.0, actual.0
            ),
            Self::InvalidChanges(e) => write!(f, "invalid changes: {e}"),
            Self::ReadOnly => f.write_str("buffer is read-only"),
        }
    }
}

impl std::error::Error for TransactionError {}

impl From<ChangeSetError> for TransactionError {
    fn from(e: ChangeSetError) -> Self {
        Self::InvalidChanges(e)
    }
}

#[derive(Debug, Clone)]
struct UndoStep {
    forward: ChangeSet,
    inverse: ChangeSet,
}

#[derive(Debug, Clone)]
struct UndoEntry {
    steps: Vec<UndoStep>,
    selection_before: SelectionSet,
    selection_after: SelectionSet,
}

/// What an undo or redo did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryReplay {
    /// The selection to restore.
    pub selection: SelectionSet,
    /// The change sets applied, in order. Map other views' selections through
    /// each of them.
    pub applied: Vec<ChangeSet>,
    pub syntax_edits: Vec<TreeSitterEdit>,
}

/// Default number of undo entries kept.
pub const DEFAULT_UNDO_CAPACITY: usize = 256;

/// Linear undo/redo history. Steps recorded while a group is open (for
/// example during one Insert-mode session) undo together.
#[derive(Debug, Clone)]
pub struct UndoHistory {
    undo: VecDeque<UndoEntry>,
    redo: Vec<UndoEntry>,
    capacity: usize,
    group_open: bool,
    group_started: bool,
    /// Entries ever recorded.
    recorded: u64,
}

/// Where a history was when several changes began that count as one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HistoryMark {
    recorded: u64,
    open: bool,
    started: bool,
}

impl Default for UndoHistory {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_UNDO_CAPACITY)
    }
}

impl UndoHistory {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A history keeping at most `capacity` entries (at least one).
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            capacity: capacity.max(1),
            group_open: false,
            group_started: false,
            recorded: 0,
        }
    }

    /// Ends an open group, so that what follows is a step of its own.
    pub(crate) fn mark(&mut self) -> HistoryMark {
        let mark = HistoryMark {
            recorded: self.recorded,
            open: self.group_open,
            started: self.group_started,
        };
        self.end_group();
        mark
    }

    /// [`Self::mark`] for changes that belong to those since `earlier`.
    pub(crate) fn mark_again(&mut self, earlier: HistoryMark) -> HistoryMark {
        HistoryMark {
            recorded: earlier.recorded,
            ..self.mark()
        }
    }

    /// Makes everything recorded since `mark` one entry. `typing` says that the person goes
    /// on typing, so a group that was open then opens again.
    pub(crate) fn merge_since(&mut self, mark: HistoryMark, typing: bool) {
        let new = usize::try_from(self.recorded - mark.recorded).unwrap_or(usize::MAX);
        // They count as one from now on, also for a step that goes on later.
        self.recorded = mark.recorded + u64::from(new > 0);
        let first = self.undo.len().saturating_sub(new);
        let mut rest = self.undo.split_off(first).into_iter();
        if let Some(mut entry) = rest.next() {
            for next in rest {
                entry.steps.extend(next.steps);
                entry.selection_after = next.selection_after;
            }
            self.undo.push_back(entry);
        }
        if self.group_open {
            // One of the changes began to type, and what the person types joins it.
            self.group_started = new > 0;
        } else if typing && mark.open {
            self.group_open = true;
            self.group_started = mark.started && new == 0;
        }
    }

    /// Records one applied change. Clears the redo stack.
    pub fn record(
        &mut self,
        forward: ChangeSet,
        inverse: ChangeSet,
        selection_before: &SelectionSet,
        selection_after: &SelectionSet,
    ) {
        self.redo.clear();
        let step = UndoStep { forward, inverse };
        if self.group_open
            && self.group_started
            && let Some(entry) = self.undo.back_mut()
        {
            entry.steps.push(step);
            entry.selection_after = selection_after.clone();
            return;
        }
        self.undo.push_back(UndoEntry {
            steps: vec![step],
            selection_before: selection_before.clone(),
            selection_after: selection_after.clone(),
        });
        self.recorded += 1;
        self.group_started = self.group_open;
        while self.undo.len() > self.capacity {
            self.undo.pop_front();
        }
    }

    /// Starts grouping subsequent records into one undo entry.
    pub fn begin_group(&mut self) {
        self.group_open = true;
        self.group_started = false;
    }

    /// Closes the current group.
    pub fn end_group(&mut self) {
        self.group_open = false;
        self.group_started = false;
    }

    #[must_use]
    pub fn is_group_open(&self) -> bool {
        self.group_open
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    /// Reverts the latest entry. Returns `Ok(None)` when there is nothing to
    /// undo.
    pub fn undo(
        &mut self,
        text: &mut DocumentText,
    ) -> Result<Option<HistoryReplay>, ChangeSetError> {
        self.end_group();
        let Some(entry) = self.undo.pop_back() else {
            return Ok(None);
        };
        let mut applied = Vec::with_capacity(entry.steps.len());
        let mut syntax_edits = Vec::new();
        for step in entry.steps.iter().rev() {
            syntax_edits.extend(step.inverse.apply(text)?);
            applied.push(step.inverse.clone());
        }
        let mut selection = entry.selection_before.clone();
        selection.clamp(text.len_bytes());
        self.redo.push(entry);
        Ok(Some(HistoryReplay {
            selection,
            applied,
            syntax_edits,
        }))
    }

    /// Re-applies the latest undone entry. Returns `Ok(None)` when there is
    /// nothing to redo.
    pub fn redo(
        &mut self,
        text: &mut DocumentText,
    ) -> Result<Option<HistoryReplay>, ChangeSetError> {
        self.end_group();
        let Some(entry) = self.redo.pop() else {
            return Ok(None);
        };
        let mut applied = Vec::with_capacity(entry.steps.len());
        let mut syntax_edits = Vec::new();
        for step in &entry.steps {
            syntax_edits.extend(step.forward.apply(text)?);
            applied.push(step.forward.clone());
        }
        let mut selection = entry.selection_after.clone();
        selection.clamp(text.len_bytes());
        self.undo.push_back(entry);
        Ok(Some(HistoryReplay {
            selection,
            applied,
            syntax_edits,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(n: usize) -> ByteOffset {
        ByteOffset(n)
    }

    #[test]
    fn a_change_set_between_texts_leaves_what_is_the_same_alone() {
        let (old, new) = ("a\nb\nc\nd", "a\nB\nc\nd\ne\n");
        let changes = ChangeSet::between(old, new);
        assert_eq!(
            changes.edits(),
            [
                Edit::new(b(2), b(4), "B\n"),
                Edit::new(b(6), b(7), "d\ne\n")
            ]
        );
        for (old, new) in [
            (old, new),
            ("", "x\r\ny"),
            ("x\r\ny\r\n", ""),
            ("é\n日\n", "日\né"),
        ] {
            let mut text = DocumentText::from(old);
            ChangeSet::between(old, new).apply(&mut text).unwrap();
            assert_eq!(text.to_string(), new);
        }
        assert!(ChangeSet::between(old, old).is_empty());
    }

    #[test]
    fn edit_positions_match_the_rope_across_line_breaks_and_chunk_edges() {
        let source = "a\r\nb\rc\n日\u{85}d\u{2028}e\u{2029}f\u{0b}g\u{0c}h".repeat(90);
        let original = DocumentText::from(source.as_str());
        let point = |doc: &DocumentText, byte: usize| {
            let (line, column) = doc.line_col_bytes(b(byte));
            TreeSitterPoint {
                row: line.0,
                column,
            }
        };
        for (start, ch) in source.char_indices().step_by(7) {
            for (end, insert) in [(start, "é"), (start + ch.len_utf8(), ""), (start, "\r\n")] {
                let mut doc = original.clone();
                let changes = ChangeSet::new(vec![Edit::new(b(start), b(end), insert)]).unwrap();
                let edit = changes.apply(&mut doc).unwrap()[0];
                assert_eq!(edit.start_position, point(&original, start));
                assert_eq!(edit.old_end_position, point(&original, end));
                assert_eq!(edit.new_end_position, point(&doc, start + insert.len()));
            }
        }
    }

    #[test]
    fn rejects_overlap_and_inversion() {
        assert!(matches!(
            ChangeSet::new(vec![Edit::delete(b(0), b(3)), Edit::delete(b(2), b(4))]),
            Err(ChangeSetError::Overlap { .. })
        ));
        assert!(matches!(
            ChangeSet::new(vec![Edit::delete(b(3), b(1))]),
            Err(ChangeSetError::InvertedRange { .. })
        ));
        assert!(ChangeSet::new(vec![Edit::delete(b(0), b(2)), Edit::insert(b(2), "x")]).is_ok());
    }

    #[test]
    fn map_offset_affinity() {
        let cs = ChangeSet::new(vec![Edit::insert(b(2), "xyz"), Edit::delete(b(5), b(8))])
            .expect("valid");
        assert_eq!(cs.map_offset(b(1), Affinity::After), b(1));
        assert_eq!(cs.map_offset(b(2), Affinity::Before), b(2));
        assert_eq!(cs.map_offset(b(2), Affinity::After), b(5));
        assert_eq!(cs.map_offset(b(4), Affinity::Before), b(7));
        assert_eq!(cs.map_offset(b(6), Affinity::Before), b(8));
        assert_eq!(cs.map_offset(b(8), Affinity::Before), b(8));
        assert_eq!(cs.map_offset(b(10), Affinity::Before), b(10));
    }

    #[test]
    fn grouped_undo_reverts_together() {
        let mut text = DocumentText::from("abc");
        let mut h = UndoHistory::new();
        let sel = SelectionSet::single(b(0));
        h.begin_group();
        for (at, s) in [(3, "d"), (4, "e")] {
            let cs = ChangeSet::new(vec![Edit::insert(b(at), s)]).expect("valid");
            let inv = cs.invert(&text).expect("valid");
            cs.apply(&mut text).expect("valid");
            h.record(cs, inv, &sel, &sel);
        }
        h.end_group();
        assert_eq!(text.to_string(), "abcde");
        assert_eq!(h.undo_len(), 1);
        h.undo(&mut text).expect("consistent");
        assert_eq!(text.to_string(), "abc");
        h.redo(&mut text).expect("consistent");
        assert_eq!(text.to_string(), "abcde");
    }

    #[test]
    fn history_is_capped() {
        let mut text = DocumentText::new();
        let mut h = UndoHistory::with_capacity(3);
        let sel = SelectionSet::single(b(0));
        for _ in 0..10 {
            let cs = ChangeSet::new(vec![Edit::insert(b(0), "x")]).expect("valid");
            let inv = cs.invert(&text).expect("valid");
            cs.apply(&mut text).expect("valid");
            h.record(cs, inv, &sel, &sel);
        }
        assert_eq!(h.undo_len(), 3);
    }
}
