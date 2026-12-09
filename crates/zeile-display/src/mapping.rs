//! Exact display-to-source byte mapping for one line with concealed ranges.
//!
//! Source offsets index the authored line text. Display offsets index the
//! visible text, which is the source with every conceal range removed. A
//! source offset strictly inside, or at the start of, a hidden range is not a
//! visible caret position; mapping back from display space always skips hidden
//! ranges in the requested direction.

use zeile_core::Affinity;

use crate::scene::ConcealRange;

/// Bidirectional byte mapping between a line's source and its visible text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LineDisplayMap {
    source_len: usize,
    /// Sorted, merged, non-empty hidden ranges within `0..source_len`.
    ranges: Vec<ConcealRange>,
    /// Hidden bytes before each range.
    hidden_before: Vec<usize>,
    /// Display offset of each range's start.
    display_starts: Vec<usize>,
    display_len: usize,
}

impl LineDisplayMap {
    /// Builds the map. Ranges are clamped to `source_len`, sorted, and merged;
    /// they should already lie on char boundaries (see
    /// [`crate::scene::normalize_conceal`]).
    #[must_use]
    pub fn new(source_len: usize, conceal: &[ConcealRange]) -> Self {
        let mut sorted: Vec<ConcealRange> = conceal
            .iter()
            .map(|r| ConcealRange::new(r.start.min(source_len), r.end.min(source_len)))
            .filter(|r| r.start < r.end)
            .collect();
        sorted.sort_unstable();
        let mut ranges: Vec<ConcealRange> = Vec::with_capacity(sorted.len());
        for r in sorted {
            match ranges.last_mut() {
                Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
                _ => ranges.push(r),
            }
        }
        let mut hidden_before = Vec::with_capacity(ranges.len());
        let mut display_starts = Vec::with_capacity(ranges.len());
        let mut hidden = 0;
        for r in &ranges {
            hidden_before.push(hidden);
            display_starts.push(r.start - hidden);
            hidden += r.end - r.start;
        }
        Self {
            source_len,
            ranges,
            hidden_before,
            display_starts,
            display_len: source_len - hidden,
        }
    }

    /// Length of the authored line in bytes.
    #[must_use]
    pub const fn source_len(&self) -> usize {
        self.source_len
    }

    /// Length of the visible text in bytes.
    #[must_use]
    pub const fn display_len(&self) -> usize {
        self.display_len
    }

    /// The merged hidden ranges.
    #[must_use]
    pub fn hidden_ranges(&self) -> &[ConcealRange] {
        &self.ranges
    }

    /// True when the byte at `source_byte` is hidden.
    #[must_use]
    pub fn is_hidden(&self, source_byte: usize) -> bool {
        let i = self.ranges.partition_point(|r| r.start <= source_byte);
        i > 0 && source_byte < self.ranges[i - 1].end
    }

    /// The display offset of `source_byte`. Offsets inside a hidden range map
    /// to the display position where that range would be.
    #[must_use]
    pub fn source_to_display(&self, source_byte: usize) -> usize {
        let s = source_byte.min(self.source_len);
        let i = self.ranges.partition_point(|r| r.start < s);
        if i == 0 {
            return s;
        }
        let r = self.ranges[i - 1];
        let hidden = self.hidden_before[i - 1];
        if s < r.end {
            r.start - hidden
        } else {
            s - hidden - (r.end - r.start)
        }
    }

    /// The source offset of `display_byte`, skipping any hidden range that
    /// starts exactly there (so the caret lands before the next visible char).
    #[must_use]
    pub fn display_to_source(&self, display_byte: usize) -> usize {
        self.display_to_source_affinity(display_byte, Affinity::After)
    }

    /// The source offset of `display_byte`. At a boundary between visible text
    /// and a hidden range, [`Affinity::Before`] stays before the hidden range
    /// and [`Affinity::After`] lands after it.
    #[must_use]
    pub fn display_to_source_affinity(&self, display_byte: usize, affinity: Affinity) -> usize {
        let d = display_byte.min(self.display_len);
        let passed = match affinity {
            Affinity::After => self.display_starts.partition_point(|&ds| ds <= d),
            Affinity::Before => self.display_starts.partition_point(|&ds| ds < d),
        };
        if passed == 0 {
            return d;
        }
        let k = passed - 1;
        self.ranges[k].end + (d - self.display_starts[k])
    }

