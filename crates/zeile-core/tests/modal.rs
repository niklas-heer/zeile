//! Helix modal engine tests, driven through keys and commands.

mod common;

use std::collections::BTreeMap;

use common::{feed, sel, text};
use zeile_core::{
    BufferKind, ByteOffset, ChangeSet, CommandId, CommandOutcome, DocumentText, Edit,
    GeneratedBuffer, GeneratedLine, KeyInput, LineEnding, Mode, ProjectionKind, Transaction,
    TransactionError, Workspace,
};

fn host_command(o: &CommandOutcome) -> Option<&CommandId> {
    match o {
        CommandOutcome::Host(r) => Some(&r.command),
        _ => None,
    }
}

#[test]
fn basic_motions() {
    let mut ws = Workspace::with_text("hello world\nfoo bar\n");
    assert_eq!(sel(&ws), vec![(0, 1)]);
    feed(&mut ws, "l");
    assert_eq!(sel(&ws), vec![(1, 2)]);
    feed(&mut ws, "h");
    assert_eq!(sel(&ws), vec![(0, 1)]);
    feed(&mut ws, "w");
    assert_eq!(sel(&ws), vec![(0, 6)], "w selects word plus trailing space");
    feed(&mut ws, "w");
    assert_eq!(sel(&ws), vec![(6, 11)]);
    feed(&mut ws, "e");
    assert_eq!(sel(&ws), vec![(11, 15)]);
    feed(&mut ws, "b");
    assert_eq!(
        sel(&ws),
        vec![(15, 12)],
        "b selects backwards to word start"
    );
    feed(&mut ws, "gg");
    assert_eq!(sel(&ws), vec![(0, 1)]);
    feed(&mut ws, "jlll");
    assert_eq!(sel(&ws), vec![(15, 16)]);
    feed(&mut ws, "k");
    assert_eq!(sel(&ws), vec![(3, 4)], "k keeps the column");
    feed(&mut ws, "ge");
    assert_eq!(sel(&ws), vec![(12, 13)], "ge goes to the last real line");
    feed(&mut ws, "gl");
    assert_eq!(sel(&ws), vec![(18, 19)]);
    feed(&mut ws, "gh");
    assert_eq!(sel(&ws), vec![(12, 13)]);
    feed(&mut ws, "jjjj");
    assert_eq!(
        sel(&ws),
        vec![(12, 13)],
        "cannot move onto the phantom last line"
    );
}

#[test]
fn vertical_motion_keeps_preferred_column_and_graphemes() {
    let mut ws = Workspace::with_text("abcdef\nx\n日本語です\n");
    feed(&mut ws, "llll");
    assert_eq!(sel(&ws), vec![(4, 5)]);
    feed(&mut ws, "j");
    assert_eq!(
        sel(&ws),
        vec![(8, 9)],
        "short line clamps onto its line break"
    );
    feed(&mut ws, "j");
    // Column 4 on the CJK line: 4 graphemes of 3 bytes each after offset 9.
    assert_eq!(sel(&ws), vec![(21, 24)]);
}

#[test]
fn extend_line_delete_undo_redo() {
    let mut ws = Workspace::with_text("one\ntwo\nthree\n");
    feed(&mut ws, "x");
    assert_eq!(sel(&ws), vec![(0, 4)]);
    feed(&mut ws, "x");
    assert_eq!(sel(&ws), vec![(0, 8)], "x again extends to the next line");
    feed(&mut ws, ";");
    assert_eq!(sel(&ws), vec![(7, 8)]);
    feed(&mut ws, "ggxd");
    assert_eq!(text(&ws), "two\nthree\n");
    assert_eq!(sel(&ws), vec![(0, 1)]);
    assert_eq!(ws.yank_register(), ["one\n".to_owned()]);
    feed(&mut ws, "u");
    assert_eq!(text(&ws), "one\ntwo\nthree\n");
    assert_eq!(sel(&ws), vec![(0, 4)], "undo restores the selection");
    feed(&mut ws, "U");
    assert_eq!(text(&ws), "two\nthree\n");
    feed(&mut ws, "uu");
    assert_eq!(text(&ws), "one\ntwo\nthree\n");
    assert_eq!(
        ws.status().map(|s| s.text.as_str()),
        Some("Already at oldest change")
    );
}

