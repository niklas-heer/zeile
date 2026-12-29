//! Keymap homes, command metadata, reverse shortcut lookup, and the key trace.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{feed, sel, text};
use zeile_core::{
    BufferKind, CommandId, CommandOutcome, DocumentText, KeyAction, KeyInput, KeyTrace,
    KeyTraceEntry, KeyTrie, Keymap, KeymapPreset, KeymapResult, Mode, RegisterKind, TextDocument,
    Workspace,
};

fn host_command(o: &CommandOutcome) -> Option<&CommandId> {
    match o {
        CommandOutcome::Host(r) => Some(&r.command),
        _ => None,
    }
}

fn last_host(outcomes: &[CommandOutcome]) -> Option<CommandId> {
    outcomes.last().and_then(host_command).cloned()
}

fn bound(km: &Keymap, mode: Mode, keys: &str) -> Option<CommandId> {
    let keys = KeyInput::parse_sequence(keys).expect("valid keys");
    match km.lookup(mode, &keys)? {
        KeyTrie::Leaf(KeyAction::Command(c)) => Some(c.clone()),
        _ => None,
    }
}

fn assert_table(km: &Keymap, mode: Mode, table: &[(&str, CommandId)]) {
    for (keys, cmd) in table {
        assert_eq!(
            bound(km, mode, keys).as_ref(),
            Some(cmd),
            "{} {mode:?}: {keys}",
            km.preset().id()
        );
    }
}

fn panel(name: &str) -> CommandId {
    CommandId::OpenPluginPanel(name.into())
}

fn buffer(name: &str) -> CommandId {
    CommandId::OpenPluginBuffer(name.into())
}

fn with_preset(text: &str, preset: KeymapPreset) -> Workspace {
    let mut ws = Workspace::with_text(text);
    ws.set_keymap(Keymap::for_preset(preset));
    ws
}

#[test]
fn preset_metadata() {
    assert_eq!(KeymapPreset::parse("HELIX"), Some(KeymapPreset::Helix));
    for name in ["neovim", "nvim", "Vim"] {
        assert_eq!(KeymapPreset::parse(name), Some(KeymapPreset::Neovim));
    }
    assert_eq!(KeymapPreset::parse("emacs"), Some(KeymapPreset::Emacs));
    for name in ["doom", "Doom-Emacs"] {
        assert_eq!(KeymapPreset::parse(name), Some(KeymapPreset::Doom));
    }
    for name in ["vscode", " VS-Code ", "vs_code", "code"] {
        assert_eq!(KeymapPreset::parse(name), Some(KeymapPreset::VsCode));
    }
    assert_eq!(KeymapPreset::parse("Zed"), Some(KeymapPreset::Zed));
    assert_eq!(KeymapPreset::parse("kakoune"), None);
    assert_eq!(KeymapPreset::all().len(), 6);
    for p in KeymapPreset::all() {
        assert_eq!(KeymapPreset::parse(p.id()), Some(*p));
        assert_eq!(Keymap::for_preset(*p).preset(), *p);
        assert!(!p.description().is_empty());
        assert_eq!(p.command().keymap_preset(), Some(*p));
        assert_eq!(p.default_mode() == Mode::Insert, p.is_modeless());
    }
    assert_eq!(KeymapPreset::Doom.label(), "Doom Emacs");
    assert_eq!(KeymapPreset::Neovim.badge(), "NVIM");
    assert_eq!(KeymapPreset::Emacs.default_mode(), Mode::Insert);
    assert_eq!(KeymapPreset::Doom.default_mode(), Mode::Normal);
    assert_eq!(KeymapPreset::VsCode.label(), "VS Code");
    assert_eq!(KeymapPreset::Zed.label(), "Zed");
    assert_eq!(Keymap::default().preset(), KeymapPreset::Helix);
}

#[test]
fn new_commands_have_names_aliases_and_metadata() {
    let categories: BTreeSet<&str> = [
        "Navigation",
        "Editing",
        "Search",
        "View",
        "Window",
        "LSP",
        "Theme",
        "Keymap",
        "Plugin",
        "Debug",
        "File",
    ]
    .into();
    for c in CommandId::all() {
        assert_eq!(CommandId::from_name(&c.name()).as_ref(), Some(c));
        assert!(categories.contains(c.category()), "{c:?}");
        assert!(!c.description().is_empty(), "{c:?}");
    }
    for (alias, cmd) in [
        ("theme_picker", CommandId::OpenThemePicker),
        ("keymap_picker", CommandId::OpenKeymapPicker),
        ("inspector", CommandId::OpenInspector),
        ("debug_inspector", CommandId::OpenInspector),
        ("reload_config", CommandId::ReloadConfig),
        ("delete_line", CommandId::DeleteLine),
        ("yank_line", CommandId::YankLine),
        ("kill_to_line_end", CommandId::KillToLineEnd),
        ("next_buffer", CommandId::CycleNextBuffer),
        ("prev_buffer", CommandId::CyclePrevBuffer),
        ("keymap_helix", CommandId::SetKeymapHelix),
        ("keymap_neovim", CommandId::SetKeymapNeovim),
        ("keymap_emacs", CommandId::SetKeymapEmacs),
        ("keymap_doom", CommandId::SetKeymapDoom),
        ("keymap_vscode", CommandId::SetKeymapVsCode),
        ("keymap_zed", CommandId::SetKeymapZed),
    ] {
        assert_eq!(CommandId::from_name(alias), Some(cmd), "{alias}");
    }
    let p = panel("outline");
    assert_eq!(p.name(), "open_plugin_panel:outline");
    assert_eq!(CommandId::from_name(&p.name()), Some(p.clone()));
    assert!(p.is_host_command());
    assert_eq!(p.category(), "Plugin");

    let palette = CommandId::all_palette_commands();
    assert!(!palette.contains(&CommandId::OpenCommandPalette));
    assert!(palette.contains(&CommandId::OpenThemePicker));
    assert!(palette.contains(&CommandId::SetKeymapDoom));
    assert!(palette.contains(&CommandId::SetKeymapVsCode));
    assert!(palette.contains(&CommandId::SetKeymapZed));
    assert!(palette.contains(&CommandId::NormalMode));
    let unique: BTreeSet<String> = palette.iter().map(CommandId::name).collect();
    assert_eq!(unique.len(), palette.len(), "no duplicate palette rows");
    assert_eq!(CommandId::OpenInspector.category(), "Debug");
    assert_eq!(CommandId::OpenThemePicker.category(), "Theme");
    assert_eq!(CommandId::SetKeymapEmacs.category(), "Keymap");
}

#[test]
fn ctrl_shift_letters_are_distinct_chords() {
    let csp = KeyInput::parse("C-S-p").expect("valid");
    assert_ne!(csp, KeyInput::parse("C-p").expect("valid"));
    assert_eq!(csp, KeyInput::ctrl('P'));
    assert_eq!(csp.to_string(), "C-S-p");
    assert_eq!(KeyInput::alt('x').to_string(), "A-x");
    assert_eq!(KeyInput::alt('x').to_emacs_string(), "M-x");
    assert_eq!(KeyInput::char('A').to_string(), "A");
}

