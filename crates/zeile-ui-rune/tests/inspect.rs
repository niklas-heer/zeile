//! Headless tests for inspect mode: the toggle, hover highlight, click routing to
//! `UiCommand::InspectElement`, keyboard stepping, cancellation, and the trusted prompts it
//! must never cover.

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::{CommandId, Workspace};
use zeile_protocol::{Action, Face, NodeKind, UiDocument, UiNode};
use zeile_ui_rune::{
    CapabilityPrompt, EditorHost, LaunchSpec, PickerKind, PickerOverlay, PickerRow, SidebarPanel,
    SimpleHost, SurfaceItem, UiCommand, UiOverlay, UiState,
};

const RUST: &str = "fn main() {\n    let answer = 42;\n    println!(\"{answer}\");\n}\n";

fn runtime(host: SimpleHost) -> Runtime<UiState> {
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime((1280.0, 800.0), Env::new(true, 2.0));
    rt.frame(0.0);
    settle(&mut rt);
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

fn key(rt: &mut Runtime<UiState>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    settle(rt);
}

fn toggle_chord(rt: &mut Runtime<UiState>) {
    key(
        rt,
        Key::Text("I".into()),
        Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    );
}

fn active_text(rt: &Runtime<UiState>) -> String {
    host(rt)
        .workspace()
        .active_document()
        .map(|d| d.text().to_string())
        .unwrap_or_default()
}

fn inspecting(rt: &Runtime<UiState>) -> bool {
    rt.find("inspect-shield").is_some()
}

fn at(rt: &Runtime<UiState>, key: &str) -> (f32, f32) {
    rt.find(key).unwrap_or_else(|| panic!("{key} is laid out"))
}

fn hover(rt: &mut Runtime<UiState>, (x, y): (f32, f32)) {
    rt.pointer_move(x, y);
    settle(rt);
}

fn click(rt: &mut Runtime<UiState>, (x, y): (f32, f32)) {
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn inspected(rt: &Runtime<UiState>) -> Vec<(String, String)> {
    host(rt)
        .commands()
        .iter()
        .filter_map(|c| match c {
            UiCommand::InspectElement { target, node } => Some((target.clone(), node.clone())),
            _ => None,
        })
        .collect()
}

fn last_inspected(rt: &Runtime<UiState>) -> (String, String) {
    inspected(rt).pop().expect("an element was inspected")
}

/// Turns inspect mode on, clicks `key`'s centre, and returns what was inspected.
fn inspect_key(rt: &mut Runtime<UiState>, key: &str) -> (String, String) {
    let point = at(rt, key);
    toggle_chord(rt);
    assert!(inspecting(rt));
    click(rt, point);
    assert!(!inspecting(rt), "a pick leaves inspect mode");
    last_inspected(rt)
}

fn tag_texts(rt: &Runtime<UiState>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("inspect-tag-"))
        })
        .filter_map(|e| e.text)
        .collect()
}

fn plugin_doc(id: &str, text: &str) -> UiDocument {
    UiDocument {
        roots: vec![0],
        nodes: vec![
            UiNode {
                children: vec![1],
                ..UiNode::new("root", NodeKind::Col)
            },
            UiNode {
                text: text.into(),
                action: Some(Action::new("go")),
                ..UiNode::new(id, NodeKind::Button)
            },
        ],
        ..UiDocument::default()
    }
}

#[test]
fn the_chord_toggles_and_a_click_on_chrome_inspects_instead_of_acting() {
    let mut rt = runtime(SimpleHost::new(Workspace::with_text(RUST)));
    assert!(!inspecting(&rt));
    toggle_chord(&mut rt);
    assert!(inspecting(&rt), "Ctrl+Shift+I turns inspect mode on");
    assert!(rt.find("inspect-banner").is_some());

    // Hover highlights the toolbar button and names it.
    let git = at(&rt, "btn-git");
    hover(&mut rt, git);
    let [hx, hy, hw, hh] = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("inspect-highlight"))
        .expect("hover draws a highlight")
        .rect;
    assert!(hx <= git.0 && git.0 <= hx + hw && hy <= git.1 && git.1 <= hy + hh);
    let tags = tag_texts(&rt);
    assert!(tags.iter().any(|t| t == "toolbar"), "{tags:?}");
    assert!(tags.iter().any(|t| t == "btn-git"), "{tags:?}");

    // The click is inspected, never run.
    click(&mut rt, git);
    assert_eq!(last_inspected(&rt), ("toolbar".into(), "btn-git".into()));
    assert!(
        !host(&rt)
            .commands()
            .contains(&UiCommand::RunCommand(CommandId::OpenGitWorkbench)),
        "the Git button did not act"
    );
    assert!(!inspecting(&rt));
    assert!(rt.find("inspect-highlight").is_none());

    // The chord turns it off again.
    toggle_chord(&mut rt);
    assert!(inspecting(&rt));
    toggle_chord(&mut rt);
    assert!(!inspecting(&rt));
}

