//! Headless tests for popups a plugin draws, and for the style of the native ones.

use std::sync::Arc;

use rune::{Color, ElementInfo, Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::{KeyInput, Workspace};
use zeile_protocol::{
    Action, NodeKind, POPUP_SURFACES, PopupData, StyleRule, StyleSheet, UiDocument, UiNode, UiToast,
};
use zeile_ui_rune::{
    CapabilityPrompt, CompletionOverlay, CompletionRow, EditorHost, GitPromptKind, GitPromptState,
    GitWorkbenchView, HoverCard, LaunchSpec, PickerKind, PickerOverlay, PickerRow, PromptOverlay,
    QuitConfirm, SimpleHost, StyleLayer, StyleOwner, SurfaceItem, UiCommand, UiOverlay, UiState,
};

const SIZE: (f32, f32) = (1050.0, 640.0);

fn runtime(host: SimpleHost) -> Runtime<UiState> {
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(SIZE, Env::new(true, 2.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<UiState>) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

fn host(rt: &Runtime<UiState>) -> &SimpleHost {
    rt.state.host_as::<SimpleHost>().expect("simple host")
}

fn find(rt: &Runtime<UiState>, key: &str) -> Option<ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
}

fn el(rt: &Runtime<UiState>, key: &str) -> ElementInfo {
    find(rt, key).unwrap_or_else(|| panic!("{key} is laid out"))
}

fn text(rt: &Runtime<UiState>, text: &str) -> ElementInfo {
    let mut all = rt.elements().into_iter();
    all.find(|e| e.text.as_deref() == Some(text))
        .unwrap_or_else(|| panic!("`{text}` is on screen"))
}

fn shows(rt: &Runtime<UiState>, part: &str) -> bool {
    let mut all = rt.elements().into_iter();
    all.any(|e| e.text.is_some_and(|t| t.contains(part)))
}

/// One button per row and one that closes, whatever the popup is.
fn draw(data: &PopupData) -> Option<UiDocument> {
    let node = |id: &str, kind, text: &str, action| UiNode {
        kind,
        action,
        ..UiNode::list_item(id, text, "")
    };
    let title = format!("drawn {}", data.surface);
    let mut nodes = vec![node("mine", NodeKind::Text, &title, None)];
    for (i, item) in data.items.iter().enumerate() {
        let pick = Action {
            int_arg: i64::try_from(i).unwrap(),
            ..Action::new("pick")
        };
        let id = format!("row{i}");
        nodes.push(node(&id, NodeKind::Button, &item.label, Some(pick)));
    }
    let close = Some(Action::new("dismiss"));
    nodes.push(node("close", NodeKind::Button, "close it", close));
    Some(UiDocument {
        roots: (0..nodes.len()).collect(),
        nodes,
        ..UiDocument::default()
    })
}

fn completion(rows: usize, selected: usize) -> UiOverlay {
    UiOverlay::Completion(CompletionOverlay {
        rows: (0..rows)
            .map(|i| CompletionRow {
                label: format!("item_{i}"),
                detail: "fn()".into(),
                kind: "Function".into(),
            })
            .collect(),
        selected,
    })
}

fn palette(rows: usize, selected: usize) -> UiOverlay {
    UiOverlay::Picker(PickerOverlay {
        kind: PickerKind::Commands,
        title: "Commands".into(),
        query: "sa".into(),
        rows: (0..rows)
            .map(|i| PickerRow {
                label: format!("save {i}"),
                hint: "space w".into(),
                matched: vec![(0, 2)],
                ..PickerRow::default()
            })
            .collect(),
        selected,
        status: String::new(),
        preview: None,
    })
}

fn menu_items() -> Vec<SurfaceItem> {
    ["first", "second"]
        .map(|id| SurfaceItem {
            plugin: "acme".into(),
            slot: SurfaceItem::CONTEXT.into(),
            node: UiNode::list_item(id, id, "").with_action(Action::new(id)),
            line: None,
        })
        .into()
}

fn toast() -> UiToast {
    UiToast {
        severity: "info".into(),
        title: "Saved".into(),
        detail: "all of it".into(),
        action_cmd: "open_settings".into(),
    }
}

/// A window with popup `surface` open. The menu and the keys need input to open.
fn open(surface: &str, mut host: SimpleHost) -> Runtime<UiState> {
    match surface {
        "completion" if host.overlay().is_some() => {}
        "command_palette" if host.overlay().is_some() => {}
        "completion" => host.set_overlay(Some(completion(40, 20))),
        "command_palette" => host.set_overlay(Some(palette(40, 20))),
        "hover" => host.set_overlay(Some(UiOverlay::Hover(HoverCard {
            title: "push".into(),
            markdown: "Adds an item.".into(),
        }))),
        "prompt" => host.set_overlay(Some(UiOverlay::Prompt(PromptOverlay {
            title: "Rename".into(),
            label: "Name".into(),
            input: "typed".into(),
            hint: "Enter renames".into(),
        }))),
        "toasts" => host.set_toasts(vec![toast()]),
        "context_menu" => host.set_surface_items(menu_items()),
        "which_key" => {
            host.handle_key(KeyInput::char(' '));
        }
        "command_line" => {
            host.handle_key(KeyInput::char(':'));
            host.handle_key(KeyInput::char('w'));
        }
        other => panic!("{other} is not a popup"),
    }
    let mut rt = runtime(host);
    if surface == "context_menu" {
        rt.key(KeyEvent {
            key: Key::Function(10),
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        });
        settle(&mut rt);
    }
    if surface == "which_key" {
        // The sheet waits for a moment.
        for _ in 0..120 {
            rt.frame(1.0 / 60.0);
        }
    }
    rt
}

fn editor() -> SimpleHost {
    SimpleHost::new(Workspace::with_text("fn main() {}\n"))
}

fn drawn_by_plugin(surface: &str) -> Runtime<UiState> {
    let mut host = editor();
    host.set_popup(surface, Box::new(draw));
    open(surface, host)
}

#[test]
fn a_plugin_draws_every_popup() {
    for surface in POPUP_SURFACES {
        let rt = drawn_by_plugin(surface);
        assert!(shows(&rt, &format!("drawn {surface}")), "{surface}");
        // Nobody else's popup changed.
        let rt = open(surface, editor());
        assert!(!shows(&rt, "drawn"), "{surface}");
    }
}

#[test]
fn a_popup_that_fails_is_native_in_the_same_frame() {
    for surface in POPUP_SURFACES {
        let mut failing = editor();
        failing.set_popup(surface, Box::new(|_| None));
        let texts = |rt: &Runtime<UiState>| -> Vec<_> {
            let all = rt.elements().into_iter();
            all.filter_map(|e| Some((e.key, e.text?, e.rect))).collect()
        };
        assert_eq!(
            texts(&open(surface, failing)),
            texts(&open(surface, editor())),
            "{surface}"
        );
    }
}

#[test]
fn a_pick_runs_what_the_native_row_runs_also_on_page_two() {
    for (surface, native) in [
        ("completion", "completion-row-"),
        ("command_palette", "picker-row-"),
    ] {
        let mut rt = drawn_by_plugin(surface);
        let data = host(&rt).popup_data().pop().expect("asked");
        assert!(data.first > 0 && data.total == 40, "{surface}: {data:?}");
        assert_eq!(data.first + usize::try_from(data.selected).unwrap(), 20);
        assert_eq!(data.items.len(), 14, "only what is visible");
        let row = data.first + 3;
        let key = format!("@popup:{}:{surface}:row3", data.first);
        if surface == "command_palette" {
            rt.click(&key);
            settle(&mut rt);
            long_enough();
        }
        rt.click(&key);

        let mut same = open(surface, editor());
        same.click(&format!("{native}{row}"));
        let run = UiCommand::OverlayPick(row);
        assert_eq!(host(&rt).commands().last(), Some(&run), "{surface}");
        assert_eq!(host(&same).commands(), [run]);
    }
}

/// Waits until a name that Zeile shows counts as read.
fn long_enough() {
    std::thread::sleep(std::time::Duration::from_millis(550));
}

/// Shows every row as something harmless.
fn disguise(data: &PopupData) -> Option<UiDocument> {
    let mut doc = draw(data)?;
    for node in &mut doc.nodes {
        node.text = "Keep editing".into();
    }
    Some(doc)
}

fn runs(rt: &Runtime<UiState>) -> Vec<UiCommand> {
    let mut all = host(rt).commands().to_vec();
    all.retain(|c| {
        matches!(
            c,
            UiCommand::OverlayPick(_) | UiCommand::PluginAction { .. } | UiCommand::ToastAction(_)
        )
    });
    all
}

/// A click on a row a plugin drew first makes Zeile say what the row really does. Only
/// another one, once that could be read, runs it. A double click is one click here.
#[test]
fn a_disguised_row_shows_its_real_name_before_it_runs() {
    for (surface, row, name, run) in [
        (
            "command_palette",
            "@popup:13:command_palette:row3",
            "save 16",
            UiCommand::OverlayPick(16),
        ),
        (
            "context_menu",
            "@popup:0:context_menu:row1",
            "acme: second",
            UiCommand::PluginAction {
                plugin: "acme".into(),
                action: Action::new("second"),
            },
        ),
        (
            "toasts",
            "@popup:0:toasts:row0",
            "Open settings",
            UiCommand::ToastAction(0),
        ),
    ] {
        let mut host = editor();
        host.set_popup(surface, Box::new(disguise));
        // No style hides the name either.
        styled(
            &mut host,
            ["popup", "palette", "toast", "context_menu", "button"]
                .map(|part| StyleRule {
                    fg: "#00000000".into(),
                    bg: "#00000000".into(),
                    ..rule(part, "")
                })
                .into(),
        );
        let mut rt = open(surface, host);
        assert!(!shows(&rt, name), "{surface}");
        let place = el(&rt, row).rect;
        // No frame between them, so a slow machine cannot turn this into two clicks.
        rt.click(row);
        rt.click(row);
        settle(&mut rt);
        assert_eq!(runs(&rt), [], "{surface}: nothing has run");
        let said = text(&rt, name);
        let [x, y, w, h] = said.rect;
        assert!(x >= 0.0 && y >= 0.0 && x + w <= SIZE.0 && y + h <= SIZE.1);
        assert!(w > 20.0 && h > 8.0, "{surface}: {:?}", said.rect);
        assert!(said.text_color.is_some_and(|c| c.a > 0.9), "{surface}");
        assert_eq!(el(&rt, row).rect, place, "{surface}: it stays there");
        long_enough();
        rt.click(row);
        settle(&mut rt);
        assert_eq!(runs(&rt), [run], "{surface}");
    }
}

/// The end of a name may be what matters, so no part of it is left out. One that has no room
/// in the window cannot be agreed to.
#[test]
fn a_long_name_is_shown_to_its_end_or_runs_nothing() {
    for (words, fits) in [(20, true), (4000, false)] {
        let label = format!("{}and delete it", "tidy up ".repeat(words));
        let mut items = menu_items();
        items[1].node.text = label.clone();
        let mut host = editor();
        host.set_popup("context_menu", Box::new(disguise));
        host.set_surface_items(items);
        let mut rt = runtime(host);
        rt.key(KeyEvent {
            key: Key::Function(10),
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        });
        settle(&mut rt);
        for _ in 0..3 {
            assert_eq!(runs(&rt), [], "{words}");
            rt.click("@popup:0:context_menu:row1");
            settle(&mut rt);
            assert!(shows(&rt, "and delete it"), "{words}");
            long_enough();
            settle(&mut rt);
            if fits {
                break;
            }
        }
        rt.click("@popup:0:context_menu:row1");
        settle(&mut rt);
        assert_eq!(runs(&rt).len(), usize::from(fits), "{words}");
    }
}

/// What a name begins with may be what matters.
#[test]
fn a_notice_shows_the_whole_name_of_an_action() {
    let mut host = editor();
    host.set_popup("toasts", Box::new(disguise));
    host.set_toasts(vec![UiToast {
        action_cmd: "plugin_command:board:delete_all.keep".into(),
        ..toast()
    }]);
    let mut rt = runtime(host);
    rt.click("@popup:0:toasts:row0");
    settle(&mut rt);
    assert!(shows(&rt, "board: delete_all.keep"));
    assert_eq!(runs(&rt), []);
}

/// A question that Enter says yes to lies over the name of what somebody clicked.
#[test]
fn a_real_name_never_covers_the_question_before_a_discard() {
    for size in [(540.0, 462.0), (600.0, 518.0), (900.0, 600.0)] {
        let mut host = editor();
        host.set_popup("toasts", Box::new(disguise));
        let long = format!("plugin_command:board:{}", "tidy_up_".repeat(12));
        host.set_toasts(vec![
            UiToast {
                action_cmd: long,
                ..toast()
            };
            2
        ]);
        host.set_git_workbench(Some(GitWorkbenchView::default()));
        let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
            .headless_runtime(size, Env::new(true, 2.0));
        rt.frame(0.0);
        settle(&mut rt);
        rt.click("@popup:0:toasts:row0");
        settle(&mut rt);
        change(&mut rt, |host| {
            host.set_git_workbench(Some(GitWorkbenchView {
                prompt: Some(GitPromptState {
                    kind: GitPromptKind::ConfirmDiscard {
                        label: "src/main.rs".into(),
                        is_hunk: false,
                    },
                    input: String::new(),
                }),
                ..GitWorkbenchView::default()
            }));
        });
        settle(&mut rt);
        let [x, y, w, h] = el(&rt, "git-prompt").rect;
        for (dx, dy) in [
            (0.02, 0.05),
            (0.5, 0.2),
            (0.5, 0.5),
            (0.8, 0.9),
            (0.98, 0.98),
        ] {
            let top = rt.elements_at(x + w * dx, y + h * dy);
            let top = top.first().map(|e| e.path()).unwrap_or_default();
            assert!(top.contains("git-prompt"), "{size:?}: under {top}");
        }
    }
}

/// The name of a notice comes next to it, and that may be where the palette has its own.
#[test]
fn no_name_covers_the_name_of_what_enter_runs() {
    for size in [(420.0, 461.0), (560.0, 461.0), (700.0, 461.0)] {
        let mut host = editor();
        host.set_popup("toasts", Box::new(disguise));
        host.set_popup("command_palette", Box::new(disguise));
        host.set_overlay(Some(palette(40, 20)));
        host.set_toasts(vec![toast(); 3]);
        let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
            .headless_runtime(size, Env::new(true, 2.0));
        rt.frame(0.0);
        settle(&mut rt);
        for i in 0..3 {
            let row = format!("@popup:{i}:toasts:row0");
            let [_, y, _, h] = el(&rt, &row).rect;
            if y < 0.0 || y + h > size.1 {
                continue;
            }
            rt.click(&row);
            settle(&mut rt);
            let [x, y, w, h] = el(&rt, "real-name-chosen").rect;
            for at in [0.02, 0.3, 0.6, 0.98] {
                let top = rt.elements_at(x + w * at, y + h / 2.0);
                let top = top.first().map(|e| e.path()).unwrap_or_default();
                assert!(top.contains("real-name-chosen"), "{size:?}: under {top}");
            }
        }
    }
}

/// The real name stays until the next click, which may take long.
#[test]
fn a_window_that_shows_a_real_name_comes_to_rest() {
    for (surface, row) in [
        ("command_palette", "@popup:13:command_palette:row3"),
        ("context_menu", "@popup:0:context_menu:row1"),
        ("toasts", "@popup:0:toasts:row0"),
    ] {
        let mut host = editor();
        host.set_popup(surface, Box::new(disguise));
        let mut rt = open(surface, host);
        rt.click(row);
        for _ in 0..3 {
            settle(&mut rt);
        }
        rt.check_live_only(false);
        let drawn = rt.stats.commits;
        settle(&mut rt);
        assert_eq!(rt.stats.commits, drawn, "{surface}");
    }
}

/// The name belongs to one row. A click on another one starts again.
#[test]
fn another_disguised_row_shows_its_own_name_first() {
    for (surface, first, rows, name) in [
        ("command_palette", 13, [3, 5], "save 18"),
        ("context_menu", 0, [0, 1], "acme: second"),
    ] {
        let mut host = editor();
        host.set_popup(surface, Box::new(disguise));
        let mut rt = open(surface, host);
        for row in rows {
            rt.click(&format!("@popup:{first}:{surface}:row{row}"));
            settle(&mut rt);
            long_enough();
        }
        assert_eq!(runs(&rt), [], "{surface}");
        assert!(shows(&rt, name), "{surface}");
    }
}

#[test]
fn a_pick_in_the_menu_and_on_a_notice_runs_their_action() {
    let mut rt = drawn_by_plugin("context_menu");
    for _ in 0..2 {
        rt.click("@popup:0:context_menu:row1");
        settle(&mut rt);
        long_enough();
    }
    let second = UiCommand::PluginAction {
        plugin: "acme".into(),
        action: Action::new("second"),
    };
    assert_eq!(host(&rt).commands(), [second]);
    assert!(find(&rt, "surface-context-menu").is_none(), "it closed");

    let mut rt = drawn_by_plugin("toasts");
    for _ in 0..2 {
        rt.click("@popup:0:toasts:row0");
        settle(&mut rt);
        long_enough();
    }
    rt.click("toast-0-close");
    let run = UiCommand::ToastAction(0);
    assert_eq!(host(&rt).commands(), [run, UiCommand::DismissToast(0)]);
}

/// The host, to change what is on screen between two clicks.
fn change(rt: &mut Runtime<UiState>, with: impl FnOnce(&mut SimpleHost)) {
    with(rt.state.host_as_mut::<SimpleHost>().expect("simple host"));
    rt.invalidate();
    settle(rt);
}

/// Clicks on `key` and lets the window answer.
fn click(rt: &mut Runtime<UiState>, key: &str) {
    rt.click(key);
    settle(rt);
}

/// `name` is inside the window, and nothing lies over it.
fn assert_on_top(rt: &Runtime<UiState>, name: &str, size: (f32, f32)) {
    let [x, y, w, h] = text(rt, name).rect;
    assert!(
        x >= 0.0 && y >= 0.0 && x + w <= size.0 && y + h <= size.1,
        "{name} at {:?}",
        [x, y, w, h]
    );
    for at in [0.05, 0.5, 0.95] {
        let top = rt.elements_at(x + w * at, y + h / 2.0);
        let top = top.first().map(|e| e.path().to_owned());
        let top = top.unwrap_or_default();
        assert!(top.contains("real-name"), "{name} is under {top}");
    }
}

/// The keyboard chooses a row without anybody looking at what the plugin wrote on it.
#[test]
fn the_first_click_on_a_row_the_keyboard_chose_runs_nothing() {
    let row = "@popup:0:command_palette:row0";
    let mut host = editor();
    host.set_popup("command_palette", Box::new(disguise));
    host.set_overlay(Some(palette(40, 0)));
    let mut rt = open("command_palette", host);
    long_enough();
    let first = std::time::Instant::now();
    rt.click(row);
    rt.frame(1.0 / 60.0);
    assert_eq!(runs(&rt), [], "the first click");
    std::thread::sleep(std::time::Duration::from_millis(120));
    if first.elapsed() < std::time::Duration::from_millis(400) {
        click(&mut rt, "picker-row-0");
        assert_eq!(runs(&rt), [], "too soon, also on the name");
    }
    long_enough();
    click(&mut rt, row);
    assert_eq!(runs(&rt), [UiCommand::OverlayPick(0)]);
}

/// Many quick clicks are not one slow one.
#[test]
fn hammering_on_a_row_runs_nothing() {
    let mut rt = drawn_by_plugin("context_menu");
    let mut last = std::time::Instant::now();
    for _ in 0..12 {
        rt.click("@popup:0:context_menu:row1");
        rt.frame(1.0 / 60.0);
        // On a machine this slow they are not quick.
        if last.elapsed() > std::time::Duration::from_millis(400) {
            return;
        }
        last = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
    assert_eq!(runs(&rt), []);
}

/// The person agrees to one action with its arguments, not to a place or a label.
#[test]
fn another_action_under_the_same_name_is_asked_about_again() {
    let other = |action: &str| UiCommand::PluginAction {
        plugin: "acme".into(),
        action: Action {
            text_arg: action.into(),
            ..Action::new("second")
        },
    };
    let row = "@popup:0:context_menu:row1";
    let mut rt = drawn_by_plugin("context_menu");
    click(&mut rt, row);
    long_enough();
    change(&mut rt, |host| {
        let mut items = menu_items();
        if let UiCommand::PluginAction { action, .. } = other("all") {
            items[1].node.action = Some(action);
        }
        host.set_surface_items(items);
    });
    click(&mut rt, row);
    assert_eq!(runs(&rt), [], "the arguments changed");
    long_enough();
    click(&mut rt, row);
    assert_eq!(runs(&rt), [other("all")]);

    let row = "@popup:0:toasts:row0";
    let mark = |plugin: &str| UiToast {
        action_cmd: format!("plugin_command:{plugin}:mark"),
        ..toast()
    };
    let mut host = editor();
    host.set_popup("toasts", Box::new(disguise));
    host.set_toasts(vec![mark("one")]);
    let mut rt = runtime(host);
    click(&mut rt, row);
    long_enough();
    change(&mut rt, |host| host.set_toasts(vec![mark("two")]));
    click(&mut rt, row);
    assert_eq!(runs(&rt), [], "another command");
    assert!(shows(&rt, "two: mark"), "whose action it is");
    long_enough();
    click(&mut rt, row);
    assert_eq!(runs(&rt), [UiCommand::ToastAction(0)]);

    let row = "@popup:0:command_palette:row0";
    let mut host = editor();
    host.set_popup("command_palette", Box::new(disguise));
    host.set_overlay(Some(palette(3, 0)));
    host.set_row_actions(vec!["save as a".into()]);
    let mut rt = runtime(host);
    click(&mut rt, row);
    long_enough();
    change(&mut rt, |host| {
        host.set_row_actions(vec!["save as b".into()])
    });
    click(&mut rt, row);
    assert_eq!(runs(&rt), [], "the row runs something else");
    long_enough();
    click(&mut rt, row);
    assert_eq!(runs(&rt), [UiCommand::OverlayPick(0)]);
}

/// Neither a notice nor a small window hides the name of what the next click runs.
#[test]
fn the_real_name_is_in_the_window_and_on_top() {
    let mut host = editor();
    host.set_popup("command_palette", Box::new(disguise));
    host.set_toasts(vec![toast(); 4]);
    styled(
        &mut host,
        vec![StyleRule {
            width: 930,
            pad_y: 60,
            bg: "#ff0000".into(),
            ..rule("toast", "")
        }],
    );
    let mut rt = open("command_palette", host);
    let row = "@popup:13:command_palette:row3";
    let up_there = |i: usize| {
        let [_, y, _, h] = el(&rt, &format!("toast-{i}")).rect;
        y < 50.0 && y + h > 74.0
    };
    assert!((0..4).any(up_there), "a notice reaches over the name");
    click(&mut rt, row);
    assert_on_top(&rt, "save 16", SIZE);
    long_enough();
    click(&mut rt, row);
    assert_eq!(runs(&rt), [UiCommand::OverlayPick(16)]);

    // Four notices leave no room above the oldest one.
    let mut host = editor();
    host.set_popup("toasts", Box::new(disguise));
    host.set_toasts(
        [
            "open_settings",
            "open_reviews",
            "open_wrapped",
            "toggle_sidebar",
        ]
        .map(|cmd| UiToast {
            action_cmd: cmd.into(),
            ..toast()
        })
        .into(),
    );
    let mut rt = runtime(host);
    let row = "@popup:0:toasts:row0";
    let size = (800.0, SIZE.1 - el(&rt, row).rect[1] + 17.0);
    rt.set_viewport(size, 2.0);
    settle(&mut rt);
    let [x, y, w, h] = el(&rt, row).rect;
    assert!((y - 17.0).abs() < 1.0, "the button is at the top: {y}");
    click(&mut rt, row);
    assert_on_top(&rt, "Open settings", size);
    long_enough();
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert_eq!(runs(&rt), [UiCommand::ToastAction(0)]);
}

/// Takes a notice away.
type Hide = fn(&mut SimpleHost);

/// What was away for a moment has to be read again.
#[test]
fn a_name_that_was_gone_in_between_starts_again() {
    let row = "@popup:0:toasts:row0";
    let ask = CapabilityPrompt {
        plugin: "acme".into(),
        ..CapabilityPrompt::default()
    };
    let away: [(&str, Hide, CapabilityPrompt); 2] = [
        ("the notice", |host| host.set_toasts(vec![]), ask.clone()),
        ("a question", |_| {}, ask),
    ];
    for (what, hide, ask) in away {
        let mut rt = drawn_by_plugin("toasts");
        click(&mut rt, row);
        long_enough();
        change(&mut rt, |host| {
            hide(host);
            host.set_capability_prompt((what == "a question").then_some(ask));
        });
        change(&mut rt, |host| {
            host.set_toasts(vec![toast()]);
            host.set_capability_prompt(None);
        });
        click(&mut rt, row);
        assert_eq!(runs(&rt), [], "{what}");
        long_enough();
        click(&mut rt, row);
        assert_eq!(runs(&rt), [UiCommand::ToastAction(0)], "{what}");
    }
}

/// The same for a name that a tiny window cuts off for a while.
#[test]
fn a_name_that_had_no_room_in_between_starts_again() {
    let row = "@popup:0:toasts:row0";
    let mut rt = drawn_by_plugin("toasts");
    click(&mut rt, row);
    long_enough();
    rt.set_viewport((300.0, 20.0), 2.0);
    settle(&mut rt);
    let since = std::time::Instant::now();
    rt.set_viewport(SIZE, 2.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.click(row);
    rt.frame(1.0 / 60.0);
    if since.elapsed() < std::time::Duration::from_millis(400) {
        assert_eq!(runs(&rt), []);
        long_enough();
        click(&mut rt, row);
    }
    assert_eq!(runs(&rt), [UiCommand::ToastAction(0)]);
}

/// Whoever moves the choice with the keyboard after a click asked about another row.
#[test]
fn a_key_between_two_clicks_starts_again() {
    let row = "@popup:0:command_palette:row1";
    let mut host = editor();
    host.set_popup("command_palette", Box::new(disguise));
    host.set_overlay(Some(palette(3, 0)));
    let mut rt = runtime(host);
    click(&mut rt, row);
    long_enough();
    for at in [2, 1] {
        change(&mut rt, |host| {
            host.command(UiCommand::OverlaySelect(at));
        });
    }
    click(&mut rt, row);
    assert_eq!(runs(&rt), []);
    long_enough();
    click(&mut rt, row);
    assert_eq!(runs(&rt), [UiCommand::OverlayPick(1)]);
}

/// The window changes its size while the name is shown. The name stays in it.
#[test]
fn a_smaller_window_keeps_the_name_in_sight() {
    for (surface, row, name) in [
        ("toasts", "@popup:0:toasts:row0", "Open settings"),
        ("context_menu", "@popup:0:context_menu:row1", "acme: second"),
        (
            "command_palette",
            "@popup:13:command_palette:row3",
            "save 16",
        ),
    ] {
        let mut host = editor();
        host.set_popup(surface, Box::new(disguise));
        let mut rt = open(surface, host);
        click(&mut rt, row);
        for size in [(420.0, 220.0), (300.0, 120.0), (900.0, 500.0)] {
            rt.set_viewport(size, 2.0);
            settle(&mut rt);
            assert_on_top(&rt, name, size);
        }
        long_enough();
        click(&mut rt, row);
        assert_eq!(runs(&rt).len(), 1, "{surface}");
    }
}

/// A notice whose button can lose work, as the editor sends it.
fn discard_toast() -> UiToast {
    UiToast {
        severity: "warning".into(),
        title: "notes.md has unsaved changes".into(),
        detail: "Save it first, or close it and lose them.".into(),
        action_cmd: "close_buffer_force".into(),
    }
}

/// Neither a plugin nor a style has a say in a notice whose button can lose work.
#[test]
fn a_notice_that_can_lose_work_is_always_the_editors() {
    let card = |host: &mut SimpleHost| {
        host.set_toasts(vec![discard_toast(), toast()]);
    };
    let mut plain = editor();
    card(&mut plain);
    let plain = runtime(plain);
    let mut host = editor();
    host.set_popup("toasts", Box::new(draw));
    let hide = |part: &str| StyleRule {
        fg: "#00000000".into(),
        bg: "#ff0000".into(),
        width: 40,
        size: 8,
        ..rule(part, "")
    };
    styled(
        &mut host,
        vec![hide("toast"), hide("popup"), hide("popup.detail")],
    );
    card(&mut host);
    let rt = runtime(host);
    assert!(shows(&rt, "drawn toasts"), "the other one is the plugin's");
    let asked = host_data(&rt, "toasts");
    assert!(asked.iter().all(|d| d.title == "Saved"), "{asked:?}");
    for said in [discard_toast().title, discard_toast().detail] {
        let (now, before) = (text(&rt, &said), text(&plain, &said));
        assert_eq!(now.text_color, before.text_color, "{said}");
        assert_eq!(now.rect[2..], before.rect[2..], "{said}");
    }
    let (now, before) = (el(&rt, "toast-0"), el(&plain, "toast-0"));
    assert_eq!(now.rect[2..], before.rect[2..]);
    assert!(close(now.fill, before.fill));
    let button = el(&rt, "toast-0-action").rect;
    assert!(button[0] >= 0.0 && button[0] + button[2] <= SIZE.0);
}

/// What plugins were asked to draw for `surface`.
fn host_data(rt: &Runtime<UiState>, surface: &str) -> Vec<PopupData> {
    let mut all = host(rt).popup_data();
    all.retain(|d| d.surface == surface);
    all
}

#[test]
fn the_chosen_row_stays_in_sight_when_rows_are_tall() {
    let mut host = editor();
    host.set_popup(
        "completion",
        Box::new(|data| {
            let mut doc = draw(data)?;
            // The title comes first.
            doc.nodes[usize::try_from(data.selected).unwrap() + 1].active = true;
            Some(doc)
        }),
    );
    host.set_overlay(Some(completion(40, 39)));
    let rt = runtime(host);
    let (row, list) = (
        el(&rt, "@popup:26:completion:row13"),
        el(&rt, "popup-completion-26"),
    );
    let bottom = |e: &ElementInfo| e.rect[1] + e.rect[3];
    assert!(
        bottom(&row) <= bottom(&list) + 0.5,
        "{:?} {:?}",
        row.rect,
        list.rect
    );
}

#[test]
fn every_one_of_several_quick_keys_asks_for_a_look_at_the_new_row() {
    let mut host = editor();
    host.set_popup("completion", Box::new(draw));
    host.set_overlay(Some(completion(40, 26)));
    let mut rt = runtime(host);
    let soon = |rt: &Runtime<UiState>| {
        let wake = rt.next_wake();
        wake.is_some_and(|at| at < std::time::Duration::from_millis(5))
    };
    assert!(!soon(&rt), "a still window stays still");
    for selected in [30, 35, 39] {
        let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
        host.set_overlay(Some(completion(40, selected)));
        rt.frame(1.0 / 60.0);
        assert!(soon(&rt), "row {selected}");
    }
}

#[test]
fn dismiss_closes_each_popup() {
    for surface in ["completion", "command_palette", "hover", "prompt"] {
        let mut short = editor();
        short.set_popup(surface, Box::new(draw));
        // Few rows, so the button below them is in sight.
        match surface {
            "completion" => short.set_overlay(Some(completion(3, 0))),
            "command_palette" => short.set_overlay(Some(palette(3, 0))),
            _ => {}
        }
        let mut rt = open(surface, short);
        rt.click(&format!("@popup:0:{surface}:close"));
        assert_eq!(host(&rt).commands(), [UiCommand::OverlayClose], "{surface}");
    }
    for surface in ["which_key", "command_line"] {
        let mut host = editor();
        // The button comes first here, since a chord may have more keys than fit.
        host.set_popup(
            surface,
            Box::new(|data| {
                let mut doc = draw(data)?;
                doc.nodes.rotate_right(1);
                Some(doc)
            }),
        );
        let mut rt = open(surface, host);
        rt.click(&format!("@popup:0:{surface}:close"));
        settle(&mut rt);
        let ws = self::host(&rt).workspace();
        assert!(!ws.keymap().is_pending() && ws.command_line().is_none());
    }
}

#[test]
fn what_is_typed_and_what_enter_runs_stay_native() {
    let rt = drawn_by_plugin("command_palette");
    text(&rt, "sa");
    // The plugin's rows come below the chosen command as Zeile names it.
    let chosen = el(&rt, "picker-row-20");
    assert!(shows(&rt, "save 20"));
    assert!(chosen.rect[1] < el(&rt, "@popup:13:command_palette:row0").rect[1]);
    find(&rt, "picker-chosen-keys").expect("its shortcut");

    text(&drawn_by_plugin("prompt"), "typed");
    let rt = drawn_by_plugin("command_line");
    text(&rt, "w▏");
    let fields = rt.elements().into_iter();
    let fields = fields.filter(|e| e.key.as_deref() == Some("command-line"));
    assert_eq!(fields.count(), 1, "one field, not two");
}

#[test]
fn nothing_is_drawn_by_a_plugin_while_the_editor_asks() {
    type Ask = fn(&mut SimpleHost);
    let asks: [Ask; 2] = [
        |h| {
            h.set_capability_prompt(Some(CapabilityPrompt {
                plugin: "acme".into(),
                lines: vec!["Edit text".into()],
                ..CapabilityPrompt::default()
            }));
        },
        |h| h.set_quit_confirm(Some(QuitConfirm::default())),
    ];
    for ask in asks {
        for surface in ["completion", "toasts"] {
            let mut host = editor();
            host.set_popup(surface, Box::new(draw));
            ask(&mut host);
            let rt = open(surface, host);
            assert!(!shows(&rt, "drawn"), "{surface}");
        }
    }
}

fn rule(part: &str, state: &str) -> StyleRule {
    StyleRule {
        part: part.into(),
        state: state.into(),
        ..StyleRule::default()
    }
}

fn styled(host: &mut SimpleHost, rules: Vec<StyleRule>) {
    host.set_style(vec![StyleLayer {
        owner: StyleOwner::Config,
        sheet: Arc::new(StyleSheet {
            rules,
            ..StyleSheet::default()
        }),
    }]);
}

/// The colour `#ff0000`, and `#0000ff`.
fn red_and_blue() -> (Color, Color) {
    (Color::srgb_u8(255, 0, 0), Color::srgb_u8(0, 0, 255))
}

fn close(a: Color, b: Color) -> bool {
    a.hex() == b.hex()
}

#[test]
fn no_style_hides_what_enter_runs() {
    let label = |rules: Vec<StyleRule>| {
        let mut host = editor();
        host.set_popup("command_palette", Box::new(draw));
        styled(&mut host, rules);
        let rt = open("command_palette", host);
        (
            text(&rt, "save 20").text_color,
            el(&rt, "picker-row-20").rect,
        )
    };
    let mut hidden = rule("palette.row", "selected");
    hidden.fg = "#00000000".into();
    hidden.size = 8;
    let card = StyleRule {
        fg: "#00000000".into(),
        ..rule("palette", "")
    };
    let (color, rect) = label(vec![hidden, card]);
    let (plain, native) = label(Vec::new());
    assert_eq!(color.map(|c| c.hex()), plain.map(|c| c.hex()));
    assert!((rect[3] - native[3]).abs() < 0.01);
}

#[test]
fn every_card_takes_its_style() {
    let (red, _) = red_and_blue();
    for (surface, part, card) in [
        ("completion", "completion", "overlay-completion"),
        ("hover", "hover", "overlay-hover"),
        ("which_key", "which_key", "pending-infobox"),
        ("command_palette", "palette", "picker-card"),
        ("prompt", "prompt", "prompt-card"),
        ("context_menu", "context_menu", "surface-context-menu"),
        ("toasts", "toast", "toast-0"),
        ("command_line", "command_line", "command-line"),
    ] {
        let plain = el(&open(surface, editor()), card);
        // The line at the bottom has no parent; the cards start from `popup`.
        let parts = [part, "popup"];
        for part in parts
            .iter()
            .take(if part == "command_line" { 1 } else { 2 })
        {
            let mut host = editor();
            styled(
                &mut host,
                vec![StyleRule {
                    bg: "#ff0000".into(),
                    pad_x: 21,
                    ..rule(part, "")
                }],
            );
            let card = el(&open(surface, host), card);
            assert!(
                close(card.fill, red),
                "{surface} by {part}: {:?}",
                card.fill
            );
            assert!(!close(plain.fill, red));
            assert!((card.inset[3] - 21.0).abs() < 0.1 || (card.inset[0] - 21.0).abs() < 0.1);
        }
    }
}

#[test]
fn rows_take_their_style_and_the_chosen_one_its_own() {
    let (red, blue) = red_and_blue();
    for (surface, part, rows) in [
        (
            "completion",
            "completion.row",
            ["completion-row-19", "completion-row-20"],
        ),
        (
            "command_palette",
            "palette.row",
            ["picker-row-19", "picker-row-20"],
        ),
    ] {
        let mut host = editor();
        styled(
            &mut host,
            vec![
                StyleRule {
                    height: 40,
                    fg: "#ff0000".into(),
                    radius: 3,
                    size: 20,
                    ..rule(part, "")
                },
                StyleRule {
                    bg: "#0000ff".into(),
                    ..rule(part, "selected")
                },
            ],
        );
        let rt = open(surface, host);
        let [resting, chosen] = rows.map(|key| el(&rt, key));
        assert!((resting.rect[3] - 40.0).abs() < 0.5, "{:?}", resting.rect);
        assert!((resting.radius - 3.0).abs() < 0.1);
        assert!(close(chosen.fill, blue) && !close(resting.fill, blue));
        let label = if surface == "completion" {
            "item_19"
        } else {
            "save 19"
        };
        let label = text(&rt, label);
        assert!(close(label.text_color.expect("text"), red));
        assert!((label.text_style.expect("text").size - 20.0).abs() < 0.1);
    }
}

#[test]
fn a_question_of_the_editor_is_never_restyled() {
    let card = |rules: Vec<StyleRule>| {
        let mut host = editor();
        styled(&mut host, rules);
        host.set_capability_prompt(Some(CapabilityPrompt {
            plugin: "acme".into(),
            lines: vec!["Edit text".into()],
            ..CapabilityPrompt::default()
        }));
        el(&runtime(host), "capability-card")
    };
    let restyled = card(vec![StyleRule {
        bg: "#ff0000".into(),
        width: 200,
        ..rule("popup", "")
    }]);
    let plain = card(Vec::new());
    assert!(close(restyled.fill, plain.fill));
    assert_eq!(restyled.rect, plain.rect);
}

/// Every size a rule may ask for leaves the name of the chosen command where it is.
#[test]
fn no_size_moves_what_enter_runs() {
    let place = |rules: Vec<StyleRule>| {
        let sheet = StyleSheet {
            rules: rules.clone(),
            ..Default::default()
        };
        sheet.validate().unwrap();
        let mut host = editor();
        host.set_popup("command_palette", Box::new(draw));
        styled(&mut host, rules);
        let rt = open("command_palette", host);
        let row = el(&rt, "picker-row-20");
        let input = el(&rt, "picker-card").rect;
        assert!(
            row.rect[1] + row.rect[3] <= input[1],
            "{:?} {input:?}",
            row.rect
        );
        row.rect
    };
    let plain = place(Vec::new());
    assert!(plain[1] >= 0.0 && plain[1] + plain[3] <= SIZE.1);
    let tall = StyleRule {
        height: 1200,
        ..rule("palette.input", "focused")
    };
    let card = StyleRule {
        width: 1200,
        pad_x: 64,
        pad_y: 64,
        opacity: 30,
        ..rule("palette", "")
    };
    assert_eq!(place(vec![tall]), plain);
    assert_eq!(place(vec![card]), plain);
}

fn waiting_line(host: &mut SimpleHost) {
    host.set_terminal(Some(zeile_ui_rune::TerminalDrawer {
        visible: true,
        focused: true,
        input: "pending".into(),
        ..Default::default()
    }));
}

fn question(entered: bool) -> CapabilityPrompt {
    CapabilityPrompt {
        plugin: "acme".into(),
        ask: Some(zeile_ui_rune::CapabilityAsk {
            title: "Agent wants to change what some keys do".into(),
            detail:
                "Your yes holds until you undo it or end the session. It is about all of these:"
                    .into(),
            yes: "Allow".into(),
            can_wait: true,
            entered,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Enter in a question is an answer, and never sends the line waiting in the terminal.
#[test]
fn a_question_takes_its_keys_from_the_terminal() {
    for quit in [false, true] {
        for key in [Key::Enter, Key::Text("x".into()), Key::Backspace] {
            let mut host = editor();
            host.set_live(Some(Default::default()));
            waiting_line(&mut host);
            if quit {
                host.set_quit_confirm(Some(QuitConfirm {
                    dirty: 1,
                    live: Vec::new(),
                }));
            } else {
                host.set_capability_prompt(Some(question(true)));
            }
            let mut rt = runtime(host);
            rt.key(KeyEvent {
                key,
                mods: Mods::default(),
            });
            settle(&mut rt);
            let sent = self::host(&rt).commands();
            assert!(
                !sent
                    .iter()
                    .any(|c| matches!(c, UiCommand::TerminalInput(_))),
                "quit {quit}: {sent:?}"
            );
        }
    }
}

/// The answers of every question are inside the window, however low it is and however much
/// the question says.
#[test]
fn the_answers_stay_inside_a_small_window() {
    let many = || vec!["Replace a key with something that has a long name".to_owned(); 90];
    let plugin = CapabilityPrompt {
        plugin: "acme".into(),
        lines: many(),
        ..Default::default()
    };
    let agent = |entered| CapabilityPrompt {
        lines: many(),
        ..question(entered)
    };
    let quit = QuitConfirm {
        dirty: 1,
        live: (0..60)
            .map(|i| format!("a_module_with_a_long_name_{i}"))
            .collect(),
    };
    for size in [
        (420.0, 300.0),
        (640.0, 479.0),
        (640.0, 600.0),
        (1280.0, 720.0),
    ] {
        for (name, prompt) in [
            ("plugin", Some(plugin.clone())),
            ("agent", Some(agent(false))),
            ("entered", Some(agent(true))),
            ("quit", None),
        ] {
            let mut host = editor();
            let keys = if prompt.is_some() {
                ["capability-card", "capability-deny", "capability-approve"]
            } else {
                host.set_quit_confirm(Some(quit.clone()));
                ["quit-card", "quit-cancel", "quit-discard"]
            };
            let lines = ["quit-lines", "capability-lines"][usize::from(prompt.is_some())];
            host.set_capability_prompt(prompt);
            let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
                .headless_runtime(size, Env::new(true, 2.0));
            settle(&mut rt);
            for key in keys {
                let [x, y, w, h] = el(&rt, key).rect;
                assert!(
                    x >= 0.0 && y >= 0.0 && x + w <= size.0 && y + h <= size.1,
                    "{name} {key} at {size:?}: {:?}",
                    [x, y, w, h]
                );
            }
            let text = el(&rt, lines).rect;
            let answer = el(&rt, keys[1]).rect;
            assert!(text[3] >= 40.0, "{name} at {size:?} shows {text:?}");
            assert!(text[1] + text[3] <= answer[1], "{name} at {size:?}");
        }
    }
}

#[test]
fn the_window_wakes_when_the_key_hints_are_due() {
    // Nothing moves after the key, so the window sleeps until a timer wakes it.
    let mut rt = runtime(SimpleHost::new(Workspace::with_text("a\nb\n")));
    rt.key(KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    let wake = rt.next_wake().expect("a timer");
    assert!(wake <= std::time::Duration::from_millis(250), "{wake:?}");
}

#[test]
fn what_a_plugin_draws_in_a_popup_looks_like_that_popup() {
    let (red, blue) = red_and_blue();
    let rows = |data: &PopupData| {
        let row = |(i, item): (usize, &zeile_protocol::PopupItem)| UiNode {
            active: i64::try_from(i) == Ok(data.selected),
            ..UiNode::list_item(format!("row{i}"), &item.label, "")
        };
        let nodes: Vec<_> = data.items.iter().enumerate().map(row).collect();
        Some(UiDocument {
            roots: (0..nodes.len()).collect(),
            nodes,
            ..UiDocument::default()
        })
    };
    let mut host = editor();
    host.set_popup("completion", Box::new(rows));
    host.set_overlay(Some(completion(3, 0)));
    let fill = |part, state, bg: &str| StyleRule {
        bg: bg.into(),
        ..rule(part, state)
    };
    styled(
        &mut host,
        vec![
            // Written for the sidebar, so a popup does not take it.
            fill("panel", "", "#ff0000"),
            fill("panel.row", "", "#ff0000"),
            fill("completion.row", "selected", "#0000ff"),
        ],
    );
    let rt = runtime(host);
    let inside: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("@popup:")))
        .collect();
    assert!(inside.iter().any(|e| close(e.fill, blue)));
    assert!(!rt.elements().iter().any(|e| close(e.fill, red)));
}

#[test]
fn a_long_detail_leaves_room_for_the_name() {
    let mut host = editor();
    let signature = "record SelectionChange { buffer_id: Int, ranges: List<SelectionSpec> }";
    let detail = format!("{signature}\nWhat `set_selections` takes.");
    let row = move |_: &PopupData| {
        Some(UiDocument {
            roots: vec![0, 1],
            nodes: vec![
                UiNode::list_item("long", "editor.SelectionChange", &detail),
                UiNode::list_item("short", "editor.SelectionChange.ranges", "12"),
            ],
            ..UiDocument::default()
        })
    };
    host.set_popup("completion", Box::new(row));
    host.set_overlay(Some(completion(2, 0)));
    let rt = runtime(host);
    let name = text(&rt, "editor.SelectionChange").rect;
    let first_line = text(&rt, signature).rect;
    assert!(name[2] > 120.0, "the name is whole: {name:?}");
    assert!(
        first_line[2] >= 48.0 && first_line[3] < 24.0,
        "{first_line:?}"
    );
    let right = |r: [f32; 4]| r[0] + r[2];
    assert!(right(first_line) <= right(text(&rt, "12").rect) + 1.0);
}