#[test]
fn select_mode_extends() {
    let mut ws = Workspace::with_text("hello world");
    feed(&mut ws, "v");
    assert_eq!(ws.mode(), Mode::Select);
    feed(&mut ws, "ll");
    assert_eq!(sel(&ws), vec![(0, 3)]);
    feed(&mut ws, "w");
    assert_eq!(sel(&ws), vec![(0, 6)]);
    feed(&mut ws, "h");
    assert_eq!(sel(&ws), vec![(0, 5)]);
    feed(&mut ws, "v");
    assert_eq!(ws.mode(), Mode::Normal);
    feed(&mut ws, ";");
    assert_eq!(sel(&ws), vec![(4, 5)], "; collapses to the cursor");
    feed(&mut ws, "w<A-;>");
    assert_eq!(sel(&ws), vec![(6, 5)], "A-; flips the selection");
}

#[test]
fn multi_cursor_insert_is_one_undo_step() {
    let mut ws = Workspace::with_text("abc\nabc\nabc\n");
    feed(&mut ws, "C");
    assert_eq!(sel(&ws), vec![(0, 1), (4, 5)]);
    assert_eq!(ws.selections().primary_index(), 1);
    feed(&mut ws, "C");
    assert_eq!(sel(&ws), vec![(0, 1), (4, 5), (8, 9)]);
    assert_eq!(ws.selections().primary_index(), 2);
    feed(&mut ws, "iX→<esc>");
    assert_eq!(text(&ws), "X→abc\nX→abc\nX→abc\n");
    assert_eq!(ws.mode(), Mode::Normal);
    feed(&mut ws, "u");
    assert_eq!(
        text(&ws),
        "abc\nabc\nabc\n",
        "whole insert session undoes at once"
    );
    feed(&mut ws, "U");
    assert_eq!(text(&ws), "X→abc\nX→abc\nX→abc\n");
    feed(&mut ws, ",");
    assert_eq!(ws.selections().len(), 1);
}

#[test]
fn append_and_line_inserts() {
    let mut ws = Workspace::with_text("    let x = 1;\nfoo\n");
    feed(&mut ws, "A;<esc>");
    assert_eq!(text(&ws), "    let x = 1;;\nfoo\n");
    feed(&mut ws, "Ilet<space><esc>");
    assert_eq!(text(&ws), "    let let x = 1;;\nfoo\n");
    feed(&mut ws, "obar<esc>");
    assert_eq!(
        text(&ws),
        "    let let x = 1;;\n    bar\nfoo\n",
        "o keeps indentation"
    );
    feed(&mut ws, "Obaz<esc>");
    assert_eq!(text(&ws), "    let let x = 1;;\n    baz\n    bar\nfoo\n");
    feed(&mut ws, "u");
    assert_eq!(text(&ws), "    let let x = 1;;\n    bar\nfoo\n");
}

#[test]
fn change_selection_and_insert_mode_editing() {
    let mut ws = Workspace::with_text("hello world");
    feed(&mut ws, "ecthere<esc>");
    assert_eq!(text(&ws), "there world");
    feed(&mut ws, "gl");
    feed(&mut ws, "a!<ret>next<esc>");
    assert_eq!(text(&ws), "there world!\nnext");
    feed(&mut ws, "u");
    assert_eq!(text(&ws), "there world");
    // Backspace and delete inside insert mode.
    feed(&mut ws, "ggi<del><del>X<backspace>Y<esc>");
    assert_eq!(text(&ws), "Yere world");
}

#[test]
fn graphemes_are_atomic_in_insert_mode() {
    let mut ws = Workspace::with_text("");
    ws.execute_command(CommandId::InsertBefore);
    ws.execute_command(CommandId::InsertText("日本👨‍👩‍👧".into()));
    assert_eq!(text(&ws), "日本👨‍👩‍👧");
    ws.execute_command(CommandId::Backspace);
    assert_eq!(text(&ws), "日本", "backspace removes a whole ZWJ cluster");
    feed(&mut ws, "<left><backspace>");
    assert_eq!(text(&ws), "本");
    feed(&mut ws, "<esc>");
    assert_eq!(sel(&ws), vec![(0, 3)]);
}

