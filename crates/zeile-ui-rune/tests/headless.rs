//! Headless UI tests: real Rune runtime, no window.

use std::path::PathBuf;

use rune::{Env, Ime, Key, KeyEvent, Mods, Runtime};
use zeile_core::{
    DocumentText, GeneratedBuffer, GeneratedLine, Mode, PanelBuffer, ProjectionKind, TextDocument,
    Workspace,
};
use zeile_protocol::{Action, Face, GraphEdge, GraphNode, NodeKind, UiDocument, UiNode};
use zeile_ui_rune::{
    AgentFollowBanner, EditorHost, KeymapPickerOverlay, KeymapRow, LaunchSpec, PickerKind,
    PickerOverlay, PickerRow, SidebarPanel, SimpleHost, TerminalDrawer, TerminalDrawerError,
    TerminalDrawerLine, TerminalDrawerSnapshot, TerminalSpan, ThemePalette, ThemePickerOverlay,
    ThemeRow, UiCommand, UiOverlay, UiState,
};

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
        ..UiDocument::default()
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

fn last_click(rt: &Runtime<UiState>) -> Option<usize> {
    host(rt).commands().iter().rev().find_map(|c| match c {
        UiCommand::Click { offset, .. } => Some(offset.0),
        _ => None,
    })
}

#[test]
fn clicking_a_wrapped_concealed_markdown_row_hits_the_glyph() {
    let para = format!(
        "{}END",
        "Intro with **bold** words and *live* markers to wrap. ".repeat(8)
    );
    let text = format!("# Title\n\n{para}\n");
    let para_start = text.find(&para).unwrap();
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(&text, "notes.md"));
    ws.active_pane_mut().projection = ProjectionKind::MarkdownRich;
    let mut rt = runtime(SimpleHost::new(ws));
    rt.frame(2.0 / 60.0);

    let key = "row-txt-1-2";
    let [x, y, w, h] = rt
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .expect("paragraph text is laid out");
    assert!(h > 60.0, "the paragraph wraps onto several lines: {h}");

    // The left edge of the last visual line: column math would say "row start".
    rt.pointer_down(x + 3.0, y + h - 6.0);
    rt.pointer_up(x + 3.0, y + h - 6.0);
    rt.frame(3.0 / 60.0);
    rt.frame(4.0 / 60.0);
    let at = last_click(&rt).expect("the click reaches the host");
    assert!(
        at > para_start + para.len() / 2,
        "a later visual line maps to a later source offset: {at}"
    );
    assert!(at <= para_start + para.len());

    // The right part of the first line lands inside it, past the concealed `**`.
    rt.pointer_down(x + w * 0.5, y + 8.0);
    rt.pointer_up(x + w * 0.5, y + 8.0);
    rt.frame(5.0 / 60.0);
    rt.frame(6.0 / 60.0);
    let mid = last_click(&rt).expect("second click");
    assert!(mid > para_start + 10 && mid < at, "{mid} vs {at}");
    let ws = host(&rt).workspace();
    let caret = ws
        .active_pane()
        .selections
        .primary()
        .cursor(ws.active_text().unwrap());
    assert_eq!(caret.0, mid, "the block caret moved to the clicked byte");
}

#[test]
fn code_rows_hit_test_columns_exactly() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(RUST, "main.rs"));
    let mut rt = runtime(SimpleHost::new(ws));
    rt.frame(2.0 / 60.0);
    let [x, y, _, h] = rt
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some("row-txt-1-1"))
        .map(|e| e.rect)
        .expect("code row text");
    // `    let answer = 42;`: column 8 is the `a` of `answer`.
    let col_w = 13.5 * 0.6;
    rt.pointer_down(x + col_w * 8.4, y + h / 2.0);
    rt.pointer_up(x + col_w * 8.4, y + h / 2.0);
    rt.frame(3.0 / 60.0);
    rt.frame(4.0 / 60.0);
    let line_start = RUST.find("    let").unwrap();
    let at = last_click(&rt).expect("click");
    assert!(
        (line_start + 7..=line_start + 9).contains(&at),
        "{at} vs {}",
        line_start + 8
    );
}

// ----- Wave 2B: themes, pickers, inspector panel nodes ---------------------------------

fn themed(id: &str) -> ThemePalette {
    let p = zeile_display::builtin_theme_by_name(id).expect("built-in theme");
    ThemePalette::from_display_palette(&p)
}