#[test]
fn every_builtin_binding_resolves_through_feed() {
    for preset in KeymapPreset::all() {
        let km = Keymap::for_preset(*preset);
        for mode in [Mode::Normal, Mode::Insert, Mode::Select] {
            for (keys, action) in km.bindings(mode) {
                let mut k = km.clone();
                let mut last = KeymapResult::Pending;
                for key in &keys {
                    last = k.feed(mode, *key);
                }
                match action {
                    KeyAction::Command(c) => assert_eq!(
                        last,
                        KeymapResult::Matched(c),
                        "{} {mode:?} {}",
                        preset.id(),
                        km.format_keys(&keys)
                    ),
                    KeyAction::AwaitChar { .. } => assert_eq!(last, KeymapResult::Pending),
                }
            }
        }
    }
}

#[test]
fn helix_home_keeps_its_bindings_and_gains_menus() {
    use CommandId as C;
    let km = Keymap::helix();
    let table = [
        ("x", C::ExtendLine),
        ("d", C::DeleteSelection),
        ("space f", C::OpenFilePicker),
        ("space p", C::OpenCommandPalette),
        ("space g", buffer("git.status")),
        ("space o", buffer("outline")),
        ("C-w v", C::SplitVertical),
        ("space t t", C::OpenThemePicker),
        ("space t k", C::OpenKeymapPicker),
        ("space t m", C::ToggleMarkdownProjection),
        ("space h d", C::OpenInspector),
        ("space h r", C::ReloadConfig),
        ("C-S-p", C::OpenCommandPalette),
    ];
    assert_table(&km, Mode::Normal, &table);
    assert_table(&km, Mode::Select, &table);
    assert_table(
        &km,
        Mode::Insert,
        &[
            ("C-S-p", C::OpenCommandPalette),
            ("C-x", C::TriggerCompletion),
        ],
    );
    assert_eq!(km, Keymap::helix_default());
}

#[test]
fn neovim_home_bindings() {
    use CommandId as C;
    let km = Keymap::neovim();
    assert_table(
        &km,
        Mode::Normal,
        &[
            ("h", C::MoveLeft),
            ("j", C::MoveDown),
            ("w", C::WordForward),
            ("0", C::LineStart),
            ("$", C::LineEnd),
            ("^", C::FirstNonBlank),
            ("g g", C::DocStart),
            ("G", C::DocEnd),
            ("o", C::OpenBelow),
            ("O", C::OpenAbove),
            ("x", C::DeleteSelection),
            ("d d", C::DeleteLine),
            ("y y", C::YankLine),
            ("p", C::PasteAfter),
            ("P", C::PasteBefore),
            ("u", C::Undo),
            ("C-r", C::Redo),
            ("v", C::SelectMode),
            (":", C::CommandMode),
            ("/", C::SearchPrompt),
            ("C-p", C::OpenFilePicker),
            ("space f f", C::OpenFilePicker),
            ("space f g", C::OpenGlobalSearch),
            ("space b b", C::OpenBufferPicker),
            ("space p", C::OpenCommandPalette),
            ("C-S-p", C::OpenCommandPalette),
            ("space g g", buffer("git_status")),
            ("space o", panel("outline")),
            ("space d", panel("diagnostics")),
            ("space e", C::ToggleFileTree),
            ("space E", C::ToggleSidebar),
            ("K", C::Hover),
            ("g d", C::GotoDefinition),
            ("space r n", C::RenameSymbol),
            ("space c f", C::FormatBuffer),
            ("C-w v", C::SplitVertical),
            ("C-w s", C::SplitHorizontal),
            ("C-w h", C::FocusLeft),
            ("C-w l", C::FocusRight),
            ("C-w q", C::ClosePane),
            ("space t t", C::OpenThemePicker),
            ("space t k", C::OpenKeymapPicker),
            ("space t m", C::ToggleMarkdownProjection),
            ("space h d", C::OpenInspector),
            ("space h r", C::ReloadConfig),
        ],
    );
    let mut k = km.clone();
    let space = KeyInput::char(' ');
    assert_eq!(k.feed(Mode::Normal, space), KeymapResult::Pending);
    assert_eq!(k.pending_label().as_deref(), Some("Leader"));
    k.feed(Mode::Normal, KeyInput::char('f'));
    assert_eq!(k.pending_label().as_deref(), Some("Find"));
    k.reset_pending();
    k.feed(Mode::Normal, KeyInput::ctrl('w'));
    assert_eq!(k.pending_label().as_deref(), Some("Window"));
}

#[test]
fn doom_home_bindings() {
    use CommandId as C;
    let km = Keymap::doom();
    assert_table(
        &km,
        Mode::Normal,
        &[
            ("d d", C::DeleteLine),
            ("y y", C::YankLine),
            ("g g", C::DocStart),
            ("G", C::DocEnd),
            ("K", C::Hover),
            ("g d", C::GotoDefinition),
            ("space :", C::OpenCommandPalette),
            ("A-x", C::OpenCommandPalette),
            ("C-S-p", C::OpenCommandPalette),
            ("space .", C::OpenFilePicker),
            ("space f f", C::OpenFilePicker),
            ("space f s", C::Save),
            ("space b b", C::OpenBufferPicker),
            ("space b k", C::CloseBuffer),
            ("space b n", C::CycleNextBuffer),
            ("space b p", C::CyclePrevBuffer),
            ("space g g", buffer("git_status")),
            ("space s p", C::OpenGlobalSearch),
            ("space o o", panel("outline")),
            ("space o d", panel("diagnostics")),
            ("space o p", C::ToggleFileTree),
            ("space o s", C::ToggleSidebar),
            ("space c r", C::RenameSymbol),
            ("space c f", C::FormatBuffer),
            ("space c d", C::GotoDefinition),
            ("space c k", C::Hover),
            ("space w v", C::SplitVertical),
            ("space w s", C::SplitHorizontal),
            ("space w h", C::FocusLeft),
            ("space w j", C::FocusDown),
            ("space w k", C::FocusUp),
            ("space w l", C::FocusRight),
            ("space w q", C::ClosePane),
            ("space t t", C::OpenThemePicker),
            ("space t k", C::OpenKeymapPicker),
            ("space t m", C::ToggleMarkdownProjection),
            ("space h d", C::OpenInspector),
            ("space h r", C::ReloadConfig),
        ],
    );
    let mut k = km.clone();
    for (key, label) in [
        ("f", "file"),
        ("b", "buffer"),
        ("g", "git"),
        ("s", "search"),
        ("o", "open"),
        ("c", "code"),
        ("w", "window"),
        ("t", "toggle"),
        ("h", "help"),
    ] {
        k.reset_pending();
        k.feed(Mode::Normal, KeyInput::char(' '));
        k.feed(Mode::Normal, KeyInput::parse(key).expect("valid"));
        assert_eq!(k.pending_label().as_deref(), Some(label), "space {key}");
    }
}

