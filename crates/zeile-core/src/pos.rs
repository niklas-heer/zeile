//! Position, identity, and selection types.
//!
//! Every position inside Zeile is a UTF-8 byte offset into the document. UTF-16
//! positions ([`Utf16Pos`]) exist only for the LSP boundary.

use serde::{Deserialize, Serialize};

use crate::document::DocumentText;
use crate::transaction::ChangeSet;

/// A UTF-8 byte offset into a document.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct ByteOffset(pub usize);

/// A zero-based line index.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct LineIdx(pub usize);

/// A monotonically increasing document revision. Background work tags results
/// with the revision it was computed against so stale results can be dropped.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Revision(pub u64);

impl Revision {
    /// The revision that follows this one.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

/// Identifies a buffer inside a [`crate::workspace::Workspace`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct BufferId(pub u64);

/// Identifies a pane (view) inside a [`crate::workspace::Workspace`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct PaneId(pub u64);

/// Which side of an insertion a position sticks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Affinity {
    /// Stay before text inserted exactly at this position.
    #[default]
    Before,
    /// Move after text inserted exactly at this position.
    After,
}

/// A position that survives edits by being mapped through each [`ChangeSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Anchor {
    pub offset: ByteOffset,
    pub affinity: Affinity,
}

impl Anchor {
    #[must_use]
    pub const fn new(offset: ByteOffset, affinity: Affinity) -> Self {
        Self { offset, affinity }
    }
}

/// A UTF-16 position as used by the Language Server Protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Utf16Pos {
    pub line: u32,
    pub character: u32,
}

/// One selection: the half-open byte range between `anchor` and `head`.
///
/// Zeile follows Helix's block-cursor model: in Normal mode a selection covers
/// at least one grapheme, and the visible cursor sits on the grapheme at
/// [`SelectionRange::cursor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SelectionRange {
    pub anchor: ByteOffset,
    pub head: ByteOffset,
}

impl SelectionRange {
    #[must_use]
    pub const fn new(anchor: ByteOffset, head: ByteOffset) -> Self {
        Self { anchor, head }
    }

    /// An empty selection at `offset`.
    #[must_use]
    pub const fn point(offset: ByteOffset) -> Self {
        Self {
            anchor: offset,
            head: offset,
        }
    }

    #[must_use]
    pub fn start(&self) -> ByteOffset {
        self.anchor.min(self.head)
    }

    #[must_use]
    pub fn end(&self) -> ByteOffset {
        self.anchor.max(self.head)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.end().0 - self.start().0
    }

    /// True when the head is before the anchor.
    #[must_use]
    pub fn is_reversed(&self) -> bool {
        self.head < self.anchor
    }

    /// The same range with anchor and head swapped.
    #[must_use]
    pub const fn flip(self) -> Self {
        Self {
            anchor: self.head,
            head: self.anchor,
        }
    }

    /// The same range oriented so the head is at the end.
    #[must_use]
    pub fn forward(self) -> Self {
        Self::new(self.start(), self.end())
    }

    /// The same range oriented so the head is at the start.
    #[must_use]
    pub fn backward(self) -> Self {
        Self::new(self.end(), self.start())
    }

    /// True when `other` overlaps this range, or both are the same empty point.
    #[must_use]
    pub fn overlaps(&self, other: &Self) -> bool {
        self.start() == other.start() || (self.end() > other.start() && other.end() > self.start())
    }

    /// True when `offset` lies within the range (end exclusive).
    #[must_use]
    pub fn contains(&self, offset: ByteOffset) -> bool {
        self.start() <= offset && offset < self.end()
    }

    /// The block-cursor position: the grapheme just before the head for a
    /// forward selection, otherwise the head itself.
    #[must_use]
    pub fn cursor(&self, text: &DocumentText) -> ByteOffset {
        if self.head > self.anchor {
            text.prev_grapheme(self.head)
        } else {
            self.head
        }
    }

    /// Moves the cursor to `pos`. Without `extend` the result is a one-grapheme
    /// block on `pos`; with `extend` the anchor side is kept so the selection
    /// grows or shrinks like Helix's Select mode.
    #[must_use]
    pub fn put_cursor(self, text: &DocumentText, pos: ByteOffset, extend: bool) -> Self {
        if !extend {
            return Self::new(pos, text.next_grapheme(pos));
        }
        let anchor = if self.head >= self.anchor && pos < self.anchor {
            text.next_grapheme(self.anchor)
        } else if self.head < self.anchor && pos >= self.anchor {
            text.prev_grapheme(self.anchor)
        } else {
            self.anchor
        };
        if anchor <= pos {
            Self::new(anchor, text.next_grapheme(pos))
        } else {
            Self::new(anchor, pos)
        }
    }

    /// Grows an empty range to cover the grapheme at its position, when there is
    /// one. Normal mode keeps every range at least one grapheme wide.
    #[must_use]
    pub fn min_width_1(self, text: &DocumentText) -> Self {
        if self.is_empty() {
            Self::new(self.head, text.next_grapheme(self.head))
        } else {
            self
        }
    }

    /// Maps the range through a change set. Empty ranges follow insertions; the
    /// edges of non-empty ranges do not absorb text inserted at their borders.
    #[must_use]
    pub fn map_through(self, changes: &ChangeSet) -> Self {
        if self.is_empty() {
            let p = changes.map_offset(self.head, Affinity::After);
            return Self::point(p);
        }
        let start = changes.map_offset(self.start(), Affinity::After);
        let end = changes.map_offset(self.end(), Affinity::Before).max(start);
        if self.is_reversed() {
            Self::new(end, start)
        } else {
            Self::new(start, end)
        }
    }
}