fn theme_rows() -> Vec<ThemeRow> {
    zeile_display::builtin_themes()
        .iter()
        .take(16)
        .enumerate()
        .map(|(i, p)| ThemeRow {
            id: p.id.clone(),
            name: p.name.clone(),
            family: p.family.clone(),
            is_light: p.is_light,
            is_custom: false,
            active: i == 0,
            swatches: p.swatches().map(|c| {
                let (r, g, b) = zeile_display::parse_hex_rgb(c).unwrap();
                (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
            }),
            matched: Vec::new(),
        })
        .collect()
}

#[test]
fn inspector_nodes_render_meters_badges_and_dividers() {
    let doc = UiDocument {
        roots: vec![0],
        nodes: vec![
            UiNode {
                children: vec![1, 2, 3, 6],
                ..UiNode::new("root", NodeKind::Col)
            },
            UiNode::meter(
                "fuel",
                "Fuel · view",
                3_700,
                1_000_000,
                "163µs · 3.7k",
                Face::Accent,
            ),
            UiNode::divider("rule"),
            UiNode {
                children: vec![4, 5],
                ..UiNode::new("badges", NodeKind::Row)
            },
            UiNode::badge("running", "Running", Face::Success),
            UiNode::badge(
                "cap",
                "a-very-long-capability-name-that-must-truncate",
                Face::Warning,
            ),
            UiNode::meter("over", "Overfull", 50, 10, "", Face::Error),
        ],
        ..UiDocument::default()
    };
    for palette in [themed("catppuccin-mocha"), themed("catppuccin-latte")] {
        let mut host = SimpleHost::new(Workspace::with_text(RUST));
        host.set_theme(palette, "Catppuccin");
        host.set_sidebar(vec![SidebarPanel {
            plugin: "inspector".into(),
            title: "Inspector".into(),
            document: doc.clone(),
        }]);
        let mut rt = runtime(host);
        rt.frame(2.0 / 60.0);
        for key in [
            "inspector:fuel",
            "inspector:rule",
            "inspector:running",
            "inspector:over",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        // Nothing in the sidebar is wider than the sidebar.
        let sidebar = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("sidebar"))
            .map(|e| e.rect)
            .expect("sidebar");
        let [sx, _, sw, _] = sidebar;
        for key in ["inspector:fuel", "inspector:cap", "inspector:badges"] {
            let [x, _, w, _] = rt
                .elements()
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .map(|e| e.rect)
                .unwrap_or_else(|| panic!("{key}"));
            assert!(
                x + w <= sx + sw + 0.5,
                "{key} overflows: {x}+{w} > {sx}+{sw}"
            );
        }
    }
}

#[test]
fn light_and_dark_themes_paint_the_whole_frame() {
    for (id, dark) in [
        ("catppuccin-mocha", true),
        ("catppuccin-latte", false),
        ("tokyo-night", true),
        ("zeile-light", false),
    ] {
        let palette = themed(id);
        assert_eq!(palette.dark, dark, "{id}");
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(MARKDOWN, "notes.md"));
        ws.active_pane_mut().projection = ProjectionKind::MarkdownRich;
        let mut host = SimpleHost::new(ws);
        host.set_theme(palette, id);
        let mut rt = runtime(host);
        rt.frame(2.0 / 60.0);
        assert!(rt.find("p1r0").is_some(), "{id}: rows render");
        assert!(rt.find("theme-badge").is_some(), "{id}: theme badge");
        assert!(rt.find("keymap-badge").is_some(), "{id}: keymap badge");
        assert!(rt.find("status-position").is_some(), "{id}: position");
    }
}

#[test]
fn status_badges_open_the_pickers() {
    let mut rt = runtime(SimpleHost::new(Workspace::with_text(RUST)));
    rt.click("keymap-badge");
    rt.frame(2.0 / 60.0);
    rt.click("theme-badge");
    rt.frame(3.0 / 60.0);
    rt.click("btn-inspect");
    rt.frame(4.0 / 60.0);
    let cmds = host(&rt).commands().to_vec();
    assert!(cmds.contains(&UiCommand::OpenKeymapPicker), "{cmds:?}");
    assert!(cmds.contains(&UiCommand::OpenThemePicker), "{cmds:?}");
    assert!(cmds.contains(&UiCommand::OpenInspector), "{cmds:?}");
}

