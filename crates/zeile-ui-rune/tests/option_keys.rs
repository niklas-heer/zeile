//! Option on a Mac, with keys as macOS delivers them: the character the layout types with
//! Option, and the one it types without.
#![cfg(target_os = "macos")]

use rune::{Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, Runtime};
use zeile_core::{KeyInput, Keymap, KeymapPreset, Mode, TextDocument, Workspace};
use zeile_protocol::live::LiveScope;
use zeile_ui_rune::{
    AgentApprovalView, AgentComposer, AgentStudioCmd, AgentStudioView, AgentThreadDetail,
    AgentThreadState, CapabilityAsk, CapabilityPrompt, EditorHost as _, GitCommitComposer,
    GitWorkbenchCmd, GitWorkbenchView, LaunchSpec, LiveUi, SimpleHost, UiCommand, UiState,
};

const OPTION: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: true,
    cmd: false,
    logo: false,
};
const OPTION_COMMAND: Mods = Mods {
    cmd: true,
    logo: true,
    ..OPTION
};
const COMMAND: Mods = Mods {
    alt: false,
    ..OPTION_COMMAND
};

fn runtime(edit: impl FnOnce(&mut SimpleHost), preset: KeymapPreset) -> Runtime<UiState> {
    let mut ws = Workspace::new();
    ws.set_keymap(Keymap::for_preset(preset));
    ws.open_document(TextDocument::new("one two\n".into()));
    let mut host = SimpleHost::new(ws);
    host.set_live(Some(LiveUi::default()));
    edit(&mut host);
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime((1280.0, 800.0), Env::new(true, 2.0));
    frames(&mut rt);
    rt
}

fn frames(rt: &mut Runtime<UiState>) {
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
    }
}

fn press(rt: &mut Runtime<UiState>, key: Key, mods: Mods, base: Option<char>) {
    let text = match &key {
        Key::Text(text) => Some(text.clone()),
        _ => None,
    };
    let input = PhysicalInput::Key {
        // Not looked at: where the key sits says nothing about its letter.
        key: PhysicalKeyCode::F13,
        mods,
        pressed: true,
        repeat: false,
        text,
        consumed_mods: Mods::default(),
    };
    rt.physical_key_input(input, KeyEvent { key, mods }, base);
    rt.frame(1.0 / 60.0);
}

/// `⌥` with the key that types `base`, and `typed` with Option.
fn option(rt: &mut Runtime<UiState>, base: char, typed: char) {
    press(rt, Key::Text(typed.into()), OPTION, Some(base));
}

fn host(rt: &Runtime<UiState>) -> &SimpleHost {
    rt.state.host_as::<SimpleHost>().unwrap()
}

fn last(rt: &Runtime<UiState>) -> Option<UiCommand> {
    host(rt).commands().last().cloned()
}

fn sent(rt: &Runtime<UiState>) -> usize {
    host(rt).commands().len()
}

fn focused(rt: &Runtime<UiState>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused)?.key
}

fn studio(text: &str) -> AgentStudioView {
    AgentStudioView {
        composer: AgentComposer {
            text: text.into(),
            ..AgentComposer::default()
        },
        thread: Some(AgentThreadDetail {
            id: "th".into(),
            state: AgentThreadState::Approval,
            pending_approval: Some(AgentApprovalView::default()),
            ..AgentThreadDetail::default()
        }),
        ..AgentStudioView::default()
    }
}

/// Agent Studio with the caret in the message field.
fn composing(text: &str) -> Runtime<UiState> {
    let mut rt = runtime(
        |h| h.set_agent_studio(Some(studio(text))),
        KeymapPreset::Helix,
    );
    rt.click("agent-composer-text");
    frames(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some("agent-composer-text"));
    rt
}

/// Every documented shortcut of Agent Studio on a letter, with what it does.
fn shortcuts() -> Vec<(char, AgentStudioCmd)> {
    use AgentStudioCmd::*;
    vec![
        ('m', CycleRuntimeMode),
        ('p', ToggleProviders),
        ('r', CycleEffort(String::new())),
        ('f', ToggleFollow),
        ('x', Settle("th".into())),
        ('d', Deny),
        ('l', ToggleModelMenu),
        ('e', SetLive(Some(LiveScope::Interface))),
        ('n', NewThread),
        ('c', ToggleCompare),
        ('a', Approve),
        ('s', StopThread),
        ('/', BeginField(zeile_ui_rune::AgentField::Search)),
    ]
}