#[test]
fn layout_regions_map_to_stable_targets() {
    let ws = Workspace::with_text(RUST);
    let pane = ws.active_pane_id().0;
    let mut rt = runtime(SimpleHost::new(ws));
    let (target, node) = inspect_key(&mut rt, "status-bar");
    assert_eq!(target, "status", "{node}");
    let (target, _) = inspect_key(&mut rt, &format!("pane-body-{pane}"));
    assert_eq!(target, "editor");
    let (target, _) = inspect_key(&mut rt, "palette-launcher");
    assert_eq!(target, "toolbar");
    let tabs = rt
        .elements()
        .into_iter()
        .find_map(|e| e.key.filter(|k| k.starts_with(&format!("tab-{pane}-"))))
        .expect("a tab is drawn");
    let (target, _) = inspect_key(&mut rt, &tabs);
    assert_eq!(target, "tabs");
    // The editor itself was never clicked.
    assert!(
        !host(&rt)
            .commands()
            .iter()
            .any(|c| matches!(c, UiCommand::Click { .. })),
        "{:?}",
        host(&rt).commands()
    );
}

#[test]
fn morrow_panels_resolve_to_surface_ids_or_plugin_names() {
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_sidebar(vec![
        SidebarPanel {
            plugin: "outline".into(),
            title: "Outline".into(),
            document: plugin_doc("sym-main", "fn main"),
        },
        SidebarPanel {
            plugin: "acme".into(),
            title: "Acme".into(),
            document: plugin_doc("deploy", "Deploy"),
        },
    ]);
    let mut node = UiNode::list_item("lint", "2 lint", "from acme").with_icon("alert");
    node.face = Face::Accent;
    host.set_surface_items(vec![SurfaceItem {
        plugin: "acme".into(),
        slot: SurfaceItem::STATUS.into(),
        node: node.with_action(Action::new("lint.open")),
        line: None,
    }]);
    let mut rt = runtime(host);

    assert_eq!(
        inspect_key(&mut rt, "outline:sym-main"),
        ("outline".into(), "sym-main".into()),
        "a built-in panel is its replaceable surface"
    );
    assert_eq!(
        inspect_key(&mut rt, "acme:deploy"),
        ("plugin:acme".into(), "deploy".into())
    );
    assert_eq!(
        inspect_key(&mut rt, "surface-status-acme-lint"),
        ("plugin:acme".into(), "lint".into()),
        "a plugin's status chip is the plugin's control"
    );
    assert!(
        !host_mut(&mut rt)
            .commands()
            .iter()
            .any(|c| matches!(c, UiCommand::PluginAction { .. })),
        "no plugin action ran"
    );
}

#[test]
fn pickers_report_their_surface() {
    let mut h = SimpleHost::new(Workspace::with_text(RUST));
    h.set_overlay(Some(UiOverlay::Picker(PickerOverlay {
        kind: PickerKind::Files,
        title: "Files".into(),
        query: String::new(),
        rows: vec![PickerRow {
            label: "main.rs".into(),
            ..PickerRow::default()
        }],
        selected: 0,
        status: "1 file".into(),
        preview: None,
    })));
    let mut rt = runtime(h);
    let (target, node) = inspect_key(&mut rt, "picker-row-0");
    assert_eq!(target, "file_picker");
    assert_eq!(node, "picker-row-0");
    assert!(!host(&rt).commands().contains(&UiCommand::OverlayPick(0)));
}