#[test]
fn theme_picker_overlay_renders_swatches_and_picks_rows() {
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_theme(themed("catppuccin-mocha"), "Catppuccin Mocha");
    host.set_overlay(Some(UiOverlay::ThemePicker(ThemePickerOverlay {
        query: String::new(),
        rows: theme_rows(),
        selected: 2,
        status: "42 themes".into(),
    })));
    let mut rt = runtime(host);
    rt.frame(2.0 / 60.0);
    assert!(rt.find("theme-picker-card").is_some());
    assert!(rt.find("theme-row-0").is_some());
    assert!(rt.find("theme-row-2").is_some());
    rt.click("theme-row-3");
    rt.frame(3.0 / 60.0);
    assert!(
        self::host(&rt)
            .commands()
            .contains(&UiCommand::OverlayPick(3)),
        "{:?}",
        self::host(&rt).commands()
    );
}

#[test]
fn keymap_picker_and_palette_pills_render() {
    let rows = ["HELIX", "NVIM", "EMACS", "DOOM"]
        .iter()
        .enumerate()
        .map(|(i, b)| KeymapRow {
            label: (*b).to_owned(),
            badge: (*b).to_owned(),
            description: "a keymap home".into(),
            chords: vec!["space f".into(), "x".into()],
            active: i == 0,
        })
        .collect();
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_overlay(Some(UiOverlay::KeymapPicker(KeymapPickerOverlay {
        rows,
        selected: 1,
    })));
    let mut rt = runtime(host);
    rt.frame(2.0 / 60.0);
    assert!(rt.find("keymap-picker-card").is_some());
    rt.click("keymap-row-3");
    rt.frame(3.0 / 60.0);
    assert!(
        self::host(&rt)
            .commands()
            .contains(&UiCommand::OverlayPick(3))
    );

    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_theme(themed("catppuccin-latte"), "Catppuccin Latte");
    host.set_overlay(Some(UiOverlay::Picker(PickerOverlay {
        kind: PickerKind::Commands,
        title: "Command palette".into(),
        query: String::new(),
        rows: vec![PickerRow {
            label: "Theme picker".into(),
            detail: "open_theme_picker".into(),
            hint: "space t t".into(),
            category: "Theme".into(),
            matched: Vec::new(),
        }],
        selected: 0,
        status: "1 items".into(),
    })));
    let mut rt = runtime(host);
    rt.frame(2.0 / 60.0);
    assert!(rt.find("picker-row-0").is_some());
}

const ORG: &str = "#+TITLE: Plan\n* TODO [#A] Ship org mode :core:\n  SCHEDULED: <2026-12-09 Wed>\n* Groceries [1/3]\n- [X] milk\n- [ ] eggs\n** DONE Nested\n";

#[test]
fn org_buffers_render_rich_rows() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(ORG, "plan.org"));
    assert_eq!(ws.active_pane().projection, ProjectionKind::OrgRich);
    let mut rt = runtime(SimpleHost::new(ws));
    assert!(
        rt.find("p1r1").is_some(),
        "the TODO heading row is laid out"
    );
    assert!(
        rt.find("proj-org-1").is_some(),
        "the Rich Org segment shows"
    );
    rt.frame(1.0 / 60.0);
}

fn graph_node(id: &str, active: bool, broken: bool) -> GraphNode {
    GraphNode {
        id: id.into(),
        label: id.trim_end_matches(".md").into(),
        group: if broken { "broken" } else { "markdown" }.into(),
        degree: 2,
        active,
        broken,
        todo_open: 0,
    }
}

#[test]
fn the_graph_panel_renders_clickable_nodes() {
    let mut ws = Workspace::with_text("# Index\n");
    let panel = ws.open_panel(PanelBuffer {
        plugin_id: "vault_graph".into(),
        title: "Knowledge Graph".into(),
        json_view: String::new(),
    });
    let edge = |from: &str, to: &str, broken| GraphEdge {
        from: from.into(),
        to: to.into(),
        broken,
    };
    let doc = UiDocument {
        graph_nodes: vec![
            graph_node("index.md", true, false),
            graph_node("ideas.md", false, false),
            graph_node("broken:mobile", false, true),
        ],
        graph_edges: vec![
            edge("index.md", "ideas.md", false),
            edge("ideas.md", "broken:mobile", true),
        ],
        ..UiDocument::default()
    };
    let mut host = SimpleHost::new(ws);
    host.set_panel_document(panel, doc);
    let mut rt = runtime(host);
    assert!(rt.find("graph-header").is_some());
    assert!(rt.find("graph-close").is_some());
    for i in 0..3 {
        assert!(rt.find(&format!("graph-n{i}-dot")).is_some(), "node {i}");
        assert!(rt.find(&format!("graph-n{i}-label")).is_some(), "label {i}");
    }
    rt.click("graph-n1-dot");
    rt.frame(1.0 / 60.0);
    let opened = self::host(&rt).commands().iter().any(|c| {
        matches!(c, UiCommand::PluginAction { plugin, action }
            if plugin == "vault_graph" && action.name == "vault:open:ideas.md")
    });
    assert!(opened, "commands: {:?}", self::host(&rt).commands());
}

