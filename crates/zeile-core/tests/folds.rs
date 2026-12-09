//! Folds stay attached to their heading through edits, undo, and redo, and
//! the cursor never rests on a hidden line.

mod common;

use common::feed;
use zeile_core::{ByteOffset, ChangeSet, Edit, SelectionSet, Transaction, Workspace};

/// Ten lines `l0`..`l9`, so line `n` starts at byte `3 * n`.
const TEN_LINES: &str = "l0\nl1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\n";

fn folded(fold: (usize, usize)) -> Workspace {
    let mut ws = Workspace::with_text(TEN_LINES);
    ws.active_pane_mut().folds = vec![fold];
    ws
}

fn cursor_line(ws: &Workspace) -> usize {
    let text = ws.active_text().expect("text buffer");
    text.byte_to_line(ws.selections().primary().cursor(text)).0
}

fn goto_line(ws: &mut Workspace, line: usize) {
    ws.set_selections(SelectionSet::single(ByteOffset(3 * line)));
}

fn folds(ws: &Workspace) -> Vec<(usize, usize)> {
    ws.active_pane().folds.clone()
}

#[test]
fn vertical_motion_skips_folded_interiors() {
    let mut ws = folded((2, 5));
    goto_line(&mut ws, 2);
    feed(&mut ws, "j");
    assert_eq!(
        cursor_line(&ws),
        6,
        "j from the heading jumps past the fold"
    );
    feed(&mut ws, "k");
    assert_eq!(
        cursor_line(&ws),
        2,
        "k from below the fold lands on its heading"
    );
    goto_line(&mut ws, 1);
    feed(&mut ws, "jj");
    assert_eq!(cursor_line(&ws), 6, "the fold counts as one line");
    assert_eq!(folds(&ws), vec![(2, 5)], "moving never opens the fold");
}

#[test]
fn moving_down_onto_a_fold_that_ends_the_buffer_stays_on_its_heading() {
    let mut ws = folded((7, 9));
    goto_line(&mut ws, 7);
    feed(&mut ws, "j");
    assert_eq!(cursor_line(&ws), 7);
    assert_eq!(folds(&ws), vec![(7, 9)]);
}

#[test]
fn folds_follow_lines_inserted_above_and_undo_restores_them() {
    let mut ws = folded((2, 5));
    feed(&mut ws, "Onew<ret>other<esc>");
    assert_eq!(cursor_line(&ws), 1);
    assert_eq!(folds(&ws), vec![(4, 7)], "two lines above shift the fold");
    feed(&mut ws, "u");
    assert_eq!(folds(&ws), vec![(2, 5)], "undo maps the fold back");
    feed(&mut ws, "U");
    assert_eq!(folds(&ws), vec![(4, 7)], "redo maps it forward again");
}

#[test]
fn external_transactions_remap_folds_on_every_pane() {
    let mut ws = folded((2, 5));
    let buffer = ws.active_buffer_id();
    let insert = ChangeSet::new(vec![Edit::insert(ByteOffset(0), "a\nb\n")]).expect("valid");
    ws.apply_transaction(buffer, &Transaction::new(insert))
        .expect("applies");
    assert_eq!(folds(&ws), vec![(4, 7)]);
    // Deleting the fold's last line shrinks it instead of hiding line 8.
    let text = ws.active_text().expect("text");
    let (from, to) = (
        text.line_start_byte(zeile_core::LineIdx(7)),
        text.line_start_byte(zeile_core::LineIdx(8)),
    );
    let delete = ChangeSet::new(vec![Edit::delete(from, to)]).expect("valid");
    ws.apply_transaction(buffer, &Transaction::new(delete))
        .expect("applies");
    assert_eq!(folds(&ws), vec![(4, 6)]);
}

#[test]
fn editing_the_fold_heading_drops_the_fold() {
    let mut ws = folded((2, 5));
    goto_line(&mut ws, 2);
    feed(&mut ws, "ix<esc>");
    assert!(folds(&ws).is_empty(), "a changed heading drops its fold");

    let mut ws = folded((2, 5));
    goto_line(&mut ws, 2);
    feed(&mut ws, "xd");
    assert!(folds(&ws).is_empty(), "deleting the heading drops its fold");
    assert_eq!(
        ws.active_text().expect("text").to_string().lines().count(),
        9
    );

    let mut ws = folded((2, 5));
    let buffer = ws.active_buffer_id();
    let join = ChangeSet::new(vec![Edit::delete(ByteOffset(5), ByteOffset(6))]).expect("valid");
    ws.apply_transaction(buffer, &Transaction::new(join))
        .expect("applies");
    assert!(
        folds(&ws).is_empty(),
        "joining onto the heading drops its fold"
    );
}

#[test]
fn deleting_a_fold_interior_drops_the_fold() {
    let mut ws = folded((2, 5));
    let buffer = ws.active_buffer_id();
    let delete = ChangeSet::new(vec![Edit::delete(ByteOffset(9), ByteOffset(18))]).expect("valid");
    ws.apply_transaction(buffer, &Transaction::new(delete))
        .expect("applies");
    assert!(folds(&ws).is_empty());
}

#[test]
fn search_into_a_fold_opens_it() {
    let mut ws = Workspace::with_text("l0\nl1\nhead\nneedle\nl4\nl5\nl6\n");
    ws.active_pane_mut().folds = vec![(2, 5), (6, 6)];
    feed(&mut ws, "/needle<ret>");
    assert_eq!(cursor_line(&ws), 3);
    assert!(
        !folds(&ws).contains(&(2, 5)),
        "the fold hiding the match opens"
    );
}

#[test]
fn goto_line_into_a_fold_opens_it() {
    let mut ws = folded((2, 5));
    feed(&mut ws, ":5<ret>");
    assert_eq!(cursor_line(&ws), 4);
    assert!(folds(&ws).is_empty());
}

#[test]
fn set_selections_onto_a_hidden_line_opens_the_fold() {
    let mut ws = folded((2, 5));
    goto_line(&mut ws, 2);
    assert_eq!(folds(&ws), vec![(2, 5)], "the heading itself stays visible");
    goto_line(&mut ws, 4);
    assert!(folds(&ws).is_empty());
    assert!(!ws.reveal_folds_for_selections());
}

#[test]
fn reload_from_disk_clears_folds() {
    let dir = common::TempDir::new("folds-reload");
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, TEN_LINES).expect("write");
    let mut ws = Workspace::new();
    ws.open_file(&path).expect("opens");
    ws.active_pane_mut().folds = vec![(2, 5)];
    std::fs::write(&path, "changed\n").expect("write");
    feed(&mut ws, ":reload<ret>");
    assert!(folds(&ws).is_empty());
}