#[test]
fn crlf_documents_insert_crlf() {
    let mut ws = Workspace::with_text("a\r\nb\r\n");
    assert_eq!(
        ws.active_text().map(DocumentText::line_ending),
        Some(LineEnding::CrLf)
    );
    feed(&mut ws, "ox<esc>");
    assert_eq!(text(&ws), "a\r\nx\r\nb\r\n");
}

#[test]
fn find_till_and_match_bracket() {
    let mut ws = Workspace::with_text("foo(bar, baz)");
    feed(&mut ws, "f(");
    assert_eq!(sel(&ws), vec![(0, 4)]);
    feed(&mut ws, "t,");
    assert_eq!(sel(&ws), vec![(3, 7)]);
    feed(&mut ws, ";");
    assert_eq!(sel(&ws), vec![(6, 7)]);
    feed(&mut ws, "gh");
    feed(&mut ws, "f(mm");
    assert_eq!(sel(&ws), vec![(12, 13)]);
    feed(&mut ws, "mm");
    assert_eq!(sel(&ws), vec![(3, 4)]);
    feed(&mut ws, "fz");
    assert_eq!(sel(&ws), vec![(3, 12)]);
    feed(&mut ws, "fq");
    assert_eq!(sel(&ws), vec![(3, 12)], "missing char leaves the selection");
}

#[test]
fn search_prompt_and_repeat() {
    let mut ws = Workspace::with_text("foo bar foo baz foo");
    feed(&mut ws, "/foo<ret>");
    assert_eq!(ws.mode(), Mode::Normal);
    assert_eq!(ws.last_search(), Some("foo"));
    assert_eq!(sel(&ws), vec![(8, 11)]);
    feed(&mut ws, "n");
    assert_eq!(sel(&ws), vec![(16, 19)]);
    feed(&mut ws, "n");
    assert_eq!(sel(&ws), vec![(0, 3)]);
    assert_eq!(
        ws.status().map(|s| s.text.as_str()),
        Some("search wrapped around")
    );
    feed(&mut ws, "N");
    assert_eq!(sel(&ws), vec![(16, 19)]);
    let out = feed(&mut ws, "/nope<ret>");
    assert!(matches!(out.last(), Some(CommandOutcome::Failed(_))));
    feed(&mut ws, "/x<esc>");
    assert_eq!(ws.mode(), Mode::Normal);
    assert_eq!(ws.last_search(), Some("nope"));
}

#[test]
fn yank_and_paste() {
    let mut ws = Workspace::with_text("one\ntwo\n");
    feed(&mut ws, "xyp");
    assert_eq!(text(&ws), "one\none\ntwo\n", "linewise paste goes below");
    assert_eq!(sel(&ws), vec![(4, 8)]);
    feed(&mut ws, "ge");
    feed(&mut ws, "P");
    assert_eq!(text(&ws), "one\none\none\ntwo\n");
    let mut ws = Workspace::with_text("ab");
    feed(&mut ws, "yp");
    assert_eq!(text(&ws), "aab");
    feed(&mut ws, "P");
    assert_eq!(text(&ws), "aaab");
    let out = Workspace::with_text("x").execute_command(CommandId::PasteAfter);
    assert!(matches!(out, CommandOutcome::Failed(_)));
}

#[test]
fn indent_and_unindent() {
    let mut ws = Workspace::with_text("a\n\nb\n");
    feed(&mut ws, "%>");
    assert_eq!(text(&ws), "    a\n\n    b\n", "empty lines stay empty");
    feed(&mut ws, "<lt>");
    assert_eq!(text(&ws), "a\n\nb\n");
}