/// A non-empty, sorted set of non-overlapping selections with one primary.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SelectionSet {
    ranges: Vec<SelectionRange>,
    primary: usize,
}

impl SelectionSet {
    /// One empty selection at `offset`.
    #[must_use]
    pub fn single(offset: ByteOffset) -> Self {
        Self::from_range(SelectionRange::point(offset))
    }

    /// One selection.
    #[must_use]
    pub fn from_range(range: SelectionRange) -> Self {
        Self {
            ranges: vec![range],
            primary: 0,
        }
    }

    /// Builds a normalized set. Returns `None` when `ranges` is empty. An
    /// out-of-range `primary` falls back to the last range.
    #[must_use]
    pub fn from_ranges(ranges: Vec<SelectionRange>, primary: usize) -> Option<Self> {
        if ranges.is_empty() {
            return None;
        }
        let primary = primary.min(ranges.len() - 1);
        let mut set = Self { ranges, primary };
        set.normalize();
        Some(set)
    }

    #[must_use]
    pub fn ranges(&self) -> &[SelectionRange] {
        &self.ranges
    }

    #[must_use]
    pub fn primary_index(&self) -> usize {
        self.primary
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    /// Always false: a selection set is never empty. Present for API symmetry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    #[must_use]
    pub fn primary(&self) -> SelectionRange {
        self.ranges[self.primary]
    }

    /// Mutable access to the primary range. Call [`SelectionSet::normalize`]
    /// afterwards if the edit can reorder or overlap ranges.
    pub fn primary_mut(&mut self) -> &mut SelectionRange {
        &mut self.ranges[self.primary]
    }

    /// Adds a range and makes it the primary.
    pub fn add_range(&mut self, range: SelectionRange) {
        self.ranges.push(range);
        self.primary = self.ranges.len() - 1;
        self.normalize();
    }

    /// Drops every range except the primary.
    pub fn keep_primary(&mut self) {
        let p = self.primary();
        self.ranges = vec![p];
        self.primary = 0;
    }

    /// Sets which range is primary (clamped to the last range).
    pub fn set_primary(&mut self, index: usize) {
        self.primary = index.min(self.ranges.len() - 1);
    }

    /// Applies `f` to every range, then normalizes.
    pub fn transform(&mut self, mut f: impl FnMut(SelectionRange) -> SelectionRange) {
        for r in &mut self.ranges {
            *r = f(*r);
        }
        self.normalize();
    }

    /// Maps every range through `changes`.
    #[must_use]
    pub fn map_through(&self, changes: &ChangeSet) -> Self {
        let mut out = self.clone();
        out.transform(|r| r.map_through(changes));
        out
    }

    /// Clamps every range to `len` bytes.
    pub fn clamp(&mut self, len: usize) {
        let len = ByteOffset(len);
        self.transform(|r| SelectionRange::new(r.anchor.min(len), r.head.min(len)));
    }

    /// Sorts by start and merges overlapping ranges, keeping the primary.
    pub fn normalize(&mut self) {
        if self.ranges.len() <= 1 {
            self.primary = 0;
            return;
        }
        let primary_range = self.ranges[self.primary];
        let mut indexed: Vec<(usize, SelectionRange)> =
            self.ranges.iter().copied().enumerate().collect();
        indexed.sort_by_key(|(_, r)| (r.start(), r.end()));
        let mut merged: Vec<SelectionRange> = Vec::with_capacity(indexed.len());
        let mut new_primary = 0;
        for (i, r) in indexed {
            let is_primary = i == self.primary;
            match merged.last_mut() {
                Some(last) if last.overlaps(&r) => {
                    let start = last.start().min(r.start());
                    let end = last.end().max(r.end());
                    // Keep the orientation of the primary when it takes part.
                    let reversed = if is_primary {
                        primary_range.is_reversed()
                    } else {
                        last.is_reversed()
                    };
                    *last = if reversed {
                        SelectionRange::new(end, start)
                    } else {
                        SelectionRange::new(start, end)
                    };
                    if is_primary {
                        new_primary = merged.len() - 1;
                    }
                }
                _ => {
                    if is_primary {
                        new_primary = merged.len();
                    }
                    merged.push(r);
                }
            }
        }
        self.ranges = merged;
        self.primary = new_primary;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(a: usize, h: usize) -> SelectionRange {
        SelectionRange::new(ByteOffset(a), ByteOffset(h))
    }

    #[test]
    fn range_accessors() {
        let x = r(5, 2);
        assert_eq!(x.start(), ByteOffset(2));
        assert_eq!(x.end(), ByteOffset(5));
        assert_eq!(x.len(), 3);
        assert!(x.is_reversed());
        assert!(!x.is_empty());
        assert!(r(3, 3).is_empty());
    }

    #[test]
    fn set_sorts_and_merges_keeping_primary() {
        let set = SelectionSet::from_ranges(vec![r(10, 12), r(0, 2), r(11, 15), r(4, 4)], 2)
            .expect("non-empty");
        assert_eq!(set.ranges(), &[r(0, 2), r(4, 4), r(10, 15)]);
        assert_eq!(set.primary(), r(10, 15));
    }

    #[test]
    fn set_never_empty() {
        assert!(SelectionSet::from_ranges(vec![], 0).is_none());
        let mut s = SelectionSet::single(ByteOffset(3));
        s.add_range(r(7, 9));
        assert_eq!(s.primary(), r(7, 9));
        s.keep_primary();
        assert_eq!(s.len(), 1);
        assert_eq!(s.primary(), r(7, 9));
    }

    #[test]
    fn adjacent_ranges_do_not_merge() {
        let set = SelectionSet::from_ranges(vec![r(0, 3), r(3, 6)], 0).expect("non-empty");
        assert_eq!(set.len(), 2);
    }
}
