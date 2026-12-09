//! Flattening of layered, possibly overlapping style spans into sorted,
//! non-overlapping [`StyledRun`]s.

use crate::scene::{
    BgKind, DisplayFace, StyledRun, UnderlineKind, ceil_char_boundary, floor_char_boundary,
};

/// Layer tiers, lowest priority first.
pub(crate) const TIER_BLOCK: u8 = 0;
pub(crate) const TIER_SYNTAX: u8 = 1;
pub(crate) const TIER_INLINE: u8 = 2;
pub(crate) const TIER_MARKER: u8 = 3;
pub(crate) const TIER_OVERLAY: u8 = 4;

/// One style contribution over a line-local byte range. Within a tier, later
/// layers win; a higher tier always wins over a lower one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Layer {
    pub start: usize,
    pub end: usize,
    pub tier: u8,
    pub face: Option<DisplayFace>,
    pub underline: Option<UnderlineKind>,
    pub bg: Option<BgKind>,
}

impl Layer {
    pub(crate) const fn face(start: usize, end: usize, tier: u8, face: DisplayFace) -> Self {
        Self {
            start,
            end,
            tier,
            face: Some(face),
            underline: None,
            bg: None,
        }
    }

    pub(crate) const fn from_run(run: StyledRun, tier: u8) -> Self {
        Self {
            start: run.start,
            end: run.end,
            tier,
            face: Some(run.face),
            underline: run.underline,
            bg: run.bg,
        }
    }
}

/// Resolves layers over `text` into sorted, non-overlapping runs on char
/// boundaries. Out-of-range layers are clamped; empty ones are dropped.
pub(crate) fn flatten(text: &str, layers: &[Layer]) -> Vec<StyledRun> {
    let mut layers: Vec<Layer> = layers
        .iter()
        .filter_map(|l| {
            let start = floor_char_boundary(text, l.start);
            let end = ceil_char_boundary(text, l.end);
            (start < end && (l.face.is_some() || l.underline.is_some() || l.bg.is_some()))
                .then_some(Layer { start, end, ..*l })
        })
        .collect();
    if layers.is_empty() {
        return Vec::new();
    }
    layers.sort_by_key(|l| l.tier);

    // Fast path: one tier, already sorted and disjoint (typical syntax runs).
    let single_tier = layers.iter().all(|l| l.tier == layers[0].tier);
    if single_tier && layers.windows(2).all(|w| w[0].end <= w[1].start) {
        return layers
            .iter()
            .map(|l| StyledRun {
                start: l.start,
                end: l.end,
                face: l.face.unwrap_or_default(),
                underline: l.underline,
                bg: l.bg,
            })
            .collect();
    }

    // Sweep over boundaries with an active set ordered by priority.
    let mut events: Vec<(usize, bool, usize)> = Vec::with_capacity(layers.len() * 2);
    for (i, l) in layers.iter().enumerate() {
        events.push((l.start, true, i));
        events.push((l.end, false, i));
    }
    events.sort_unstable_by_key(|&(pos, is_start, i)| (pos, is_start, i));
    let mut active: Vec<usize> = Vec::new();
    let mut out: Vec<StyledRun> = Vec::new();
    let mut prev_pos = 0;
    let mut e = 0;
    while e < events.len() {
        let pos = events[e].0;
        if pos > prev_pos && !active.is_empty() {
            let mut face = None;
            let mut underline = None;
            let mut bg = None;
            for &i in &active {
                let l = &layers[i];
                face = l.face.or(face);
                underline = l.underline.or(underline);
                bg = l.bg.or(bg);
            }
            let run = StyledRun {
                start: prev_pos,
                end: pos,
                face: face.unwrap_or_default(),
                underline,
                bg,
            };
            match out.last_mut() {
                Some(last)
                    if last.end == run.start
                        && last.face == run.face
                        && last.underline == run.underline
                        && last.bg == run.bg =>
                {
                    last.end = run.end;
                }
                _ => out.push(run),
            }
        }
        while e < events.len() && events[e].0 == pos {
            let (_, is_start, i) = events[e];
            match active.binary_search(&i) {
                Ok(at) if !is_start => {
                    active.remove(at);
                }
                Err(at) if is_start => active.insert(at, i),
                _ => {}
            }
            e += 1;
        }
        prev_pos = pos;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inner_and_higher_tiers_win() {
        let text = "a **bold** b";
        let runs = flatten(
            text,
            &[
                Layer::face(0, 12, TIER_BLOCK, DisplayFace::Heading1),
                Layer::face(2, 10, TIER_INLINE, DisplayFace::Bold),
                Layer::face(2, 4, TIER_MARKER, DisplayFace::SyntaxDim),
                Layer::face(8, 10, TIER_MARKER, DisplayFace::SyntaxDim),
                Layer {
                    bg: Some(BgKind::DiffAdd),
                    face: None,
                    ..Layer::face(0, 1, TIER_OVERLAY, DisplayFace::Plain)
                },
            ],
        );
        let faces: Vec<(usize, usize, DisplayFace)> =
            runs.iter().map(|r| (r.start, r.end, r.face)).collect();
        assert_eq!(
            faces,
            vec![
                (0, 1, DisplayFace::Heading1),
                (1, 2, DisplayFace::Heading1),
                (2, 4, DisplayFace::SyntaxDim),
                (4, 8, DisplayFace::Bold),
                (8, 10, DisplayFace::SyntaxDim),
                (10, 12, DisplayFace::Heading1),
            ]
        );
        assert_eq!(runs[0].bg, Some(BgKind::DiffAdd));
        assert_eq!(runs[1].bg, None);
    }

    #[test]
    fn clamps_to_char_boundaries() {
        let text = "中x";
        let runs = flatten(
            text,
            &[Layer::face(1, 50, TIER_SYNTAX, DisplayFace::String)],
        );
        assert_eq!(runs, vec![StyledRun::new(0, 4, DisplayFace::String)]);
    }
}
