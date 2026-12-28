//! Yank and paste through the system clipboard, with Rune's in-memory one in its place.

use rune::clipboard::{MemoryClipboard, memory};
use rune::{Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::{Keymap, KeymapPreset, Mode, Workspace};
use zeile_ui_rune::{EditorHost as _, LaunchSpec, SimpleHost, UiState};

const NONE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};
const CTRL: Mods = Mods {
    ctrl: true,
    cmd: cfg!(not(target_os = "macos")),
    ..NONE
};
const SUPER: Mods = Mods {
    logo: true,
    cmd: cfg!(target_os = "macos"),
    ..NONE
};

fn runtime(preset: KeymapPreset, text: &str) -> Runtime<UiState> {
    let mut ws = Workspace::with_text(text);
    ws.set_keymap(Keymap::for_preset(preset));
    let mut rt = zeile_ui_rune::build_app(Box::new(SimpleHost::new(ws)), LaunchSpec::default())
        .headless_runtime((1000.0, 700.0), Env::new(true, 2.0));
    frames(&mut rt);
    rt
}

fn with_clipboard(preset: KeymapPreset, text: &str) -> (Runtime<UiState>, MemoryClipboard) {
    let mut rt = runtime(preset, text);
    let clipboard = memory();
    rt.use_clipboard(&clipboard);
    (rt, clipboard)
}

fn frames(rt: &mut Runtime<UiState>) {
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
}

fn key(rt: &mut Runtime<UiState>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
}

fn typed(rt: &mut Runtime<UiState>, keys: &str) {
    for c in keys.chars() {
        key(rt, Key::Text(c.to_string()), NONE);
        frames(rt);
    }
}

fn text(rt: &Runtime<UiState>) -> String {
    let ws = rt.state.host_as::<SimpleHost>().unwrap().workspace();
    ws.active_text().unwrap().to_string()
}

#[test]
fn yank_and_paste_use_the_system_clipboard() {
    let (mut rt, clipboard) = with_clipboard(KeymapPreset::Helix, "häuser 🦀\nzwei\n");
    typed(&mut rt, "xy");
    assert_eq!(clipboard.text().unwrap().as_str(), "häuser 🦀\n");
    // Zeile's own text: still a whole line.
    typed(&mut rt, "p");
    assert_eq!(text(&rt), "häuser 🦀\nhäuser 🦀\nzwei\n");
    clipboard.set_text("von außen");
    typed(&mut rt, "p");
    assert!(text(&rt).contains("von außen"), "{:?}", text(&rt));
}

#[test]
fn the_desktops_shortcuts_work_in_every_home() {
    for preset in [
        KeymapPreset::Helix,
        KeymapPreset::Neovim,
        KeymapPreset::Doom,
        KeymapPreset::Emacs,
        KeymapPreset::VsCode,
        KeymapPreset::Zed,
    ] {
        let (mut rt, clipboard) = with_clipboard(preset, "ab\n");
        clipboard.set_text("X🦀");
        key(&mut rt, Key::Command('v'), SUPER);
        frames(&mut rt);
        assert_eq!(text(&rt), "X🦀ab\n", "{preset:?}");
        // Linux desktops with one copy key for every app send these.
        key(
            &mut rt,
            Key::Insert,
            Mods {
                shift: true,
                ..NONE
            },
        );
        frames(&mut rt);
        assert_eq!(text(&rt).matches("X🦀").count(), 2, "{preset:?}");
    }
    let (mut rt, clipboard) = with_clipboard(KeymapPreset::Neovim, "one two\n");
    typed(&mut rt, "ve");
    key(&mut rt, Key::Command('c'), SUPER);
    frames(&mut rt);
    assert_eq!(clipboard.text().unwrap().as_str(), "one");
    typed(&mut rt, "ve");
    key(&mut rt, Key::Command('x'), SUPER);
    frames(&mut rt);
    assert_eq!(text(&rt), " two\n");
}

#[test]
fn control_v_pastes_unless_the_keymap_uses_it() {
    let (mut rt, clipboard) = with_clipboard(KeymapPreset::Helix, "ab\n");
    clipboard.set_text("X");
    typed(&mut rt, "i");
    key(&mut rt, Key::Command('v'), CTRL);
    frames(&mut rt);
    assert_eq!(text(&rt), "Xab\n");

    // Emacs scrolls with it.
    let (mut rt, clipboard) = with_clipboard(KeymapPreset::Emacs, "ab\n");
    clipboard.set_text("X");
    key(&mut rt, Key::Command('v'), CTRL);
    frames(&mut rt);
    assert_eq!(text(&rt), "ab\n");
}

#[test]
fn keys_wait_for_a_slow_clipboard() {
    let mut rt = runtime(KeymapPreset::Helix, "ab\n");
    typed(&mut rt, "p");
    typed(&mut rt, "i!");
    assert_eq!(text(&rt), "ab\n", "the paste comes first");
    let reads = rt.take_clipboard_read_requests();
    assert_eq!(reads.len(), 1);
    assert!(rt.complete_clipboard_read(reads[0].id, rune::ClipboardContent::new("XY")));
    frames(&mut rt);
    assert_eq!(text(&rt), "a!XYb\n");
    let ws = rt.state.host_as::<SimpleHost>().unwrap().workspace();
    assert_eq!(ws.mode(), Mode::Insert);
}

#[test]
fn an_answer_that_comes_after_the_next_paste_began_is_only_text() {
    let mut rt = runtime(KeymapPreset::Helix, "ab\n");
    typed(&mut rt, "p");
    // The first one takes so long that the keys stop waiting for it. Asking the host directly
    // is the same without the two seconds.
    let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
    host.handle_key(zeile_core::KeyInput::char('p'));
    frames(&mut rt);
    typed(&mut rt, "u");
    let reads = rt.take_clipboard_read_requests();
    assert_eq!(reads.len(), 2);
    let answer = |rt: &mut Runtime<UiState>, id, with: &str| {
        assert!(rt.complete_clipboard_read(id, rune::ClipboardContent::new(with)));
        frames(rt);
    };
    answer(&mut rt, reads[0].id, "1");
    assert_eq!(text(&rt), "a1b\n", "`u` waits for the second one");
    answer(&mut rt, reads[1].id, "2");
    assert_eq!(text(&rt), "a1b\n", "and takes that back");
    let host = rt.state.host_as::<SimpleHost>().unwrap();
    let answers: Vec<_> = host.pasted().iter().map(|r| (r.id, r.overtaken)).collect();
    assert_eq!(answers, [(1, true), (2, false)]);
}

#[test]
fn the_command_line_takes_a_paste() {
    let (mut rt, clipboard) = with_clipboard(KeymapPreset::Helix, "ab\n");
    clipboard.set_text("write\nnotes.md\n");
    typed(&mut rt, ":");
    key(
        &mut rt,
        Key::Command('v'),
        if cfg!(target_os = "macos") {
            SUPER
        } else {
            CTRL
        },
    );
    frames(&mut rt);
    let ws = rt.state.host_as::<SimpleHost>().unwrap().workspace();
    assert_eq!(ws.command_line().unwrap().input, "write notes.md");
    assert_eq!(text(&rt), "ab\n");
}
