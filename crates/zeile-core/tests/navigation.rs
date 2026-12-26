//! v0.5 navigation ergonomics: buffer history, split sizing and maximize,
//! keymap introspection, and mouse selection helpers.

mod common;

use std::collections::BTreeSet;

use common::{feed, sel};
use zeile_core::{
    BufferId, BufferKind, ByteOffset, CommandId, CommandOutcome, DocumentText, KeyAction, KeyInput,
    KeyTrie, Keymap, KeymapPreset, Mode, Rect, SPLIT_RATIO_MAX, SPLIT_RATIO_MIN, SplitAxis,
    SplitTree, TextDocument, Workspace, bracket_pair_at, matching_bracket,
};

fn add_text(ws: &mut Workspace, text: &str) -> BufferId {
    ws.add_buffer(BufferKind::Text(TextDocument::new(DocumentText::from(
        text,
    ))))
}

fn bound(km: &Keymap, mode: Mode, keys: &str) -> Option<CommandId> {
    let keys = KeyInput::parse_sequence(keys).expect("valid keys");
    match km.lookup(mode, &keys)? {
        KeyTrie::Leaf(KeyAction::Command(c)) => Some(c.clone()),
        _ => None,
    }
}

// ----- buffer history ----------------------------------------------------------

#[test]
fn mru_puts_the_previous_buffer_first_in_switcher_order() {
    let mut ws = Workspace::new();
    let scratch = ws.active_buffer_id();
    let a = add_text(&mut ws, "a");
    let b = add_text(&mut ws, "b");
    let c = add_text(&mut ws, "c");
    assert_eq!(
        ws.mru_buffers(),
        &[scratch],
        "added buffers are not history"
    );

    ws.show_buffer(a);
    ws.show_buffer(b);
    ws.show_buffer(c);
    assert_eq!(ws.mru_buffers(), &[c, b, a, scratch]);
    assert_eq!(ws.previous_buffer(), Some(b));
    assert_eq!(ws.recent_buffers(), vec![b, a, scratch, c]);

    // `space b` + Enter picks the first entry: toggles between two files.
    let first = ws.recent_buffers()[0];
    ws.show_buffer(first);
    assert_eq!(ws.active_buffer_id(), b);
    assert_eq!(ws.recent_buffers()[0], c);
    let first = ws.recent_buffers()[0];
    ws.show_buffer(first);
    assert_eq!(ws.active_buffer_id(), c);
    assert_eq!(ws.recent_buffers()[0], b);
}

#[test]
fn never_shown_buffers_follow_history_in_id_order() {
    let mut ws = Workspace::new();
    let scratch = ws.active_buffer_id();
    let a = add_text(&mut ws, "a");
    let b = add_text(&mut ws, "b");
    ws.show_buffer(b);
    assert_eq!(ws.recent_buffers(), vec![scratch, a, b]);
}

#[test]
fn closing_a_buffer_drops_it_and_falls_back_to_the_most_recent() {
    let mut ws = Workspace::new();
    let a = add_text(&mut ws, "a");
    let b = add_text(&mut ws, "b");
    let c = add_text(&mut ws, "c");
    ws.show_buffer(b);
    ws.show_buffer(a);
    ws.show_buffer(c);
    assert!(ws.close_buffer(c));
    assert_eq!(ws.active_buffer_id(), a, "the previous buffer takes over");
    assert!(!ws.mru_buffers().contains(&c));
    assert_eq!(ws.mru_buffers()[0], a);
    assert!(!ws.recent_buffers().contains(&c));
}

#[test]
fn closing_a_background_buffer_keeps_history_order() {
    let mut ws = Workspace::new();
    let a = add_text(&mut ws, "a");
    let b = add_text(&mut ws, "b");
    ws.show_buffer(a);
    ws.execute_command(CommandId::SplitVertical);
    ws.show_buffer(b);
    // The left pane still shows `a`; close `b` from the right pane's view
    // of history while focusing the left pane.
    let left = ws.layout().panes()[0];
    ws.focus_pane(left);
    assert_eq!(ws.mru_buffers()[0], a);
    assert!(ws.close_buffer(b));
    assert_eq!(ws.mru_buffers()[0], a);
    assert_eq!(ws.active_buffer_id(), a);
}

