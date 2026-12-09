//! Property tests for change sets, anchors, selections, undo, tree-sitter
//! edits, and UTF-16 conversion. Deterministic seeds; no extra crates.

mod common;

use common::{ATOMS, Rng, char_boundaries, random_text};
use zeile_core::{
    Affinity, Anchor, ByteOffset, ChangeSet, DocumentText, Edit, SelectionRange, SelectionSet,
    TextDocument, Transaction, TransactionError, Utf16Pos,
};

const CASES: u64 = 400;

/// Random non-overlapping edits on char boundaries of `s`.
fn random_changes(rng: &mut Rng, s: &str) -> ChangeSet {
    let bounds = char_boundaries(s);
    let k = rng.below(6);
    let mut picks: Vec<usize> = (0..2 * k).map(|_| *rng.pick(&bounds)).collect();
    picks.sort_unstable();
    let mut edits: Vec<Edit> = picks
        .chunks(2)
        .map(|p| {
            let insert = if rng.chance(70) {
                random_text(rng, 4, ATOMS)
            } else {
                String::new()
            };
            Edit::new(ByteOffset(p[0]), ByteOffset(p[1]), insert)
        })
        .collect();
    // Feed the edits unsorted (pure inserts at one point keep relative order).
    edits.reverse();
    ChangeSet::new(edits).expect("generated edits never overlap")
}

/// Reference application on a plain String.
fn apply_reference(s: &str, cs: &ChangeSet) -> String {
    let mut out = s.to_owned();
    for e in cs.edits().iter().rev() {
        out.replace_range(e.start.0..e.end.0, &e.insert);
    }
    out
}

#[test]
fn apply_matches_reference_and_inverse_restores() {
    for seed in 0..CASES {
        let mut rng = Rng::new(seed);
        let original = random_text(&mut rng, 40, ATOMS) + &random_text(&mut rng, 5, &["\r\n", "x"]);
        let cs = random_changes(&mut rng, &original);
        let mut doc = DocumentText::from(original.as_str());
        let inverse = cs.invert(&doc).expect("valid");
        cs.apply(&mut doc).expect("valid");
        assert_eq!(
            doc.to_string(),
            apply_reference(&original, &cs),
            "seed {seed}"
        );
        assert_eq!(cs.new_len(original.len()), doc.len_bytes(), "seed {seed}");
        inverse.apply(&mut doc).expect("inverse valid");
        assert_eq!(doc.to_string(), original, "seed {seed}");
    }
}

#[test]
fn offsets_and_anchors_map_consistently() {
    for seed in 0..CASES {
        let mut rng = Rng::new(seed ^ 0xA5A5);
        let original = random_text(&mut rng, 40, ATOMS);
        let cs = random_changes(&mut rng, &original);
        let old = DocumentText::from(original.as_str());
        let mut new = old.clone();
        cs.apply(&mut new).expect("valid");
        let bounds = char_boundaries(&original);
        let mut prev = [ByteOffset(0); 2];
        for &o in &bounds {
            let o = ByteOffset(o);
            let before = cs.map_offset(o, Affinity::Before);
            let after = cs.map_offset(o, Affinity::After);
            assert!(before <= after, "seed {seed}: before > after at {o:?}");
            assert!(after.0 <= new.len_bytes(), "seed {seed}");
            assert!(
                new.is_char_boundary(before) && new.is_char_boundary(after),
                "seed {seed}"
            );
            assert!(
                before >= prev[0] && after >= prev[1],
                "seed {seed}: not monotonic"
            );
            prev = [before, after];
            let stable = cs
                .edits()
                .iter()
                .all(|e| o < e.start || (o >= e.end && o != e.start));
            if stable {
                assert_eq!(before, after, "seed {seed}");
                assert_eq!(new.char_at(after), old.char_at(o), "seed {seed} at {o:?}");
            }
            let anchor = cs.map_anchor(Anchor::new(o, Affinity::After));
            assert_eq!(anchor.offset, after);
            assert_eq!(anchor.affinity, Affinity::After);
        }
    }
}

#[test]
fn insertion_point_affinity() {
    let cs = ChangeSet::new(vec![Edit::insert(ByteOffset(3), "日本")]).expect("valid");
    let mut doc = DocumentText::from("abcdef");
    cs.apply(&mut doc).expect("valid");
    assert_eq!(doc.to_string(), "abc日本def");
    assert_eq!(
        cs.map_offset(ByteOffset(3), Affinity::Before),
        ByteOffset(3)
    );
    assert_eq!(cs.map_offset(ByteOffset(3), Affinity::After), ByteOffset(9));
}