#[test]
fn emacs_home_bindings() {
    use CommandId as C;
    let km = Keymap::emacs();
    let chords = [
        ("C-f", C::MoveRight),
        ("C-b", C::MoveLeft),
        ("C-n", C::MoveDown),
        ("C-p", C::MoveUp),
        ("C-a", C::LineStart),
        ("C-e", C::LineEnd),
        ("A-f", C::WordForward),
        ("A-b", C::WordBackward),
        ("A-<", C::DocStart),
        ("A->", C::DocEnd),
        ("C-k", C::KillToLineEnd),
        ("C-y", C::PasteBefore),
        ("C-/", C::Undo),
        ("C-g", C::NormalMode),
        ("C-s", C::OpenGlobalSearch),
        ("A-x", C::OpenCommandPalette),
        ("C-S-p", C::OpenCommandPalette),
        ("C-x C-f", C::OpenFilePicker),
        ("C-x C-s", C::Save),
        ("C-x b", C::OpenBufferPicker),
        ("C-x k", C::CloseBuffer),
        ("C-x 2", C::SplitHorizontal),
        ("C-x 3", C::SplitVertical),
        ("C-x 0", C::ClosePane),
        ("C-x o", C::FocusNextPane),
        ("C-x g", buffer("git_status")),
        ("C-x C-c", C::Quit),
        ("C-h d", C::OpenInspector),
        ("C-h t", C::OpenThemePicker),
        ("C-h k", C::OpenKeymapPicker),
        ("C-h r", C::ReloadConfig),
        ("C-h o", panel("outline")),
        ("C-h e", panel("diagnostics")),
    ];
    assert_table(&km, Mode::Insert, &chords);
    assert_table(&km, Mode::Normal, &chords);
    assert_table(&km, Mode::Insert, &[("C-d", C::DeleteForward)]);
    assert_eq!(bound(&km, Mode::Insert, "a"), None, "letters type");

    let mut k = km.clone();
    k.feed(Mode::Insert, KeyInput::ctrl('x'));
    assert_eq!(k.pending_label().as_deref(), Some("File / Window"));
    let hints = k.pending_hints();
    assert!(
        hints
            .iter()
            .any(|(key, d)| key == "C-f" && d == "File picker")
    );
}

#[test]
fn emacs_types_in_insert_and_honors_chords() {
    let mut ws = with_preset("one two\nthree\n", KeymapPreset::Emacs);
    assert_eq!(ws.mode(), Mode::Insert);
    feed(&mut ws, "ab");
    assert_eq!(text(&ws), "abone two\nthree\n");

    feed(&mut ws, "<C-e>");
    assert_eq!(sel(&ws), vec![(9, 9)]);
    feed(&mut ws, "<C-a><A-f>");
    assert_eq!(sel(&ws), vec![(5, 5)], "M-f lands after the word");
    feed(&mut ws, "<C-k>");
    assert_eq!(text(&ws), "abone\nthree\n");
    assert_eq!(ws.yank_register(), [" two"]);
    feed(&mut ws, "<C-k>");
    assert_eq!(text(&ws), "abonethree\n", "C-k at line end joins lines");
    assert_eq!(ws.yank_register(), [" two\n"], "consecutive kills append");
    feed(&mut ws, "<C-a><C-y>");
    assert_eq!(
        text(&ws),
        " two\nabonethree\n",
        "C-y yanks charwise at point"
    );
    assert_eq!(sel(&ws), vec![(5, 5)], "point lands after the yanked text");

    let out = feed(&mut ws, "<C-x><C-f>");
    assert_eq!(out[0], CommandOutcome::Pending);
    assert_eq!(last_host(&out), Some(CommandId::OpenFilePicker));
    let out = feed(&mut ws, "<C-x>b");
    assert_eq!(last_host(&out), Some(CommandId::OpenBufferPicker));
    let out = feed(&mut ws, "<A-x>");
    assert_eq!(last_host(&out), Some(CommandId::OpenCommandPalette));

    let before = text(&ws);
    let out = feed(&mut ws, "<C-x>z");
    assert_eq!(out[1], CommandOutcome::Unhandled, "unknown chord cancels");
    assert_eq!(text(&ws), before, "the cancelled key is not typed");

    feed(&mut ws, "<C-g>");
    assert_eq!(
        ws.mode(),
        Mode::Insert,
        "C-g cancels without leaving Insert"
    );
    feed(&mut ws, "<C-space><C-f><C-f>");
    assert_eq!(ws.mode(), Mode::Select);
    feed(&mut ws, "<C-g>");
    assert_eq!(ws.mode(), Mode::Insert);
    assert!(ws.selections().ranges().iter().all(|r| r.is_empty()));
}

#[test]
fn neovim_verbs_delete_yank_and_move() {
    let mut ws = with_preset("alpha beta\ngamma\ndelta\n", KeymapPreset::Neovim);
    assert_eq!(ws.mode(), Mode::Normal);
    feed(&mut ws, "w");
    assert_eq!(sel(&ws), vec![(6, 7)], "w moves the cursor, no selection");
    feed(&mut ws, "e");
    assert_eq!(sel(&ws), vec![(9, 10)]);
    feed(&mut ws, "b");
    assert_eq!(sel(&ws), vec![(6, 7)]);
    feed(&mut ws, "x");
    assert_eq!(text(&ws), "alpha eta\ngamma\ndelta\n");
    feed(&mut ws, "u");

    feed(&mut ws, "yy");
    assert_eq!(ws.yank_register(), ["alpha beta\n"]);
    feed(&mut ws, "jp");
    assert_eq!(text(&ws), "alpha beta\ngamma\nalpha beta\ndelta\n");

    feed(&mut ws, "ggdd");
    assert_eq!(text(&ws), "gamma\nalpha beta\ndelta\n");
    assert_eq!(ws.yank_register(), ["alpha beta\n"]);
    assert_eq!(sel(&ws), vec![(0, 1)]);

    feed(&mut ws, "Gdd");
    assert_eq!(text(&ws), "gamma\nalpha beta\n");
    feed(&mut ws, "dd");
    assert_eq!(text(&ws), "gamma\n");

    feed(&mut ws, "$D");
    assert_eq!(text(&ws), "gamm\n");

    feed(&mut ws, "0vld");
    assert_eq!(text(&ws), "mm\n");
    assert_eq!(ws.mode(), Mode::Normal, "visual verbs return to Normal");
}

#[test]
fn delete_line_without_trailing_newline() {
    let mut ws = with_preset("one\ntwo", KeymapPreset::Neovim);
    feed(&mut ws, "jdd");
    assert_eq!(text(&ws), "one");
    assert_eq!(ws.yank_register(), ["two\n"]);
    feed(&mut ws, "dd");
    assert_eq!(text(&ws), "");
}