#[test]
fn focus_and_cycle_commands_update_history() {
    let mut ws = Workspace::new();
    let a = add_text(&mut ws, "a");
    let b = add_text(&mut ws, "b");
    ws.show_buffer(a);
    ws.execute_command(CommandId::SplitVertical);
    ws.show_buffer(b);
    assert_eq!(ws.mru_buffers()[0], b);
    ws.execute_command(CommandId::FocusLeft);
    assert_eq!(ws.active_buffer_id(), a);
    assert_eq!(
        ws.mru_buffers()[0],
        a,
        "focusing a pane makes its buffer recent"
    );
    ws.execute_command(CommandId::FocusNextPane);
    assert_eq!(ws.mru_buffers()[0], b);
}

// ----- splits -------------------------------------------------------------------

#[test]
fn split_ratios_clamp_and_equalize() {
    let mut ws = Workspace::with_text("x");
    assert_eq!(ws.active_split_ratio(), None);
    assert!(!ws.resize_split(0.1));
    assert_eq!(
        ws.execute_command(CommandId::GrowSplit),
        CommandOutcome::Handled
    );

    ws.execute_command(CommandId::SplitVertical);
    assert_eq!(ws.active_split_ratio(), Some(0.5));
    ws.execute_command(CommandId::GrowSplit);
    let r = ws.active_split_ratio().expect("split");
    assert!((r - 0.55).abs() < 1e-5, "{r}");
    for _ in 0..40 {
        ws.execute_command(CommandId::GrowSplit);
    }
    let r = ws.active_split_ratio().expect("split");
    assert!((r - SPLIT_RATIO_MAX).abs() < 1e-5, "{r}");
    for _ in 0..40 {
        ws.execute_command(CommandId::ShrinkSplit);
    }
    let r = ws.active_split_ratio().expect("split");
    assert!((r - SPLIT_RATIO_MIN).abs() < 1e-5, "{r}");
    assert!(!ws.resize_split(f32::NAN));

    ws.execute_command(CommandId::SplitVertical);
    ws.execute_command(CommandId::EqualizeSplits);
    let rects = ws.layout().layout(Rect::UNIT);
    assert_eq!(rects.len(), 3);
    for (_, r) in &rects {
        assert!((r.width - 1.0 / 3.0).abs() < 1e-4, "{r:?}");
    }
}

#[test]
fn equalize_treats_cross_axis_subtrees_as_one_slot() {
    let mut t = SplitTree::new(zeile_core::PaneId(1));
    let (a, b, c) = (
        zeile_core::PaneId(1),
        zeile_core::PaneId(2),
        zeile_core::PaneId(3),
    );
    assert!(t.split(a, b, SplitAxis::Vertical));
    assert!(t.split(b, c, SplitAxis::Horizontal));
    assert!(t.resize_nearest(a, 0.3));
    t.equalize();
    let rects = t.layout(Rect::UNIT);
    assert!((rects[0].1.width - 0.5).abs() < 1e-5);
    assert!((rects[1].1.height - 0.5).abs() < 1e-5);
}

#[test]
fn maximize_shows_one_pane_and_clears_on_focus_change() {
    let mut ws = Workspace::with_text("x");
    assert!(!ws.toggle_maximize_pane(), "a single pane cannot maximize");
    ws.execute_command(CommandId::ToggleMaximizePane);
    assert_eq!(ws.maximized_pane(), None);

    ws.execute_command(CommandId::SplitVertical);
    let active = ws.active_pane_id();
    ws.execute_command(CommandId::ToggleMaximizePane);
    assert_eq!(ws.maximized_pane(), Some(active));
    let area = Rect {
        x: 0.0,
        y: 0.0,
        width: 800.0,
        height: 600.0,
    };
    assert_eq!(ws.visible_layout(area), vec![(active, area)]);
    ws.execute_command(CommandId::ToggleMaximizePane);
    assert_eq!(ws.maximized_pane(), None);
    assert_eq!(ws.visible_layout(area).len(), 2);

    ws.execute_command(CommandId::ToggleMaximizePane);
    ws.execute_command(CommandId::FocusLeft);
    assert_eq!(ws.maximized_pane(), None, "focusing another pane restores");

    ws.execute_command(CommandId::ToggleMaximizePane);
    ws.execute_command(CommandId::ClosePane);
    assert_eq!(ws.maximized_pane(), None, "closing the pane restores");
}

