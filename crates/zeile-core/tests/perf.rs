//! 100K-line responsiveness budget: transactions, selection mapping, undo/redo.

mod common;

use std::time::{Duration, Instant};

use common::Rng;
use zeile_core::{
    Affinity, ByteOffset, ChangeSet, CommandId, DocumentText, Edit, LineIdx, SelectionRange,
    SelectionSet, TextDocument, Transaction, Workspace,
};

const LINES: usize = 100_000;
const BUDGET: Duration = Duration::from_millis(8);

fn big_rust_source() -> String {
    let mut s = String::with_capacity(LINES * 48);
    for i in 0..LINES {
        s.push_str(&format!(
            "    let value_{i} = compute({i}) + \"日本\".len();\n"
        ));
    }
    s
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort_unstable();
    v[v.len() / 2]
}

/// Measures up to five times until every time is in the budget. A busy machine slows some
/// runs down, slow code all of them.
fn assert_within_budget(measure: fn() -> Vec<(&'static str, Duration)>) {
    for left in (0..5).rev() {
        let times = measure();
        println!("100K lines, medians: {times:?}");
        if times.iter().all(|(_, t)| *t < BUDGET) {
            return;
        }
        assert!(left > 0, "over the budget of {BUDGET:?}: {times:?}");
    }
}

#[test]
fn hundred_k_line_transactions_stay_within_frame_budget() {
    assert_within_budget(transactions);
}

/// 100 edits in each transaction.
fn transactions() -> Vec<(&'static str, Duration)> {
    let source = big_rust_source();
    let mut doc = TextDocument::new(DocumentText::from(source.as_str()));
    assert_eq!(doc.text().line_count(), LINES + 1);
    let mut rng = Rng::new(42);

    // 100 cursors spread across the file, as in a large multi-cursor edit.
    let mut selection = SelectionSet::from_ranges(
        (0..100)
            .map(|i| SelectionRange::point(doc.text().line_start_byte(LineIdx(i * 997 + 3))))
            .collect(),
        0,
    )
    .expect("non-empty");

    let mut tx_times = Vec::new();
    let mut map_times = Vec::new();
    for round in 0..50 {
        let text = doc.text();
        let edits: Vec<Edit> = if round % 3 == 2 {
            // Delete the first 4 bytes of 100 random lines.
            let mut lines: Vec<usize> = (0..100).map(|_| rng.below(LINES - 1)).collect();
            lines.sort_unstable();
            lines.dedup();
            lines
                .into_iter()
                .map(|l| {
                    let s = text.line_start_byte(LineIdx(l));
                    Edit::delete(s, ByteOffset(s.0 + 4))
                })
                .collect()
        } else {
            // Type at every cursor.
            selection
                .ranges()
                .iter()
                .map(|r| Edit::insert(r.head, "x日"))
                .collect()
        };
        let changes = ChangeSet::new(edits).expect("valid");
        let tx = Transaction::new(changes).with_expected_revision(doc.revision());

        let start = Instant::now();
        let applied = doc.apply_transaction(&tx, &selection).expect("applies");
        tx_times.push(start.elapsed());

        let start = Instant::now();
        let anchors: Vec<ByteOffset> = selection
            .ranges()
            .iter()
            .map(|r| applied.changes.map_offset(r.anchor, Affinity::Before))
            .collect();
        map_times.push(start.elapsed());
        assert_eq!(anchors.len(), selection.len());
        assert_eq!(applied.syntax_edits.len(), tx.changes.edits().len());
        selection = applied.selection;
    }

    let mut undo_times = Vec::new();
    for _ in 0..50 {
        let start = Instant::now();
        doc.undo().expect("consistent").expect("has history");
        undo_times.push(start.elapsed());
    }
    assert_eq!(
        doc.text().to_string(),
        source,
        "undo restores the original exactly"
    );
    let mut redo_times = Vec::new();
    for _ in 0..50 {
        let start = Instant::now();
        doc.redo().expect("consistent").expect("has redo");
        redo_times.push(start.elapsed());
    }

    vec![
        ("transaction", median(tx_times)),
        ("selection map", median(map_times)),
        ("undo", median(undo_times)),
        ("redo", median(redo_times)),
    ]
}

#[test]
fn hundred_k_line_commands_stay_within_frame_budget() {
    assert_within_budget(commands);
}

/// Typing and moving with 21 cursors.
fn commands() -> Vec<(&'static str, Duration)> {
    let mut ws = Workspace::with_text(&big_rust_source());
    let mut times = Vec::new();
    ws.execute_command(CommandId::DocEnd);
    for _ in 0..20 {
        ws.execute_command(CommandId::AddCursorAbove);
    }
    assert_eq!(ws.selections().len(), 21);
    ws.execute_command(CommandId::InsertBefore);
    for i in 0..50 {
        let start = Instant::now();
        ws.execute_command(CommandId::InsertText(if i % 10 == 9 {
            "\n".into()
        } else {
            "a".into()
        }));
        times.push(start.elapsed());
    }
    ws.execute_command(CommandId::NormalMode);
    for _ in 0..25 {
        let start = Instant::now();
        ws.execute_command(CommandId::MoveUp);
        ws.execute_command(CommandId::WordForward);
        times.push(start.elapsed());
    }
    let start = Instant::now();
    ws.execute_command(CommandId::Undo);
    times.push(start.elapsed());
    vec![("command", median(times))]
}
