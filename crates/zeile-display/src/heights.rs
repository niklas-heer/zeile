//! Row heights with estimated values, measured overrides, and O(log n)
//! prefix-sum lookups through a Fenwick tree.
//!
//! Heights are stored in fixed-point units (1/256 px) so repeated updates never
//! accumulate floating-point drift: the offset of a row is always the exact sum
//! of the heights above it.

/// Fixed-point resolution: units per pixel.
const UNITS_PER_PX: f32 = 256.0;

fn to_units(px: f32) -> i64 {
    if px.is_finite() && px > 0.0 {
        // Heights beyond i64 range are not meaningful; saturate.
        (f64::from(px) * f64::from(UNITS_PER_PX)).round() as i64
    } else {
        0
    }
}

fn to_px(units: i64) -> f32 {
    (units as f64 / f64::from(UNITS_PER_PX)) as f32
}

/// A stable scroll position: a source line and a pixel offset into its row.
/// Re-resolving an anchor after rows measure keeps that line fixed on screen.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollAnchor {
    pub source_line: usize,
    pub pixel_offset: f32,
}

/// Per-row heights with estimates, measured overrides, and prefix sums.
#[derive(Debug, Clone, Default)]
pub struct HeightIndex {
    heights: Vec<i64>,
    measured: Vec<bool>,
    /// 1-based Fenwick tree over `heights`.
    tree: Vec<i64>,
}

impl HeightIndex {
    /// `rows` rows, each estimated at `estimate_px`.
    #[must_use]
    pub fn new(rows: usize, estimate_px: f32) -> Self {
        Self::from_estimates_iter(std::iter::repeat_n(estimate_px, rows))
    }

    /// One estimated height per row.
    #[must_use]
    pub fn from_estimates(estimates: &[f32]) -> Self {
        Self::from_estimates_iter(estimates.iter().copied())
    }

    fn from_estimates_iter(estimates: impl Iterator<Item = f32>) -> Self {
        let heights: Vec<i64> = estimates.map(to_units).collect();
        let measured = vec![false; heights.len()];
        let mut index = Self {
            heights,
            measured,
            tree: Vec::new(),
        };
        index.rebuild_tree();
        index
    }

    /// O(n) Fenwick construction.
    fn rebuild_tree(&mut self) {
        let n = self.heights.len();
        let mut tree = vec![0i64; n + 1];
        for i in 1..=n {
            tree[i] += self.heights[i - 1];
            let parent = i + i.isolate_lowest_one();
            if parent <= n {
                tree[parent] += tree[i];
            }
        }
        self.tree = tree;
    }

    fn add(&mut self, row: usize, delta: i64) {
        let n = self.heights.len();
        let mut i = row + 1;
        while i <= n {
            self.tree[i] += delta;
            i += i.isolate_lowest_one();
        }
    }

    /// Sum of the first `rows` heights, in units.
    fn prefix(&self, rows: usize) -> i64 {
        let mut i = rows.min(self.heights.len());
        let mut sum = 0;
        while i > 0 {
            sum += self.tree[i];
            i -= i.isolate_lowest_one();
        }
        sum
    }

