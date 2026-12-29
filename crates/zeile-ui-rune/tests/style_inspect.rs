//! Headless tests for the Style view of inspect mode: what a click finds, which layer wins,
//! previews that become one change or none, and the buttons.

use std::sync::Arc;

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::Workspace;
use zeile_display::{BufferDecorations, DiagSeverity, DisplayFace, GutterMark, InlineDiagnostic};
use zeile_protocol::{Action, NodeKind, Prop, StyleRule, StyleSheet, UiDocument, UiNode};
use zeile_ui_rune::{
    CapabilityPrompt, EditorHost, LaunchSpec, LiveChangeState, LiveChangeView, LiveCmd, LiveUi,
    PickerKind, PickerOverlay, PickerRow, SidebarPanel, SimpleHost, StyleEdit, StyleLayer,
    StyleOwner, SurfaceItem, UiCommand, UiOverlay, UiState,
};

const RUST: &str = "fn main() {\n    let answer = 42;\n    println!(\"{answer}\");\n}\n";

fn rule(part: &str, state: &str, props: &[(Prop, &str)]) -> StyleRule {
    let mut rule = StyleRule {
        part: part.into(),
        state: state.into(),
        ..StyleRule::default()
    };
    for (prop, value) in props {
        rule.set(*prop, Some(value)).unwrap();
    }
    rule
}

fn layer(owner: StyleOwner, rules: Vec<StyleRule>) -> StyleLayer {
    StyleLayer {
        owner,
        sheet: Arc::new(StyleSheet {
            rules,
            ..StyleSheet::default()
        }),
    }
}

/// A window whose status line is restyled by the config and a plugin, in the Style view.
fn styling() -> Runtime<UiState> {
    let ws = Workspace::with_text(RUST);
    let buffer = ws.active_buffer_id();
    let mut host = SimpleHost::new(ws);
    host.set_decorations(
        buffer,
        BufferDecorations {
            syntax_runs_by_line: [(1, vec![(4, 7, DisplayFace::Keyword)])].into(),
            ..BufferDecorations::default()
        },
    );
    host.set_style(vec![
        layer(
            StyleOwner::Config,
            vec![rule(
                "status",
                "",
                &[(Prop::Height, "24"), (Prop::Bg, "#203040")],
            )],
        ),
        layer(
            StyleOwner::Plugin("neon".into()),
            vec![rule("status", "", &[(Prop::Height, "30")])],
        ),
    ]);
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime((1280.0, 800.0), Env::new(true, 2.0));
    rt.frame(0.0);
    settle(&mut rt);
    chord(&mut rt);
    press(&mut rt, Key::Text("s".into()));
    rt
}

fn settle(rt: &mut Runtime<UiState>) {
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
    }
}

fn host(rt: &Runtime<UiState>) -> &SimpleHost {
    rt.state.host_as::<SimpleHost>().expect("simple host")
}

fn host_mut(rt: &mut Runtime<UiState>) -> &mut SimpleHost {
    rt.state.host_as_mut::<SimpleHost>().expect("simple host")
}

fn text_of(rt: &Runtime<UiState>) -> String {
    let document = host(rt).workspace().active_document();
    document.map(|d| d.text().to_string()).unwrap_or_default()
}