#[test]
fn selection_sets_stay_normalized_after_mapping() {
    for seed in 0..CASES {
        let mut rng = Rng::new(seed ^ 0x5EED);
        let original = random_text(&mut rng, 40, ATOMS);
        let bounds = char_boundaries(&original);
        let ranges: Vec<SelectionRange> = (0..1 + rng.below(6))
            .map(|_| {
                SelectionRange::new(
                    ByteOffset(*rng.pick(&bounds)),
                    ByteOffset(*rng.pick(&bounds)),
                )
            })
            .collect();
        let n = ranges.len();
        let set = SelectionSet::from_ranges(ranges, rng.below(n)).expect("non-empty");
        let cs = random_changes(&mut rng, &original);
        let mut doc = DocumentText::from(original.as_str());
        cs.apply(&mut doc).expect("valid");
        for s in [set.clone(), set.map_through(&cs)] {
            assert!(!s.ranges().is_empty());
            assert!(s.primary_index() < s.len());
            for pair in s.ranges().windows(2) {
                assert!(
                    pair[0].start() < pair[1].start(),
                    "seed {seed}: unsorted {s:?}"
                );
                assert!(
                    pair[0].end() <= pair[1].start(),
                    "seed {seed}: overlap {s:?}"
                );
            }
        }
        for r in set.map_through(&cs).ranges() {
            assert!(r.end().0 <= doc.len_bytes(), "seed {seed}");
            assert!(doc.is_char_boundary(r.anchor) && doc.is_char_boundary(r.head));
        }
    }
}

#[test]
fn multi_cursor_simultaneous_edits() {
    // Three cursors type at once; each insertion lands at its own cursor and
    // every cursor ends up after its own text.
    let mut doc = TextDocument::new(DocumentText::from("ab\ncd\nef\n"));
    let sel = SelectionSet::from_ranges(
        [0, 3, 6]
            .map(|o| SelectionRange::point(ByteOffset(o)))
            .to_vec(),
        0,
    )
    .expect("non-empty");
    let cs = ChangeSet::new(
        sel.ranges()
            .iter()
            .map(|r| Edit::insert(r.head, "→"))
            .collect(),
    )
    .expect("valid");
    let applied = doc
        .apply_transaction(&Transaction::new(cs), &sel)
        .expect("applies");
    assert_eq!(doc.text().to_string(), "→ab\n→cd\n→ef\n");
    let heads: Vec<usize> = applied
        .selection
        .ranges()
        .iter()
        .map(|r| r.head.0)
        .collect();
    assert_eq!(heads, vec![3, 9, 15]);
}

#[test]
fn undo_redo_round_trips_random_histories() {
    for seed in 0..60 {
        let mut rng = Rng::new(seed ^ 0xBEEF);
        let mut doc = TextDocument::new(DocumentText::from(random_text(&mut rng, 30, ATOMS)));
        let mut snapshots = vec![doc.text().to_string()];
        let sel = SelectionSet::single(ByteOffset(0));
        for step in 0..25 {
            if rng.chance(30) {
                doc.begin_undo_group();
            }
            let cs = random_changes(&mut rng, &doc.text().to_string());
            let tx = Transaction::new(cs).with_expected_revision(doc.revision());
            doc.apply_transaction(&tx, &sel).expect("applies");
            if doc.history().is_group_open() && rng.chance(50) {
                doc.end_undo_group();
            }
            // Only entry boundaries are observable through undo.
            if !doc.history().is_group_open() {
                snapshots.push(doc.text().to_string());
            }
            let _ = step;
        }
        doc.end_undo_group();
        let last = doc.text().to_string();
        if snapshots.last() != Some(&last) {
            snapshots.push(last);
        }
        let entries = doc.history().undo_len();
        let mut undone = 0;
        while doc.undo().expect("consistent").is_some() {
            undone += 1;
        }
        assert_eq!(undone, entries);
        assert_eq!(doc.text().to_string(), snapshots[0], "seed {seed}");
        while doc.redo().expect("consistent").is_some() {}
        assert_eq!(
            &doc.text().to_string(),
            snapshots.last().expect("non-empty"),
            "seed {seed}"
        );
    }
}

