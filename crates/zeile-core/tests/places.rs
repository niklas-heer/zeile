//! Every open file keeps the place where the person was.

mod common;

use common::{TempDir, feed};
use zeile_core::{
    BufferId, CommandId, Keymap, KeymapPreset, Mode, ProjectionKind, SelectionRange, Workspace,
};

const LINES: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";

/// The line and the column of the cursor, from 1.
fn at(ws: &Workspace) -> (usize, usize) {
    let text = ws.active_document().unwrap().text();
    let cursor = ws.active_pane().selections.primary().cursor(text);
    let line = text.byte_to_line(cursor);
    (line.0 + 1, cursor.0 - text.line_start_byte(line).0 + 1)
}

fn two_files(dir: &TempDir) -> (Workspace, BufferId, BufferId) {
    let mut ws = Workspace::new();
    let [one, two] = ["one.md", "two.txt"].map(|name| {
        let path = dir.path().join(name);
        std::fs::write(&path, LINES).unwrap();
        ws.open_file(&path).unwrap()
    });
    (ws, one, two)
}

fn write(dir: &TempDir, text: &str) {
    std::fs::write(dir.path().join("two.txt"), text).unwrap();
}

#[test]
fn a_file_shown_again_is_the_way_it_was_left() {
    let dir = TempDir::new("places");
    let (mut ws, one, two) = two_files(&dir);
    feed(&mut ws, ":7<ret>ll");
    let pane = ws.active_pane_mut();
    (pane.scroll_top_line, pane.folds) = (3, vec![(0, 2)]);
    ws.show_buffer(one);
    assert_eq!(at(&ws), (1, 1), "never looked at before");
    assert_ne!(ws.active_pane().projection, ProjectionKind::Code);
    ws.active_pane_mut().projection = ProjectionKind::Code;
    feed(&mut ws, ":b two.txt<ret>");
    ws.show_buffer(two);
    assert_eq!(at(&ws), (7, 3));
    assert_eq!(ws.active_pane().scroll_top_line, 3);
    assert_eq!(ws.active_pane().folds, [(0, 2)]);
    ws.show_buffer(one);
    assert_eq!(ws.active_pane().projection, ProjectionKind::Code);
    // Opening it by its path is the same.
    ws.open_file(dir.path().join("two.txt")).unwrap();
    assert_eq!(at(&ws), (7, 3));
    // So is what comes up when another file or the pane it was in closes.
    ws.show_buffer(one);
    ws.close_buffer(one);
    assert_eq!((ws.active_buffer_id(), at(&ws)), (two, (7, 3)));
}

#[test]
fn a_closed_pane_leaves_the_place_behind() {
    let dir = TempDir::new("places-pane");
    let (mut ws, one, two) = two_files(&dir);
    ws.execute_command(CommandId::SplitVertical);
    feed(&mut ws, ":5<ret>");
    ws.execute_command(CommandId::ClosePane);
    assert_eq!(at(&ws), (1, 1), "the other pane has its own place");
    ws.execute_command(CommandId::SplitVertical);
    ws.show_buffer(one);
    feed(&mut ws, ":4<ret>");
    ws.execute_command(CommandId::ClosePane);
    assert_eq!(ws.active_buffer_id(), two);
    ws.show_buffer(one);
    assert_eq!(at(&ws), (4, 1));
}

#[test]
fn the_place_moves_with_edits_made_meanwhile() {
    let dir = TempDir::new("places-edits");
    let (mut ws, one, two) = two_files(&dir);
    ws.execute_command(CommandId::SplitVertical);
    feed(&mut ws, ":7<ret>l");
    ws.active_pane_mut().folds = vec![(2, 3)];
    ws.show_buffer(one);
    // The other pane adds a line above it.
    ws.execute_command(CommandId::FocusNextPane);
    assert_eq!(ws.active_buffer_id(), two);
    feed(&mut ws, "ggOzero<esc>");
    ws.execute_command(CommandId::FocusNextPane);
    ws.show_buffer(two);
    assert_eq!(at(&ws), (8, 2));
    assert_eq!(ws.active_pane().folds, [(3, 4)]);
}

#[test]
fn the_cursor_fits_the_mode_it_comes_back_in() {
    let dir = TempDir::new("places-mode");
    let (mut ws, one, two) = two_files(&dir);
    feed(&mut ws, ":7<ret>lvl");
    assert_eq!(ws.mode(), Mode::Select);
    ws.show_buffer(one);
    assert_eq!(ws.mode(), Mode::Normal);
    ws.show_buffer(two);
    ws.show_buffer(one);
    ws.set_keymap(Keymap::for_preset(KeymapPreset::VsCode));
    ws.show_buffer(two);
    assert_eq!((ws.mode(), at(&ws)), (Mode::Insert, (7, 3)));
    assert!(ws.active_pane().selections.primary().is_empty(), "a caret");
    ws.show_buffer(one);
    ws.set_keymap(Keymap::for_preset(KeymapPreset::Neovim));
    ws.show_buffer(two);
    let text = ws.active_document().unwrap().text();
    let range = ws.active_pane().selections.primary();
    assert_eq!(
        range,
        SelectionRange::point(range.start()).min_width_1(text)
    );
}

#[test]
fn a_reload_keeps_every_place() {
    let dir = TempDir::new("places-reload");
    let (mut ws, one, two) = two_files(&dir);
    feed(&mut ws, ":5<ret>ll");
    ws.active_pane_mut().folds = vec![(5, 6)];
    ws.active_pane_mut().scroll_top_line = 3;
    let new = LINES.replace("one", "1\n1b").replace("eight", "8");
    write(&dir, &new);
    feed(&mut ws, ":reload<ret>");
    assert_eq!(ws.active_document().unwrap().text().to_string(), new);
    assert_eq!(at(&ws), (6, 3));
    assert_eq!(ws.active_pane().scroll_top_line, 4);
    assert_eq!(ws.active_pane().folds, [(6, 7)]);
    assert!(!ws.is_buffer_modified(two));

    // The line with the cursor changed: it stays in it.
    write(&dir, &new.replace("five", "    five!"));
    ws.reload_buffer(two).unwrap();
    assert_eq!(at(&ws), (6, 3));
    // The same for a file that is not on screen.
    ws.show_buffer(one);
    write(&dir, &format!("zero\n{new}"));
    ws.reload_buffer(two).unwrap();
    ws.show_buffer(two);
    assert_eq!(at(&ws), (7, 3));
    // Shorter than the place it was at.
    write(&dir, "x");
    ws.reload_buffer(two).unwrap();
    assert_eq!(at(&ws), (1, 1));
    write(&dir, "");
    ws.reload_buffer(two).unwrap();
    assert_eq!(at(&ws), (1, 1));
}

#[test]
fn a_reload_is_one_step_of_undo_and_none_without_a_change() {
    let dir = TempDir::new("places-undo");
    let (mut ws, _, two) = two_files(&dir);
    let revision = ws.active_document().unwrap().revision();
    write(&dir, LINES);
    ws.reload_buffer(two).unwrap();
    assert_eq!(ws.active_document().unwrap().revision(), revision);
    write(&dir, &LINES.replace("two", "2").replace("six", "6"));
    ws.reload_buffer(two).unwrap();
    feed(&mut ws, "u");
    assert_eq!(ws.active_document().unwrap().text().to_string(), LINES);
}