#[test]
fn space_leader_shows_pending_hints() {
    let mut ws = Workspace::with_text("x");
    assert!(ws.pending_hints().is_empty());
    let out = feed(&mut ws, "<space>");
    assert_eq!(out, vec![CommandOutcome::Pending]);
    let hints = ws.pending_hints();
    let get = |k: &str| {
        hints
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, d)| d.clone())
    };
    assert_eq!(get("f").as_deref(), Some("File picker"));
    assert_eq!(get("/").as_deref(), Some("Global search"));
    assert_eq!(get("w").as_deref(), Some("Window"));
    assert_eq!(get("g").as_deref(), Some("Open git.status"));
    assert_eq!(ws.keymap().pending_label().as_deref(), Some("Space"));
    let out = feed(&mut ws, "f");
    assert_eq!(host_command(&out[0]), Some(&CommandId::OpenFilePicker));
    assert!(ws.pending_hints().is_empty());

    feed(&mut ws, "g");
    assert!(
        ws.pending_hints()
            .iter()
            .any(|(k, d)| k == "g" && d == "Document start")
    );
    feed(&mut ws, "<esc>");
    assert!(
        ws.pending_hints().is_empty(),
        "unbound key cancels the sequence"
    );

    feed(&mut ws, "f");
    assert_eq!(ws.pending_hints().len(), 1);
    assert_eq!(ws.keymap().pending_label().as_deref(), Some("Find char"));
    feed(&mut ws, "<esc>");

    let out = feed(&mut ws, "<space>m");
    assert!(
        matches!(out[1], CommandOutcome::Failed(_)),
        "not a markdown buffer"
    );
    let out = feed(&mut ws, "<space>d");
    assert_eq!(
        host_command(&out[1]),
        Some(&CommandId::OpenPluginBuffer("diagnostics".into()))
    );
}