#[test]
fn escape_and_secondary_click_cancel_and_plain_keys_never_reach_the_buffer() {
    let mut rt = runtime(SimpleHost::new(Workspace::with_text(RUST)));
    let before = active_text(&rt);
    toggle_chord(&mut rt);
    for k in ["i", "x", "d"] {
        key(&mut rt, Key::Text(k.into()), Mods::default());
    }
    assert!(inspecting(&rt), "plain keys keep the mode");
    assert_eq!(active_text(&rt), before);
    key(&mut rt, Key::Escape, Mods::default());
    assert!(!inspecting(&rt), "Escape cancels");

    toggle_chord(&mut rt);
    let (x, y) = at(&rt, "status-bar");
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(&mut rt);
    assert!(!inspecting(&rt), "a secondary click cancels");
    assert!(inspected(&rt).is_empty());
}

#[test]
fn the_keyboard_steps_through_regions_and_enter_inspects() {
    let mut rt = runtime(SimpleHost::new(Workspace::with_text(RUST)));
    toggle_chord(&mut rt);
    key(&mut rt, Key::Tab, Mods::default());
    assert!(
        rt.find("inspect-highlight").is_some(),
        "Tab highlights a region"
    );
    let first = tag_texts(&rt);
    key(&mut rt, Key::Tab, Mods::default());
    let second = tag_texts(&rt);
    assert_ne!(first, second, "Tab moves on");
    key(
        &mut rt,
        Key::Tab,
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    assert_eq!(tag_texts(&rt), first, "Shift+Tab moves back");
    key(&mut rt, Key::Enter, Mods::default());
    assert!(!inspecting(&rt));
    let (target, node) = last_inspected(&rt);
    assert_eq!(first, vec![target, node]);
}

#[test]
fn the_toolbar_button_toggles_the_mode() {
    let mut rt = runtime(SimpleHost::new(Workspace::with_text(RUST)));
    let button = at(&rt, "btn-inspect");
    click(&mut rt, button);
    assert!(inspecting(&rt), "the toolbar button turns it on");
    click(&mut rt, button);
    assert!(!inspecting(&rt), "and off again");
    assert!(
        inspected(&rt).is_empty(),
        "the toggle itself is not inspected"
    );
}

#[test]
fn trusted_prompts_are_never_covered() {
    let mut rt = runtime(SimpleHost::new(Workspace::with_text(RUST)));
    let prompt = CapabilityPrompt {
        plugin: "acme".into(),
        lines: vec!["Read the open buffer".into()],
        expanded: false,
        ask: None,
    };

    // It cannot start over an approval prompt...
    host_mut(&mut rt).set_capability_prompt(Some(prompt.clone()));
    settle(&mut rt);
    toggle_chord(&mut rt);
    assert!(!inspecting(&rt));

    // ...and ends when one appears, leaving the prompt's buttons working.
    host_mut(&mut rt).set_capability_prompt(None);
    settle(&mut rt);
    toggle_chord(&mut rt);
    assert!(inspecting(&rt));
    host_mut(&mut rt).set_capability_prompt(Some(prompt));
    settle(&mut rt);
    assert!(!inspecting(&rt));
    let deny = at(&rt, "capability-deny");
    click(&mut rt, deny);
    assert!(
        host(&rt)
            .commands()
            .iter()
            .any(|c| matches!(c, UiCommand::CapabilityDecision { approve: false, .. })),
        "{:?}",
        host(&rt).commands()
    );
    assert!(inspected(&rt).is_empty());
}

#[test]
fn shortcut_guide_takes_search_keys_and_closes_without_editing() {
    let mut rt = runtime(SimpleHost::new(Workspace::with_text(RUST)));
    let pos = at(&rt, "btn-shortcuts");
    click(&mut rt, pos);
    at(&rt, "guide");
    for ch in "new thread".chars() {
        key(&mut rt, Key::Text(ch.to_string()), Mods::default());
    }
    at(&rt, "guide-item-0");
    key(&mut rt, Key::Escape, Mods::default());
    assert!(rt.find("guide").is_none());
    key(
        &mut rt,
        Key::Function(1),
        Mods {
            shift: true,
            ..Default::default()
        },
    );
    at(&rt, "guide");
    assert_eq!(active_text(&rt), RUST);
}