fn press(rt: &mut Runtime<UiState>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

/// `Ctrl+Shift+I`.
fn chord(rt: &mut Runtime<UiState>) {
    rt.key(KeyEvent {
        key: Key::Text("I".into()),
        mods: Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    });
    settle(rt);
}

fn at(rt: &Runtime<UiState>, key: &str) -> (f32, f32) {
    rt.find(key).unwrap_or_else(|| panic!("{key} is laid out"))
}

fn click(rt: &mut Runtime<UiState>, (x, y): (f32, f32)) {
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

/// Points at the empty middle of the status line.
fn choose_status(rt: &mut Runtime<UiState>) {
    let [x, y, w, h] = rect(rt, "status-bar");
    click(rt, (x + w * 0.45, y + h / 2.0));
    assert_eq!(words(rt, "inspect-style-part"), "status");
}

fn element(rt: &Runtime<UiState>, key: &str) -> Option<([f32; 4], Option<String>)> {
    let mut all = rt.elements().into_iter();
    all.find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| (e.rect, e.text))
}

fn rect(rt: &Runtime<UiState>, key: &str) -> [f32; 4] {
    element(rt, key)
        .unwrap_or_else(|| panic!("{key} is laid out"))
        .0
}

fn words(rt: &Runtime<UiState>, key: &str) -> String {
    element(rt, key)
        .and_then(|(_, text)| text)
        .unwrap_or_default()
}

fn shown(rt: &Runtime<UiState>, key: &str) -> bool {
    element(rt, key).is_some()
}

fn edits(rt: &Runtime<UiState>) -> Vec<StyleEdit> {
    let commands = host(rt).commands().iter();
    commands
        .filter_map(|c| match c {
            UiCommand::Live(LiveCmd::Style(edit)) => Some((**edit).clone()),
            _ => None,
        })
        .collect()
}

fn sets(rt: &Runtime<UiState>) -> Vec<StyleRule> {
    edits(rt)
        .into_iter()
        .filter_map(|edit| match edit {
            StyleEdit::Set(rule) => Some(rule),
            _ => None,
        })
        .collect()
}

/// Holds the height of the status line and moves it `dx` points to the right.
fn drag_height(rt: &mut Runtime<UiState>, dx: f32) -> (f32, f32) {
    let (x, y) = at(rt, "inspect-style-number-height");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    for i in 1..=4_u8 {
        rt.pointer_move(x + dx * f32::from(i) / 4.0, y);
        rt.frame(1.0 / 60.0);
    }
    (x + dx, y)
}

#[test]
fn a_click_shows_the_part_and_who_decided_its_look() {
    let mut rt = styling();
    let before = text_of(&rt);
    choose_status(&mut rt);
    assert!(shown(&rt, "inspect-shield"), "a choice stays in the mode");
    assert!(
        !host(&rt)
            .commands()
            .iter()
            .any(|c| matches!(c, UiCommand::InspectElement { .. }))
    );
    assert_eq!(words(&rt, "inspect-style-from-height"), "plugin neon");
    assert_eq!(words(&rt, "inspect-style-over-height-0"), "24  config.mr");
    assert_eq!(words(&rt, "inspect-style-from-bg"), "config.mr");
    assert!(!shown(&rt, "inspect-style-from-gap"), "nobody set it");
    // The card leaves the part free.
    let (card, status) = (rect(&rt, "inspect-style-card"), rect(&rt, "status-bar"));
    assert!(card[1] + card[3] <= status[1]);

    // Another part, with the states it has.
    let pill = at(&rt, "mode-pill");
    click(&mut rt, pill);
    assert_eq!(words(&rt, "inspect-style-part"), "status.mode");
    assert!(shown(&rt, "inspect-style-state-insert"));
    // And from there up to what is around it.
    let up = at(&rt, "inspect-style-at-1");
    click(&mut rt, up);
    assert_eq!(words(&rt, "inspect-style-part"), "status");
    assert_eq!(text_of(&rt), before);
}

#[test]
fn a_letter_in_the_text_is_its_syntax_and_the_line_is_around_it() {
    let mut rt = styling();
    let [x, y, _, h] = rect(&rt, "row-txt-1-1");
    let advance = rect(&rt, "row-txt-1-1")[2] / 20.0;
    // The `e` of `let`, after four spaces.
    click(&mut rt, (x + advance * 5.5, y + h / 2.0));
    assert_eq!(words(&rt, "inspect-style-part"), "syntax.keyword");
    let up = at(&rt, "inspect-style-at-1");
    click(&mut rt, up);
    assert_eq!(words(&rt, "inspect-style-part"), "editor.text");
    let up = at(&rt, "inspect-style-at-2");
    click(&mut rt, up);
    assert_eq!(words(&rt, "inspect-style-part"), "editor");

    // The caret lies in the text and is found first, in the state of the mode.
    let [x, y, w, h] = rect(&rt, "caret-1");
    click(&mut rt, (x + w / 2.0, y + h / 2.0));
    assert_eq!(words(&rt, "inspect-style-part"), "editor.caret");
    press(&mut rt, Key::Escape);
    press(&mut rt, Key::Escape);
    assert!(!shown(&rt, "inspect-shield"));
}

#[test]
fn a_drag_previews_and_commits_once() {
    let mut rt = styling();
    choose_status(&mut rt);
    let (x, y) = drag_height(&mut rt, 40.0);
    let tried = edits(&rt);
    assert!(tried.len() > 1 && sets(&rt).is_empty(), "{tried:?}");
    rt.pointer_up(x, y);
    settle(&mut rt);
    let set = sets(&rt);
    assert_eq!(set.len(), 1, "{set:?}");
    assert!(set[0].height > 30, "{set:?}");
    assert_eq!(
        set[0],
        rule("status", "", &[(Prop::Height, &set[0].height.to_string())])
    );
    assert_eq!(words(&rt, "inspect-style-from-height"), "you");
    assert_eq!(words(&rt, "inspect-style-over-height-0"), "30  plugin neon");

    // A press that goes nowhere is no change, and one step is one.
    let number = at(&rt, "inspect-style-number-height");
    click(&mut rt, number);
    assert_eq!(sets(&rt).len(), 1);
    let more = at(&rt, "inspect-style-more-height");
    click(&mut rt, more);
    assert_eq!(sets(&rt)[1].height, set[0].height + 1);
    let clear = at(&rt, "inspect-style-clear-height");
    click(&mut rt, clear);
    assert!(sets(&rt)[2].is_empty());
    assert_eq!(words(&rt, "inspect-style-from-height"), "plugin neon");
}

#[test]
fn escape_takes_a_drag_back_then_closes_the_card_then_leaves() {
    let mut rt = styling();
    choose_status(&mut rt);
    let (x, y) = drag_height(&mut rt, 40.0);
    assert_eq!(words(&rt, "inspect-style-from-height"), "you");
    press(&mut rt, Key::Escape);
    assert_eq!(edits(&rt).last(), Some(&StyleEdit::Preview(None)));
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert!(sets(&rt).is_empty());
    assert_eq!(words(&rt, "inspect-style-from-height"), "plugin neon");
    press(&mut rt, Key::Escape);
    assert!(!shown(&rt, "inspect-style-card") && shown(&rt, "inspect-shield"));
    press(&mut rt, Key::Escape);
    assert!(!shown(&rt, "inspect-shield"));
}

#[test]
fn a_colour_is_typed_picked_and_faded() {
    let mut rt = styling();
    choose_status(&mut rt);
    let color = at(&rt, "inspect-style-color-fg");
    click(&mut rt, color);
    // The field has the keyboard at once, so `c` does not open the colours.
    type_in(&mut rt, "$accent");
    assert!(sets(&rt).is_empty());
    let tried = Some(StyleEdit::Preview(Some(rule(
        "status",
        "",
        &[(Prop::Fg, "$accent")],
    ))));
    assert_eq!(edits(&rt).last(), tried.as_ref());
    // Half a name is no colour, so the preview goes.
    press(&mut rt, Key::Backspace);
    assert_eq!(edits(&rt).last(), Some(&StyleEdit::Preview(None)));
    press(&mut rt, Key::Text("t".into()));
    press(&mut rt, Key::Enter);
    assert_eq!(sets(&rt), [rule("status", "", &[(Prop::Fg, "$accent")])]);
    assert_eq!(text_of(&rt), RUST, "nothing was typed into the file");

    let token = at(&rt, "inspect-style-token-error");
    click(&mut rt, token);
    assert_eq!(sets(&rt)[1].fg, "$error");
    let [x, y, w, h] = rect(&rt, "inspect-style-tone-opacity");
    click(&mut rt, (x + w * 0.5, y + h / 2.0));
    assert_eq!(sets(&rt)[2].fg, "$error/50");
    let [x, y, w, h] = rect(&rt, "inspect-style-tone-lightness");
    click(&mut rt, (x + w * 0.5, y + h / 2.0));
    assert!(sets(&rt)[3].fg.starts_with('#'), "{:?}", sets(&rt)[3]);
    assert_eq!(sets(&rt).len(), 4);
}

#[test]
fn keep_reset_and_copy_do_what_they_say() {
    let mut rt = styling();
    choose_status(&mut rt);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    let copy = at(&rt, "inspect-style-copy");
    click(&mut rt, copy);
    assert_eq!(
        clipboard.text().unwrap().as_str(),
        r##"editor.StyleRule(part: "status", bg: "#203040", height: 30)"##
    );
    // Nothing is live yet, so there is nothing to keep or to reset.
    for key in ["inspect-style-keep", "inspect-style-reset"] {
        let before = host(&rt).commands().len();
        let button = at(&rt, key);
        click(&mut rt, button);
        assert_eq!(host(&rt).commands().len(), before, "{key}");
    }
    let more = at(&rt, "inspect-style-more-height");
    click(&mut rt, more);
    let keep = at(&rt, "inspect-style-keep");
    click(&mut rt, keep);
    let module = Some(String::new());
    assert_eq!(
        host(&rt).commands().last(),
        Some(&UiCommand::Live(LiveCmd::Keep { module }))
    );
    let reset = at(&rt, "inspect-style-reset");
    click(&mut rt, reset);
    assert_eq!(sets(&rt).last(), Some(&rule("status", "", &[])));
}

#[test]
fn a_pause_locks_the_values_and_a_prompt_takes_the_preview_down() {
    let mut rt = styling();
    host_mut(&mut rt).set_live(Some(LiveUi {
        paused: true,
        ..LiveUi::default()
    }));
    choose_status(&mut rt);
    assert!(shown(&rt, "inspect-style-paused"));
    drag_height(&mut rt, 40.0);
    rt.pointer_up(0.0, 0.0);
    settle(&mut rt);
    assert!(edits(&rt).is_empty());
    let resume = at(&rt, "inspect-style-resume");
    click(&mut rt, resume);
    assert!(!shown(&rt, "inspect-style-paused"));

    drag_height(&mut rt, 40.0);
    assert!(matches!(
        edits(&rt).last(),
        Some(StyleEdit::Preview(Some(_)))
    ));
    host_mut(&mut rt).set_capability_prompt(Some(CapabilityPrompt::default()));
    settle(&mut rt);
    assert!(!shown(&rt, "inspect-shield"));
    assert_eq!(edits(&rt).last(), Some(&StyleEdit::Preview(None)));
    assert!(sets(&rt).is_empty());
}

#[test]
fn the_keyboard_reaches_every_part_of_it() {
    let mut rt = styling();
    press(&mut rt, Key::Tab);
    press(&mut rt, Key::Enter);
    assert_eq!(words(&rt, "inspect-style-part"), "toolbar");
    // Into the card, and through its controls to the first number.
    for _ in 0..40 {
        press(&mut rt, Key::Tab);
        let focused = rt.elements().into_iter().find(|e| e.focused);
        let key = focused.and_then(|e| e.key).unwrap_or_default();
        if key.starts_with("inspect-style-number-") {
            break;
        }
    }
    press(&mut rt, Key::Right);
    assert_eq!(sets(&rt).len(), 1);
    assert_eq!(sets(&rt)[0].part, "toolbar");
    press(&mut rt, Key::Escape);
    assert!(!shown(&rt, "inspect-style-card"));
    press(&mut rt, Key::Text("s".into()));
    let git = at(&rt, "btn-git");
    click(&mut rt, git);
    assert!(
        matches!(host(&rt).commands().last(), Some(UiCommand::InspectElement { target, .. }) if target == "toolbar")
    );
}

/// A window over `host` with `keys` pressed before the Style view opens.
fn styling_over(host: SimpleHost, keys: &[KeyEvent]) -> Runtime<UiState> {
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime((1280.0, 800.0), Env::new(true, 2.0));
    rt.frame(0.0);
    for key in keys {
        rt.key(key.clone());
        settle(&mut rt);
    }
    // The card with the next keys waits for a moment.
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    chord(&mut rt);
    press(&mut rt, Key::Text("s".into()));
    rt
}

/// The part and the state in the card after a click on `key`.
fn picked(rt: &mut Runtime<UiState>, key: &str) -> String {
    let [x, y, w, h] = rect(rt, key);
    // Near the left edge, beside what the element holds.
    click(rt, (x + 3.0_f32.min(w / 2.0), y + h / 2.0));
    words(rt, "inspect-style-part")
}

fn editor() -> SimpleHost {
    SimpleHost::new(Workspace::with_text(RUST))
}

#[test]
fn shift_may_still_be_held_for_s() {
    let mut rt = styling();
    choose_status(&mut rt);
    press(&mut rt, Key::Text("S".into()));
    assert!(!shown(&rt, "inspect-style-card") && shown(&rt, "inspect-shield"));
    press(&mut rt, Key::Text("S".into()));
    choose_status(&mut rt);
    assert_eq!(text_of(&rt), RUST);
}

#[test]
fn an_open_menu_stays_to_be_picked() {
    let mut window = editor();
    window.set_surface_items(vec![
        SurfaceItem {
            plugin: "acme".into(),
            slot: SurfaceItem::CONTEXT.into(),
            node: UiNode::list_item("run", "Run it", "").with_action(Action::new("run")),
            line: None,
        },
        SurfaceItem {
            plugin: "acme".into(),
            slot: SurfaceItem::CONTEXT.into(),
            node: UiNode::list_item("note", "Only a note", ""),
            line: None,
        },
    ]);
    let menu = KeyEvent {
        key: Key::Function(10),
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    };
    let mut rt = styling_over(window, &[menu]);
    for row in ["run", "note"] {
        let key = format!("surface-context-acme-{row}");
        assert_eq!(picked(&mut rt, &key), "context_menu.row", "{row}");
    }
    let up = at(&rt, "inspect-style-at-1");
    click(&mut rt, up);
    assert_eq!(words(&rt, "inspect-style-part"), "context_menu");
    assert!(host(&rt).commands().is_empty(), "nothing ran");
    // Where a row comes from is a question the menu does not have to wait for.
    press(&mut rt, Key::Text("s".into()));
    let row = at(&rt, "surface-context-acme-run");
    click(&mut rt, row);
    assert!(matches!(
        host(&rt).commands(),
        [UiCommand::InspectElement { target, node }] if target == "plugin:acme" && node == "run"
    ));
    assert!(!shown(&rt, "surface-context-menu"));
}

/// What the card calls the letter `i` of the text element `label` after a click on it.
fn letter(rt: &mut Runtime<UiState>, label: &str, i: usize) -> String {
    let all = rt.elements();
    let e = all.iter().find(|e| e.text.as_deref() == Some(label));
    let [x, y, w, h] = e.expect("the label is on screen").rect;
    let each = w / label.chars().count() as f32;
    click(rt, (x + each * (i as f32 + 0.5), y + h / 2.0));
    words(rt, "inspect-style-part")
}

#[test]
fn matched_letters_and_quiet_text_of_a_popup_can_be_picked() {
    let mut window = editor();
    let row = |label: &str, matched: Vec<(usize, usize)>| PickerRow {
        label: label.into(),
        detail: "src".into(),
        matched,
        ..PickerRow::default()
    };
    window.set_overlay(Some(UiOverlay::Picker(PickerOverlay {
        kind: PickerKind::Commands,
        title: "Commands".into(),
        query: "sa".into(),
        rows: vec![row("save", vec![(0, 2)]), row("open", Vec::new())],
        selected: 0,
        status: String::new(),
        preview: None,
    })));
    let mut rt = styling_over(window, &[]);
    let row = "palette.row";
    assert_eq!(letter(&mut rt, "save", 0), "popup.match");
    assert_eq!(letter(&mut rt, "save", 1), "popup.match");
    assert_eq!(letter(&mut rt, "save", 2), row);
    assert_eq!(letter(&mut rt, "open", 0), row);
    assert_eq!(letter(&mut rt, "src", 1), "popup.detail");
    let [x, y, _, h] = {
        let all = rt.elements();
        let e = all.iter().find(|e| e.text.as_deref() == Some("save"));
        e.expect("the label").rect
    };
    rt.pointer_move(x + 4.0, y + h / 2.0);
    settle(&mut rt);
    assert_eq!(words(&rt, "inspect-tag-target"), "popup.match");
    assert_eq!(words(&rt, "inspect-tag-node"), "selected");
    // The row is around both.
    let up = at(&rt, "inspect-style-at-1");
    click(&mut rt, up);
    assert_eq!(words(&rt, "inspect-style-part"), row);
}

#[test]
fn everything_that_marks_letters_of_the_text_can_be_picked() {
    let ws = Workspace::with_text(RUST);
    let buffer = ws.active_buffer_id();
    let mut host = SimpleHost::new(ws);
    let problem = InlineDiagnostic {
        start: 17,
        end: 19,
        severity: DiagSeverity::Error,
        message: "too large".into(),
    };
    host.set_decorations(
        buffer,
        BufferDecorations {
            syntax_runs_by_line: [(1, vec![(4, 7, DisplayFace::Keyword)])].into(),
            diagnostics_by_line: [(1, vec![problem])].into(),
            gutter_by_line: [(2, GutterMark::Added)].into(),
            ..BufferDecorations::default()
        },
    );
    let mut keys: Vec<KeyEvent> = "/answer".chars().map(|c| typed(&c.to_string())).collect();
    keys.push(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    let mut rt = styling_over(host, &keys);
    let code = "    let answer = 42;";
    for (i, part) in [
        (5, "syntax.keyword"),
        (9, "editor.selection"),
        (15, "editor.text"),
        (17, "diagnostic.error"),
    ] {
        assert_eq!(letter(&mut rt, code, i), part, "letter {i}");
    }
    // The words after the line, the mark in the gutter of the next one and its number.
    assert_eq!(letter(&mut rt, "too large", 3), "diagnostic.error");
    let [x, y, _, h] = rect(&rt, "row-txt-1-2");
    click(&mut rt, (x - 25.0, y + h / 2.0));
    assert_eq!(words(&rt, "inspect-style-part"), "editor.gutter");
    let left = rect(&rt, "pane-scroll-1")[0];
    let mark = (0..8).any(|at| {
        click(&mut rt, (left + 2.0 * at as f32, y + h / 2.0));
        words(&rt, "inspect-style-part") == "diff.added"
    });
    assert!(mark, "the mark of an added line");
}

fn typed(text: &str) -> KeyEvent {
    KeyEvent {
        key: Key::Text(text.into()),
        mods: Mods::default(),
    }
}

#[test]
fn the_card_with_the_next_keys_can_be_picked() {
    let space = KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    };
    let mut rt = styling_over(editor(), &[space]);
    let [x, y, _, h] = rect(&rt, "whichkey-grid");
    // Right of the first key, in its row.
    let first = (0..60).map(|i| x + 4.0 * i as f32).find_map(|x| {
        click(&mut rt, (x, y + 8.0));
        (words(&rt, "inspect-style-part") == "which_key.row").then_some(())
    });
    assert!(first.is_some());
    click(&mut rt, (x + 5.0, y + 8.0));
    assert_eq!(words(&rt, "inspect-style-part"), "key");
    click(&mut rt, (x + 1.0, y + h + 8.0));
    assert_eq!(words(&rt, "inspect-style-part"), "which_key");
}

#[test]
fn controls_of_the_window_and_the_palette_can_be_picked() {
    let mut window = editor();
    window.set_sidebar(vec![SidebarPanel {
        plugin: "acme".into(),
        title: "Acme".into(),
        document: UiDocument {
            roots: vec![0],
            nodes: vec![UiNode {
                text: "12".into(),
                ..UiNode::new("count", NodeKind::Badge)
            }],
            ..UiDocument::default()
        },
    }]);
    let mut rt = styling_over(window, &[]);
    for (key, part) in [
        ("btn-git", "button"),
        ("palette-launcher", "input"),
        ("status-position", "status.item"),
    ] {
        assert_eq!(picked(&mut rt, key), part, "{key}");
    }
    let badge = rt.elements().into_iter().find(|e| {
        let key = e.key.as_deref().unwrap_or_default();
        key.contains("acme") && key.contains("count")
    });
    let [x, y, w, h] = badge.expect("the badge is on screen").rect;
    click(&mut rt, (x + 6.0_f32.min(w / 2.0), y + h / 2.0));
    assert_eq!(words(&rt, "inspect-style-part"), "badge");

    let mut window = editor();
    window.set_overlay(Some(UiOverlay::Picker(PickerOverlay {
        kind: PickerKind::Commands,
        title: "Commands".into(),
        query: "sa".into(),
        rows: vec![PickerRow {
            label: "save".into(),
            ..PickerRow::default()
        }],
        selected: 0,
        status: String::new(),
        preview: None,
    })));
    let mut rt = styling_over(window, &[]);
    assert_eq!(picked(&mut rt, "picker-row-0"), "palette.row");
    let [x, y, w, _] = rect(&rt, "picker-card");
    let field = (0..20).map(|i| y + 4.0 * i as f32).any(|y| {
        click(&mut rt, (x + w * 0.6, y));
        words(&rt, "inspect-style-part") == "palette.input"
    });
    assert!(field, "the field of the palette");
}

#[test]
fn swatches_show_the_colours_after_every_layer() {
    let mut window = editor();
    window.set_style(vec![StyleLayer {
        owner: StyleOwner::Config,
        sheet: Arc::new(StyleSheet {
            tokens: [("accent".to_owned(), "#ff8800".to_owned())].into(),
            rules: Vec::new(),
        }),
    }]);
    let mut rt = styling_over(window, &[]);
    choose_status(&mut rt);
    let color = at(&rt, "inspect-style-color-fg");
    click(&mut rt, color);
    let mut all = rt.elements().into_iter();
    let shown = all.find(|e| e.path.contains("inspect-style-token-accent/") && e.fill.a > 0.9);
    let shown = shown.expect("a filled square").fill;
    let orange = rune::Color::srgb(0x00ff_8800);
    let near = |a: f32, b: f32| (a - b).abs() < 0.01;
    assert!(near(shown.r, orange.r) && near(shown.g, orange.g) && near(shown.b, orange.b));
}

/// Types `text` one letter at a time.
fn type_in(rt: &mut Runtime<UiState>, text: &str) {
    for c in text.chars() {
        press(rt, Key::Text(c.to_string()));
    }
}

#[test]
fn a_part_that_is_not_on_screen_is_found_by_name_and_restyled() {
    let mut rt = styling();
    press(&mut rt, Key::Text("/".into()));
    assert!(shown(&rt, "inspect-style-list-0"), "the list is open");
    type_in(&mut rt, "completion.row");
    assert!(shown(&rt, "inspect-style-list-0") && !shown(&rt, "inspect-style-list-1"));
    press(&mut rt, Key::Enter);
    assert_eq!(words(&rt, "inspect-style-part"), "completion.row");
    assert!(shown(&rt, "inspect-style-sample"), "nothing else shows it");
    assert!(
        !shown(&rt, "inspect-style-pin"),
        "there is nothing to outline"
    );
    let state = at(&rt, "inspect-style-state-selected");
    click(&mut rt, state);
    let more = at(&rt, "inspect-style-more-radius");
    click(&mut rt, more);
    assert_eq!(
        sets(&rt),
        [rule("completion.row", "selected", &[(Prop::Radius, "5")])]
    );
    // And up to the part it starts from, in the same state.
    let up = at(&rt, "inspect-style-start");
    click(&mut rt, up);
    assert_eq!(words(&rt, "inspect-style-part"), "popup.row");
    let more = at(&rt, "inspect-style-more-radius");
    click(&mut rt, more);
    assert_eq!(sets(&rt)[1].part, "popup.row");
    assert_eq!(sets(&rt)[1].state, "selected");
    assert_eq!(text_of(&rt), RUST, "nothing was typed into the file");
}

#[test]
fn the_list_is_walked_with_the_arrows_and_finds_a_state() {
    let mut rt = styling();
    press(&mut rt, Key::Text("/".into()));
    type_in(&mut rt, "button:");
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Up);
    press(&mut rt, Key::Enter);
    assert_eq!(words(&rt, "inspect-style-part"), "button");
    let bold = |rt: &Runtime<UiState>, state: &str| {
        let key = format!("inspect-style-state-{state}");
        let mut all = rt.elements().into_iter();
        all.find(|e| e.key.as_deref() == Some(&*key))
            .map(|e| e.fill)
    };
    assert_ne!(bold(&rt, "pressed"), bold(&rt, "always"));
    assert_eq!(bold(&rt, "hover"), bold(&rt, "always"));

    // Back to the list, which starts at that part, and out of it one step at a time.
    let list = at(&rt, "inspect-style-page-parts");
    click(&mut rt, list);
    let about = "inspect-style-about";
    assert!(
        words(&rt, about).starts_with("A button."),
        "{}",
        words(&rt, about)
    );
    press(&mut rt, Key::Down);
    assert!(words(&rt, about).starts_with("A text field."));
    press(&mut rt, Key::Escape);
    assert_eq!(words(&rt, "inspect-style-part"), "button");
    press(&mut rt, Key::Escape);
    assert!(!shown(&rt, "inspect-style-card") && shown(&rt, "inspect-shield"));
}

