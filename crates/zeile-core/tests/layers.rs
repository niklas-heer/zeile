//! Keys that plugins and live sessions put on top of the keymap home, and commands that the
//! host runs in steps.

use std::collections::BTreeMap;

use zeile_core::{
    BufferKind, ByteOffset, ChangeSet, CommandId, CommandOutcome, Edit, KeyAction, KeyInput,
    KeyLayer, KeyStep, KeyTrie, Keymap, KeymapPreset, Mode, Transaction, Workspace,
};

fn layer(km: &Keymap, keys: &[(&str, &str)]) -> Result<KeyLayer, String> {
    let keys: BTreeMap<String, String> = keys
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let command = |name: &str| CommandId::from_name(name).map(|c| (c, None));
    KeyLayer::parse("todos", &keys, km.preset(), command).map_err(|e| e.to_string())
}

/// What the layer displaced, or why it was refused.
fn put(km: &mut Keymap, keys: &[(&str, &str)]) -> Result<Vec<(String, String)>, String> {
    let layer = layer(km, keys)?;
    let lost = km.apply_layer(&layer).map_err(|e| e.to_string())?;
    Ok(lost.into_iter().map(|d| (d.lost, d.was)).collect())
}

fn bound(km: &Keymap, mode: Mode, keys: &str) -> Option<CommandId> {
    match km.lookup(mode, &KeyInput::parse_sequence(keys).unwrap())? {
        KeyTrie::Leaf(KeyAction::Command(c)) => Some(c.clone()),
        _ => None,
    }
}

#[test]
fn a_layer_binds_free_keys_and_says_what_it_displaced() {
    let mut km = Keymap::helix();
    assert_eq!(put(&mut km, &[("insert:C-j", "move_down")]), Ok(vec![]));
    assert_eq!(bound(&km, Mode::Insert, "C-j"), Some(CommandId::MoveDown));
    let lost = put(&mut km, &[("x", "move_left")]).unwrap();
    assert_eq!(lost, [("x".to_owned(), "extend_line".to_owned())]);
    let entries = km.bindings_summary();
    let x = entries.iter().find(|b| b.chord == "x").unwrap();
    assert_eq!(x.owner.as_deref(), Some("todos"));
    let w = entries.iter().find(|b| b.chord == "w").unwrap();
    assert_eq!(w.owner, None);
    // A chord that starts with a bound key takes that key away.
    let lost = put(&mut km, &[("w w", "move_left")]).unwrap();
    assert_eq!(lost, [("w".to_owned(), "word_forward".to_owned())]);
    // Binding a key to what it does already loses nothing.
    assert_eq!(put(&mut km, &[("b", "word_backward")]), Ok(vec![]));
    assert_eq!(put(&mut km, &[("j", "no_op")]).unwrap().len(), 1);
    assert_eq!(bound(&km, Mode::Normal, "j"), None);
}

#[test]
fn a_bad_key_drops_the_whole_layer() {
    for preset in KeymapPreset::all() {
        let before = Keymap::for_preset(*preset);
        for keys in [
            &[("C-j", "move_down"), ("z z", "no such command")][..],
            &[("C-j", "move_down"), ("C-nonsense", "move_down")],
            &[("C-j", "move_down"), ("normal:C-j", "move_up")],
            &[("f12", "move_down"), ("f12 x", "move_up")],
            &[("f12", "move_down"), ("insert:a", "move_down")],
            &[("f12", "move_down"), ("insert:j k", "normal_mode")],
            &[("f12", "move_down"), ("esc", "move_down")],
            &[("f12", "move_down"), ("insert:C-A-esc", "move_down")],
        ] {
            let mut km = before.clone();
            let error = put(&mut km, keys).unwrap_err();
            assert_eq!(km, before, "{preset}: {keys:?}: {error}");
        }
    }
}

