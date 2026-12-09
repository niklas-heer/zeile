//! Headless UI tests: real Rune runtime, no window.

use std::path::PathBuf;

use rune::{Env, Ime, Key, KeyEvent, Mods, Runtime};
use zeile_core::{DocumentText, GeneratedBuffer, GeneratedLine, Mode, TextDocument, Workspace};
use zeile_protocol::{Action, NodeKind, UiDocument, UiNode};
use zeile_ui_rune::{EditorHost, LaunchSpec, SidebarPanel, SimpleHost, UiCommand, UiState};

const SIZE: (f32, f32) = (1280.0, 800.0);

fn runtime(host: SimpleHost) -> Runtime<UiState> {
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(SIZE, Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn host(rt: &Runtime<UiState>) -> &SimpleHost {
    rt.state.host_as::<SimpleHost>().expect("simple host")
}

fn press(rt: &mut Runtime<UiState>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn type_text(rt: &mut Runtime<UiState>, text: &str) {
    for c in text.chars() {
        press(rt, Key::Text(c.to_string()));
    }
}

fn doc_with_path(text: &str, path: &str) -> TextDocument {
    let mut t = DocumentText::from(text);
    t.set_path(Some(PathBuf::from(path)));
    TextDocument::new(t)
}

fn active_text(rt: &Runtime<UiState>) -> String {
    host(rt)
        .workspace()
        .active_text()
        .map(ToString::to_string)
        .unwrap_or_default()
}

const RUST: &str = "fn main() {\n    let answer = 42;\n    println!(\"{answer}\");\n}\n";

const MARKDOWN: &str = "# Zeile\n\nSome *rich* text with `code`.\n\n- [x] done\n- [ ] todo\n\n\
| Name | Value |\n| ---- | ----- |\n| a | 1 |\n| b | 2 |\n\n\
```mermaid\nflowchart LR\n  A[Edit] --> B[Render]\n```\n\n## Next\n\n> quote\n";

#[test]
fn code_frame_renders_rows() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(RUST, "main.rs"));
    let mut rt = runtime(SimpleHost::new(ws));
    assert!(rt.find("p1r0").is_some(), "first code row is laid out");
    assert!(rt.find("mode-pill").is_some());
    assert!(rt.find("btn-outline").is_some());
    rt.frame(1.0 / 60.0);
}

#[test]
fn markdown_frame_renders_islands() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(MARKDOWN, "notes.md"));
    let mut rt = runtime(SimpleHost::new(ws));
    assert!(rt.find("p1r0").is_some(), "heading row is laid out");
    assert!(rt.find("proj-md-1").is_some(), "projection toggle shows");
    // Raw projection still renders.
    rt.click("proj-raw-1");
    rt.frame(1.0 / 60.0);
    assert!(
        host(&rt)
            .commands()
            .iter()
            .any(|c| matches!(c, UiCommand::SetProjection { .. })),
        "projection toggle reaches the host"
    );
}

#[test]
fn generated_git_buffer_renders() {
    let mut ws = Workspace::new();
    let mut head = GeneratedLine::new("Unstaged changes (1)");
    head.section = "unstaged".into();
    let mut file = GeneratedLine::new("modified  src/main.rs");
    file.depth = 1;
    file.action = Some("visit".into());
    ws.open_generated(GeneratedBuffer::new(
        "git_status",
        "Git status",
        vec![head, file],
    ));
    let mut rt = runtime(SimpleHost::new(ws));
    assert!(rt.find("p1r1").is_some(), "generated rows are laid out");
    rt.frame(1.0 / 60.0);
}

#[test]
fn stress_buffer_virtualizes() {
    let mut text = String::with_capacity(100_000 * 40);
    for i in 0..100_000 {
        text.push_str(&format!("let value_{i} = compute({i}) + 1;\n"));
    }
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(&text, "stress.rs"));
    let mut rt = runtime(SimpleHost::new(ws));
    assert!(rt.find("p1r0").is_some());
    let rows = rt
        .elements()
        .iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("p1r")))
        .count();
    assert!(rows < 500, "only visible rows are built, got {rows}");
    // Jump to the end and keep rendering.
    press(&mut rt, Key::Text("g".into()));
    press(&mut rt, Key::Text("e".into()));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    let line = host(&rt)
        .workspace()
        .active_pane()
        .selections
        .primary()
        .head;
    assert!(line.0 > text.len() / 2, "cursor moved to the end");
}

#[test]
fn modal_keys_and_ime_edit_the_buffer() {
    let ws = Workspace::with_text("hello\n");
    let mut rt = runtime(SimpleHost::new(ws));
    press(&mut rt, Key::Text("i".into()));
    assert_eq!(host(&rt).workspace().mode(), Mode::Insert);
    type_text(&mut rt, "ab");
    assert!(
        active_text(&rt).starts_with("abhello"),
        "{}",
        active_text(&rt)
    );

    rt.ime(Ime::Preedit("ka".into(), Some((2, 2)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(host(&rt).workspace().ime_preedit().is_some());
    assert!(
        active_text(&rt).starts_with("abhello"),
        "preedit is not text"
    );

    rt.ime(Ime::Commit("か".into()));
    rt.frame(1.0 / 60.0);
    assert!(host(&rt).workspace().ime_preedit().is_none());
    assert!(
        active_text(&rt).starts_with("abかhello"),
        "{}",
        active_text(&rt)
    );

    press(&mut rt, Key::Escape);
    assert_eq!(host(&rt).workspace().mode(), Mode::Normal);
}

#[test]
fn outline_button_reaches_host() {
    let action = Action {
        name: "jump".into(),
        int_arg: 3,
        text_arg: String::new(),
    };
    let doc = UiDocument {
        roots: vec![0],
        nodes: vec![
            UiNode {
                children: vec![1],
                ..UiNode::new("root", NodeKind::Col)
            },
            UiNode {
                text: "fn main".into(),
                action: Some(action.clone()),
                ..UiNode::new("sym-main", NodeKind::Button)
            },
        ],
    };
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_sidebar(vec![SidebarPanel {
        plugin: "outline".into(),
        title: "Outline".into(),
        document: doc,
    }]);
    let mut rt = runtime(host);
    rt.click("outline:sym-main");
    rt.frame(1.0 / 60.0);
    let got = self::host(&rt).commands().iter().any(|c| {
        matches!(c, UiCommand::PluginAction { plugin, action: a } if plugin == "outline" && *a == action)
    });
    assert!(got, "commands: {:?}", self::host(&rt).commands());
}