#[test]
fn doom_leader_cycles_buffers_and_routes_host_commands() {
    let mut ws = with_preset("text", KeymapPreset::Doom);
    let first = ws.active_buffer_id();
    let other = ws.add_buffer(BufferKind::Text(TextDocument::new(DocumentText::from(
        "other",
    ))));
    feed(&mut ws, " bn");
    assert_eq!(ws.active_buffer_id(), other);
    feed(&mut ws, " bp");
    assert_eq!(ws.active_buffer_id(), first);
    assert_eq!(
        last_host(&feed(&mut ws, " hd")),
        Some(CommandId::OpenInspector)
    );
    assert_eq!(
        last_host(&feed(&mut ws, " tt")),
        Some(CommandId::OpenThemePicker)
    );
    assert_eq!(last_host(&feed(&mut ws, " oo")), Some(panel("outline")));
    assert_eq!(
        last_host(&feed(&mut ws, "<A-x>")),
        Some(CommandId::OpenCommandPalette)
    );
}

#[test]
fn focus_next_pane_wraps() {
    let mut ws = Workspace::with_text("x");
    let first = ws.active_pane_id();
    ws.execute_command(CommandId::SplitVertical);
    let second = ws.active_pane_id();
    assert_ne!(first, second);
    ws.execute_command(CommandId::FocusNextPane);
    assert_eq!(ws.active_pane_id(), first);
    ws.execute_command(CommandId::FocusPrevPane);
    assert_eq!(ws.active_pane_id(), second);
}

#[test]
fn host_commands_route_to_the_host() {
    for cmd in [
        CommandId::OpenThemePicker,
        CommandId::OpenKeymapPicker,
        CommandId::OpenInspector,
        CommandId::ReloadConfig,
        CommandId::SetKeymapHelix,
        CommandId::SetKeymapNeovim,
        CommandId::SetKeymapEmacs,
        CommandId::SetKeymapDoom,
        panel("outline"),
    ] {
        let mut ws = Workspace::with_text("x");
        let out = ws.execute_command(cmd.clone());
        assert_eq!(host_command(&out), Some(&cmd));
        assert!(cmd.is_host_command());
    }
}

fn emacs(text: &str) -> Workspace {
    with_preset(text, KeymapPreset::Emacs)
}

#[test]
fn emacs_region_is_exclusive_and_may_be_empty() {
    let mut ws = emacs("abc");
    feed(&mut ws, "<C-space><C-w>");
    assert_eq!(text(&ws), "abc", "an empty region kills nothing");
    assert_eq!(ws.mode(), Mode::Insert);
    assert_eq!(sel(&ws), vec![(0, 0)]);

    let mut ws = emacs("abc");
    feed(&mut ws, "<C-space>");
    assert_eq!(ws.mode(), Mode::Select);
    assert_eq!(sel(&ws), vec![(0, 0)], "the mark starts as an empty region");
    feed(&mut ws, "<C-f>");
    assert_eq!(sel(&ws), vec![(0, 1)]);
    feed(&mut ws, "<C-w>");
    assert_eq!(text(&ws), "bc", "C-w kills only the region");
    assert_eq!(ws.yank_register(), ["a"]);
    assert_eq!(ws.mode(), Mode::Insert);
    assert_eq!(sel(&ws), vec![(0, 0)]);

    let mut ws = emacs("one\ntwo");
    feed(&mut ws, "<C-space><C-n><C-w>");
    assert_eq!(text(&ws), "two", "C-n extends the region to the next line");

    let mut ws = emacs("one two");
    feed(&mut ws, "<C-space><A-f><A-w>");
    assert_eq!(ws.yank_register(), ["one"]);
    assert_eq!(text(&ws), "one two");
    assert_eq!(sel(&ws), vec![(3, 3)], "M-w keeps point");
    feed(&mut ws, "<C-y>");
    assert_eq!(text(&ws), "oneone two", "region yanks paste charwise");
}

#[test]
fn emacs_c_g_keeps_point() {
    let mut ws = emacs("abc def");
    feed(&mut ws, "<C-f><C-f>");
    assert_eq!(sel(&ws), vec![(2, 2)]);
    feed(&mut ws, "<C-space><C-g>");
    assert_eq!(ws.mode(), Mode::Insert);
    assert_eq!(sel(&ws), vec![(2, 2)], "C-space C-g leaves point unchanged");

    feed(&mut ws, "<C-space><C-f><C-f><C-g>");
    assert_eq!(ws.mode(), Mode::Insert);
    assert_eq!(sel(&ws), vec![(4, 4)], "C-g drops the region at point");
    assert_eq!(text(&ws), "abc def");
}

#[test]
fn delete_and_backspace_remove_a_selection_without_copying_it() {
    for preset in [KeymapPreset::VsCode, KeymapPreset::Zed] {
        for key in ["<del>", "<backspace>"] {
            let mut ws = with_preset("abc", preset);
            feed(&mut ws, &format!("<C-a>{key}"));
            assert_eq!(text(&ws), "", "{preset} {key}");
            assert_eq!(ws.mode(), Mode::Insert);
            assert_eq!(ws.yank_register(), [] as [String; 0]);
        }
    }
}

#[test]
fn typing_replaces_an_active_emacs_region() {
    let mut ws = emacs("abc");
    feed(&mut ws, "<C-space><C-f><C-f>X");
    assert_eq!(text(&ws), "Xc");
    assert_eq!(ws.mode(), Mode::Insert);
    assert_eq!(sel(&ws), vec![(1, 1)]);
    feed(&mut ws, "y");
    assert_eq!(text(&ws), "Xyc", "typing continues in Insert");

    let mut ws = emacs("abc");
    feed(&mut ws, "<C-f><C-space>Z");
    assert_eq!(text(&ws), "aZbc", "an empty region just inserts");
    assert_eq!(ws.mode(), Mode::Insert);

    let mut ws = emacs("abc");
    feed(&mut ws, "<C-space><C-f><C-f><backspace>");
    assert_eq!(text(&ws), "c", "backspace deletes only the region");
    assert_eq!(ws.mode(), Mode::Insert);

    let mut ws = emacs("abc");
    feed(&mut ws, "<C-e><C-space><C-b><ret>");
    assert_eq!(text(&ws), "ab\n", "enter replaces the region");
    assert_eq!(ws.mode(), Mode::Insert);
    assert_eq!(
        ws.yank_register(),
        [] as [String; 0],
        "replacing does not kill"
    );
}

#[test]
fn emacs_kills_append_and_yank_charwise() {
    let mut ws = emacs("abc\ndef");
    feed(&mut ws, "<C-k><C-k>");
    assert_eq!(text(&ws), "def");
    assert_eq!(ws.yank_register(), ["abc\n"]);
    assert_eq!(ws.yank_register_kind(), RegisterKind::Charwise);
    feed(&mut ws, "<C-y>");
    assert_eq!(
        text(&ws),
        "abc\ndef",
        "C-k C-k C-y restores text and newline"
    );
    assert_eq!(sel(&ws), vec![(4, 4)]);

    let mut ws = emacs("abc\ndef");
    feed(&mut ws, "<C-e><C-k>");
    assert_eq!(text(&ws), "abcdef");
    assert_eq!(ws.yank_register(), ["\n"]);
    feed(&mut ws, "<C-y>");
    assert_eq!(text(&ws), "abc\ndef", "a killed newline yanks at point");

    let mut ws = emacs("ab\ncd\n");
    feed(&mut ws, "<C-k><C-f><C-k>");
    assert_eq!(text(&ws), "\n\n");
    assert_eq!(
        ws.yank_register(),
        ["cd"],
        "a motion between kills starts a new kill"
    );
}

