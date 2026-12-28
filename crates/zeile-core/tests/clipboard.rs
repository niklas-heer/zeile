//! The yank register tied to a system clipboard the host owns.

mod common;

use common::{feed, text};
use zeile_core::{CommandId, CommandOutcome, Keymap, KeymapPreset, Mode, RegisterKind, Workspace};

fn linked(preset: KeymapPreset, content: &str) -> Workspace {
    let mut ws = Workspace::with_text(content);
    ws.set_keymap(Keymap::for_preset(preset));
    ws.use_system_clipboard();
    ws
}

/// Runs the paste the last key asked for, with `clipboard` as the clipboard's text.
fn answer(ws: &mut Workspace, key: &str, clipboard: Option<&str>) {
    let before = text(ws);
    let key = zeile_core::KeyInput::parse(key).unwrap();
    let CommandOutcome::Host(req) = ws.handle_key(key) else {
        panic!("{key:?} does not ask the host for the clipboard");
    };
    assert_eq!(text(ws), before, "nothing changes before the text is here");
    ws.paste_clipboard(req.command, clipboard);
}

#[test]
fn a_yank_is_offered_to_the_clipboard_once() {
    let mut ws = linked(KeymapPreset::Helix, "häuser 🦀\nzwei\n");
    assert_eq!(ws.take_clipboard_copy(), None);
    feed(&mut ws, "x");
    feed(&mut ws, "y");
    assert_eq!(ws.take_clipboard_copy().as_deref(), Some("häuser 🦀\n"));
    assert_eq!(ws.take_clipboard_copy(), None);
}

#[test]
fn without_a_clipboard_pastes_run_at_once() {
    let mut ws = Workspace::with_text("ab\n");
    feed(&mut ws, "y");
    feed(&mut ws, "p");
    assert_eq!(text(&ws), "aab\n");
    assert_eq!(ws.take_clipboard_copy(), None);
}

#[test]
fn own_text_keeps_its_lines_and_selections() {
    // Whole lines stay whole lines, also when another app turned the line breaks around.
    let mut ws = linked(KeymapPreset::Neovim, "one\ntwo\n");
    feed(&mut ws, "y");
    feed(&mut ws, "y");
    let copied = ws.take_clipboard_copy().unwrap();
    assert_eq!(copied, "one\n");
    answer(&mut ws, "p", Some("one\r\n"));
    assert_eq!(text(&ws), "one\none\ntwo\n");
    assert_eq!(ws.yank_register_kind(), RegisterKind::Linewise);

    // Two selections come back as two.
    let mut ws = linked(KeymapPreset::Helix, "ab\ncd\n");
    feed(&mut ws, "C");
    feed(&mut ws, "y");
    let copied = ws.take_clipboard_copy().unwrap();
    assert_eq!(copied, "a\nc");
    answer(&mut ws, "p", Some(&copied));
    assert_eq!(text(&ws), "aab\nccd\n");
}

#[test]
fn text_from_another_app_replaces_the_register() {
    let mut ws = linked(KeymapPreset::Helix, "ab\n");
    feed(&mut ws, "y");
    ws.take_clipboard_copy();
    answer(&mut ws, "p", Some("Grüße 🦀"));
    assert_eq!(text(&ws), "aGrüße 🦀b\n");
    assert_eq!(
        ws.take_clipboard_copy(),
        None,
        "it came from there, so it does not go back"
    );
    // No text in the clipboard, for example a picture: what was yanked last.
    answer(&mut ws, "p", None);
    assert_eq!(text(&ws).matches("Grüße 🦀").count(), 2);
}

#[test]
fn pasted_lines_take_the_documents_line_breaks() {
    let mut ws = linked(KeymapPreset::Helix, "ab\r\ncd\r\n");
    answer(&mut ws, "p", Some("x\ny"));
    assert_eq!(text(&ws), "ax\r\nyb\r\ncd\r\n");
}

#[test]
fn repeated_emacs_kills_reach_the_clipboard_together() {
    let mut ws = linked(KeymapPreset::Emacs, "one\ntwo\n");
    let kill = zeile_core::KeyInput::parse("C-k").unwrap();
    ws.handle_key(kill);
    assert_eq!(ws.take_clipboard_copy().as_deref(), Some("one"));
    ws.handle_key(kill);
    assert_eq!(ws.take_clipboard_copy().as_deref(), Some("one\n"));
    answer(&mut ws, "C-y", Some("one\n"));
    assert_eq!(text(&ws), "one\ntwo\n");
}

#[test]
fn the_desktop_shortcut_pastes_at_the_caret_in_every_home() {
    for preset in [
        KeymapPreset::Helix,
        KeymapPreset::Neovim,
        KeymapPreset::Doom,
        KeymapPreset::Emacs,
        KeymapPreset::VsCode,
        KeymapPreset::Zed,
    ] {
        let mut ws = linked(preset, "ab\ncd\n");
        ws.execute_command(CommandId::MoveRight);
        ws.execute_command(CommandId::InsertBefore);
        assert_eq!(ws.mode(), Mode::Insert, "{preset:?}");
        // Whole lines too: while typing, a paste goes where the caret is.
        ws.paste_clipboard_at_caret(Some("x\n"));
        assert_eq!(text(&ws), "ax\nb\ncd\n", "{preset:?}");
        assert_eq!(ws.mode(), Mode::Insert, "{preset:?}");
        feed(&mut ws, "!");
        assert_eq!(text(&ws), "ax\n!b\ncd\n", "{preset:?}");
        ws.execute_command(CommandId::Undo);
        ws.execute_command(CommandId::Undo);
        assert_eq!(text(&ws), "ab\ncd\n", "{preset:?}");
    }
}

#[test]
fn the_desktop_shortcut_replaces_a_selection_and_keeps_the_register_for_it() {
    let mut ws = linked(KeymapPreset::Neovim, "one two\n");
    feed(&mut ws, "v");
    feed(&mut ws, "e");
    ws.paste_clipboard_at_caret(Some("1"));
    assert_eq!(text(&ws), "1 two\n");
    assert_eq!(ws.mode(), Mode::Normal);
    assert_eq!(ws.yank_register(), ["1"]);
}