#[test]
fn zen_mode_hides_the_chrome() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(MARKDOWN, "notes.md"));
    let mut host = SimpleHost::new(ws);
    host.set_chrome_modes(true, false);
    let rt = runtime(host);
    assert!(rt.find("top-bar").is_none());
    assert!(rt.find("status-bar").is_none());
    assert!(rt.find("zen-hint").is_some());
    assert!(rt.find("p1r0").is_some(), "the text still renders");

    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(MARKDOWN, "notes.md"));
    let mut host = SimpleHost::new(ws);
    host.set_chrome_modes(false, true);
    let rt = runtime(host);
    assert!(rt.find("top-bar").is_none(), "minimal hides the toolbar");
    assert!(
        rt.find("status-bar").is_some(),
        "minimal keeps the status bar"
    );
}

fn rect_of(rt: &Runtime<UiState>, key: &str) -> [f32; 4] {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("{key} is laid out"))
}

#[test]
fn hero_cards_and_sparklines_render_and_click_through() {
    let open = Action::new("wrap:period:year");
    let doc = UiDocument {
        roots: vec![0],
        nodes: vec![
            UiNode {
                children: vec![1, 2, 3, 4],
                ..UiNode::new("root", NodeKind::Col)
            },
            UiNode::hero_card(
                "hero",
                "Your Year Wrapped",
                "412h 5m · 18.4k lines · 12-day streak",
                Face::Accent,
            )
            .with_action(open.clone()),
            UiNode::sparkline(
                "spark",
                "Last 14 days",
                vec![0, 3, -2, 40, 12, i64::MAX, 7],
                "avg 1h 2m/day",
                Face::Accent,
            ),
            UiNode::sparkline("empty", "Nothing yet", Vec::new(), "", Face::Muted),
            UiNode::hero_card("static", "No action", "", Face::Success),
        ],
        ..UiDocument::default()
    };
    for palette in [themed("tokyo-night"), themed("catppuccin-latte")] {
        let mut host = SimpleHost::new(Workspace::with_text(RUST));
        host.set_theme(palette, "Theme");
        host.set_sidebar(vec![SidebarPanel {
            plugin: "wrapped".into(),
            title: "Wrapped".into(),
            document: doc.clone(),
        }]);
        let mut rt = runtime(host);
        rt.frame(2.0 / 60.0);
        let [sx, _, sw, _] = rect_of(&rt, "sidebar");
        for key in [
            "wrapped:hero",
            "wrapped:spark",
            "wrapped:empty",
            "wrapped:static",
        ] {
            let [x, _, w, h] = rect_of(&rt, key);
            assert!(h > 0.0, "{key} has height");
            assert!(x + w <= sx + sw + 0.5, "{key} stays inside the sidebar");
        }
        // The sparkline is a real chart, taller than a text row.
        assert!(rect_of(&rt, "wrapped:spark")[3] >= 44.0);
        rt.click("wrapped:hero");
        rt.frame(1.0 / 60.0);
        let clicked = self::host(&rt).commands().iter().any(|c| {
            matches!(c, UiCommand::PluginAction { plugin, action } if plugin == "wrapped" && *action == open)
        });
        assert!(clicked, "commands: {:?}", self::host(&rt).commands());
    }
}

fn sample_drawer() -> TerminalDrawer {
    TerminalDrawer {
        visible: true,
        focused: true,
        input: String::new(),
        snapshot: TerminalDrawerSnapshot {
            shell: "zsh".into(),
            cwd: "~/zeile".into(),
            running: false,
            exit_code: Some(101),
            lines: vec![
                TerminalDrawerLine {
                    text: "$ cargo test".into(),
                    spans: Vec::new(),
                },
                TerminalDrawerLine {
                    text: "error[E0308]: mismatched types".into(),
                    spans: vec![TerminalSpan {
                        start: 0,
                        end: 5,
                        fg: "red".into(),
                        bold: true,
                    }],
                },
                TerminalDrawerLine {
                    text: "  --> src/config.rs:42:9".into(),
                    spans: vec![TerminalSpan {
                        start: 6,
                        end: 99,
                        fg: "bright_blue".into(),
                        bold: false,
                    }],
                },
            ],
            detected_errors: vec![TerminalDrawerError {
                path: "src/config.rs".into(),
                line: 42,
                col: 9,
                text: "mismatched types".into(),
            }],
        },
    }
}