#[test]
fn emacs_reaches_ide_actions_and_redo() {
    use CommandId as C;
    let km = Keymap::emacs();
    assert_table(
        &km,
        Mode::Insert,
        &[
            ("A-.", C::GotoDefinition),
            ("A-s", C::SearchPrompt),
            ("C-?", C::Redo),
            ("C-A-_", C::Redo),
            ("C-_", C::Undo),
            ("C-/", C::Undo),
        ],
    );
    assert_eq!(
        km.binding_for(Mode::Insert, C::GotoDefinition).as_deref(),
        Some("M-.")
    );

    let mut ws = emacs("one");
    feed(&mut ws, "x<C-/>");
    assert_eq!(text(&ws), "one");
    feed(&mut ws, "<C-?>");
    assert_eq!(text(&ws), "xone", "C-? redoes");
}

#[test]
fn meta_notation_overrides_parse_as_alt() {
    use CommandId as C;
    for preset in [KeymapPreset::Emacs, KeymapPreset::Doom] {
        let mut km = Keymap::for_preset(preset);
        let overrides: BTreeMap<String, String> = [
            ("insert:M-o".to_owned(), "open_file_picker".to_owned()),
            ("normal:M-o".to_owned(), "open_file_picker".to_owned()),
        ]
        .into();
        km.apply_overrides(&overrides).expect("valid overrides");
        let mode = preset.default_mode();
        assert_eq!(
            km.lookup(mode, &[KeyInput::alt('o')]),
            Some(&KeyTrie::Leaf(KeyAction::Command(C::OpenFilePicker))),
            "{preset}: M-o is Alt+o"
        );
        let shown = km.binding_for(mode, C::OpenFilePicker);
        assert!(
            shown
                .as_deref()
                .is_some_and(|b| b == "M-o" || b.contains(' ')),
            "{preset}: {shown:?}"
        );
    }
    assert_eq!(
        KeyInput::parse_for("M-x", KeymapPreset::Emacs),
        Ok(KeyInput::alt('x'))
    );
    let sup = KeyInput::parse("M-x").expect("valid key");
    assert!(
        sup.super_key && !sup.alt,
        "Helix notation keeps M- as Super"
    );
    assert_eq!(KeyInput::parse_for("M-x", KeymapPreset::Helix), Ok(sup));
    assert_eq!(KeyInput::parse_for("s-x", KeymapPreset::Doom), Ok(sup));
    assert_eq!(
        KeyInput::parse_sequence_for("C-x M-f", KeymapPreset::Emacs),
        Ok(vec![KeyInput::ctrl('x'), KeyInput::alt('f')])
    );
}

#[test]
fn vim_homes_collapse_selections_after_normal_commands() {
    for preset in [KeymapPreset::Neovim, KeymapPreset::Doom] {
        let mut ws = with_preset("hello world\nsecond\n", preset);
        feed(&mut ws, "yyp");
        assert_eq!(text(&ws), "hello world\nhello world\nsecond\n", "{preset}");
        assert_eq!(
            sel(&ws),
            vec![(12, 13)],
            "{preset}: cursor on the pasted line"
        );
        feed(&mut ws, "x");
        assert_eq!(
            text(&ws),
            "hello world\nello world\nsecond\n",
            "{preset}: x after yyp deletes one character"
        );

        let mut ws = with_preset("say hello there\n", preset);
        feed(&mut ws, "/hello<ret>");
        assert_eq!(ws.mode(), Mode::Normal, "{preset}");
        assert_eq!(
            sel(&ws),
            vec![(4, 5)],
            "{preset}: cursor at the match start"
        );
        feed(&mut ws, "x");
        assert_eq!(
            text(&ws),
            "say ello there\n",
            "{preset}: x after a search deletes one character"
        );
        feed(&mut ws, "n");
        assert_eq!(sel(&ws).len(), 1, "{preset}");

        let mut ws = with_preset("abc def\n", preset);
        feed(&mut ws, "w");
        assert_eq!(sel(&ws), vec![(4, 5)], "{preset}: w moves one cursor");
        feed(&mut ws, "vl<esc>");
        assert_eq!(ws.mode(), Mode::Normal);
        let (a, h) = sel(&ws)[0];
        assert_eq!(h - a, 1, "{preset}: leaving Visual leaves one cursor");
    }
}

#[test]
fn switching_from_helix_collapses_selections() {
    for preset in [KeymapPreset::Neovim, KeymapPreset::Doom] {
        let mut ws = Workspace::with_text("hello world\n");
        feed(&mut ws, "w");
        assert!(sel(&ws)[0].1 - sel(&ws)[0].0 > 1, "Helix w selects a word");
        ws.set_keymap(Keymap::for_preset(preset));
        assert_eq!(ws.mode(), Mode::Normal);
        let (a, h) = sel(&ws)[0];
        assert_eq!(h - a, 1, "{preset}: one cursor after the switch");
    }
}

#[test]
fn set_keymap_keeps_the_mode_when_the_preset_is_unchanged() {
    let mut ws = Workspace::with_text("abc");
    feed(&mut ws, "i");
    assert_eq!(ws.mode(), Mode::Insert);
    ws.set_keymap(Keymap::helix());
    assert_eq!(ws.mode(), Mode::Insert, "a config reload keeps Insert");
    feed(&mut ws, "x");
    assert_eq!(text(&ws), "xabc");

    let mut ws = with_preset("abc", KeymapPreset::Neovim);
    feed(&mut ws, "i");
    ws.set_keymap(Keymap::neovim());
    assert_eq!(ws.mode(), Mode::Insert);

    let mut ws = Workspace::with_text("abc");
    assert_eq!(ws.mode(), Mode::Normal);
    ws.set_keymap(Keymap::emacs());
    assert_eq!(ws.mode(), Mode::Insert, "Helix -> Emacs types");
    ws.set_keymap(Keymap::emacs());
    assert_eq!(ws.mode(), Mode::Insert);
    ws.set_keymap(Keymap::helix());
    assert_eq!(ws.mode(), Mode::Normal, "Emacs -> Helix rests in Normal");
}

#[test]
fn switching_homes_moves_to_the_resting_mode() {
    let mut ws = Workspace::with_text("abc");
    ws.set_keymap(Keymap::emacs());
    assert_eq!(ws.mode(), Mode::Insert);
    ws.set_keymap(Keymap::doom());
    assert_eq!(ws.mode(), Mode::Normal);
    assert_eq!(ws.keymap().preset(), KeymapPreset::Doom);
}