#[test]
fn the_list_outlines_what_is_on_screen_and_takes_a_click() {
    let mut rt = styling();
    let all = at(&rt, "inspect-all-parts");
    click(&mut rt, all);
    type_in(&mut rt, "status");
    assert_eq!(rect(&rt, "inspect-highlight"), rect(&rt, "status-bar"));
    // Who restyles a part stands beside it.
    let mut all = rt.elements().into_iter();
    assert!(
        all.any(|e| e.path.contains("inspect-style-list-0/")
            && e.text.as_deref() == Some("plugin neon"))
    );
    type_in(&mut rt, "zzz");
    assert!(!shown(&rt, "inspect-highlight") && !shown(&rt, "inspect-style-list-0"));
    for _ in 0..3 {
        press(&mut rt, Key::Backspace);
    }
    let row = at(&rt, "inspect-style-list-0");
    click(&mut rt, row);
    assert_eq!(words(&rt, "inspect-style-part"), "status");
    assert_eq!(rect(&rt, "inspect-style-pin"), rect(&rt, "status-bar"));
    assert!(!shown(&rt, "inspect-style-sample"), "it is on screen");
    assert_eq!(words(&rt, "inspect-style-from-height"), "plugin neon");
}

#[test]
fn every_page_fits_a_small_window() {
    let mut rt = zeile_ui_rune::build_app(Box::new(editor()), LaunchSpec::default())
        .headless_runtime((900.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);
    chord(&mut rt);
    press(&mut rt, Key::Text("s".into()));
    let fits = |rt: &Runtime<UiState>, key: &str| {
        let [x, y, w, h] = rect(rt, key);
        assert!(
            x >= 0.0 && y >= 0.0 && x + w <= 900.0 && y + h <= 600.0,
            "{key}"
        );
    };
    fits(&rt, "inspect-banner");
    press(&mut rt, Key::Text("/".into()));
    fits(&rt, "inspect-style-card");
    let (card, about) = (
        rect(&rt, "inspect-style-card"),
        rect(&rt, "inspect-style-about"),
    );
    assert!(about[1] + about[3] <= card[1] + card[3]);
    // The last row scrolls into sight.
    for _ in 0..12 {
        press(&mut rt, Key::PageDown);
    }
    let last = rt.elements().into_iter().rfind(|e| e.role == "option");
    let (row, list) = (last.unwrap().rect, rect(&rt, "inspect-style-list"));
    assert!(row[1] >= list[1] && row[1] + row[3] <= list[1] + list[3] + 0.5);
    type_in(&mut rt, "palette:");
    press(&mut rt, Key::Enter);
    fits(&rt, "inspect-style-card");
    fits(&rt, "inspect-style-actions");
}

fn token(name: &str, value: &str) -> StyleEdit {
    StyleEdit::SetToken {
        name: name.into(),
        value: value.into(),
    }
}

fn preview(name: &str, value: &str) -> StyleEdit {
    StyleEdit::PreviewToken {
        name: name.into(),
        value: value.into(),
    }
}

fn clear_field(rt: &mut Runtime<UiState>) {
    for _ in 0..12 {
        press(rt, Key::Backspace);
    }
}

#[test]
fn a_colour_is_changed_once_for_everything_that_uses_it() {
    let mut rt = styling();
    host_mut(&mut rt).set_style(vec![StyleLayer {
        owner: StyleOwner::Config,
        sheet: Arc::new(StyleSheet {
            tokens: [("brand".to_owned(), "$accent/50".to_owned())].into(),
            rules: vec![rule("status", "", &[(Prop::Bg, "$accent")])],
        }),
    }]);
    press(&mut rt, Key::Text("c".into()));
    // The names of the layers are there beside those of the theme.
    type_in(&mut rt, "brand");
    assert_eq!(words(&rt, "inspect-style-from-$brand"), "config.mr");
    clear_field(&mut rt);
    type_in(&mut rt, "accent");
    assert_eq!(words(&rt, "inspect-style-from-$accent"), "theme");
    assert_eq!(words(&rt, "inspect-style-from-$accent_soft"), "derived");
    press(&mut rt, Key::Enter);
    assert!(shown(&rt, "inspect-style-editor"));
    clear_field(&mut rt);
    type_in(&mut rt, "#ff8800");
    assert_eq!(edits(&rt).last(), Some(&preview("accent", "#ff8800")));
    let fill = |rt: &Runtime<UiState>| {
        let mut all = rt.elements().into_iter();
        let bar = all.find(|e| e.key.as_deref() == Some("status-bar"));
        bar.unwrap().fill
    };
    let orange = fill(&rt);
    press(&mut rt, Key::Escape);
    assert_eq!(edits(&rt).last(), Some(&StyleEdit::Preview(None)));
    assert_ne!(fill(&rt), orange, "the preview is gone");

    clear_field(&mut rt);
    type_in(&mut rt, "#ff8800");
    press(&mut rt, Key::Enter);
    assert_eq!(edits(&rt).last(), Some(&token("accent", "#ff8800")));
    assert_eq!(fill(&rt), orange);
    assert_eq!(words(&rt, "inspect-style-from-$accent"), "you");
    assert!(words(&rt, "inspect-style-over-$accent-0").ends_with("  theme"));
    // One of the colours that are worked out followed.
    let clear = at(&rt, "inspect-style-clear-$accent");
    click(&mut rt, clear);
    assert_eq!(edits(&rt).last(), Some(&token("accent", "")));
    assert_eq!(words(&rt, "inspect-style-from-$accent"), "theme");
    assert!(sets(&rt).is_empty());
    assert_eq!(text_of(&rt), RUST);
}

#[test]
fn a_colour_goes_with_the_sliders_and_never_leads_back_to_itself() {
    let mut rt = styling();
    let colours = at(&rt, "inspect-colours");
    click(&mut rt, colours);
    type_in(&mut rt, "$brand");
    // There is none, so the only line offers to make one.
    press(&mut rt, Key::Enter);
    assert!(matches!(
        edits(&rt).last(),
        Some(StyleEdit::SetToken { name, value }) if name == "brand" && value.starts_with('#')
    ));
    let before = edits(&rt).len();
    clear_field(&mut rt);
    type_in(&mut rt, "$brand");
    press(&mut rt, Key::Enter);
    let after = edits(&rt);
    let own = |edit: &StyleEdit| {
        matches!(edit, StyleEdit::PreviewToken { value, .. } | StyleEdit::SetToken { value, .. }
            if value.starts_with("$brand"))
    };
    assert!(!after[before..].iter().any(own), "{after:?}");
    assert!(
        !shown(&rt, "inspect-style-token-brand"),
        "not on offer either"
    );

    let accent = at(&rt, "inspect-style-token-accent");
    click(&mut rt, accent);
    assert_eq!(edits(&rt).last(), Some(&token("brand", "$accent")));
    let [x, y, w, h] = rect(&rt, "inspect-style-tone-opacity");
    click(&mut rt, (x + w * 0.5, y + h / 2.0));
    assert_eq!(edits(&rt).last(), Some(&token("brand", "$accent/50")));
    // A rule can use it at once.
    choose_status(&mut rt);
    let color = at(&rt, "inspect-style-color-fg");
    click(&mut rt, color);
    let brand = at(&rt, "inspect-style-token-brand");
    click(&mut rt, brand);
    assert_eq!(sets(&rt).last().unwrap().fg, "$brand");
}

#[test]
fn the_colours_and_the_sliders_work_without_a_mouse() {
    let mut rt = styling();
    // Shift may be held here too.
    press(&mut rt, Key::Text("C".into()));
    type_in(&mut rt, "accent");
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Up);
    press(&mut rt, Key::Enter);
    for _ in 0..40 {
        press(&mut rt, Key::Tab);
        let focused = rt.elements().into_iter().find(|e| e.focused);
        let key = focused.and_then(|e| e.key).unwrap_or_default();
        if key == "inspect-style-tone-lightness" {
            break;
        }
    }
    let changes = |rt: &Runtime<UiState>| {
        let all = edits(rt).into_iter();
        all.filter(StyleEdit::commits).count()
    };
    press(&mut rt, Key::Right);
    press(&mut rt, Key::Right);
    assert_eq!(changes(&rt), 2);
    // Back out: the editor, the list, the card, the mode.
    press(&mut rt, Key::Escape);
    assert!(!shown(&rt, "inspect-style-editor"));
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Enter);
    assert!(shown(&rt, "inspect-style-editor"), "the arrows go on");
    for left in ["inspect-style-list", "inspect-shield"] {
        press(&mut rt, Key::Escape);
        assert!(shown(&rt, left), "{left}");
    }
    assert!(!shown(&rt, "inspect-style-card"));
    press(&mut rt, Key::Escape);
    assert!(!shown(&rt, "inspect-shield"));
}