    /// Number of rows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.heights.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.heights.is_empty()
    }

    /// The current height of `row` (0 past the end).
    #[must_use]
    pub fn height(&self, row: usize) -> f32 {
        self.heights.get(row).map_or(0.0, |&h| to_px(h))
    }

    /// True when `row` has a measured height.
    #[must_use]
    pub fn is_measured(&self, row: usize) -> bool {
        self.measured.get(row).copied().unwrap_or(false)
    }

    /// Records a measured height for `row`. Returns the change in pixels, which
    /// a caller can add to its scroll position when the row is above the
    /// viewport. Out-of-range rows are ignored.
    pub fn measure(&mut self, row: usize, px: f32) -> f32 {
        if row >= self.heights.len() {
            return 0.0;
        }
        self.measured[row] = true;
        self.set_units(row, to_units(px))
    }

    /// Updates the estimate for `row` unless it is already measured.
    pub fn set_estimate(&mut self, row: usize, px: f32) -> f32 {
        if row >= self.heights.len() || self.measured[row] {
            return 0.0;
        }
        self.set_units(row, to_units(px))
    }

    /// Drops the measurement for `row` and sets its estimate again.
    pub fn invalidate(&mut self, row: usize, estimate_px: f32) -> f32 {
        if row >= self.heights.len() {
            return 0.0;
        }
        self.measured[row] = false;
        self.set_units(row, to_units(estimate_px))
    }

    fn set_units(&mut self, row: usize, units: i64) -> f32 {
        let delta = units - self.heights[row];
        if delta != 0 {
            self.heights[row] = units;
            self.add(row, delta);
        }
        to_px(delta)
    }

    /// The y offset of the top of `row` (the total height when `row == len`).
    #[must_use]
    pub fn row_offset_y(&self, row: usize) -> f32 {
        to_px(self.prefix(row))
    }

    /// The sum of every row height.
    #[must_use]
    pub fn total_height(&self) -> f32 {
        to_px(self.prefix(self.heights.len()))
    }

    /// The row at `y` and the offset of `y` into that row. `y` is clamped to
    /// the content; zero-height rows are never returned when a taller row
    /// covers `y`. An empty index returns `(0, 0.0)`.
    #[must_use]
    pub fn row_at_y(&self, y: f32) -> (usize, f32) {
        let n = self.heights.len();
        if n == 0 {
            return (0, 0.0);
        }
        let target = to_units(y);
        let mut pos = 0usize;
        let mut rem = target;
        let mut step = 1usize << (usize::BITS - 1 - n.leading_zeros());
        while step > 0 {
            let next = pos + step;
            if next <= n && self.tree[next] <= rem {
                pos = next;
                rem -= self.tree[next];
            }
            step >>= 1;
        }
        if pos >= n {
            let last = n - 1;
            return (last, self.height(last));
        }
        (pos, to_px(rem))
    }

    /// Replaces `removed` rows starting at `at` with `inserted` rows estimated
    /// at `estimate_px`, keeping every other measurement. O(n).
    pub fn splice(&mut self, at: usize, removed: usize, inserted: usize, estimate_px: f32) {
        let at = at.min(self.heights.len());
        let end = (at + removed).min(self.heights.len());
        let unit = to_units(estimate_px);
        self.heights
            .splice(at..end, std::iter::repeat_n(unit, inserted));
        self.measured
            .splice(at..end, std::iter::repeat_n(false, inserted));
        self.rebuild_tree();
    }

    /// Captures a scroll anchor at `scroll_y`, using `row_to_line` to name the
    /// row's first source line.
    #[must_use]
    pub fn anchor_at(&self, scroll_y: f32, row_to_line: impl Fn(usize) -> usize) -> ScrollAnchor {
        let (row, offset) = self.row_at_y(scroll_y);
        ScrollAnchor {
            source_line: row_to_line(row),
            pixel_offset: offset,
        }
    }

    /// The scroll position that puts `anchor` back where it was captured. The
    /// pixel offset is clamped to the anchored row's current height.
    #[must_use]
    pub fn resolve_anchor(
        &self,
        anchor: ScrollAnchor,
        line_to_row: impl Fn(usize) -> usize,
    ) -> f32 {
        if self.heights.is_empty() {
            return 0.0;
        }
        let row = line_to_row(anchor.source_line).min(self.heights.len() - 1);
        let offset = anchor.pixel_offset.clamp(0.0, self.height(row));
        self.row_offset_y(row) + offset
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::mapping::tests::Rng;

    #[test]
    fn prefix_sums_match_naive() {
        let mut rng = Rng::new(42);
        let n = 777;
        let mut naive: Vec<f32> = (0..n).map(|_| 18.0).collect();
        let mut index = HeightIndex::new(n, 18.0);
        for _ in 0..2000 {
            let row = rng.below(n);
            let px = (rng.below(200) as f32) * 0.5;
            index.measure(row, px);
            naive[row] = px;
            let probe = rng.below(n + 1);
            let expected: f32 = naive[..probe].iter().sum();
            assert!((index.row_offset_y(probe) - expected).abs() < 1e-3);
        }
        let total: f32 = naive.iter().sum();
        assert!((index.total_height() - total).abs() < 1e-3);

        // row_at_y agrees with a linear scan.
        for _ in 0..500 {
            let y = rng.below(total as usize + 50) as f32 + 0.25;
            let (row, off) = index.row_at_y(y);
            let mut acc = 0.0;
            let mut expect_row = n - 1;
            for (i, h) in naive.iter().enumerate() {
                if y < acc + h {
                    expect_row = i;
                    break;
                }
                acc += h;
            }
            if y < total {
                assert_eq!(row, expect_row, "y={y}");
                assert!((index.row_offset_y(row) + off - y).abs() < 1e-2);
            } else {
                assert_eq!(row, n - 1);
            }
        }
    }

    #[test]
    fn zero_height_rows_are_skipped() {
        let mut index = HeightIndex::from_estimates(&[10.0, 0.0, 0.0, 10.0]);
        assert_eq!(index.row_at_y(10.0), (3, 0.0));
        assert_eq!(index.row_at_y(9.5).0, 0);
        assert_eq!(index.row_at_y(-5.0), (0, 0.0));
        index.measure(2, 4.0);
        assert_eq!(index.row_at_y(12.0), (2, 2.0));
        assert!(index.is_measured(2));
        assert_eq!(index.set_estimate(2, 99.0), 0.0);
        assert_eq!(index.height(2), 4.0);
    }

    #[test]
    fn measure_returns_delta_and_splice_keeps_measurements() {
        let mut index = HeightIndex::new(5, 20.0);
        assert_eq!(index.measure(1, 50.0), 30.0);
        index.splice(3, 1, 3, 10.0);
        assert_eq!(index.len(), 7);
        assert!(index.is_measured(1));
        assert_eq!(index.total_height(), 20.0 + 50.0 + 20.0 + 30.0 + 20.0);
    }

    #[test]
    fn scroll_anchor_holds_when_rows_above_measure() {
        let mut index = HeightIndex::new(1000, 20.0);
        let identity = |r: usize| r;
        let scroll = 20.0 * 500.0 + 7.0;
        let anchor = index.anchor_at(scroll, identity);
        assert_eq!(anchor.source_line, 500);
        assert!((anchor.pixel_offset - 7.0).abs() < 1e-4);

        // Rows above grow, rows below shrink.
        for row in 0..100 {
            index.measure(row, 45.0);
        }
        for row in 600..700 {
            index.measure(row, 5.0);
        }
        let new_scroll = index.resolve_anchor(anchor, identity);
        assert!((new_scroll - (scroll + 100.0 * 25.0)).abs() < 1e-2);
        let (row, off) = index.row_at_y(new_scroll);
        assert_eq!(row, 500);
        assert!((off - 7.0).abs() < 1e-3);
    }

    fn best_of<F: FnMut()>(mut f: F) -> Duration {
        (0..7)
            .map(|_| {
                let t = Instant::now();
                f();
                t.elapsed()
            })
            .min()
            .unwrap_or_default()
    }

    #[test]
    fn hundred_thousand_rows_are_fast() {
        let n = 100_000;
        let mut index = HeightIndex::new(n, 18.0);
        let mut rng = Rng::new(7);
        let rows: Vec<usize> = (0..1000).map(|_| rng.below(n)).collect();
        let ys: Vec<f32> = (0..1000).map(|_| rng.below(n * 18) as f32).collect();

        let updates = best_of(|| {
            for (i, &row) in rows.iter().enumerate() {
                index.measure(row, 18.0 + (i % 40) as f32);
            }
        });
        let mut sink = 0.0f32;
        let offsets = best_of(|| {
            for &row in &rows {
                sink += index.row_offset_y(row);
            }
        });
        let lookups = best_of(|| {
            for &y in &ys {
                sink += index.row_at_y(y).1;
            }
        });
        assert!(sink.is_finite());
        let limit = Duration::from_millis(1);
        assert!(updates < limit, "1000 updates took {updates:?}");
        assert!(offsets < limit, "1000 offset lookups took {offsets:?}");
        assert!(lookups < limit, "1000 y lookups took {lookups:?}");
    }
}