#[test]
fn vscode_and_zed_type_immediately_and_escape_clears_the_selection() {
    use CommandId as C;
    for preset in [KeymapPreset::VsCode, KeymapPreset::Zed] {
        let mut ws = Workspace::with_text("abc");
        let command = preset.command();
        let outcome = ws.execute_command(command.clone());
        assert!(command.is_host_command());
        assert_eq!(host_command(&outcome), Some(&command));
        ws.set_keymap(Keymap::for_preset(preset));
        assert_eq!(ws.mode(), Mode::Insert);

        feed(&mut ws, "é<esc>日");
        assert_eq!(text(&ws), "é日abc");
        assert_eq!(ws.mode(), Mode::Insert);

        feed(&mut ws, "<C-a>");
        assert_eq!(sel(&ws), [(0, "é日abc".len())]);
        feed(&mut ws, "<esc>!");
        assert_eq!(text(&ws), "é日abc!");
        assert_eq!(ws.mode(), Mode::Insert);

        ws.execute_command(C::NormalMode);
        assert_eq!(ws.mode(), Mode::Normal);
        assert_eq!(last_host(&feed(&mut ws, "<C-p>")), Some(C::OpenFilePicker));
        feed(&mut ws, "i");
        assert_eq!(ws.mode(), Mode::Insert);

        feed(&mut ws, "<ret>second<C-g>1<ret>");
        assert_eq!(ws.mode(), Mode::Insert);
        assert_eq!(sel(&ws), [(0, 0)]);
    }
}

#[test]
fn vscode_and_zed_copy_cut_and_paste_using_the_selection() {
    for preset in [KeymapPreset::VsCode, KeymapPreset::Zed] {
        let mut ws = with_preset("abc", preset);
        feed(&mut ws, "<C-a><C-c>");
        assert_eq!(sel(&ws), [(0, 3)]);
        feed(&mut ws, "<C-v>!");
        assert_eq!(text(&ws), "abc!");
        assert_eq!(ws.mode(), Mode::Insert);

        feed(&mut ws, "<C-a><C-x>");
        assert_eq!(text(&ws), "");
        feed(&mut ws, "<C-v>");
        assert_eq!(text(&ws), "abc!");
        feed(&mut ws, "<C-z>");
        assert_eq!(text(&ws), "");
        feed(&mut ws, "<C-S-z>");
        assert_eq!(text(&ws), "abc!");
    }
}

#[test]
fn vscode_and_zed_control_chords_work_in_insert_and_normal() {
    use CommandId as C;
    for mode in [Mode::Insert, Mode::Normal] {
        for km in [Keymap::vscode(), Keymap::zed()] {
            assert_table(
                &km,
                mode,
                &[
                    ("C-p", C::OpenFilePicker),
                    ("C-S-p", C::OpenCommandPalette),
                    ("C-b", C::ToggleSidebar),
                    ("C-S-f", C::OpenGlobalSearch),
                    ("C-f", C::SearchPrompt),
                    ("C-s", C::Save),
                    ("C-S-s", C::SaveAll),
                    ("C-z", C::Undo),
                    ("C-S-z", C::Redo),
                    ("C-w", C::CloseBuffer),
                    ("C-,", C::OpenSettings),
                    ("C-S-g", C::OpenGitWorkbench),
                    ("C-S-r", C::OpenReviews),
                    ("C-S-a", C::ToggleAgentMode),
                    ("C-S-o", panel("outline")),
                    ("C-g", C::CommandMode),
                    ("C-k C-t", C::OpenThemePicker),
                    ("C-k C-s", C::OpenKeymapPicker),
                    ("F12", C::GotoDefinition),
                    ("F2", C::RenameSymbol),
                    ("C-\\", C::SplitVertical),
                    ("esc", C::CollapseSelection),
                ],
            );
        }
        assert_table(&Keymap::vscode(), mode, &[("C-y", C::Redo)]);
        assert_table(
            &Keymap::zed(),
            mode,
            &[
                ("C-j", C::ToggleTerminal),
                ("C-A-a", C::ToggleAgentMode),
                ("C-k left", C::SplitVertical),
                ("C-k right", C::SplitVertical),
            ],
        );
    }
}

#[test]
fn binding_for_follows_the_home_and_overrides() {
    use CommandId as C;
    let helix = Keymap::helix();
    assert_eq!(
        helix
            .binding_for(Mode::Normal, C::OpenFilePicker)
            .as_deref(),
        Some("space f")
    );
    assert_eq!(
        helix
            .binding_for(Mode::Normal, C::OpenThemePicker)
            .as_deref(),
        Some("space t t")
    );
    assert_eq!(
        helix
            .binding_for(Mode::Normal, C::OpenCommandPalette)
            .as_deref(),
        Some("C-S-p")
    );
    assert_eq!(
        helix
            .binding_for_action(Mode::Normal, &KeyAction::AwaitChar { inclusive: true })
            .as_deref(),
        Some("f")
    );
    assert_eq!(helix.binding_for(Mode::Normal, C::SetKeymapDoom), None);

    let nvim = Keymap::neovim();
    assert_eq!(
        nvim.binding_for(Mode::Normal, C::OpenFilePicker).as_deref(),
        Some("C-p")
    );
    assert_eq!(
        nvim.binding_for(Mode::Normal, C::OpenGlobalSearch)
            .as_deref(),
        Some("space f g")
    );
    assert_eq!(
        nvim.binding_for(Mode::Normal, C::DeleteLine).as_deref(),
        Some("d d")
    );

    let emacs = Keymap::emacs();
    assert_eq!(
        emacs
            .binding_for(Mode::Insert, C::OpenFilePicker)
            .as_deref(),
        Some("C-x C-f")
    );
    assert_eq!(
        emacs
            .binding_for(Mode::Insert, C::OpenCommandPalette)
            .as_deref(),
        Some("M-x")
    );
    let doom = Keymap::doom();
    assert_eq!(
        doom.binding_for(Mode::Normal, C::OpenCommandPalette)
            .as_deref(),
        Some("M-x")
    );
    assert_eq!(
        doom.binding_for(Mode::Normal, C::Save).as_deref(),
        Some("space f s")
    );

    let mut custom = Keymap::helix();
    let overrides: BTreeMap<String, String> = [
        ("normal:C-o".to_owned(), "open_file_picker".to_owned()),
        ("normal:space f".to_owned(), "no_op".to_owned()),
    ]
    .into();
    custom.apply_overrides(&overrides).expect("valid overrides");
    assert_eq!(
        custom
            .binding_for(Mode::Normal, C::OpenFilePicker)
            .as_deref(),
        Some("C-o")
    );
}

#[test]
fn key_trace_records_keys_and_outcomes() {
    let mut ws = Workspace::with_text("hello");
    feed(&mut ws, " f");
    let entries: Vec<&KeyTraceEntry> = ws.key_trace().entries().collect();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].key, "space");
    assert_eq!(entries[0].mode, Mode::Normal);
    assert_eq!(entries[0].outcome, "pending space (Space)");
    assert_eq!(entries[1].key, "f");
    assert_eq!(entries[1].outcome, "open_file_picker -> host");

    feed(&mut ws, "iz<esc>Q");
    let latest: Vec<&str> = ws
        .key_trace()
        .entries()
        .rev()
        .take(4)
        .map(|e| e.outcome.as_str())
        .collect();
    assert_eq!(
        latest,
        ["unbound", "normal_mode", "insert_text:z", "insert_before"]
    );
    assert_eq!(ws.key_trace().latest().map(|e| e.mode), Some(Mode::Normal));

    let mut emacs = with_preset("", KeymapPreset::Emacs);
    feed(&mut emacs, "<A-x>");
    let e = emacs.key_trace().latest().expect("entry");
    assert_eq!(e.key, "M-x");
    assert_eq!(e.mode, Mode::Insert);
    assert_eq!(e.outcome, "open_command_palette -> host");

    ws.key_trace_mut().clear();
    assert!(ws.key_trace().is_empty());
}

