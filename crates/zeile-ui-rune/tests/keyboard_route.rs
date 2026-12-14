//! Headless tests for the keyboard route between the editor and the sidebar: F6 and
//! Shift+F6 cycle editor → plugin controls → resize grip, Escape returns to the editor,
//! focused controls activate from the keyboard, and nothing typed there reaches the buffer.

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::{Mode, Workspace};
use zeile_protocol::{Action, EditorLayout, NodeKind, SidebarSide, UiDocument, UiNode};
use zeile_ui_rune::{
    CapabilityPrompt, EditorHost, LaunchSpec, SidebarPanel, SimpleHost, UiCommand, UiState,
};

const SIZE: (f32, f32) = (1280.0, 800.0);
const TEXT: &str = "fn main() {\n    println!(\"route\");\n}\n";

fn action(name: &str) -> Action {
    Action {
        name: name.into(),
        int_arg: 0,
        text_arg: String::new(),
    }
}

fn runtime(side: SidebarSide) -> Runtime<UiState> {
    let mut host = SimpleHost::new(Workspace::with_text(TEXT));
    host.set_layout(EditorLayout {
        sidebar: side,
        ..EditorLayout::default()
    });
    host.set_sidebar(vec![SidebarPanel {
        plugin: "deploy".into(),
        title: "Deploy".into(),
        document: UiDocument {
            roots: vec![0],
            nodes: vec![
                UiNode {
                    children: vec![1, 2],
                    ..UiNode::new("root", NodeKind::Col)
                },
                UiNode {
                    text: "Run".into(),
                    action: Some(action("run")),
                    ..UiNode::new("run", NodeKind::Button)
                },
                UiNode {
                    text: "Watch".into(),
                    action: Some(action("watch")),
                    ..UiNode::new("watch", NodeKind::Toggle)
                },
            ],
            ..UiDocument::default()
        },
    }]);
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(SIZE, Env::new(true, 2.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<UiState>) {
    for _ in 0..45 {
        rt.frame(1.0 / 60.0);
    }
}

fn key(rt: &mut Runtime<UiState>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    settle(rt);
}

fn press(rt: &mut Runtime<UiState>, k: Key) {
    key(rt, k, Mods::default());
}

fn shift() -> Mods {
    Mods {
        shift: true,
        ..Mods::default()
    }
}

fn host(rt: &Runtime<UiState>) -> &SimpleHost {
    rt.state.host_as::<SimpleHost>().expect("simple host")
}

fn focused(rt: &Runtime<UiState>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

fn ring_shown(rt: &Runtime<UiState>) -> bool {
    rt.elements()
        .into_iter()
        .any(|e| e.focused && e.focus_visible)
}

fn width_of(rt: &Runtime<UiState>, key: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect[2])
        .unwrap_or_else(|| panic!("{key} is laid out"))
}

fn actions(rt: &Runtime<UiState>) -> Vec<String> {
    host(rt)
        .commands()
        .iter()
        .filter_map(|c| match c {
            UiCommand::PluginAction { plugin, action } if plugin == "deploy" => {
                Some(action.name.clone())
            }
            _ => None,
        })
        .collect()
}

fn caret(rt: &Runtime<UiState>) -> (usize, usize) {
    let r = host(rt).workspace().selections().primary();
    (r.anchor.0, r.head.0)
}

fn text(rt: &Runtime<UiState>) -> String {
    host(rt)
        .workspace()
        .active_text()
        .map(ToString::to_string)
        .unwrap_or_default()
}

#[test]
fn f6_walks_editor_controls_grip_and_back_without_leaking_keys() {
    let mut rt = runtime(SidebarSide::Right);
    // Move the caret so returning to the editor can prove it kept its place.
    press(&mut rt, Key::Text("j".into()));
    press(&mut rt, Key::Text("w".into()));
    let start = caret(&rt);
    assert_eq!(focused(&rt), None, "the editor starts with keyboard focus");

    // F6: into the plugin controls, with a visible focus ring.
    press(&mut rt, Key::Function(6));
    assert_eq!(focused(&rt).as_deref(), Some("deploy:run"));
    assert!(ring_shown(&rt), "keyboard focus draws its ring");

    // Modal editor keys and text stay out of the buffer while a control has focus.
    for k in ["j", "d", "d", "i", "x"] {
        press(&mut rt, Key::Text(k.into()));
    }
    assert_eq!(text(&rt), TEXT);
    assert_eq!(caret(&rt), start);
    assert_eq!(host(&rt).workspace().mode(), Mode::Normal);
    assert_eq!(focused(&rt).as_deref(), Some("deploy:run"));

    // Enter activates the button; Tab moves on and Space flips the switch.
    press(&mut rt, Key::Enter);
    press(&mut rt, Key::Tab);
    assert_eq!(focused(&rt).as_deref(), Some("deploy:watch"));
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(actions(&rt), ["run", "watch"]);

    // F6: on to the resize grip. Left grows a right-hand rail; Home resets it.
    press(&mut rt, Key::Function(6));
    assert_eq!(focused(&rt).as_deref(), Some("sidebar-resize"));
    let w0 = width_of(&rt, "sidebar");
    press(&mut rt, Key::Left);
    assert!((width_of(&rt, "sidebar") - (w0 + 16.0)).abs() < 1.0);
    key(&mut rt, Key::Left, shift());
    assert!(
        (width_of(&rt, "sidebar") - (w0 + 80.0)).abs() < 1.0,
        "{} {w0} {:?}",
        width_of(&rt, "sidebar"),
        focused(&rt)
    );
    press(&mut rt, Key::Right);
    assert!((width_of(&rt, "sidebar") - (w0 + 64.0)).abs() < 1.0);
    press(&mut rt, Key::Home);
    assert!((width_of(&rt, "sidebar") - w0).abs() < 1.0);

    // F6: back to the editor, where the caret waits where it was.
    press(&mut rt, Key::Function(6));
    assert_eq!(focused(&rt), None);
    assert_eq!(caret(&rt), start);
    assert_eq!(text(&rt), TEXT);
    press(&mut rt, Key::Text("j".into()));
    assert_ne!(caret(&rt), start, "editor keys work again");

    // Shift+F6 runs backward: grip, then the control focus last left.
    key(&mut rt, Key::Function(6), shift());
    assert_eq!(focused(&rt).as_deref(), Some("sidebar-resize"));
    key(&mut rt, Key::Function(6), shift());
    assert_eq!(focused(&rt).as_deref(), Some("deploy:watch"));
    // Escape leaves a control for the editor; F6 comes back to the same control.
    press(&mut rt, Key::Escape);
    assert_eq!(focused(&rt), None);
    press(&mut rt, Key::Function(6));
    assert_eq!(focused(&rt).as_deref(), Some("deploy:watch"));
}

#[test]
fn a_trusted_prompt_takes_focus_and_keys_from_sidebar_controls() {
    let mut rt = runtime(SidebarSide::Left);
    press(&mut rt, Key::Function(6));
    assert_eq!(focused(&rt).as_deref(), Some("deploy:run"));

    rt.state
        .host_as_mut::<SimpleHost>()
        .expect("simple host")
        .set_capability_prompt(Some(CapabilityPrompt {
            plugin: "deploy".into(),
            lines: vec!["Run shell commands".into()],
            expanded: false,
        }));
    settle(&mut rt);
    press(&mut rt, Key::Enter);
    press(&mut rt, Key::Text(" ".into()));
    assert!(
        actions(&rt).is_empty(),
        "nothing behind the prompt activates"
    );
    assert_ne!(focused(&rt).as_deref(), Some("deploy:run"));
    // F6 cannot carry focus back behind the prompt either.
    press(&mut rt, Key::Function(6));
    assert!(
        !focused(&rt).is_some_and(|k| k.starts_with("deploy:") || k == "sidebar-resize"),
        "focus stays off the sidebar while the prompt is open"
    );
    assert!(actions(&rt).is_empty());
    assert_eq!(text(&rt), TEXT);
}

#[test]
fn the_floating_panel_resizes_from_its_corner_by_keyboard() {
    let mut rt = runtime(SidebarSide::Floating);
    key(&mut rt, Key::Function(6), shift());
    assert_eq!(focused(&rt).as_deref(), Some("sidebar-resize"));
    let w0 = width_of(&rt, "sidebar");
    press(&mut rt, Key::Right);
    assert!((width_of(&rt, "sidebar") - (w0 + 16.0)).abs() < 1.0);
    press(&mut rt, Key::Home);
    assert!((width_of(&rt, "sidebar") - w0).abs() < 1.0);
    press(&mut rt, Key::Escape);
    assert_eq!(focused(&rt), None);
    assert_eq!(text(&rt), TEXT);
}

#[test]
fn sidebar_focus_keeps_composed_text_out_of_insert_mode() {
    let mut rt = runtime(SidebarSide::Right);
    press(&mut rt, Key::Text("i".into()));
    assert_eq!(host(&rt).workspace().mode(), Mode::Insert);
    for expected in ["deploy:run", "sidebar-resize"] {
        press(&mut rt, Key::Function(6));
        assert_eq!(focused(&rt).as_deref(), Some(expected));
        rt.ime(rune::Ime::Preedit("ka".into(), Some((2, 2)), Vec::new()));
        rt.frame(1.0 / 60.0);
        assert!(host(&rt).workspace().ime_preedit().is_none());
        rt.ime(rune::Ime::Commit("か".into()));
        rt.frame(1.0 / 60.0);
        assert_eq!(text(&rt), TEXT);
    }
    press(&mut rt, Key::Escape);
    assert_eq!(focused(&rt), None);
    assert_eq!(host(&rt).workspace().mode(), Mode::Insert);
    rt.ime(rune::Ime::Commit("か".into()));
    rt.frame(1.0 / 60.0);
    assert!(text(&rt).contains('か'));
}