#[test]
fn keys_that_run_sealed_commands_cannot_be_taken_in_any_home() {
    for preset in KeymapPreset::all() {
        let home = Keymap::for_preset(*preset);
        for mode in [Mode::Normal, Mode::Insert, Mode::Select] {
            for (keys, action) in home.bindings(mode) {
                let KeyAction::Command(command) = action else {
                    continue;
                };
                if !command.is_sealed() {
                    continue;
                }
                for take in [
                    // The key itself, a key that starts it, and a chord that starts with it.
                    keys.clone(),
                    keys[..1].to_vec(),
                    [keys.clone(), vec![KeyInput::ctrl('j')]].concat(),
                ] {
                    let mut km = home.clone();
                    let layer = KeyLayer {
                        owner: "todos".into(),
                        keys: vec![zeile_core::LayerKey {
                            mode,
                            keys: take.clone(),
                            command: Some(CommandId::MoveDown),
                            label: None,
                            asks: false,
                        }],
                    };
                    assert!(
                        km.apply_layer(&layer).is_err(),
                        "{preset} {mode:?} {take:?} hides {command:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_clipboard_shortcut_counts_as_what_its_key_does() {
    let paste = |lost: &str| Ok(vec![(lost.to_owned(), "paste".to_owned())]);
    let mut km = Keymap::helix();
    for keys in ["C-v", "C-v x", "insert:C-v", "insert:C-S-v"] {
        let shown = if keys.contains("S-") { "C-S-v" } else { "C-v" };
        let lost = put(&mut km.clone(), &[(keys, "close_buffer_force")]);
        assert_eq!(lost, paste(shown), "{keys}");
    }
    let lost = put(&mut km.clone(), &[("select:M-c", "undo"), ("M-x", "undo")]);
    assert_eq!(lost.unwrap().len(), 2);
    // To its own meaning, or to nothing: both leave it as it was.
    assert_eq!(put(&mut km.clone(), &[("M-c", "yank")]), Ok(vec![]));
    assert_eq!(put(&mut km.clone(), &[("C-v", "no_op")]), Ok(vec![]));
    // Two chords of one layer both say so, whichever comes first.
    let both = [("C-v a", "move_down"), ("C-v b", "move_up")];
    assert_eq!(put(&mut km, &both).unwrap().len(), 2);
    assert_eq!(put(&mut km, &[("C-v c", "move_up")]), Ok(vec![]));
    // A home with a binding of its own for the key says what that does.
    let lost = put(&mut Keymap::emacs(), &[("C-v", "move_down")]).unwrap();
    assert_eq!(lost[0].1, "page_down");
}

#[test]
fn what_replaces_a_marked_region_counts_too() {
    for preset in KeymapPreset::all() {
        let home = Keymap::for_preset(*preset);
        let marks = preset.default_mode() == Mode::Insert;
        for key in [
            "select:backspace",
            "select:S-backspace",
            "select:backspace x",
        ] {
            let taken = put(&mut home.clone(), &[(key, "move_down")]);
            assert_eq!(taken.is_err(), marks, "{preset} {key}: {taken:?}");
        }
        if marks {
            // The region goes first, so the plain command is no substitute.
            for command in ["move_down", "insert_newline"] {
                let lost = put(&mut home.clone(), &[("select:ret", command)]).unwrap();
                let was = "replace_region_with_newline";
                assert_eq!(lost, [("ret".to_owned(), was.to_owned())], "{preset}");
            }
        } else {
            // Enter runs the marked line of a plugin's buffer.
            let lost = put(&mut home.clone(), &[("select:ret", "move_down")]).unwrap();
            let was = "run_plugin_line";
            assert_eq!(lost, [("ret".to_owned(), was.to_owned())], "{preset}");
        }
    }
}

#[test]
fn a_chord_goes_on_across_a_new_keymap_or_ends() {
    let mut ws = Workspace::new();
    ws.handle_key(KeyInput::char(' '));
    assert!(ws.keymap().is_pending());
    let mut km = Keymap::helix();
    put(&mut km, &[("space y y", "move_down")]).unwrap();
    ws.set_keymap(km);
    assert!(ws.keymap().is_pending(), "space still starts chords");
    ws.handle_key(KeyInput::char('y'));
    assert!(ws.keymap().is_pending());
    let hints = ws.pending_hints();
    assert_eq!(hints.len(), 1);
    assert!(hints[0].1.ends_with("· todos"), "{hints:?}");
    // The layer goes in the middle of its own chord.
    ws.set_keymap(Keymap::helix());
    assert!(!ws.keymap().is_pending());

    ws.handle_key(KeyInput::char('f'));
    ws.set_keymap(Keymap::helix());
    assert!(ws.keymap().is_pending(), "it still waits for a character");
    ws.set_keymap(Keymap::neovim());
    assert!(!ws.keymap().is_pending());
}

#[test]
fn a_key_stops_before_its_command() {
    let mut ws = Workspace::with_text("one\ntwo\n");
    let id = ws.active_buffer_id();
    let text = |ws: &Workspace| match ws.buffer(id) {
        Some(BufferKind::Text(d)) => d.text().to_string(),
        _ => panic!(),
    };
    let step = |ws: &mut Workspace, key| ws.resolve_key(key, |text| text);
    let KeyStep::Run(run) = step(&mut ws, KeyInput::char('x')) else {
        panic!()
    };
    assert_eq!(run.command(), &CommandId::ExtendLine);
    let before = ws.selections().clone();
    assert_eq!(ws.run_key(run), CommandOutcome::Handled);
    assert_ne!(&before, ws.selections());
    assert_eq!(ws.key_trace().latest().unwrap().outcome, "extend_line");

    ws.handle_key(KeyInput::char('i'));
    assert_eq!(
        step(&mut ws, KeyInput::char('q')),
        KeyStep::Done(CommandOutcome::Handled),
        "typing never waits"
    );
    assert!(text(&ws).starts_with('q'));

    ws.execute_command(CommandId::NormalMode);
    for c in ":vs".chars() {
        ws.handle_key(KeyInput::char(c));
    }
    let KeyStep::Run(run) = step(&mut ws, KeyInput::new(zeile_core::LogicalKey::Enter)) else {
        panic!()
    };
    assert_eq!(run.command(), &CommandId::SplitVertical);
    assert_eq!(ws.layout().panes().len(), 1);
    ws.skip_key(&run, "was replaced");
    assert_eq!(ws.layout().panes().len(), 1);
    assert_eq!(ws.mode(), Mode::Normal);
}

#[test]
fn several_changes_undo_as_one_step() {
    let mut ws = Workspace::with_text("one\ntwo\n");
    let id = ws.active_buffer_id();
    let text = |ws: &Workspace| match ws.buffer(id) {
        Some(BufferKind::Text(d)) => d.text().to_string(),
        _ => panic!(),
    };
    let own = |ws: &mut Workspace, insert: &str| {
        let edit = Edit::new(ByteOffset(0), ByteOffset(0), insert);
        let tx = Transaction::new(ChangeSet::new(vec![edit]).unwrap());
        ws.apply_own_step(id, &tx).unwrap();
    };
    ws.handle_key(KeyInput::char('i'));
    ws.handle_key(KeyInput::char('a'));
    let step = ws.begin_step();
    own(&mut ws, "b");
    ws.execute_command(CommandId::InsertNewline);
    own(&mut ws, "c");
    ws.end_step(step);
    ws.handle_key(KeyInput::char('d'));
    ws.handle_key(KeyInput::char('e'));
    ws.execute_command(CommandId::Undo);
    assert_eq!(text(&ws), "cba\none\ntwo\n");
    ws.execute_command(CommandId::Undo);
    assert_eq!(text(&ws), "aone\ntwo\n");
    ws.execute_command(CommandId::Redo);
    assert_eq!(text(&ws), "cba\none\ntwo\n");
    ws.execute_command(CommandId::Undo);
    ws.execute_command(CommandId::Undo);
    assert_eq!(text(&ws), "one\ntwo\n");

    // A step without edits leaves typing as one undo.
    ws.execute_command(CommandId::NormalMode);
    ws.handle_key(KeyInput::char('i'));
    ws.handle_key(KeyInput::char('x'));
    let step = ws.begin_step();
    ws.execute_command(CommandId::MoveLeft);
    ws.end_step(step);
    ws.handle_key(KeyInput::char('y'));
    ws.execute_command(CommandId::Undo);
    assert_eq!(text(&ws), "one\ntwo\n");
}

#[test]
fn a_paused_step_never_takes_back_what_happened_meanwhile() {
    let text = |ws: &Workspace| ws.active_text().unwrap().to_string();
    let own = |ws: &mut Workspace, insert: &str| {
        let edit = Edit::new(ByteOffset(0), ByteOffset(0), insert);
        let tx = Transaction::new(ChangeSet::new(vec![edit]).unwrap());
        ws.apply_own_step(ws.active_buffer_id(), &tx).unwrap();
    };
    // Nothing happens in between: one step, although typing had begun before.
    let mut ws = Workspace::with_text("one");
    ws.handle_key(KeyInput::char('i'));
    ws.handle_key(KeyInput::char('a'));
    let step = ws.begin_step();
    own(&mut ws, "1");
    own(&mut ws, "2");
    let paused = ws.pause_step(step);
    let step = ws.resume_step(&paused);
    own(&mut ws, "3");
    own(&mut ws, "4");
    ws.end_step(step);
    assert_eq!(text(&ws), "4321aone");
    ws.execute_command(CommandId::Undo);
    assert_eq!(text(&ws), "aone");
    ws.execute_command(CommandId::Undo);
    assert_eq!(text(&ws), "one");

    // Someone types: the two halves and the typing are three steps.
    let mut ws = Workspace::with_text("one");
    ws.handle_key(KeyInput::char('i'));
    let step = ws.begin_step();
    own(&mut ws, "1");
    own(&mut ws, "2");
    let paused = ws.pause_step(step);
    for c in "xyz".chars() {
        ws.handle_key(KeyInput::char(c));
    }
    let typed = text(&ws);
    let step = ws.resume_step(&paused);
    own(&mut ws, "3");
    own(&mut ws, "4");
    ws.end_step(step);
    ws.execute_command(CommandId::Undo);
    assert_eq!(text(&ws), typed);
    ws.execute_command(CommandId::Undo);
    assert_eq!(text(&ws), "21one", "typing stays one step");
    ws.execute_command(CommandId::Undo);
    assert_eq!(text(&ws), "one");

    // An undo in between counts as a change too.
    own(&mut ws, "a");
    let step = ws.begin_step();
    own(&mut ws, "1");
    let paused = ws.pause_step(step);
    ws.execute_command(CommandId::Undo);
    let step = ws.resume_step(&paused);
    own(&mut ws, "3");
    ws.end_step(step);
    ws.execute_command(CommandId::Undo);
    assert_eq!(text(&ws), "aone");
}

#[test]
fn a_free_key_says_so_when_its_command_needs_a_yes() {
    let nothing = |key: &str| Ok(vec![(key.to_owned(), String::new())]);
    let mut km = Keymap::helix();
    for command in ["undo", "close_buffer_force", "quit", "insert_text:x"] {
        let lost = put(&mut km.clone(), &[("C-y", command)]);
        assert_eq!(lost, nothing("C-y"), "{command}");
    }
    // Once, and by what it takes away when it takes something.
    let lost = put(&mut km.clone(), &[("d", "close_buffer_force")]);
    assert_eq!(lost.unwrap().len(), 1);
    assert_eq!(put(&mut km.clone(), &[("C-y", "move_down")]), Ok(vec![]));
    assert_eq!(put(&mut km, &[("C-y", "close_buffer")]), Ok(vec![]));
}