#[test]
fn key_trace_is_a_capped_ring() {
    let mut trace = KeyTrace::new();
    assert_eq!(trace.capacity(), 24);
    for i in 0..30 {
        trace.push(KeyTraceEntry {
            key: i.to_string(),
            mode: Mode::Normal,
            outcome: String::new(),
        });
    }
    assert_eq!(trace.len(), 24);
    assert_eq!(trace.entries().next().map(|e| e.key.as_str()), Some("6"));
    assert_eq!(trace.latest().map(|e| e.key.as_str()), Some("29"));
    let mut small = KeyTrace::with_capacity(0);
    small.push(KeyTraceEntry {
        key: "a".into(),
        mode: Mode::Insert,
        outcome: String::new(),
    });
    assert_eq!(small.len(), 1);
}

#[test]
fn notes_and_org_commands_have_names_aliases_and_route_to_the_host() {
    use CommandId as C;
    let all = [
        (C::ToggleZenMode, "toggle_zen_mode", "View"),
        (C::ToggleMinimalMode, "toggle_minimal_mode", "View"),
        (C::FollowLink, "follow_link", "Navigation"),
        (C::ToggleFoldAtCursor, "toggle_fold", "View"),
        (C::CycleGlobalFolds, "cycle_global_folds", "View"),
        (C::OrgCycleTodo, "org_cycle_todo", "Editing"),
        (C::OrgToggleCheckbox, "org_toggle_checkbox", "Editing"),
        (C::OrgPromote, "org_promote", "Editing"),
        (C::OrgDemote, "org_demote", "Editing"),
        (C::OpenVaultGraph, "open_vault_graph", "View"),
        (C::OpenOrgAgenda, "open_org_agenda", "View"),
    ];
    let palette = CommandId::all_palette_commands();
    for (cmd, name, category) in all {
        assert_eq!(cmd.name(), name);
        assert_eq!(CommandId::from_name(name), Some(cmd.clone()));
        assert_eq!(cmd.category(), category, "{name}");
        assert!(!cmd.description().is_empty(), "{name}");
        assert!(cmd.is_host_command(), "{name}");
        assert!(palette.contains(&cmd), "{name} in palette");
        let mut ws = Workspace::with_text("x");
        let out = ws.execute_command(cmd.clone());
        assert_eq!(host_command(&out), Some(&cmd), "{name}");
    }
    for (alias, cmd) in [
        ("zen", C::ToggleZenMode),
        ("minimal", C::ToggleMinimalMode),
        ("org_todo", C::OrgCycleTodo),
        ("org_checkbox", C::OrgToggleCheckbox),
        ("graph", C::OpenVaultGraph),
        ("vault_graph", C::OpenVaultGraph),
        ("agenda", C::OpenOrgAgenda),
        ("org_agenda", C::OpenOrgAgenda),
    ] {
        assert_eq!(CommandId::from_name(alias), Some(cmd), "{alias}");
    }
}

#[test]
fn notes_bindings_exist_in_every_home() {
    use CommandId as C;
    let leader = [
        ("space z", C::ToggleZenMode),
        ("space Z", C::ToggleMinimalMode),
        ("space a", C::OpenOrgAgenda),
        ("space n a", C::OpenOrgAgenda),
        ("space n t", C::OrgCycleTodo),
        ("space n c", C::OrgToggleCheckbox),
        ("space n lt", C::OrgPromote),
        ("space n gt", C::OrgDemote),
        ("space n f", C::ToggleFoldAtCursor),
        ("space n g", C::OpenVaultGraph),
        ("space n b", panel("vault_graph")),
        ("space v g", C::OpenVaultGraph),
        ("space v b", panel("vault_graph")),
        ("g f", C::FollowLink),
        ("tab", C::ToggleFoldAtCursor),
        ("S-tab", C::CycleGlobalFolds),
        // Existing projection toggles are untouched.
        ("space t m", C::ToggleMarkdownProjection),
    ];
    for km in [Keymap::helix(), Keymap::neovim(), Keymap::doom()] {
        assert_table(&km, Mode::Normal, &leader);
    }
    assert_table(
        &Keymap::helix(),
        Mode::Normal,
        &[("space m", C::ToggleMarkdownProjection)],
    );
    let emacs = Keymap::emacs();
    for mode in [Mode::Insert, Mode::Normal] {
        assert_table(
            &emacs,
            mode,
            &[
                ("C-c z", C::ToggleZenMode),
                ("C-c Z", C::ToggleMinimalMode),
                ("C-c o", C::FollowLink),
                ("C-c t", C::OrgCycleTodo),
                ("C-c c", C::OrgToggleCheckbox),
                ("C-c lt", C::OrgPromote),
                ("C-c gt", C::OrgDemote),
                ("C-c a", C::OpenOrgAgenda),
                ("C-c g", C::OpenVaultGraph),
                ("C-c b", panel("vault_graph")),
                ("C-c f", C::ToggleFoldAtCursor),
                ("S-tab", C::CycleGlobalFolds),
            ],
        );
    }
    // Tab still indents in Insert mode.
    assert_eq!(
        bound(&Keymap::helix(), Mode::Insert, "tab"),
        Some(C::InsertText("    ".into()))
    );
}

#[test]
fn projection_toggle_cycles_org_between_rich_and_code() {
    use zeile_core::{LanguageId, ProjectionKind};
    let mut ws = Workspace::new();
    ws.open_scratch("plan.org", "* TODO Ship\n", LanguageId::Org);
    assert_eq!(ws.active_pane().projection, ProjectionKind::OrgRich);
    ws.execute_command(CommandId::ToggleMarkdownProjection);
    assert_eq!(ws.active_pane().projection, ProjectionKind::Code);
    ws.execute_command(CommandId::ToggleMarkdownProjection);
    assert_eq!(ws.active_pane().projection, ProjectionKind::OrgRich);

    ws.open_scratch("notes.md", "# Hi\n", LanguageId::Markdown);
    assert_eq!(ws.active_pane().projection, ProjectionKind::MarkdownRich);
    ws.execute_command(CommandId::ToggleMarkdownProjection);
    assert_eq!(ws.active_pane().projection, ProjectionKind::RawSource);
}