// ----- commands and bindings --------------------------------------------------

#[test]
fn new_commands_have_names_categories_and_routes() {
    use CommandId as C;
    let host = [
        C::OpenStartPage,
        C::ChangeZeile,
        C::ToggleFileTree,
        C::ToggleWrappedCanvas,
        C::ExportWrappedPng,
        C::OpenCheatsheet,
    ];
    let core = [
        C::GrowSplit,
        C::ShrinkSplit,
        C::EqualizeSplits,
        C::ToggleMaximizePane,
    ];
    for c in host.iter().chain(&core) {
        assert_eq!(CommandId::from_name(&c.name()).as_ref(), Some(c));
        assert!(!c.description().is_empty());
        assert!(CommandId::all_palette_commands().contains(c), "{c:?}");
    }
    for c in &host {
        assert!(c.is_host_command());
        let mut ws = Workspace::with_text("x");
        assert!(matches!(
            ws.execute_command(c.clone()),
            CommandOutcome::Host(r) if r.command == *c
        ));
    }
    for c in &core {
        assert!(!c.is_host_command());
        assert_eq!(c.category(), "Window");
    }
    for (alias, cmd) in [
        ("cheatsheet", C::OpenCheatsheet),
        ("explorer", C::ToggleFileTree),
        ("zoom", C::ToggleMaximizePane),
        ("balance_windows", C::EqualizeSplits),
        ("start", C::OpenStartPage),
    ] {
        assert_eq!(CommandId::from_name(alias), Some(cmd), "{alias}");
    }
}

#[test]
fn new_bindings_exist_in_every_home() {
    use CommandId as C;
    let helix = Keymap::helix();
    for mode in [Mode::Normal, Mode::Select] {
        for (keys, cmd) in [
            ("space e", C::ToggleFileTree),
            ("space E", C::ToggleSidebar),
            ("space ?", C::OpenCheatsheet),
            ("space h s", C::OpenStartPage),
            ("space w =", C::EqualizeSplits),
            ("space w m", C::ToggleMaximizePane),
            ("C-w +", C::GrowSplit),
            ("C-w minus", C::ShrinkSplit),
        ] {
            assert_eq!(bound(&helix, mode, keys), Some(cmd), "helix {keys}");
        }
    }
    let neovim = Keymap::neovim();
    for (keys, cmd) in [
        ("space e", C::ToggleFileTree),
        ("space E", C::ToggleSidebar),
        ("space ?", C::OpenCheatsheet),
        ("C-w =", C::EqualizeSplits),
        ("C-w m", C::ToggleMaximizePane),
        ("C-w +", C::GrowSplit),
        ("C-w minus", C::ShrinkSplit),
    ] {
        assert_eq!(bound(&neovim, Mode::Normal, keys), Some(cmd), "nvim {keys}");
    }
    let doom = Keymap::doom();
    for (keys, cmd) in [
        ("space o p", C::ToggleFileTree),
        ("space o s", C::ToggleSidebar),
        ("space ?", C::OpenCheatsheet),
        ("space w =", C::EqualizeSplits),
        ("space w m m", C::ToggleMaximizePane),
        ("C-w =", C::EqualizeSplits),
    ] {
        assert_eq!(bound(&doom, Mode::Normal, keys), Some(cmd), "doom {keys}");
    }
    let emacs = Keymap::emacs();
    for mode in [Mode::Insert, Mode::Normal] {
        for (keys, cmd) in [
            ("C-x d", C::ToggleFileTree),
            ("C-h b", C::OpenCheatsheet),
            ("C-h ?", C::OpenCheatsheet),
            ("C-h s", C::OpenStartPage),
            ("C-x 1", C::ToggleMaximizePane),
            ("C-x +", C::EqualizeSplits),
            ("C-x ^", C::GrowSplit),
            ("C-x minus", C::ShrinkSplit),
        ] {
            assert_eq!(bound(&emacs, mode, keys), Some(cmd), "emacs {keys}");
        }
    }
}