#[test]
fn option_runs_the_studio_shortcuts_from_the_message_field() {
    let symbols = [
        ('m', 'µ'),
        ('p', 'π'),
        ('r', '®'),
        ('f', 'ƒ'),
        ('x', '≈'),
        ('d', '∂'),
    ];
    for (base, typed) in symbols {
        let mut rt = composing("");
        option(&mut rt, base, typed);
        let (_, want) = shortcuts().into_iter().find(|s| s.0 == base).unwrap();
        assert_eq!(last(&rt), Some(UiCommand::Agent(want)), "⌥{base}");
    }
    // `⌥L` is free on the U.S. layout only.
    let mut rt = composing("");
    option(&mut rt, 'l', '¬');
    assert_eq!(
        last(&rt),
        Some(UiCommand::Agent(AgentStudioCmd::ToggleModelMenu))
    );
}

#[test]
fn option_and_command_reach_every_studio_shortcut_on_every_layout() {
    for (key, want) in shortcuts() {
        let mut rt = composing("");
        // `/` is `⇧7` on a German keyboard.
        let (mods, base) = if key == '/' {
            (
                Mods {
                    shift: true,
                    ..OPTION_COMMAND
                },
                '7',
            )
        } else {
            (OPTION_COMMAND, key)
        };
        press(&mut rt, Key::Command(key), mods, Some(base));
        assert_eq!(last(&rt), Some(UiCommand::Agent(want)), "⌥⌘{key}");
    }
}

#[test]
fn characters_typed_with_option_reach_the_message_field() {
    // German keys. `å` and `ß` would approve and stop, `@` choose a model.
    for (base, typed) in [
        ('l', '@'),
        ('5', '['),
        ('6', ']'),
        ('7', '|'),
        ('8', '{'),
        ('9', '}'),
        ('e', '€'),
        ('a', 'å'),
        ('s', 'ß'),
        ('c', 'ç'),
    ] {
        let mut rt = composing("");
        option(&mut rt, base, typed);
        assert_eq!(
            last(&rt),
            Some(UiCommand::Agent(AgentStudioCmd::ComposerEdit(
                typed.to_string()
            ))),
            "⌥{base}"
        );
    }
}

#[test]
fn option_arrows_still_move_by_words_in_the_message_field() {
    let mut rt = composing("one two");
    let before = sent(&rt);
    press(&mut rt, Key::End, Mods::default(), None);
    press(&mut rt, Key::Left, OPTION, None);
    assert_eq!(sent(&rt), before, "a move, not a command");
    press(&mut rt, Key::Text("x".into()), Mods::default(), Some('x'));
    assert_eq!(
        last(&rt),
        Some(UiCommand::Agent(AgentStudioCmd::ComposerEdit(
            "one xtwo".into()
        )))
    );
}

#[test]
fn the_document_takes_characters_and_keeps_its_shortcuts() {
    let text = |rt: &Runtime<UiState>| {
        let ws = host(rt).workspace();
        ws.active_document().unwrap().text().to_string()
    };
    let mut rt = runtime(|_| {}, KeymapPreset::Helix);
    press(&mut rt, Key::Text("i".into()), Mods::default(), Some('i'));
    for (base, typed) in [
        ('l', '@'),
        ('5', '['),
        ('7', '|'),
        ('m', 'µ'),
        (' ', '\u{a0}'),
    ] {
        option(&mut rt, base, typed);
    }
    assert_eq!(text(&rt), "@[|µ one two\n");

    // Meta in Emacs, which always types.
    let mut rt = runtime(|_| {}, KeymapPreset::Emacs);
    option(&mut rt, 'f', 'ƒ');
    press(&mut rt, Key::Text("x".into()), Mods::default(), Some('x'));
    assert_ne!(text(&rt), "xone two\n", "⌥F went a word further");
    option(&mut rt, 'l', '@');
    assert!(text(&rt).contains("x@"));
}