#[test]
fn stale_revision_is_rejected_without_changes() {
    let mut doc = TextDocument::new(DocumentText::from("abc"));
    let sel = SelectionSet::single(ByteOffset(0));
    let tx =
        Transaction::new(ChangeSet::new(vec![Edit::insert(ByteOffset(0), "x")]).expect("valid"))
            .with_expected_revision(doc.revision());
    doc.apply_transaction(&tx, &sel)
        .expect("fresh revision applies");
    let err = doc.apply_transaction(&tx, &sel).expect_err("stale");
    assert!(matches!(err, TransactionError::StaleRevision { .. }));
    assert_eq!(doc.text().to_string(), "xabc");
    let bad = Transaction::new(
        ChangeSet::new(vec![Edit::delete(ByteOffset(1), ByteOffset(99))]).expect("valid"),
    );
    assert!(matches!(
        doc.apply_transaction(&bad, &sel),
        Err(TransactionError::InvalidChanges(_))
    ));
    let split =
        Transaction::new(ChangeSet::new(vec![Edit::insert(ByteOffset(1), "y")]).expect("valid"));
    let mut cjk = TextDocument::new(DocumentText::from("日本"));
    assert!(matches!(
        cjk.apply_transaction(&split, &sel),
        Err(TransactionError::InvalidChanges(_))
    ));
    assert_eq!(cjk.text().to_string(), "日本");
}

#[test]
fn tree_sitter_edits_describe_each_step() {
    let atoms: Vec<&str> = ATOMS
        .iter()
        .copied()
        .filter(|a| !a.contains('\r'))
        .collect();
    for seed in 0..CASES {
        let mut rng = Rng::new(seed ^ 0x7EE);
        let original = random_text(&mut rng, 40, &atoms);
        let cs = random_changes(&mut rng, &original);
        let mut doc = DocumentText::from(original.as_str());
        let ts = cs.apply(&mut doc).expect("valid");
        assert_eq!(ts.len(), cs.edits().len());
        let point = |s: &str, b: usize| {
            let prefix = &s[..b];
            let row = prefix.matches('\n').count();
            let col = b - prefix.rfind('\n').map_or(0, |i| i + 1);
            (row, col)
        };
        let mut reference = original.clone();
        for (t, e) in ts.iter().zip(cs.edits().iter().rev()) {
            assert_eq!((t.start_byte, t.old_end_byte), (e.start.0, e.end.0));
            assert_eq!(t.new_end_byte, e.start.0 + e.insert.len());
            let sp = point(&reference, t.start_byte);
            let op = point(&reference, t.old_end_byte);
            assert_eq!(
                (t.start_position.row, t.start_position.column),
                sp,
                "seed {seed}"
            );
            assert_eq!(
                (t.old_end_position.row, t.old_end_position.column),
                op,
                "seed {seed}"
            );
            reference.replace_range(e.start.0..e.end.0, &e.insert);
            let np = point(&reference, t.new_end_byte);
            assert_eq!(
                (t.new_end_position.row, t.new_end_position.column),
                np,
                "seed {seed}"
            );
        }
        assert_eq!(reference, doc.to_string());
    }
}

#[test]
fn utf16_round_trips_with_cjk_and_emoji() {
    let text = "fn 日本() {\n    let s = \"👨‍👩‍👧 é\";\n}\n𝔘nicode\n";
    let doc = DocumentText::from(text);
    for b in char_boundaries(text) {
        let pos = doc.byte_to_utf16(ByteOffset(b));
        let line_start = text[..b].rfind('\n').map_or(0, |i| i + 1);
        let expected = Utf16Pos {
            line: text[..b].matches('\n').count() as u32,
            character: text[line_start..b].encode_utf16().count() as u32,
        };
        assert_eq!(pos, expected, "byte {b}");
        assert_eq!(doc.utf16_to_byte(pos), ByteOffset(b), "byte {b}");
    }
    // 👨 is a surrogate pair: offset 1 inside it floors to its start.
    let line1 = doc.line_start_byte(zeile_core::LineIdx(1)).0;
    let emoji = line1 + "    let s = \"".len();
    let inside = Utf16Pos {
        line: 1,
        character: 13 + 1,
    };
    assert_eq!(doc.utf16_to_byte(inside), ByteOffset(emoji));
    // Past the line end clamps to the content end; past the last line clamps.
    let far = doc.utf16_to_byte(Utf16Pos {
        line: 0,
        character: 999,
    });
    assert_eq!(far, doc.line_end_byte(zeile_core::LineIdx(0)));
    let beyond = doc.utf16_to_byte(Utf16Pos {
        line: 99,
        character: 0,
    });
    assert_eq!(beyond, ByteOffset(text.len()));
}