#[test]
fn terminal_drawer_renders_types_runs_and_opens_errors() {
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_terminal(Some(sample_drawer()));
    let mut rt = runtime(host);
    rt.frame(2.0 / 60.0);
    for key in [
        "terminal-drawer",
        "term-header",
        "term-clear",
        "term-kill",
        "term-close",
        "term-line-0",
        "term-line-2",
        "term-error-0",
        "term-prompt",
    ] {
        assert!(rt.find(key).is_some(), "{key} is laid out");
    }
    // The drawer docks under the editor and above the status bar, inside the window.
    let [_, y, _, h] = rect_of(&rt, "terminal-drawer");
    assert!(y > 100.0 && y + h <= SIZE.1, "drawer at {y}+{h}");

    // Typing goes to the focused prompt, not the buffer; Enter runs it.
    let before = active_text(&rt);
    type_text(&mut rt, "ls -la");
    assert_eq!(
        self::host(&rt).terminal().map(|d| d.input.as_str()),
        Some("ls -la")
    );
    assert_eq!(active_text(&rt), before, "the buffer is untouched");
    press(&mut rt, Key::Backspace);
    press(&mut rt, Key::Enter);
    assert!(
        self::host(&rt)
            .commands()
            .contains(&UiCommand::TerminalInput("ls -l".into())),
        "{:?}",
        self::host(&rt).commands()
    );
    assert_eq!(
        self::host(&rt).terminal().map(|d| d.input.as_str()),
        Some("")
    );

    // Ctrl-C interrupts.
    rt.key(KeyEvent {
        key: Key::Text("c".into()),
        mods: Mods {
            ctrl: true,
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert!(
        self::host(&rt)
            .commands()
            .contains(&UiCommand::TerminalInterrupt)
    );

    // Esc hands the keys back to the editor; clicking the drawer takes them again.
    press(&mut rt, Key::Escape);
    assert_eq!(self::host(&rt).terminal().map(|d| d.focused), Some(false));
    type_text(&mut rt, "x");
    assert_eq!(
        self::host(&rt).terminal().map(|d| d.input.as_str()),
        Some("")
    );
    rt.click("term-line-1");
    rt.frame(1.0 / 60.0);
    assert_eq!(self::host(&rt).terminal().map(|d| d.focused), Some(true));

    // An error pill opens its location.
    rt.click("term-error-0");
    rt.frame(1.0 / 60.0);
    assert!(
        self::host(&rt)
            .commands()
            .contains(&UiCommand::OpenTerminalError {
                path: "src/config.rs".into(),
                line: 42,
                col: 9,
            }),
        "{:?}",
        self::host(&rt).commands()
    );

    // Close hides it.
    rt.click("term-close");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("terminal-drawer").is_none());
}

#[test]
fn agent_follow_hud_and_highlighted_rows_render() {
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    let buffer = host.workspace().active_pane().buffer_id;
    host.set_agent_follow(Some(AgentFollowBanner {
        active: true,
        task_title: "Refactor config parser".into(),
        agent_name: "claude".into(),
        project: "zeile".into(),
        summary: "+24 -6 · Following live".into(),
        highlighted_lines: vec![1, 2],
        buffer: Some(buffer),
    }));
    let mut rt = runtime(host);
    rt.frame(2.0 / 60.0);
    for key in [
        "agent-hud",
        "agent-hud-task",
        "agent-hud-summary",
        "agent-hud-pause",
    ] {
        assert!(rt.find(key).is_some(), "{key} is laid out");
    }
    // The HUD floats inside the editor panes, near the top right.
    let [hx, hy, hw, _] = rect_of(&rt, "agent-hud");
    assert!(hx + hw <= SIZE.0 && hx > SIZE.0 / 3.0, "HUD x {hx}+{hw}");
    assert!(hy < SIZE.1 / 3.0, "HUD y {hy}");
    assert!(
        self::host(&rt)
            .agent_follow()
            .is_some_and(|b| b.highlights(buffer, 2))
    );

    rt.click("agent-hud-pause");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(
        self::host(&rt)
            .commands()
            .contains(&UiCommand::ToggleAgentFollow)
    );
    assert!(rt.find("agent-hud").is_none(), "pausing hides the HUD");
}