#[test]
fn normal_mode_reads_brackets_and_shifted_shortcuts() {
    let mut rt = runtime(|_| {}, KeymapPreset::Helix);
    let ranges = |rt: &Runtime<UiState>| {
        host(rt)
            .workspace()
            .active_pane()
            .selections
            .ranges()
            .iter()
            .map(|r| (r.anchor.0, r.head.0))
            .collect::<Vec<_>>()
    };
    press(&mut rt, Key::Text("w".into()), Mods::default(), Some('w'));
    let before = ranges(&rt);
    // `⌥;` turns the selection around, on a U.S. and on a German keyboard.
    option(&mut rt, ';', '…');
    let turned = ranges(&rt);
    assert_eq!(turned, [(before[0].1, before[0].0)]);
    let shifted = Mods {
        shift: true,
        ..OPTION
    };
    press(&mut rt, Key::Text("˛".into()), shifted, Some(','));
    assert_eq!(ranges(&rt), before);
    // `]` starts a chord, as it does on a U.S. keyboard.
    assert_eq!(host(&rt).workspace().mode(), Mode::Normal);
    option(&mut rt, '6', ']');
    assert!(host(&rt).workspace().keymap().is_pending());
}

#[test]
fn the_commit_message_takes_characters_and_the_amend_key() {
    let mut rt = runtime(
        |h| {
            h.set_git_workbench(Some(GitWorkbenchView {
                composer: Some(GitCommitComposer::default()),
                ..GitWorkbenchView::default()
            }));
        },
        KeymapPreset::Helix,
    );
    option(&mut rt, 'a', 'å');
    assert_eq!(
        last(&rt),
        Some(UiCommand::Git(GitWorkbenchCmd::ComposerSubject("å".into())))
    );
    press(&mut rt, Key::Command('a'), OPTION_COMMAND, Some('a'));
    assert_eq!(
        last(&rt),
        Some(UiCommand::Git(GitWorkbenchCmd::ToggleAmend))
    );
}

#[test]
fn command_i_opens_the_ask_field_in_every_home() {
    let cmd_i = KeyInput {
        super_key: true,
        ..KeyInput::char('i')
    };
    for preset in KeymapPreset::ALL {
        let mut rt = runtime(|_| {}, preset);
        for mode in [Mode::Normal, Mode::Insert, Mode::Select] {
            let keymap = host(&rt).workspace().keymap();
            assert!(keymap.lookup(mode, &[cmd_i]).is_none(), "{preset}");
        }
        press(&mut rt, Key::Command('i'), COMMAND, Some('i'));
        frames(&mut rt);
        assert_eq!(focused(&rt).as_deref(), Some("live-ask-field"), "{preset}");
        press(&mut rt, Key::Command('i'), COMMAND, Some('i'));
        frames(&mut rt);
        assert_ne!(focused(&rt).as_deref(), Some("live-ask-field"));
    }
    let mut rt = composing("");
    press(&mut rt, Key::Command('i'), COMMAND, Some('i'));
    frames(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some("live-ask-field"));
}

#[test]
fn typing_with_option_in_the_ask_field_opens_no_shortcut_look() {
    let mut rt = runtime(|_| {}, KeymapPreset::Helix);
    press(&mut rt, Key::Command('i'), COMMAND, Some('i'));
    frames(&mut rt);
    for typed in [false, true] {
        rt.physical_input(PhysicalInput::Modifiers(OPTION));
        rt.frame(1.0 / 60.0);
        if typed {
            option(&mut rt, '5', '[');
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        frames(&mut rt);
        assert_eq!(rt.find("guide-close").is_some(), !typed);
        rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
        frames(&mut rt);
    }
}

/// The characters of a German keyboard, for a question that opened while someone types.
#[test]
fn a_question_of_an_agent_leaves_option_characters_to_the_text() {
    for (base, typed) in [('l', '@'), ('5', '[')] {
        let mut rt = runtime(|_| {}, KeymapPreset::Helix);
        press(&mut rt, Key::Text("i".into()), Mods::default(), Some('i'));
        rt.state
            .host_as_mut::<SimpleHost>()
            .unwrap()
            .set_capability_prompt(Some(CapabilityPrompt {
                plugin: "live_timer".into(),
                ask: Some(CapabilityAsk {
                    can_wait: true,
                    ..CapabilityAsk::default()
                }),
                ..CapabilityPrompt::default()
            }));
        frames(&mut rt);
        option(&mut rt, base, typed);
        assert!(host(&rt).capability_prompt().is_none());
        let ws = host(&rt).workspace();
        let pane = ws.pane(ws.active_pane_id()).unwrap();
        let Some(zeile_core::BufferKind::Text(doc)) = ws.buffer(pane.buffer_id) else {
            panic!("a text buffer");
        };
        assert!(doc.text().to_string().starts_with(typed));
    }
}