#[test]
fn bindings_summary_lists_real_bindings_for_every_home() {
    for preset in KeymapPreset::all() {
        let km = Keymap::for_preset(*preset);
        let summary = km.bindings_summary();
        assert!(summary.len() > 30, "{}: {}", preset.id(), summary.len());
        let commands: BTreeSet<String> = summary.iter().map(|e| e.command.name()).collect();
        assert!(
            commands.contains("open_cheatsheet"),
            "{} lists the cheatsheet",
            preset.id()
        );
        for e in &summary {
            assert_eq!(e.chord, km.format_keys(&e.keys));
            assert!(!e.group.is_empty(), "{e:?}");
            assert!(!e.description.is_empty() || e.command.name().is_empty());
            // Every entry resolves to its command through the trie.
            let mode = preset.default_mode();
            match km.lookup(mode, &e.keys) {
                Some(KeyTrie::Leaf(KeyAction::Command(c))) => assert_eq!(c, &e.command),
                other => panic!("{}: {} -> {other:?}", preset.id(), e.chord),
            }
        }
    }
    let helix = Keymap::helix().bindings_summary();
    let window = helix
        .iter()
        .find(|e| e.chord == "space w v")
        .expect("space w v");
    assert_eq!(window.group, "Window");
    assert_eq!(window.command, CommandId::SplitVertical);
    let top = helix.iter().find(|e| e.chord == "x").expect("x");
    assert_eq!(top.group, "Navigation", "ungrouped keys use the category");

    let emacs = Keymap::emacs().bindings_summary();
    let find = emacs
        .iter()
        .find(|e| e.chord == "C-x C-f")
        .expect("C-x C-f");
    assert_eq!(find.group, "File / Window");
    assert!(emacs.iter().any(|e| e.chord == "M-x"), "Emacs notation");
}

#[test]
fn bindings_summary_reflects_overrides() {
    let mut km = Keymap::helix();
    km.bind(
        Mode::Normal,
        &KeyInput::parse_sequence("space q").expect("keys"),
        CommandId::Quit,
    );
    assert!(
        km.bindings_summary()
            .iter()
            .any(|e| e.chord == "space q" && e.command == CommandId::Quit)
    );
    assert!(km.bindings_summary_for(Mode::Insert).len() > 5);
}

// ----- brackets -----------------------------------------------------------------

#[test]
fn bracket_pairs_match_nested_adjacent_and_unmatched() {
    let t = DocumentText::from("f(a[1], {b}) (");
    assert_eq!(
        matching_bracket(&t, ByteOffset(1), usize::MAX),
        Some(ByteOffset(11))
    );
    assert_eq!(
        matching_bracket(&t, ByteOffset(11), usize::MAX),
        Some(ByteOffset(1))
    );
    assert_eq!(
        bracket_pair_at(&t, ByteOffset(3), 1000),
        Some((ByteOffset(3), ByteOffset(5)))
    );
    // Just after a closing bracket (a bar caret) still matches.
    assert_eq!(
        bracket_pair_at(&t, ByteOffset(12), 1000),
        Some((ByteOffset(1), ByteOffset(11)))
    );
    assert_eq!(bracket_pair_at(&t, ByteOffset(13), 1000), None, "unmatched");
    // Right after an opening bracket also counts as adjacent.
    assert_eq!(
        bracket_pair_at(&t, ByteOffset(2), 1000),
        Some((ByteOffset(1), ByteOffset(11)))
    );
    assert_eq!(bracket_pair_at(&t, ByteOffset(7), 1000), None);
    assert_eq!(matching_bracket(&t, ByteOffset(1), 4), None, "scan limit");
}

// ----- mouse selection ------------------------------------------------------------

#[test]
fn double_click_selects_the_word_and_enters_select_mode() {
    let mut ws = Workspace::with_text("let héllo_wörld = 1;\n\nfoo\n");
    assert!(ws.select_word_at(0, 6));
    assert_eq!(sel(&ws), vec![(4, 17)], "UTF-8 word incl. underscore");
    assert_eq!(ws.mode(), Mode::Select);
    // Punctuation and spaces select their own runs.
    assert!(ws.select_word_at(0, 18));
    assert_eq!(sel(&ws), vec![(18, 19)]);
    assert!(ws.select_word_at(0, 3));
    assert_eq!(sel(&ws), vec![(3, 4)]);
    // Past the end of a line takes the line's last run.
    assert!(ws.select_word_at(2, 99));
    assert_eq!(sel(&ws), vec![(24, 27)]);
    // An empty line selects its line break.
    assert!(ws.select_word_at(1, 0));
    assert_eq!(sel(&ws), vec![(23, 24)]);
    // A column inside a multi-byte char snaps back.
    assert!(ws.select_word_at(0, 6));
    assert_eq!(sel(&ws), vec![(4, 17)]);
}