#[test]
fn workbench_commands_have_names_aliases_and_route_to_the_host() {
    use CommandId as C;
    let all = [
        (C::ToggleTerminal, "toggle_terminal", "View"),
        (C::OpenProjects, "open_projects", "Navigation"),
        (C::ToggleAgentMode, "toggle_agent_mode", "Plugin"),
        (C::ToggleAgentFollow, "toggle_agent_follow", "Plugin"),
        (C::OpenWrapped, "open_wrapped", "View"),
        (C::OpenPluginManager, "open_plugin_manager", "Plugin"),
    ];
    let palette = CommandId::all_palette_commands();
    for (cmd, name, category) in all {
        assert_eq!(cmd.name(), name);
        assert_eq!(CommandId::from_name(name), Some(cmd.clone()));
        assert_eq!(cmd.category(), category, "{name}");
        assert!(!cmd.description().is_empty(), "{name}");
        assert!(cmd.is_host_command(), "{name}");
        assert!(palette.contains(&cmd), "{name} in palette");
        let mut ws = Workspace::with_text("x");
        let out = ws.execute_command(cmd.clone());
        assert_eq!(host_command(&out), Some(&cmd), "{name}");
    }
    for (alias, cmd) in [
        ("terminal", C::ToggleTerminal),
        ("projects", C::OpenProjects),
        ("agent", C::ToggleAgentMode),
        ("agent_studio", C::ToggleAgentMode),
        ("agent_follow", C::ToggleAgentFollow),
        ("follow_agent", C::ToggleAgentFollow),
        ("wrapped", C::OpenWrapped),
        ("stats", C::OpenWrapped),
        ("plugins", C::OpenPluginManager),
        ("plugin_manager", C::OpenPluginManager),
    ] {
        assert_eq!(CommandId::from_name(alias), Some(cmd), "{alias}");
    }
}

#[test]
fn workbench_bindings_exist_in_every_home() {
    use CommandId as C;
    let leader = [
        ("C-`", C::ToggleTerminal),
        ("space T", C::ToggleTerminal),
        ("space P", C::OpenProjects),
        ("space A", C::ToggleAgentMode),
        ("space F", C::ToggleAgentFollow),
        ("space W", C::OpenWrapped),
        ("space h p", C::OpenPluginManager),
    ];
    for km in [Keymap::helix(), Keymap::neovim(), Keymap::doom()] {
        assert_table(&km, Mode::Normal, &leader);
        assert_table(&km, Mode::Insert, &[("C-`", C::ToggleTerminal)]);
    }
    // Doom keeps its projectile prefix.
    assert_table(
        &Keymap::doom(),
        Mode::Normal,
        &[("space p p", C::OpenProjects)],
    );
    // The existing leaf bindings next to the new ones are untouched.
    for km in [Keymap::helix(), Keymap::neovim()] {
        assert_table(&km, Mode::Normal, &[("space p", C::OpenCommandPalette)]);
    }
    for km in [Keymap::helix(), Keymap::neovim(), Keymap::doom()] {
        assert_table(
            &km,
            Mode::Normal,
            &[
                ("space a", C::OpenOrgAgenda),
                ("space h d", C::OpenInspector),
                ("space h r", C::ReloadConfig),
            ],
        );
    }

    let emacs = Keymap::emacs();
    for mode in [Mode::Insert, Mode::Normal] {
        assert_table(
            &emacs,
            mode,
            &[
                ("C-`", C::ToggleTerminal),
                ("C-c T", C::ToggleTerminal),
                ("C-x p", C::OpenProjects),
                ("C-c A", C::ToggleAgentMode),
                ("C-c F", C::ToggleAgentFollow),
                ("C-c W", C::OpenWrapped),
                ("C-h p", C::OpenPluginManager),
                // Lowercase neighbours keep their Org meaning.
                ("C-c a", C::OpenOrgAgenda),
                ("C-c f", C::ToggleFoldAtCursor),
                ("C-c t", C::OrgCycleTodo),
            ],
        );
    }
}

#[test]
fn ctrl_backtick_toggles_the_terminal_while_typing() {
    let toggle = KeyInput::parse("C-`").expect("valid");
    for preset in KeymapPreset::all() {
        let mut ws = with_preset("abc", *preset);
        if ws.mode() != Mode::Insert {
            ws.handle_key(KeyInput::char('i'));
        }
        assert_eq!(ws.mode(), Mode::Insert, "{}", preset.id());
        let out = ws.handle_key(toggle);
        assert_eq!(
            host_command(&out),
            Some(&CommandId::ToggleTerminal),
            "{}",
            preset.id()
        );
        assert_eq!(ws.mode(), Mode::Insert, "{}", preset.id());
        assert_eq!(text(&ws), "abc", "{}", preset.id());
    }
}

#[test]
fn open_reviews_keys_reach_the_host_in_every_home() {
    use CommandId as C;
    let reviews = Some(C::OpenReviews);
    for (preset, chords) in [
        (KeymapPreset::Helix, &[" R"][..]),
        (KeymapPreset::Neovim, &[" R", " gr"][..]),
        (KeymapPreset::Doom, &[" R", " gr"][..]),
        (KeymapPreset::Emacs, &["<C-x><A-r>", "<C-c>R"][..]),
        (KeymapPreset::VsCode, &["<C-S-r>"][..]),
        (KeymapPreset::Zed, &["<C-S-r>"][..]),
    ] {
        for chord in chords {
            let mut ws = with_preset("text", preset);
            assert_eq!(
                last_host(&feed(&mut ws, chord)),
                reviews,
                "{} {chord}",
                preset.id()
            );
            assert_eq!(text(&ws), "text", "{} {chord} leaves the text", preset.id());
        }
    }
    // Existing Git chords around the new ones are untouched.
    assert_table(
        &Keymap::helix(),
        Mode::Normal,
        &[
            ("space g", buffer("git.status")),
            ("space G", C::OpenGitWorkbench),
            ("space r", C::RenameSymbol),
        ],
    );
    for km in [Keymap::neovim(), Keymap::doom()] {
        assert_table(
            &km,
            Mode::Normal,
            &[
                ("space g g", buffer("git_status")),
                ("space g G", C::OpenGitWorkbench),
                ("space g r", C::OpenReviews),
                ("space R", C::OpenReviews),
            ],
        );
    }
    let emacs = Keymap::emacs();
    for mode in [Mode::Insert, Mode::Normal, Mode::Select] {
        assert_table(
            &emacs,
            mode,
            &[
                ("C-x g", buffer("git_status")),
                ("C-x A-g", C::OpenGitWorkbench),
                ("C-x A-r", C::OpenReviews),
                ("C-c R", C::OpenReviews),
                ("C-c G", C::OpenGitWorkbench),
            ],
        );
    }
    // The cheatsheet shows the chord in each home's own notation.
    let summary = Keymap::emacs().bindings_summary();
    assert!(
        summary
            .iter()
            .any(|e| e.chord == "C-x M-r" && e.command == C::OpenReviews)
    );
    let helix = Keymap::helix().bindings_summary();
    let entry = helix
        .iter()
        .find(|e| e.command == C::OpenReviews)
        .expect("helix lists open_reviews");
    assert_eq!(entry.chord, "space R");
    assert_eq!(entry.description, "Open pull / merge requests");
}