#[test]
fn custom_keymap_overrides() {
    let mut ws = Workspace::with_text("abc\ndef\n");
    let overrides: BTreeMap<String, String> = [
        ("C-s", "save"),
        ("space x", "open_plugin_buffer:scratch"),
        ("g g", "no_op"),
        ("insert:C-s", "save"),
        ("select:q", "doc_end"),
        ("Z", "not_a_command"),
        ("C-nonsense", "save"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let errors = ws
        .keymap_mut()
        .apply_overrides(&overrides)
        .expect_err("two bad entries");
    assert_eq!(errors.len(), 2);
    let out = feed(&mut ws, "<C-s>");
    assert!(matches!(&out[0], CommandOutcome::Failed(m) if m.contains("No file path")));
    let out = feed(&mut ws, "<space>x");
    assert_eq!(
        host_command(&out[1]),
        Some(&CommandId::OpenPluginBuffer("scratch".into()))
    );
    feed(&mut ws, "j");
    let out = feed(&mut ws, "gg");
    assert_eq!(out[1], CommandOutcome::Unhandled, "gg was unbound");
    assert_eq!(sel(&ws), vec![(4, 5)]);
    feed(&mut ws, "ge");
    feed(&mut ws, "kvq");
    assert_eq!(sel(&ws), vec![(0, 5)], "select-mode override extends");
    let mut km = zeile_core::Keymap::empty();
    km.bind(
        Mode::Normal,
        &KeyInput::parse_sequence("space f").expect("valid"),
        CommandId::Save,
    );
    assert!(km.lookup(Mode::Normal, &[KeyInput::char(' ')]).is_some());
}

#[test]
fn command_line_windows_and_quit() {
    let mut ws = Workspace::with_text("hello\nworld\n");
    feed(&mut ws, ":vsplit<ret>");
    assert_eq!(ws.layout().panes().len(), 2);
    let right = ws.active_pane_id();
    feed(&mut ws, "<space>wh");
    assert_ne!(ws.active_pane_id(), right);
    feed(&mut ws, "j");
    assert_eq!(sel(&ws), vec![(6, 7)]);
    feed(&mut ws, "<C-w>l");
    assert_eq!(ws.active_pane_id(), right);
    feed(&mut ws, "iXY<esc>");
    assert_eq!(text(&ws), "XYhello\nworld\n");
    let left = ws.layout().panes()[0];
    let mapped: Vec<(usize, usize)> = ws
        .pane(left)
        .expect("left pane")
        .selections
        .ranges()
        .iter()
        .map(|r| (r.anchor.0, r.head.0))
        .collect();
    assert_eq!(mapped, vec![(8, 9)], "other panes follow the edit");
    feed(&mut ws, ":q<ret>");
    assert_eq!(ws.layout().panes().len(), 1, ":q closes the window first");
    let out = feed(&mut ws, ":q<ret>");
    assert!(matches!(out.last(), Some(CommandOutcome::Failed(m)) if m.contains("unsaved")));
    assert!(!ws.quit_requested());
    let out = feed(&mut ws, ":q!<ret>");
    assert_eq!(
        host_command(out.last().expect("outcome")),
        Some(&CommandId::Quit)
    );
    assert!(ws.quit_requested());
    let out = ws.execute_command_line("frobnicate");
    assert!(matches!(out, CommandOutcome::Failed(_)));
    ws.execute_command_line("2");
    assert_eq!(sel(&ws), vec![(8, 9)]);
    assert_eq!(
        ws.execute_command_line("doc_start"),
        CommandOutcome::Handled
    );
    assert_eq!(sel(&ws), vec![(0, 1)]);
}

#[test]
fn stale_external_transactions_are_rejected() {
    let mut ws = Workspace::with_text("abc");
    let buffer = ws.active_buffer_id();
    let rev = ws.active_document().expect("doc").revision();
    feed(&mut ws, "iZ<esc>");
    let tx =
        Transaction::new(ChangeSet::new(vec![Edit::insert(ByteOffset(0), "!")]).expect("valid"))
            .with_expected_revision(rev);
    assert!(matches!(
        ws.apply_transaction(buffer, &tx),
        Err(TransactionError::StaleRevision { .. })
    ));
    assert_eq!(text(&ws), "Zabc");
    let fresh = Transaction {
        expected_revision: Some(ws.active_document().expect("doc").revision()),
        ..tx
    };
    ws.apply_transaction(buffer, &fresh).expect("fresh applies");
    assert_eq!(text(&ws), "!Zabc");
}

#[test]
fn generated_buffers_are_navigable_and_read_only() {
    let mut ws = Workspace::new();
    let lines = vec![
        GeneratedLine {
            text: "Unstaged changes (1)".into(),
            section: "unstaged".into(),
            ..GeneratedLine::default()
        },
        GeneratedLine {
            text: "modified   src/lib.rs".into(),
            section: "unstaged".into(),
            depth: 1,
            action: Some("git.stage:src/lib.rs".into()),
            ..GeneratedLine::default()
        },
    ];
    let id = ws.open_generated(GeneratedBuffer::new("git", "Git status", lines));
    assert!(matches!(ws.buffer(id), Some(BufferKind::Generated(_))));
    feed(&mut ws, "jw");
    assert_eq!(sel(&ws), vec![(21, 32)]);
    let out = feed(&mut ws, "d");
    assert!(matches!(&out[0], CommandOutcome::Failed(m) if m.contains("read-only")));
    feed(&mut ws, "xy");
    assert_eq!(ws.yank_register(), ["modified   src/lib.rs".to_owned()]);
    feed(&mut ws, ";");
    let out = feed(&mut ws, "<ret>");
    assert_eq!(
        host_command(&out[0]),
        Some(&CommandId::PluginKeyAction("git.stage:src/lib.rs".into()))
    );
    feed(&mut ws, "/lib<ret>");
    assert_eq!(sel(&ws), vec![(36, 39)]);
    assert!(ws.update_generated(id, vec![GeneratedLine::new("clean")]));
    assert!(ws.selections().primary().end().0 <= 5);
}

#[test]
fn markdown_projection_toggles() {
    let mut text = DocumentText::from("# Title\n");
    text.set_path(Some("notes.md".into()));
    let mut ws = Workspace::new();
    ws.open_document(zeile_core::TextDocument::new(text));
    assert_eq!(ws.active_pane().projection, ProjectionKind::MarkdownRich);
    feed(&mut ws, "<space>m");
    assert_eq!(ws.active_pane().projection, ProjectionKind::RawSource);
    feed(&mut ws, "<space>m");
    assert_eq!(ws.active_pane().projection, ProjectionKind::MarkdownRich);
}

#[test]
fn host_requests_carry_context() {
    let mut ws = Workspace::with_text("fn main() {}\n");
    feed(&mut ws, "w");
    let out = feed(&mut ws, "gd");
    let CommandOutcome::Host(req) = &out[1] else {
        panic!("expected host request, got {out:?}");
    };
    assert_eq!(req.command, CommandId::GotoDefinition);
    assert_eq!(req.buffer_id, ws.active_buffer_id());
    assert_eq!(req.cursor, Some(ByteOffset(2)), "block cursor of `fn `");
}