#[test]
fn triple_click_selects_the_line_with_its_break() {
    let mut ws = Workspace::with_text("one\n\nthree");
    assert!(ws.select_line_at(0));
    assert_eq!(sel(&ws), vec![(0, 4)]);
    assert_eq!(ws.mode(), Mode::Select);
    assert!(ws.select_line_at(1));
    assert_eq!(sel(&ws), vec![(4, 5)], "empty line: just the break");
    assert!(ws.select_line_at(42));
    assert_eq!(sel(&ws), vec![(5, 10)], "past the end clamps to the last");
}

#[test]
fn drag_extends_from_the_anchor_in_both_directions() {
    let mut ws = Workspace::with_text("hello wörld\nsecond line\n");
    // Click on `w` (Normal mode block), then drag right onto `d`.
    ws.set_selections(zeile_core::SelectionSet::from_range(
        zeile_core::SelectionRange::new(ByteOffset(6), ByteOffset(7)),
    ));
    assert!(ws.extend_selection_to(0, 11));
    assert_eq!(
        sel(&ws),
        vec![(6, 12)],
        "includes the grapheme under the pointer"
    );
    assert_eq!(ws.mode(), Mode::Select);
    // Drag back above the anchor: the clicked grapheme stays selected.
    assert!(ws.extend_selection_to(0, 1));
    assert_eq!(sel(&ws), vec![(7, 1)]);
    // Onto the next line, across the line break.
    assert!(ws.extend_selection_to(1, 2));
    assert_eq!(sel(&ws), vec![(6, 16)]);
    // A following motion extends the same selection.
    feed(&mut ws, "l");
    assert_eq!(sel(&ws), vec![(6, 17)]);
}

#[test]
fn emacs_drag_sets_an_exact_region() {
    let mut ws = Workspace::with_text("abc def\n");
    ws.set_keymap(Keymap::emacs());
    assert_eq!(ws.mode(), Mode::Insert);
    ws.set_selections(zeile_core::SelectionSet::single(ByteOffset(2)));
    assert!(ws.extend_selection_to(0, 5));
    assert_eq!(sel(&ws), vec![(2, 5)]);
    assert_eq!(ws.mode(), Mode::Select);
    // Typing replaces the region, as in Emacs.
    feed(&mut ws, "X");
    assert_eq!(common::text(&ws), "abXef\n");
}

#[test]
fn mouse_selection_leaves_insert_mode_and_prompts_cleanly() {
    let mut ws = Workspace::with_text("alpha beta\n");
    feed(&mut ws, "i");
    assert_eq!(ws.mode(), Mode::Insert);
    feed(&mut ws, "x");
    assert!(ws.select_word_at(0, 7));
    assert_eq!(ws.mode(), Mode::Select);
    assert_eq!(sel(&ws), vec![(7, 11)]);
    // The insert was closed as one undo step.
    feed(&mut ws, "u");
    assert_eq!(common::text(&ws), "alpha beta\n");

    let mut ws = Workspace::with_text("alpha beta\n");
    feed(&mut ws, ":");
    assert_eq!(ws.mode(), Mode::CommandLine);
    assert!(ws.select_line_at(0));
    assert!(ws.command_line().is_none());
    assert_eq!(ws.mode(), Mode::Select);
}

#[test]
fn mouse_helpers_refuse_buffers_without_text() {
    let mut ws = Workspace::new();
    let panel = ws.open_panel(zeile_core::PanelBuffer::default());
    assert_eq!(ws.active_buffer_id(), panel);
    assert!(!ws.select_word_at(0, 0));
    assert!(!ws.select_line_at(0));
    assert!(!ws.extend_selection_to(0, 0));
    assert_eq!(ws.offset_at(0, 0), None);
}