    /// The next visible caret position after `source_byte`, stepping over a
    /// whole hidden marker run in one step. Returns `source_len` at the end.
    #[must_use]
    pub fn step_visible_next(&self, source_text: &str, source_byte: usize) -> usize {
        let d = self.source_to_display(source_byte);
        if d >= self.display_len {
            return self.source_len;
        }
        let p = self.display_to_source(d);
        let len = source_text
            .get(p..)
            .and_then(|s| s.chars().next())
            .map_or(1, char::len_utf8);
        self.display_to_source(d + len)
    }

    /// The previous visible caret position before `source_byte`, stepping over
    /// a whole hidden marker run in one step. Returns 0 at the start.
    #[must_use]
    pub fn step_visible_prev(&self, source_text: &str, source_byte: usize) -> usize {
        let d = self.source_to_display(source_byte);
        if d == 0 {
            return 0;
        }
        let q = self.display_to_source_affinity(d, Affinity::Before);
        let len = source_text
            .get(..q)
            .and_then(|s| s.chars().next_back())
            .map_or(1, char::len_utf8);
        self.display_to_source(d.saturating_sub(len))
    }

    /// The visible text: `source` without its hidden ranges.
    #[must_use]
    pub fn visible_text(&self, source: &str) -> String {
        let mut out = String::with_capacity(self.display_len);
        let mut at = 0;
        for r in &self.ranges {
            if let Some(s) = source.get(at..r.start) {
                out.push_str(s);
            }
            at = r.end;
        }
        if let Some(s) = source.get(at.min(source.len())..) {
            out.push_str(s);
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::scene::normalize_conceal;

    /// A tiny deterministic xorshift generator for property-style tests.
    pub(crate) struct Rng(u64);

    impl Rng {
        pub(crate) const fn new(seed: u64) -> Self {
            Self(seed | 1)
        }

        pub(crate) fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        pub(crate) fn below(&mut self, n: usize) -> usize {
            if n == 0 {
                0
            } else {
                usize::try_from(self.next_u64() % n as u64).unwrap_or(0)
            }
        }
    }

    fn boundaries(s: &str) -> Vec<usize> {
        s.char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(s.len()))
            .collect()
    }

    fn random_line(rng: &mut Rng) -> String {
        const PIECES: &[&str] = &[
            "a",
            "b",
            "*",
            "**",
            "`",
            "~~",
            "#",
            " ",
            "€",
            "中",
            "文",
            "😀",
            "👩‍💻",
            "é",
            "e\u{301}",
            "[",
            "](x)",
        ];
        let n = rng.below(14);
        (0..n).map(|_| PIECES[rng.below(PIECES.len())]).collect()
    }

    fn random_conceal(rng: &mut Rng, text: &str) -> Vec<ConcealRange> {
        let b = boundaries(text);
        let n = rng.below(5);
        let raw: Vec<ConcealRange> = (0..n)
            .map(|_| {
                let a = b[rng.below(b.len())];
                let z = b[rng.below(b.len())];
                ConcealRange::new(a.min(z), a.max(z))
            })
            .collect();
        normalize_conceal(text, &raw)
    }

    fn check_invariants(text: &str, conceal: &[ConcealRange]) {
        let map = LineDisplayMap::new(text.len(), conceal);
        let visible = map.visible_text(text);
        assert_eq!(visible.len(), map.display_len(), "{text:?} {conceal:?}");

        // source_to_display is monotonic and lands on visible char boundaries.
        let mut last = 0;
        for s in boundaries(text) {
            let d = map.source_to_display(s);
            assert!(d >= last, "monotonic {text:?} {conceal:?} at {s}");
            assert!(visible.is_char_boundary(d));
            last = d;
        }

        // display_to_source is strictly increasing, round-trips, and never
        // lands inside a hidden range.
        let mut prev: Option<usize> = None;
        for d in boundaries(&visible) {
            for aff in [Affinity::Before, Affinity::After] {
                let s = map.display_to_source_affinity(d, aff);
                assert!(text.is_char_boundary(s), "{text:?} {conceal:?} d={d}");
                assert_eq!(map.source_to_display(s), d, "round trip {text:?} d={d}");
                if aff == Affinity::After && s < text.len() {
                    assert!(!map.is_hidden(s), "after-affinity is visible");
                    // The char at display d is the char at source s.
                    assert_eq!(visible[d..].chars().next(), text[s..].chars().next());
                }
            }
            let s = map.display_to_source(d);
            if let Some(p) = prev {
                assert!(s > p, "strictly increasing");
            }
            prev = Some(s);
        }

        // Visible positions round-trip from source to display and back.
        for s in boundaries(text) {
            if !map.is_hidden(s) || s == text.len() {
                let back = map.display_to_source(map.source_to_display(s));
                let is_hidden_start = map.hidden_ranges().iter().any(|r| r.start == s);
                if !is_hidden_start {
                    assert_eq!(back, s, "visible round trip {text:?} {conceal:?}");
                }
            }
        }

        // Stepping forward visits each visible char boundary exactly once.
        let expected: Vec<usize> = boundaries(&visible)
            .into_iter()
            .map(|d| map.display_to_source(d))
            .collect();
        let mut walk = vec![map.display_to_source(0)];
        let mut at = walk[0];
        while at < text.len() {
            let next = map.step_visible_next(text, at);
            assert!(next > at, "progress {text:?} {conceal:?}");
            walk.push(next);
            at = next;
        }
        assert_eq!(walk, expected, "forward walk {text:?} {conceal:?}");

        // Stepping backward visits the same positions in reverse.
        let mut back_walk = vec![text.len()];
        let mut at = text.len();
        while map.source_to_display(at) > 0 {
            let p = map.step_visible_prev(text, at);
            assert!(p < at);
            back_walk.push(p);
            at = p;
        }
        back_walk.reverse();
        let mut expected_back = expected.clone();
        expected_back[0] = back_walk[0];
        assert_eq!(
            back_walk, expected_back,
            "backward walk {text:?} {conceal:?}"
        );
    }

    #[test]
    fn bold_markers_map_both_ways() {
        let text = "a**b**c";
        let map = LineDisplayMap::new(
            text.len(),
            &[ConcealRange::new(1, 3), ConcealRange::new(4, 6)],
        );
        assert_eq!(map.visible_text(text), "abc");
        assert_eq!(map.source_to_display(0), 0);
        assert_eq!(map.source_to_display(2), 1);
        assert_eq!(map.source_to_display(3), 1);
        assert_eq!(map.source_to_display(6), 2);
        assert_eq!(map.display_to_source(1), 3);
        assert_eq!(map.display_to_source_affinity(1, Affinity::Before), 1);
        assert_eq!(map.display_to_source(2), 6);
        assert_eq!(map.display_to_source(3), 7);
        // One keystroke skips a whole marker.
        assert_eq!(map.step_visible_next(text, 0), 3);
        assert_eq!(map.step_visible_next(text, 3), 6);
        assert_eq!(map.step_visible_prev(text, 6), 3);
        assert_eq!(map.step_visible_prev(text, 3), 0);
    }

    #[test]
    fn heading_prefix_and_unicode() {
        let text = "## 中文 😀";
        let map = LineDisplayMap::new(text.len(), &[ConcealRange::new(0, 3)]);
        assert_eq!(map.visible_text(text), "中文 😀");
        assert_eq!(map.display_to_source(0), 3);
        assert_eq!(map.step_visible_next(text, 3), 6);
        assert_eq!(map.step_visible_next(text, 9), 10);
        assert_eq!(map.step_visible_next(text, 10), text.len());
        assert_eq!(map.step_visible_prev(text, text.len()), 10);
        check_invariants(text, &[ConcealRange::new(0, 3)]);
    }

    #[test]
    fn adjacent_and_nested_spans_merge() {
        // `***x***` with nested emphasis and strong markers.
        let text = "***x***";
        let conceal = normalize_conceal(
            text,
            &[
                ConcealRange::new(0, 1),
                ConcealRange::new(1, 3),
                ConcealRange::new(4, 6),
                ConcealRange::new(6, 7),
            ],
        );
        let map = LineDisplayMap::new(text.len(), &conceal);
        assert_eq!(map.visible_text(text), "x");
        assert_eq!(map.step_visible_next(text, 0), text.len());
        assert_eq!(map.step_visible_next(text, 3), text.len());
        assert_eq!(map.step_visible_prev(text, text.len()), 3);
        check_invariants(text, &conceal);
    }

    #[test]
    fn everything_hidden() {
        let text = "**";
        check_invariants(text, &[ConcealRange::new(0, 2)]);
        let map = LineDisplayMap::new(2, &[ConcealRange::new(0, 2)]);
        assert_eq!(map.display_len(), 0);
        assert_eq!(map.display_to_source(0), 2);
        assert_eq!(map.step_visible_next(text, 0), 2);
        assert_eq!(map.step_visible_prev(text, 2), 0);
    }

    #[test]
    fn randomized_mapping_invariants() {
        let mut rng = Rng::new(0x5eed_cafe_f00d);
        for _ in 0..3000 {
            let text = random_line(&mut rng);
            let conceal = random_conceal(&mut rng, &text);
            check_invariants(&text, &conceal);
        }
    }
}