#[test]
fn undo_is_for_the_latest_change_of_the_person() {
    let mut rt = styling();
    let change = |yours| LiveChangeView {
        id: 7,
        module: String::new(),
        client: "you".into(),
        note: "$accent #ff8800".into(),
        generation: 0,
        state: LiveChangeState::Applied,
        yours,
    };
    let undone = |rt: &Runtime<UiState>| {
        let mut all = host(rt).commands().iter();
        all.any(|c| matches!(c, UiCommand::Live(LiveCmd::Undo { to: None })))
    };
    for yours in [false, true] {
        host_mut(&mut rt).set_live(Some(LiveUi {
            changes: vec![change(yours)],
            ..LiveUi::default()
        }));
        press(&mut rt, Key::Text("c".into()));
        settle(&mut rt);
        let undo = at(&rt, "inspect-style-undo");
        click(&mut rt, undo);
        assert_eq!(undone(&rt), yours);
        press(&mut rt, Key::Escape);
    }
}

/// Whether `key` lies wholly inside the scrolling frame `frame`.
fn in_sight(rt: &Runtime<UiState>, key: &str, frame: &str) -> bool {
    let (inner, outer) = (rect(rt, key), rect(rt, frame));
    inner[1] >= outer[1] - 0.5 && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
}

#[test]
fn what_the_keyboard_reaches_is_in_sight_in_a_small_window() {
    let mut rt = zeile_ui_rune::build_app(Box::new(editor()), LaunchSpec::default())
        .headless_runtime((900.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    settle(&mut rt);
    chord(&mut rt);
    press(&mut rt, Key::Text("s".into()));
    press(&mut rt, Key::Text("c".into()));
    // Well below the first screenful.
    press(&mut rt, Key::PageDown);
    press(&mut rt, Key::PageDown);
    press(&mut rt, Key::Enter);
    settle(&mut rt);
    assert!(in_sight(&rt, "inspect-style-editor", "inspect-style-list"));

    press(&mut rt, Key::Text("/".into()));
    press(&mut rt, Key::Escape);
    press(&mut rt, Key::Escape);
    press(&mut rt, Key::Escape);
    chord(&mut rt);
    press(&mut rt, Key::Text("s".into()));
    press(&mut rt, Key::Text("/".into()));
    type_in(&mut rt, "completion:");
    clear_field(&mut rt);
    type_in(&mut rt, "completion.row");
    press(&mut rt, Key::Enter);
    let color = at(&rt, "inspect-style-color-fg");
    click(&mut rt, color);
    let mut reached = Vec::new();
    for _ in 0..80 {
        press(&mut rt, Key::Tab);
        let focused = rt.elements().into_iter().find(|e| e.focused);
        let Some(key) = focused.and_then(|e| e.key) else {
            continue;
        };
        if key.contains("-tone-") || key.contains("-number-") || key.contains("-color-") {
            assert!(in_sight(&rt, &key, "inspect-style-values"), "{key}");
            reached.push(key);
        }
        if reached
            .iter()
            .any(|key| key.ends_with("italic") || key.ends_with("weight"))
        {
            break;
        }
    }
    assert!(
        reached.iter().any(|key| key.ends_with("tone-opacity")),
        "{reached:?}"
    );
    assert!(
        reached.iter().any(|key| key.ends_with("number-weight")),
        "{reached:?}"
    );
}

/// The page with the colours, where a config added some.
fn colours_with(added: &[(&str, &str)]) -> Runtime<UiState> {
    let mut rt = styling();
    let tokens = added.iter().map(|(n, v)| ((*n).into(), (*v).into()));
    host_mut(&mut rt).set_style(vec![StyleLayer {
        owner: StyleOwner::Config,
        sheet: Arc::new(StyleSheet {
            tokens: tokens.collect(),
            ..StyleSheet::default()
        }),
    }]);
    press(&mut rt, Key::Text("c".into()));
    rt
}

#[test]
fn a_colour_found_by_its_value_stays_while_the_value_changes() {
    // The second search also finds `$accent` and two more by their names.
    for (value, search, above) in [("#123456", "#123456", 0), ("#acc123", "acc", 3)] {
        let mut rt = colours_with(&[("brand", value)]);
        type_in(&mut rt, search);
        for _ in 0..above {
            press(&mut rt, Key::Down);
        }
        press(&mut rt, Key::Enter);
        clear_field(&mut rt);
        type_in(&mut rt, "#ff8800");
        assert!(shown(&rt, "inspect-style-colour-brand"), "{search}");
        press(&mut rt, Key::Enter);
        assert_eq!(edits(&rt).last(), Some(&token("brand", "#ff8800")));
    }
}

#[test]
fn a_new_search_lets_go_of_the_open_colour() {
    let mut rt = colours_with(&[("brand", "#123456"), ("other", "#654321")]);
    type_in(&mut rt, "#123456");
    press(&mut rt, Key::Enter);
    let search = at(&rt, "inspect-style-search");
    click(&mut rt, search);
    clear_field(&mut rt);
    type_in(&mut rt, "#654321");
    assert!(!shown(&rt, "inspect-style-colour-brand"));
    press(&mut rt, Key::Enter);
    clear_field(&mut rt);
    type_in(&mut rt, "#ff8800");
    press(&mut rt, Key::Enter);
    assert_eq!(edits(&rt).last(), Some(&token("other", "#ff8800")));
}

#[test]
fn a_search_that_hides_the_open_colour_closes_it_with_its_preview() {
    let mut rt = colours_with(&[("brand", "#123456")]);
    type_in(&mut rt, "#123456");
    press(&mut rt, Key::Enter);
    clear_field(&mut rt);
    type_in(&mut rt, "#ff8800");
    assert_eq!(edits(&rt).last(), Some(&preview("brand", "#ff8800")));
    let search = at(&rt, "inspect-style-search");
    click(&mut rt, search);
    clear_field(&mut rt);
    type_in(&mut rt, "accent");
    assert_eq!(edits(&rt).last(), Some(&StyleEdit::Preview(None)));
    // The first search again finds the colour, but does not open it.
    clear_field(&mut rt);
    type_in(&mut rt, "#123456");
    assert!(shown(&rt, "inspect-style-colour-brand"));
    assert!(!shown(&rt, "inspect-style-field"));
}

#[test]
fn the_hint_fits_into_the_smallest_window() {
    let host = SimpleHost::new(Workspace::with_text(RUST));
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime((420.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    settle(&mut rt);
    let inside = |rt: &Runtime<UiState>, keys: &[&str]| {
        for key in keys {
            let [x, y, w, h] = rect(rt, key);
            assert!(x >= 0.0 && x + w <= 420.0, "{key}: x {x}, width {w}");
            assert!(y >= 0.0 && y + h <= 400.0, "{key}: y {y}, height {h}");
        }
    };
    chord(&mut rt);
    let views = ["inspect-view-source", "inspect-view-style"];
    inside(&rt, &["inspect-banner"]);
    inside(&rt, &views);
    press(&mut rt, Key::Text("s".into()));
    inside(
        &rt,
        &["inspect-banner", "inspect-all-parts", "inspect-colours"],
    );
    inside(&rt, &views);
}

/// What the card took out of `config.mr`.
fn unset(rt: &Runtime<UiState>) -> Vec<StyleSheet> {
    let commands = host(rt).commands().iter();
    commands
        .filter_map(|c| match c {
            UiCommand::Live(LiveCmd::Unset(patch)) => Some((**patch).clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn values_of_the_config_can_be_removed_and_the_button_says_from_where() {
    let mut rt = styling();
    choose_status(&mut rt);
    let label = |rt: &Runtime<UiState>, key: &str| {
        let mut all = rt.elements().into_iter();
        let e = all.find(|e| e.key.as_deref() == Some(key));
        e.and_then(|e| e.label).unwrap_or_default()
    };
    // A value that a plugin covers is still one of the config.
    for prop in ["bg", "height"] {
        let key = format!("inspect-style-unset-{prop}");
        assert_eq!(label(&rt, &key), format!("Remove {prop} from config.mr"));
    }
    assert!(!shown(&rt, "inspect-style-unset-fg"));
    let remove = at(&rt, "inspect-style-unset-bg");
    click(&mut rt, remove);
    let mut bg = rule("status", "", &[]);
    bg.clear.push("bg".into());
    assert_eq!(unset(&rt)[0].rules, [bg]);
    assert_eq!(words(&rt, "inspect-style-from-bg"), "");
    let remove = at(&rt, "inspect-style-unset-rule");
    click(&mut rt, remove);
    assert_eq!(unset(&rt)[1].rules, [rule("status", "", &[])]);
    assert!(!shown(&rt, "inspect-style-unset-rule"), "nothing is left");
    assert!(sets(&rt).is_empty(), "nothing of the person's own changed");

    let mut rt = colours_with(&[("brand", "#123456")]);
    type_in(&mut rt, "accent");
    press(&mut rt, Key::Enter);
    assert!(!shown(&rt, "inspect-style-unset-$accent"));
    press(&mut rt, Key::Escape);
    clear_field(&mut rt);
    type_in(&mut rt, "brand");
    press(&mut rt, Key::Enter);
    let remove = at(&rt, "inspect-style-unset-$brand");
    click(&mut rt, remove);
    let gone = [("brand".to_owned(), String::new())].into();
    assert_eq!(unset(&rt)[0].tokens, gone);
}

#[test]
fn a_pause_locks_the_config_too() {
    let mut rt = styling();
    host_mut(&mut rt).set_live(Some(LiveUi {
        paused: true,
        ..LiveUi::default()
    }));
    choose_status(&mut rt);
    assert!(!shown(&rt, "inspect-style-unset-bg"));
    assert!(!shown(&rt, "inspect-style-unset-rule"));
}
