//! Headless UI tests: real Rune runtime, no window.

use std::path::PathBuf;

use rune::{Env, Ime, Key, KeyEvent, Mods, PointerButton, Runtime};
use zeile_core::{
    CommandId, DocumentText, GeneratedBuffer, GeneratedLine, Mode, PanelBuffer, ProjectionKind,
    TextDocument, Workspace,
};
use zeile_protocol::{
    Action, Face, GraphEdge, GraphNode, LAYOUT_CANVAS, NodeKind, UiDocument, UiNode, UiToast,
};
use zeile_ui_rune::{
    AgentFollowBanner, EditorHost, KeymapPickerOverlay, KeymapRow, LaunchSpec, PickerKind,
    PickerOverlay, PickerRow, RecentProject, SidebarPanel, SimpleHost, StartPage, TerminalDrawer,
    TerminalDrawerError, TerminalDrawerLine, TerminalDrawerSnapshot, TerminalSpan, ThemePalette,
    ThemePickerOverlay, ThemeRow, UiCommand, UiOverlay, UiState,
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
    assert!(rt.find("top-bar").is_some());
    assert!(rt.find("palette-launcher").is_some());
    assert!(rt.find("ruler-1").is_some(), "the overview ruler shows");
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
fn rust_card_opens_source_and_the_pencil_reveals_the_directive() {
    let source = "# Client\n\n![[src/lib.rs#Client::new]]\n";
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(source, "guide.md"));
    let pane = ws.active_pane_id();
    let mut rt = runtime(SimpleHost::new(ws));
    for action in ["open", "body"] {
        rt.click(&format!("code-embed-1-2-{action}"));
        rt.frame(1.0 / 60.0);
        assert_eq!(
            host(&rt).commands().last(),
            Some(&UiCommand::OpenCodeEmbed { pane, line: 2 })
        );
    }
    rt.click("code-embed-1-2-edit");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        host(&rt).commands().last(),
        Some(&UiCommand::Click {
            pane,
            offset: zeile_core::ByteOffset("# Client\n\n".len()),
        })
    );
    assert!(rt.find("code-embed-1-2").is_none());
    assert_eq!(active_text(&rt), source);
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
            source_node: String::new(),
            palette: None,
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

/// The Morrow v1.0 inspector cards: an explore status row, recorded host calls, the two
/// time-travel buttons side by side, and a long fork outcome. They fit the sidebar and the
/// buttons reach the host.
#[test]
fn morrow_v1_inspector_cards_fit_the_sidebar_and_click_through() {
    let fork = Action::new("inspector:fork_replay:7");
    let save = Action::new("inspector:save_test:7");
    let long = format!(
        "fork PluginView(title: \"Outline\", lines: [{}])",
        "GenLine(…), ".repeat(12)
    );
    let doc = UiDocument {
        roots: vec![0, 4],
        nodes: vec![
            UiNode {
                text: "Explore · Outline.init".into(),
                children: vec![1],
                ..UiNode::new("explore", NodeKind::Section)
            },
            UiNode {
                children: vec![2, 3],
                ..UiNode::new("explore-badges", NodeKind::Row)
            },
            UiNode::badge("explore-status", "exhaustive", Face::Success),
            UiNode::badge("explore-coverage", "12/14 branches", Face::Accent),
            UiNode {
                text: "Time travel · outline.view #7".into(),
                children: vec![5, 8, 11],
                ..UiNode::new("travel", NodeKind::Section)
            },
            UiNode {
                children: vec![6, 7],
                ..UiNode::new("travel-call-0-row", NodeKind::Row)
            },
            UiNode::badge("travel-call-0-index", "#0", Face::Muted),
            UiNode {
                text: "buffer_kind() → \"code\"".into(),
                ..UiNode::new("travel-call-0-text", NodeKind::Text)
            },
            UiNode {
                children: vec![9, 10],
                ..UiNode::new("travel-actions", NodeKind::Row)
            },
            UiNode {
                text: "Save .mr test".into(),
                action: Some(save.clone()),
                ..UiNode::new("travel-save-test", NodeKind::Button)
            },
            UiNode {
                text: "Fork what-if".into(),
                action: Some(fork.clone()),
                ..UiNode::new("travel-fork", NodeKind::Button)
            },
            UiNode {
                text: long,
                face: Face::Warning,
                ..UiNode::new("fork-forked", NodeKind::Text)
            },
        ],
        ..UiDocument::default()
    };
    doc.validate().expect("a valid document");
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_sidebar(vec![SidebarPanel {
        plugin: "inspector".into(),
        title: "Inspector".into(),
        document: doc,
    }]);
    let mut rt = runtime(host);
    rt.frame(2.0 / 60.0);
    let [sx, _, sw, _] = rect_of(&rt, "sidebar");
    for key in [
        "inspector:explore-badges",
        "inspector:explore-status",
        "inspector:travel-call-0-row",
        "inspector:travel-actions",
        "inspector:travel-save-test",
        "inspector:travel-fork",
        "inspector:fork-forked",
    ] {
        let [x, _, w, _] = rect_of(&rt, key);
        assert!(
            x + w <= sx + sw + 0.5,
            "{key} overflows: {x}+{w} > {sx}+{sw}"
        );
    }
    let [save_x, save_y, save_w, _] = rect_of(&rt, "inspector:travel-save-test");
    let [fork_x, fork_y, _, _] = rect_of(&rt, "inspector:travel-fork");
    assert!(
        (save_y - fork_y).abs() < 0.5 && fork_x >= save_x + save_w,
        "the two time-travel actions share one row"
    );
    for (key, action) in [
        ("inspector:travel-fork", &fork),
        ("inspector:travel-save-test", &save),
    ] {
        rt.click(key);
        rt.frame(1.0 / 60.0);
        let got = self::host(&rt).commands().iter().any(|c| {
            matches!(c, UiCommand::PluginAction { plugin, action: a } if plugin == "inspector" && a == action)
        });
        assert!(got, "{key}: {:?}", self::host(&rt).commands());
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
    rt.click("btn-terminal");
    rt.frame(4.0 / 60.0);
    let cmds = host(&rt).commands().to_vec();
    assert!(cmds.contains(&UiCommand::OpenKeymapPicker), "{cmds:?}");
    assert!(cmds.contains(&UiCommand::OpenThemePicker), "{cmds:?}");
    assert!(cmds.contains(&UiCommand::ToggleTerminal), "{cmds:?}");
}

#[test]
fn theme_picker_overlay_renders_swatches_and_picks_rows() {
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_theme(themed("catppuccin-mocha"), "Catppuccin Mocha");
    host.set_overlay(Some(UiOverlay::ThemePicker(ThemePickerOverlay {
        filter: Default::default(),
        sandbox: false,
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
            source_node: String::new(),
            label: (*b).to_owned(),
            badge: (*b).to_owned(),
            description: "a keymap home".into(),
            chords: vec!["space f".into(), "x".into()],
            active: i == 0,
        })
        .collect();
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_overlay(Some(UiOverlay::KeymapPicker(KeymapPickerOverlay {
        sandbox: false,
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
        preview: None,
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
    // The frosted HUD floats at the bottom center of the editor canvas.
    let [hx, hy, hw, _] = rect_of(&rt, "agent-hud");
    let center = hx + hw / 2.0;
    assert!(
        (center - SIZE.0 / 2.0).abs() < SIZE.0 / 4.0,
        "HUD centered: {hx}+{hw}"
    );
    assert!(hy > SIZE.1 * 2.0 / 3.0, "HUD y {hy}");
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

fn key_with_prefix(rt: &Runtime<UiState>, prefix: &str) -> Option<String> {
    rt.elements()
        .iter()
        .filter_map(|e| e.key.as_deref())
        .find(|k| k.starts_with(prefix))
        .map(ToOwned::to_owned)
}

#[test]
fn the_search_field_makes_room_for_the_buttons() {
    for width in [
        1440.0, 1000.0, 900.0, 700.0, 599.0, 520.0, 459.0, 420.0, 360.0,
    ] {
        let mut host = SimpleHost::new(Workspace::with_text(RUST));
        host.set_branch("main", true);
        let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
            .headless_runtime((width, 700.0), Env::new(true, 2.0));
        rt.frame(1.0 / 60.0);
        let field = rect_of(&rt, "palette-launcher");
        let left = if width < 600.0 {
            "brand-mark"
        } else {
            "project-selector"
        };
        let left = rect_of(&rt, left);
        for button in ["btn-shortcuts", "btn-split", "btn-settings"] {
            let b = rect_of(&rt, button);
            assert!(
                field[0] + field[2] <= b[0],
                "{button} at {width}: {field:?} {b:?}"
            );
            assert!(b[0] + b[2] <= width, "{button} at {width}: {b:?}");
        }
        assert!(
            left[0] + left[2] <= field[0],
            "at {width}: {left:?} {field:?}"
        );
    }
}

#[test]
fn command_strip_buttons_reach_the_host() {
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_branch("main", true);
    let mut rt = runtime(host);
    for key in [
        "top-bar",
        "brand-mark",
        "project-selector",
        "project-branch",
        "palette-launcher",
        "btn-split",
        "btn-terminal",
        "btn-agent",
        "btn-zen",
        "btn-sidebar",
    ] {
        assert!(rt.find(key).is_some(), "{key} is laid out");
    }
    let [_, _, w, h] = rect_of(&rt, "top-bar");
    assert!((h - 34.0).abs() < 0.5, "the strip is 34pt tall: {h}");
    assert!((w - SIZE.0).abs() < 0.5, "the strip spans the window: {w}");
    for key in [
        "palette-launcher",
        "project-selector",
        "btn-agent",
        "btn-split",
    ] {
        rt.click(key);
        rt.frame(1.0 / 60.0);
    }
    let cmds = host_cmds(&rt);
    assert!(cmds.contains(&UiCommand::OpenCommandPalette), "{cmds:?}");
    assert!(cmds.contains(&UiCommand::OpenProjects), "{cmds:?}");
    assert!(cmds.contains(&UiCommand::ToggleAgentMode), "{cmds:?}");
    assert!(
        cmds.contains(&UiCommand::RunCommand(CommandId::SplitVertical)),
        "{cmds:?}"
    );
    assert_eq!(
        self::host(&rt).workspace().layout().panes().len(),
        2,
        "the split button splits"
    );
}

/// Runs half a second of frames so springs and delays finish.
fn settle(rt: &mut Runtime<UiState>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

fn host_cmds(rt: &Runtime<UiState>) -> Vec<UiCommand> {
    host(rt).commands().to_vec()
}

#[test]
fn tabs_switch_and_close_buffers() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(RUST, "main.rs"));
    ws.open_document(doc_with_path(MARKDOWN, "notes.md"));
    let host = SimpleHost::new(ws);
    let pane = host.workspace().active_pane().id;
    let shown = host.workspace().active_pane().buffer_id;
    let tabs = host.tabs(pane);
    assert!(tabs.len() >= 2, "{tabs:?}");
    let other = tabs
        .iter()
        .find(|t| t.buffer != shown)
        .expect("a second tab")
        .buffer;
    let tab_key = |b: zeile_core::BufferId| format!("tab-{}-{}", pane.0, b.0);
    let mut rt = runtime(host);
    assert!(rt.find(&tab_key(shown)).is_some());
    assert!(rt.find(&tab_key(other)).is_some());
    assert!(
        rt.find(&format!("tab-underline-{}", pane.0)).is_some(),
        "the active tab is underlined"
    );
    let [_, _, _, h] = rect_of(&rt, &tab_key(shown));
    assert!((h - 32.0).abs() < 0.5, "tabs are 32pt tall: {h}");

    rt.click(&tab_key(other));
    rt.frame(1.0 / 60.0);
    assert_eq!(self::host(&rt).workspace().active_pane().buffer_id, other);

    // A middle click closes the tab under the pointer.
    let (x, y) = rt.find(&tab_key(shown)).expect("first tab");
    rt.button_down(x, y, PointerButton::Middle);
    rt.button_up(x, y, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    assert!(
        host_cmds(&rt).contains(&UiCommand::CloseBuffer(shown)),
        "{:?}",
        host_cmds(&rt)
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.find(&tab_key(shown)).is_none(), "the closed tab is gone");
}

#[test]
fn breadcrumb_shows_in_full_chrome_only() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(RUST, "src/main.rs"));
    let pane = ws.active_pane().id;
    let crumb = format!("crumb-{}", pane.0);
    let rt = runtime(SimpleHost::new(ws));
    assert!(rt.find(&crumb).is_some(), "the breadcrumb shows");
    let [_, _, _, h] = rect_of(&rt, &crumb);
    assert!((h - 22.0).abs() < 0.5, "the breadcrumb is 22pt tall: {h}");

    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(RUST, "src/main.rs"));
    let mut host = SimpleHost::new(ws);
    host.set_chrome_modes(false, true);
    let rt = runtime(host);
    assert!(rt.find(&crumb).is_none(), "minimal chrome hides it");
    assert!(
        rt.find("top-bar").is_none(),
        "minimal chrome hides the strip"
    );
}

#[test]
fn dragging_a_divider_resizes_the_split() {
    let mut ws = Workspace::with_text(RUST);
    let _ = ws.execute_command(CommandId::SplitVertical);
    let mut rt = runtime(SimpleHost::new(ws));
    rt.frame(1.0 / 60.0);
    let divider = key_with_prefix(&rt, "divider-v-").expect("a vertical divider");
    let [x0, _, w0, _] = rect_of(&rt, &divider);
    let (x, y) = rt.find(&divider).expect("divider center");
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x + 120.0, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x + 120.0, y);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let grew = host_cmds(&rt)
        .iter()
        .any(|c| matches!(c, UiCommand::ResizeSplit { delta, .. } if *delta > 0.0));
    assert!(grew, "{:?}", host_cmds(&rt));
    let [x1, _, w1, _] = rect_of(&rt, &divider);
    assert!(
        x1 + w1 / 2.0 > x0 + w0 / 2.0 + 60.0,
        "the divider followed the drag: {x0} -> {x1}"
    );
}

#[test]
fn ruler_click_jumps_to_the_line() {
    let text: String = (0..400).map(|i| format!("let v{i} = {i};\n")).collect();
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(&text, "long.rs"));
    let pane = ws.active_pane().id;
    let mut rt = runtime(SimpleHost::new(ws));
    let ruler = format!("ruler-{}", pane.0);
    let [x, y, w, h] = rect_of(&rt, &ruler);
    assert!((w - 10.0).abs() < 0.5, "the ruler is 10pt wide: {w}");
    rt.pointer_down(x + w / 2.0, y + h - 4.0);
    rt.pointer_up(x + w / 2.0, y + h - 4.0);
    rt.frame(1.0 / 60.0);
    let line = host_cmds(&rt).iter().find_map(|c| match c {
        UiCommand::RulerJump { line, .. } => Some(*line),
        _ => None,
    });
    assert!(
        line.is_some_and(|l| l > 300),
        "jumped near the end: {line:?}"
    );
}

fn toast(severity: &str, title: &str, action: &str) -> UiToast {
    UiToast {
        severity: severity.into(),
        title: title.into(),
        detail: String::new(),
        action_cmd: action.into(),
    }
}

#[test]
fn toasts_stack_bottom_right_and_dismiss() {
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_toasts(vec![
        toast("info", "Saved main.rs", ""),
        toast("warning", "git_status took 40ms", "plugin.git_status"),
    ]);
    let mut rt = runtime(host);
    for key in ["toast-dock", "toast-0", "toast-1", "toast-1-action"] {
        assert!(rt.find(key).is_some(), "{key} is laid out");
    }
    let [x, y, w, _] = rect_of(&rt, "toast-0");
    assert!(
        x + w > SIZE.0 * 0.75 && y > SIZE.1 / 2.0,
        "bottom right: {x},{y}"
    );

    rt.click("toast-1-action");
    rt.frame(1.0 / 60.0);
    assert!(
        host_cmds(&rt).contains(&UiCommand::ToastAction(1)),
        "{:?}",
        host_cmds(&rt)
    );
    rt.click("toast-0-close");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(host_cmds(&rt).contains(&UiCommand::DismissToast(0)));
    assert!(rt.find("toast-1").is_none(), "one toast is left");
}

#[test]
fn start_page_offers_keymaps_themes_and_recents() {
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_start_page(Some(StartPage {
        no_folder: false,
        palettes: Default::default(),
        design: None,
        sandbox: false,
        recent: vec![RecentProject {
            name: "zeile".into(),
            path: "/src/zeile".into(),
            when: "today".into(),
        }],
        keymap: "helix".into(),
        theme: "zeile-dark".into(),
    }));
    let mut rt = runtime(host);
    for key in [
        "start-page",
        "start-wordmark",
        "start-keymap-helix",
        "start-keymap-neovim",
        "start-keymap-emacs",
        "start-keymap-doom",
        "start-theme-zeile-dark",
        "start-theme-zeile-light",
        "start-theme-tokyo-night",
        "start-recent-0",
        "start-note",
    ] {
        assert!(rt.find(key).is_some(), "{key} is laid out");
    }
    rt.click("start-keymap-neovim");
    rt.frame(1.0 / 60.0);
    rt.click("start-theme-tokyo-night");
    rt.frame(1.0 / 60.0);
    rt.click("start-recent-0");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let cmds = host_cmds(&rt);
    assert!(
        cmds.contains(&UiCommand::SelectKeymap("neovim".into())),
        "{cmds:?}"
    );
    assert!(
        cmds.contains(&UiCommand::SelectTheme("tokyo-night".into())),
        "{cmds:?}"
    );
    assert!(
        cmds.contains(&UiCommand::OpenRecentProject("/src/zeile".into())),
        "{cmds:?}"
    );
    assert!(
        rt.find("start-page").is_none(),
        "opening a project closes it"
    );
    assert!(rt.find("p1r0").is_some(), "the editor is back");
}

#[test]
fn theme_picker_shows_the_last_choice_on_a_laptop() {
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    let mut rows = theme_rows();
    for row in &mut rows {
        row.family.clone_from(&row.name);
    }
    let selected = rows.len() - 1;
    host.set_overlay(Some(UiOverlay::ThemePicker(ThemePickerOverlay {
        filter: Default::default(),
        sandbox: false,
        query: String::new(),
        rows,
        selected,
        status: "Themes".into(),
    })));
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime((1050., 640.), Env::new(true, 2.0));
    settle(&mut rt);
    let [_, y, _, h] = rect_of(&rt, &format!("theme-row-{selected}"));
    assert!(y > 0. && y + h <= 610., "row {y} + {h}");
}

#[test]
fn theme_sheet_filters_light_and_dark() {
    let rows = theme_rows();
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_overlay(Some(UiOverlay::ThemePicker(ThemePickerOverlay {
        filter: Default::default(),
        sandbox: false,
        query: String::new(),
        rows: rows.clone(),
        selected: 0,
        status: format!("{} themes", rows.len()),
    })));
    let mut rt = runtime(host);
    let [x, _, w, _] = rect_of(&rt, "theme-picker-card");
    assert!(
        x + w > SIZE.0 - 40.0 && w < 480.0,
        "a right-side sheet: {x}+{w}"
    );
    rt.click("theme-filter-light");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    for (i, row) in rows.iter().enumerate() {
        if !row.is_light {
            assert!(
                rt.find(&format!("theme-row-{i}")).is_none(),
                "dark {} hidden",
                row.id
            );
        }
    }
    let shown = (0..rows.len())
        .filter(|i| rt.find(&format!("theme-row-{i}")).is_some())
        .count();
    assert!(shown > 0, "light themes stay listed");
}

#[test]
fn whichkey_sheet_shows_the_pending_chord() {
    let mut rt = runtime(SimpleHost::new(Workspace::with_text(RUST)));
    press(&mut rt, Key::Text(" ".into()));
    assert!(
        host(&rt).workspace().keymap().is_pending(),
        "space starts a chord"
    );
    // The sheet waits a beat (200 ms by default) before it appears.
    settle(&mut rt);
    for key in ["pending-infobox", "whichkey-crumb", "whichkey-grid"] {
        assert!(rt.find(key).is_some(), "{key} is laid out");
    }
    press(&mut rt, Key::Escape);
    assert!(
        !host(&rt).workspace().keymap().is_pending(),
        "escape ends the chord"
    );
    settle(&mut rt);
    assert!(
        rt.find("pending-infobox").is_none(),
        "escape closes the sheet"
    );
}

#[test]
fn canvas_layout_panels_fill_the_center() {
    let mut header = UiNode::new("wrap.header", NodeKind::Header);
    header.text = "Zeile Wrapped".into();
    let metric = |id: &str, label: &str, value: &str| {
        let mut m = UiNode::new(id, NodeKind::Metric);
        m.text = label.into();
        m.detail = value.into();
        m
    };
    let doc = UiDocument {
        roots: vec![0, 1, 2, 6],
        nodes: vec![
            header,
            UiNode::hero_card("wrap.hero", "412h 5m", "this year", Face::Accent),
            UiNode {
                children: vec![3, 4, 5],
                ..UiNode::new("wrap.metrics", NodeKind::Row)
            },
            metric("m-lines", "Lines", "18.4k"),
            metric("m-streak", "Streak", "12 days"),
            metric("m-files", "Files", "214"),
            UiNode::sparkline(
                "wrap.activity",
                "Last 7 days",
                vec![2, 5, 3, 9, 4, 7, 6],
                "avg 1h/day",
                Face::Accent,
            ),
        ],
        layout: LAYOUT_CANVAS.into(),
        ..UiDocument::default()
    };
    let mut host = SimpleHost::new(Workspace::with_text(RUST));
    host.set_canvas_export(UiCommand::RunCommand(CommandId::ExportWrappedPng));
    host.set_sidebar(vec![SidebarPanel {
        plugin: "wrapped".into(),
        title: "Wrapped".into(),
        document: doc,
    }]);
    let mut rt = runtime(host);
    for key in [
        "canvas",
        "canvas-wrapped",
        "canvas-hero",
        "kpi-0",
        "canvas-spark",
    ] {
        assert!(rt.find(key).is_some(), "{key} is laid out");
    }
    assert!(
        rt.find("sidebar").is_none(),
        "a canvas panel is not a rail panel"
    );
    rt.click("canvas-export");
    rt.frame(1.0 / 60.0);
    assert!(
        host_cmds(&rt).contains(&UiCommand::RunCommand(CommandId::ExportWrappedPng)),
        "{:?}",
        host_cmds(&rt)
    );
}

#[test]
fn dropped_files_reach_the_host() {
    let mut rt = runtime(SimpleHost::new(Workspace::with_text(RUST)));
    let path = PathBuf::from("/notes/today.md");
    rt.drop_files(vec![path.clone()], Some((SIZE.0 / 2.0, SIZE.1 / 2.0)));
    rt.frame(1.0 / 60.0);
    assert!(
        host_cmds(&rt).contains(&UiCommand::DropFiles(vec![path])),
        "{:?}",
        host_cmds(&rt)
    );
}

#[test]
fn graph_pans_zooms_and_resets() {
    let mut ws = Workspace::with_text("# Index\n");
    let buffer = ws.open_panel(PanelBuffer {
        plugin_id: "vault_graph".into(),
        title: "Knowledge Graph".into(),
        json_view: String::new(),
    });
    let doc = UiDocument {
        graph_nodes: vec![
            graph_node("index.md", true, false),
            graph_node("ideas.md", false, false),
            graph_node("todo.org", false, false),
        ],
        graph_edges: vec![
            GraphEdge::new("index.md", "ideas.md"),
            GraphEdge::new("index.md", "todo.org"),
        ],
        ..UiDocument::default()
    };
    let mut host = SimpleHost::new(ws);
    host.set_panel_document(buffer, doc);
    let mut rt = runtime(host);
    for key in ["graph-legend", "graph-n0-here", "graph-zoom", "graph-reset"] {
        assert!(rt.find(key).is_some(), "{key} is laid out");
    }
    settle(&mut rt);
    let before = rect_of(&rt, "graph-n1-dot");
    rt.click("graph-zoom-in");
    settle(&mut rt);
    let zoomed = rect_of(&rt, "graph-n1-dot");
    assert_ne!(before[..2], zoomed[..2], "zooming moves the nodes");
    assert!(rt.find("graph-zoom").is_some());
    rt.click("graph-reset");
    settle(&mut rt);
    let reset = rect_of(&rt, "graph-n1-dot");
    assert!(
        (reset[0] - before[0]).abs() < 0.5 && (reset[1] - before[1]).abs() < 0.5,
        "reset restores the fitted view: {before:?} vs {reset:?}"
    );
}

// ----- Wave 6B: Git Workbench, Config Studio, live typography ------------------------------

mod wave6b {
    use super::*;
    use zeile_protocol::{EditorConfig, render_config_mr};
    use zeile_ui_rune::{
        FontOption, GitBranchView, GitDiffHunkView, GitDiffLine, GitDiffLineKind, GitPromptKind,
        GitSectionKind, GitStashView, GitStatusItem, GitWorkbenchCmd, GitWorkbenchFocus,
        GitWorkbenchTab, GitWorkbenchView, SettingsCategoryTab, SettingsCmd, SettingsView,
        ViewPrefs, code_font_features,
    };

    fn line(kind: GitDiffLineKind, old: Option<u32>, new: Option<u32>, text: &str) -> GitDiffLine {
        GitDiffLine {
            kind,
            old_line: old,
            new_line: new,
            text: text.to_owned(),
            ..GitDiffLine::default()
        }
    }

    fn item(path: &str, status: &str, section: GitSectionKind) -> GitStatusItem {
        GitStatusItem {
            path: path.to_owned(),
            status: status.to_owned(),
            section,
            added: Some(3),
            removed: Some(1),
        }
    }

    /// Hunk indices are deliberately not list positions: commands must carry the index.
    fn workbench() -> GitWorkbenchView {
        GitWorkbenchView {
            branch: "main".into(),
            upstream: Some("origin/main".into()),
            ahead: 2,
            behind: 1,
            head_short: "1c75a8f".into(),
            head_subject: "feat(app): wire the overhaul".into(),
            status_items: vec![
                item("src/host.rs", "M", GitSectionKind::Staged),
                item("src/pane.rs", "M", GitSectionKind::Unstaged),
                item("README.md", "M", GitSectionKind::Unstaged),
                item("notes.org", "?", GitSectionKind::Untracked),
            ],
            diff_title: "src/host.rs".into(),
            diff_hunks: vec![
                GitDiffHunkView {
                    index: 3,
                    header: "@@ -1,3 +1,3 @@ fn main()".into(),
                    added: 1,
                    removed: 1,
                    lines: vec![
                        line(GitDiffLineKind::Context, Some(1), Some(1), "use a;"),
                        line(GitDiffLineKind::Removed, Some(2), None, "use b;"),
                        line(GitDiffLineKind::Added, None, Some(2), "use c; // -> !="),
                    ],
                    file_path: None,
                },
                GitDiffHunkView {
                    index: 7,
                    header: "@@ -40,2 +40,3 @@".into(),
                    added: 1,
                    removed: 0,
                    lines: vec![
                        line(GitDiffLineKind::Context, Some(40), Some(40), "}"),
                        line(GitDiffLineKind::Added, None, Some(41), "// new"),
                    ],
                    file_path: None,
                },
            ],
            branches: vec![
                GitBranchView {
                    name: "main".into(),
                    is_current: true,
                    ..GitBranchView::default()
                },
                GitBranchView {
                    name: "wave-6b".into(),
                    subject: "feat(ui): the workbench".into(),
                    ..GitBranchView::default()
                },
            ],
            stashes: vec![GitStashView {
                index: 4,
                selector: "stash@{4}".into(),
                branch: "main".into(),
                message: "WIP on main".into(),
            }],
            ..GitWorkbenchView::default()
        }
    }

    fn git_host() -> SimpleHost {
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut host = SimpleHost::new(ws);
        host.set_branch("main", false);
        host.set_git_workbench(Some(workbench()));
        host
    }

    fn view(rt: &Runtime<UiState>) -> GitWorkbenchView {
        host(rt)
            .git_workbench()
            .cloned()
            .expect("the workbench is open")
    }

    fn git_cmds(rt: &Runtime<UiState>) -> Vec<GitWorkbenchCmd> {
        host_cmds(rt)
            .into_iter()
            .filter_map(|c| match c {
                UiCommand::Git(g) => Some(g),
                _ => None,
            })
            .collect()
    }

    fn text_of(rt: &Runtime<UiState>, key: &str) -> String {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .and_then(|e| e.text)
            .unwrap_or_else(|| panic!("{key} shows text"))
    }

    fn press_mods(rt: &mut Runtime<UiState>, key: Key, mods: Mods) {
        rt.key(KeyEvent { key, mods });
        rt.frame(1.0 / 60.0);
    }

    fn ctrl() -> Mods {
        Mods {
            ctrl: true,
            cmd: true,
            ..Mods::default()
        }
    }

    #[test]
    fn git_workbench_fills_the_body_with_its_layout() {
        let mut rt = runtime(git_host());
        settle(&mut rt);
        for key in [
            "git-workbench",
            "git-top",
            "git-branch-name",
            "git-ahead-behind",
            "git-head-pill",
            "git-tabs",
            "git-tab-status",
            "git-tab-log",
            "git-fetch",
            "git-pull",
            "git-push",
            "git-commit",
            "git-close",
            "git-list",
            "git-list-header",
            "git-stage-all",
            "git-section-staged",
            "git-section-unstaged",
            "git-section-untracked",
            "git-file-0",
            "git-file-3",
            "git-diff",
            "git-diff-header",
            "git-hunk-header-3",
            "git-hunk-header-7",
            "git-stage-hunk-3",
            "git-discard-hunk-7",
            "git-keybar",
            "status-bar",
            "top-bar",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        assert!(rt.find("p1r0").is_none(), "the canvas replaces the panes");
        let [_, _, top_w, top_h] = rect_of(&rt, "git-top");
        assert!((top_h - 44.0).abs() < 0.5, "the strip is 44pt: {top_h}");
        assert!(
            (top_w - SIZE.0).abs() < 0.5,
            "the strip spans the window: {top_w}"
        );
        let [_, _, _, bar_h] = rect_of(&rt, "git-keybar");
        assert!((bar_h - 30.0).abs() < 0.5, "the keybar is 30pt: {bar_h}");
        let [list_x, _, list_w, _] = rect_of(&rt, "git-list");
        let [diff_x, _, diff_w, _] = rect_of(&rt, "git-diff");
        let share = list_w / (list_w + diff_w);
        assert!((share - 0.35).abs() < 0.02, "the list takes 35%: {share}");
        assert!(
            diff_x >= list_x + list_w - 1.0,
            "the diff sits right of the list"
        );
        assert_eq!(text_of(&rt, "git-branch-name"), "main");
    }

    #[test]
    fn git_workbench_keys_drive_the_host_and_never_edit_the_buffer() {
        let mut rt = runtime(git_host());
        settle(&mut rt);
        let before = active_text(&rt);

        press(&mut rt, Key::Text("j".into()));
        assert_eq!(view(&rt).selected_index, 1, "j moves down the list");
        press(&mut rt, Key::Text("s".into()));
        assert_eq!(
            view(&rt).status_items[1].section,
            GitSectionKind::Staged,
            "s stages the selected file"
        );
        press(&mut rt, Key::Text("u".into()));
        assert_eq!(view(&rt).status_items[1].section, GitSectionKind::Unstaged);
        press(&mut rt, Key::Text("k".into()));
        assert_eq!(view(&rt).selected_index, 0);

        // TAB moves to the diff, where j/k walk hunks by their index.
        press(&mut rt, Key::Tab);
        assert_eq!(view(&rt).focus, GitWorkbenchFocus::Diff);
        press(&mut rt, Key::Text("j".into()));
        assert_eq!(
            view(&rt).selected_hunk,
            7,
            "j selects the next hunk's index"
        );
        press(&mut rt, Key::Text("s".into()));
        assert!(
            git_cmds(&rt).contains(&GitWorkbenchCmd::StageHunk(7)),
            "{:?}",
            git_cmds(&rt)
        );
        press(&mut rt, Key::Text("k".into()));
        assert_eq!(view(&rt).selected_hunk, 3);
        press(&mut rt, Key::Text("x".into()));
        assert!(git_cmds(&rt).contains(&GitWorkbenchCmd::RequestDiscardHunk(3)));
        assert!(rt.find("git-prompt").is_some(), "discard asks first");
        press(&mut rt, Key::Text("n".into()));
        assert!(view(&rt).prompt.is_none(), "n cancels the discard");
        press(&mut rt, Key::Escape);
        assert_eq!(
            view(&rt).focus,
            GitWorkbenchFocus::List,
            "esc leaves the diff"
        );

        // Help overlay.
        press(&mut rt, Key::Text("?".into()));
        settle(&mut rt);
        assert!(rt.find("git-help").is_some(), "? shows every key");
        press(&mut rt, Key::Escape);
        settle(&mut rt);
        assert!(!view(&rt).show_help, "esc closes the help first");
        assert!(rt.find("git-help").is_none());

        // Tabs by number, and remote operations by letter.
        press(&mut rt, Key::Text("2".into()));
        assert_eq!(view(&rt).tab, GitWorkbenchTab::Log);
        press(&mut rt, Key::Text("1".into()));
        for k in ["f", "F", "P", "r", "S", "U"] {
            press(&mut rt, Key::Text(k.into()));
        }
        let cmds = git_cmds(&rt);
        for want in [
            GitWorkbenchCmd::SwitchTab(GitWorkbenchTab::Log),
            GitWorkbenchCmd::Fetch,
            GitWorkbenchCmd::Pull,
            GitWorkbenchCmd::Push,
            GitWorkbenchCmd::Refresh,
            GitWorkbenchCmd::StageAll,
            GitWorkbenchCmd::UnstageAll,
        ] {
            assert!(cmds.contains(&want), "{want:?} in {cmds:?}");
        }

        // `i` would enter insert mode in the buffer; unbound keys here do nothing.
        type_text(&mut rt, "iwy");
        press(&mut rt, Key::Delete);
        assert_eq!(active_text(&rt), before, "keys never reach the buffer");
        assert_eq!(host(&rt).workspace().mode(), Mode::Normal);

        // Ctrl chords the workbench does not claim still reach the editor keymap.
        press_mods(&mut rt, Key::Text("p".into()), ctrl());

        press(&mut rt, Key::Escape);
        settle(&mut rt);
        assert!(
            host(&rt).git_workbench().is_none(),
            "esc closes the workbench"
        );
        assert!(rt.find("git-workbench").is_none());
        assert!(rt.find("p1r0").is_some(), "the panes come back");
    }

    #[test]
    fn git_composer_and_prompts_take_typing_and_ime() {
        let mut rt = runtime(git_host());
        settle(&mut rt);
        let before = active_text(&rt);

        press(&mut rt, Key::Text("c".into()));
        settle(&mut rt);
        assert!(rt.find("git-composer").is_some(), "c opens the composer");
        assert!(rt.find("git-composer-scrim").is_some());
        type_text(&mut rt, "feat: add");
        rt.ime(Ime::Commit(" grün".into()));
        rt.frame(1.0 / 60.0);
        let c = view(&rt).composer.expect("composer");
        assert_eq!(c.subject, "feat: add grün");
        assert_eq!(c.staged_count, 1);
        assert_eq!(text_of(&rt, "git-composer-counter"), "14/72");
        press(&mut rt, Key::Backspace);
        assert_eq!(view(&rt).composer.unwrap().subject, "feat: add grü");
        press(&mut rt, Key::Enter);
        assert!(
            view(&rt).composer.unwrap().focus_body,
            "enter moves to the body"
        );
        type_text(&mut rt, "why");
        assert_eq!(view(&rt).composer.unwrap().body, "why");
        rt.click("git-composer-amend");
        rt.frame(1.0 / 60.0);
        assert!(view(&rt).composer.unwrap().amend);
        press_mods(&mut rt, Key::Enter, ctrl());
        assert!(git_cmds(&rt).contains(&GitWorkbenchCmd::CommitSubmit));
        assert!(view(&rt).composer.is_none(), "ctrl+enter commits");

        // A new-branch prompt: spaces type as dashes.
        press(&mut rt, Key::Text("b".into()));
        settle(&mut rt);
        assert!(rt.find("git-prompt-input").is_some());
        type_text(&mut rt, "feature x");
        let p = view(&rt).prompt.expect("prompt");
        assert_eq!(p.kind, GitPromptKind::NewBranch);
        assert_eq!(p.input, "feature-x");
        press(&mut rt, Key::Enter);
        assert!(git_cmds(&rt).contains(&GitWorkbenchCmd::PromptSubmit));
        assert!(view(&rt).prompt.is_none());

        // The file discard confirmation, answered with a click. The computer is busy while the
        // card slides in, so that takes longer than a second and must not make it deaf.
        press(&mut rt, Key::Text("x".into()));
        for _ in 0..5 {
            rt.frame(1.0 / 60.0);
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        settle(&mut rt);
        assert!(matches!(
            view(&rt).prompt.map(|p| p.kind),
            Some(GitPromptKind::ConfirmDiscard { is_hunk: false, .. })
        ));
        // A click counts once the question was in sight for half a second.
        std::thread::sleep(std::time::Duration::from_millis(550));
        rt.click("git-prompt-confirm");
        settle(&mut rt);
        assert!(git_cmds(&rt).contains(&GitWorkbenchCmd::ConfirmDiscard));

        // IME text with no field open is dropped, not inserted into the buffer.
        rt.ime(Ime::Commit("ß".into()));
        rt.frame(1.0 / 60.0);
        assert_eq!(active_text(&rt), before);
    }

    #[test]
    fn git_workbench_clicks_reach_the_host() {
        let mut rt = runtime(git_host());
        settle(&mut rt);
        rt.click("git-file-2");
        rt.frame(1.0 / 60.0);
        assert_eq!(view(&rt).selected_index, 2, "clicking a row selects it");
        rt.click("git-stage-hunk-7");
        rt.click("git-fetch");
        rt.click("git-push");
        // Discarding opens a modal confirmation over the workbench.
        rt.click("git-discard-hunk-3");
        rt.frame(1.0 / 60.0);
        let cmds = git_cmds(&rt);
        for want in [
            GitWorkbenchCmd::SelectIndex(2),
            GitWorkbenchCmd::StageHunk(7),
            GitWorkbenchCmd::RequestDiscardHunk(3),
            GitWorkbenchCmd::Fetch,
            GitWorkbenchCmd::Push,
        ] {
            assert!(cmds.contains(&want), "{want:?} in {cmds:?}");
        }
        rt.click("git-prompt-cancel");
        rt.frame(1.0 / 60.0);

        rt.click("git-tab-branches");
        settle(&mut rt);
        assert_eq!(view(&rt).tab, GitWorkbenchTab::Branches);
        assert!(
            rt.find("git-current-0").is_some(),
            "the current branch is marked"
        );
        assert!(
            rt.find("git-checkout-0").is_none(),
            "the current branch has no checkout"
        );
        press(&mut rt, Key::Text("j".into()));
        settle(&mut rt);
        rt.click("git-checkout-1");
        rt.frame(1.0 / 60.0);
        assert!(
            git_cmds(&rt).contains(&GitWorkbenchCmd::CheckoutBranch("wave-6b".into())),
            "{:?}",
            git_cmds(&rt)
        );

        rt.click("git-tab-stashes");
        settle(&mut rt);
        rt.click("git-stash-pop-0");
        rt.frame(1.0 / 60.0);
        assert!(
            git_cmds(&rt).contains(&GitWorkbenchCmd::StashPop(4)),
            "stash commands carry the stash index"
        );

        rt.click("git-commit");
        settle(&mut rt);
        assert!(
            rt.find("git-composer").is_some(),
            "the strip's Commit opens the composer"
        );
        rt.click("git-composer-cancel");
        settle(&mut rt);
        assert!(rt.find("git-composer").is_none());
        rt.click("git-close");
        settle(&mut rt);
        assert!(host(&rt).git_workbench().is_none());
    }

    fn settings_view(config: EditorConfig) -> SettingsView {
        SettingsView {
            rendered_mr: render_config_mr(&config),
            config,
            config_path: "~/.config/zeile/config.mr".into(),
            mono_fonts: vec![
                FontOption {
                    family: "JetBrainsMono Nerd Font".into(),
                    is_nerd_font: true,
                    supports_ligatures: true,
                },
                FontOption {
                    family: "Fira Code".into(),
                    is_nerd_font: false,
                    supports_ligatures: true,
                },
            ],
            resolved_mono: "JetBrainsMono Nerd Font".into(),
            resolved_ui: "Inter".into(),
            nerd_font_active: true,
            ..SettingsView::default()
        }
    }

    fn settings_host(v: SettingsView) -> SimpleHost {
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut host = SimpleHost::new(ws);
        host.set_settings_view(Some(v));
        host
    }

    fn studio(rt: &Runtime<UiState>) -> SettingsView {
        host(rt)
            .settings_view()
            .cloned()
            .expect("the studio is open")
    }

    #[test]
    fn config_studio_lays_out_rail_canvas_and_preview() {
        let mut rt = runtime(settings_host(settings_view(EditorConfig::default())));
        settle(&mut rt);
        for key in [
            "settings-studio",
            "settings-top",
            "settings-live-pill",
            "settings-search",
            "settings-search-caret",
            "settings-edit-source",
            "settings-reset",
            "settings-close",
            "settings-rail",
            "settings-tab-all",
            "settings-tab-typography",
            "settings-tab-source",
            "settings-typography-preview",
            "settings-font-badge",
            "settings-sample-code",
            "settings-nerd-glyphs",
            "setting-theme",
            "setting-ligatures",
            "setting-toggle-ligatures",
            "setting-stepper-font_size",
            "setting-fonts-font_family",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        assert!(rt.find("p1r0").is_none(), "the canvas replaces the panes");
        assert!(rt.find("settings-nerd-hint").is_none());
        let [_, _, _, top_h] = rect_of(&rt, "settings-top");
        assert!((top_h - 48.0).abs() < 0.5, "the top bar is 48pt: {top_h}");
        let [_, _, rail_w, _] = rect_of(&rt, "settings-rail");
        assert!((rail_w - 186.0).abs() < 1.0, "the rail is 186pt: {rail_w}");
        let [_, _, col_w, _] = rect_of(&rt, "settings-column");
        assert!(col_w <= 780.5, "the canvas column is capped: {col_w}");
        assert_eq!(text_of(&rt, "settings-ligature-state"), "Ligatures ON");
        assert_eq!(text_of(&rt, "settings-size-badge"), "14pt · 145%");
        let [_, _, caret_w, _] = rect_of(&rt, "settings-search-caret");
        assert!((caret_w - 1.5).abs() < 0.1, "a 1.5pt caret: {caret_w}");

        // Without a Nerd Font the glyph strip becomes a hint.
        let mut v = settings_view(EditorConfig::default());
        v.nerd_font_active = false;
        let mut rt = runtime(settings_host(v));
        settle(&mut rt);
        assert!(rt.find("settings-nerd-hint").is_some());
        assert!(rt.find("settings-nerd-glyphs").is_none());
    }

    #[test]
    fn config_studio_search_focus_and_toggles_own_the_keyboard() {
        let mut rt = runtime(settings_host(settings_view(EditorConfig::default())));
        settle(&mut rt);
        let before = active_text(&rt);

        type_text(&mut rt, "ligatures");
        settle(&mut rt);
        assert_eq!(studio(&rt).query, "ligatures");
        assert_eq!(active_text(&rt), before, "typing searches, not edits");
        assert!(rt.find("setting-ligatures").is_some());
        assert!(rt.find("setting-theme").is_none(), "the query filters rows");
        assert!(rt.find("settings-typography-preview").is_none());
        assert!(rt.find("settings-result-count").is_some());

        press(&mut rt, Key::Down);
        assert_eq!(studio(&rt).focused_setting_id.as_deref(), Some("ligatures"));
        press(&mut rt, Key::Text(" ".into()));
        assert!(!studio(&rt).config.ligatures, "space toggles the setting");
        assert!(
            !host(&rt).view_prefs_ref().ligatures,
            "the live prefs follow the config"
        );
        assert!(
            studio(&rt).rendered_mr.contains("ligatures: false"),
            "the Morrow source re-renders"
        );

        press(&mut rt, Key::Escape);
        assert!(
            studio(&rt).focused_setting_id.is_none(),
            "esc returns to search"
        );
        press(&mut rt, Key::Escape);
        assert!(studio(&rt).query.is_empty(), "esc clears the query");
        // Committed IME text lands in the search box.
        rt.ime(Ime::Commit("schrift".into()));
        rt.frame(1.0 / 60.0);
        assert_eq!(studio(&rt).query, "schrift");
        press_mods(&mut rt, Key::Text("u".into()), Mods::default());
        assert_eq!(active_text(&rt), before);
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        settle(&mut rt);
        assert!(host(&rt).settings_view().is_none(), "esc closes the studio");
        assert!(rt.find("p1r0").is_some());
    }

    #[test]
    fn config_studio_controls_step_choose_and_edit() {
        let mut rt = runtime(settings_host(settings_view(EditorConfig::default())));
        settle(&mut rt);
        rt.click("setting-inc-font_size");
        rt.frame(1.0 / 60.0);
        rt.click("setting-inc-font_size");
        rt.frame(1.0 / 60.0);
        assert_eq!(studio(&rt).config.font_size, 16);
        assert!((host(&rt).view_prefs_ref().font_size - 16.0).abs() < f32::EPSILON);
        settle(&mut rt);
        assert_eq!(text_of(&rt, "settings-size-badge"), "16pt · 145%");
        rt.click("setting-toggle-caret_glide");
        rt.frame(1.0 / 60.0);
        assert!(!studio(&rt).config.caret_glide);

        rt.click("setting-font-font_family-1");
        rt.frame(1.0 / 60.0);
        assert_eq!(studio(&rt).config.font_family, "Fira Code");
        assert_eq!(host(&rt).view_prefs_ref().mono_family, "Fira Code");

        // Search narrows to one row; arrows focus it; its stepper steps in its own units.
        type_text(&mut rt, "line height");
        press(&mut rt, Key::Down);
        settle(&mut rt);
        assert_eq!(
            studio(&rt).focused_setting_id.as_deref(),
            Some("line_height_pct")
        );
        rt.click("setting-dec-line_height_pct");
        rt.frame(1.0 / 60.0);
        assert_eq!(
            studio(&rt).config.line_height_pct,
            140,
            "line height steps by 5"
        );
        assert!(
            host_cmds(&rt).contains(&UiCommand::Settings(SettingsCmd::Step {
                id: "line_height_pct".into(),
                delta: -5,
            })),
            "Step carries the delta in the setting's units"
        );
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        assert!(studio(&rt).query.is_empty());

        // The text control: begin, type, save.
        rt.click("settings-tab-workbench");
        settle(&mut rt);
        rt.click("setting-agent_command");
        rt.frame(1.0 / 60.0);
        rt.click("setting-text-agent_command");
        settle(&mut rt);
        assert_eq!(
            studio(&rt).editing_text_id.as_deref(),
            Some("agent_command")
        );
        assert!(rt.find("setting-draft-agent_command").is_some());
        press_mods(&mut rt, Key::Text("u".into()), ctrl());
        type_text(&mut rt, "codex exec");
        assert_eq!(studio(&rt).text_draft, "codex exec");
        press(&mut rt, Key::Enter);
        assert!(studio(&rt).editing_text_id.is_none());
        assert!(
            studio(&rt).rendered_mr.contains("\"codex\", \"exec\""),
            "{}",
            studio(&rt).rendered_mr
        );

        // Rail tabs and the Morrow source.
        rt.click("settings-tab-source");
        settle(&mut rt);
        assert_eq!(studio(&rt).tab, SettingsCategoryTab::MorrowSource);
        assert!(rt.find("settings-source").is_some());
        assert!(rt.find("settings-source-code").is_some());
        rt.click("settings-reset");
        rt.frame(1.0 / 60.0);
        assert_eq!(studio(&rt).config, EditorConfig::default());
        rt.click("settings-close");
        settle(&mut rt);
        assert!(host(&rt).settings_view().is_none());
    }

    #[test]
    fn config_studio_marks_hand_written_sources() {
        let mut v = settings_view(EditorConfig::default());
        v.is_handwritten_source = true;
        let mut rt = runtime(settings_host(v));
        settle(&mut rt);
        assert!(rt.find("settings-handwritten-banner").is_some());
    }

    #[test]
    fn chrome_buttons_open_git_and_settings() {
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut host = SimpleHost::new(ws);
        host.set_branch("main", false);
        let mut rt = runtime(host);
        for key in ["btn-git", "btn-settings", "project-branch-button"] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        rt.click("btn-settings");
        settle(&mut rt);
        assert!(
            host_cmds(&rt).contains(&UiCommand::RunCommand(CommandId::OpenSettings)),
            "{:?}",
            host_cmds(&rt)
        );
        assert!(rt.find("settings-studio").is_some(), "the studio opens");
        rt.click("settings-close");
        settle(&mut rt);

        rt.click("project-branch-button");
        settle(&mut rt);
        assert!(host_cmds(&rt).contains(&UiCommand::RunCommand(CommandId::OpenGitWorkbench)));
        assert!(
            rt.find("git-workbench").is_some(),
            "the branch badge opens Git"
        );
        let git_cmds_before = host_cmds(&rt).len();
        rt.click("btn-git");
        rt.frame(1.0 / 60.0);
        assert_eq!(
            host_cmds(&rt).len(),
            git_cmds_before + 1,
            "btn-git reaches the host"
        );
    }

    #[test]
    fn the_palette_lists_the_settings_prefix() {
        let mut host = SimpleHost::new(Workspace::with_text(RUST));
        host.set_overlay(Some(UiOverlay::Picker(PickerOverlay {
            kind: PickerKind::Commands,
            title: "Command palette".into(),
            query: String::new(),
            rows: Vec::new(),
            selected: 0,
            status: String::new(),
            preview: None,
        })));
        let mut rt = runtime(host);
        settle(&mut rt);
        let [px, py, pw, ph] = rect_of(&rt, "palette-prefixes");
        let inside = |r: [f32; 4]| {
            r[0] >= px - 0.5
                && r[1] >= py - 0.5
                && r[0] + r[2] <= px + pw + 0.5
                && r[1] + r[3] <= py + ph + 0.5
        };
        let texts: Vec<String> = rt
            .elements()
            .into_iter()
            .filter(|e| inside(e.rect))
            .filter_map(|e| e.text)
            .collect();
        assert!(texts.iter().any(|t| t == ","), "{texts:?}");
        assert!(texts.iter().any(|t| t == "settings"), "{texts:?}");
    }

    #[test]
    fn code_font_features_toggle_calt_and_liga() {
        assert_eq!(code_font_features(true), [(*b"calt", 1), (*b"liga", 1)]);
        assert_eq!(code_font_features(false), [(*b"calt", 0), (*b"liga", 0)]);
    }

    fn row_h(rt: &Runtime<UiState>) -> f32 {
        rect_of(rt, "p1r1")[3]
    }

    #[test]
    fn font_size_and_line_height_scale_code_rows() {
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut rt = runtime(SimpleHost::new(ws));
        rt.frame(2.0 / 60.0);
        assert!(
            (row_h(&rt) - 20.0).abs() < 0.5,
            "14pt at 145% is 20pt: {}",
            row_h(&rt)
        );

        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut host = SimpleHost::new(ws);
        host.set_view_prefs(ViewPrefs {
            font_size: 20.0,
            line_height_pct: 160,
            ..ViewPrefs::default()
        });
        let mut rt = runtime(host);
        rt.frame(2.0 / 60.0);
        assert!(
            (row_h(&rt) - 32.0).abs() < 0.5,
            "20pt at 160% is 32pt: {}",
            row_h(&rt)
        );

        // Live: the studio's stepper resizes rows on the next frame.
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut rt = runtime(SimpleHost::new(ws));
        rt.click("btn-settings");
        settle(&mut rt);
        for _ in 0..4 {
            rt.click("setting-inc-font_size");
            rt.frame(1.0 / 60.0);
        }
        rt.click("settings-close");
        settle(&mut rt);
        // 18pt at 145% rounds to 26pt.
        assert!((row_h(&rt) - 26.0).abs() < 0.5, "{}", row_h(&rt));
    }

    #[test]
    fn code_rows_hit_test_exactly_at_a_larger_size() {
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut host = SimpleHost::new(ws);
        host.set_view_prefs(ViewPrefs {
            font_size: 22.0,
            ..ViewPrefs::default()
        });
        let mut rt = runtime(host);
        rt.frame(2.0 / 60.0);
        let [x, y, _, h] = rect_of(&rt, "row-txt-1-1");
        // `    let answer = 42;`: column 17 is the `=`.
        let col_w = 22.0 * 0.6;
        rt.pointer_down(x + col_w * 17.4, y + h / 2.0);
        rt.pointer_up(x + col_w * 17.4, y + h / 2.0);
        rt.frame(3.0 / 60.0);
        rt.frame(4.0 / 60.0);
        let line_start = RUST.find("    let").unwrap();
        let at = super::last_click(&rt).expect("click");
        assert!(
            (line_start + 16..=line_start + 18).contains(&at),
            "{at} vs {}",
            line_start + 17
        );
    }

    #[test]
    fn font_families_reach_rune_at_launch_and_live() {
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let rt = runtime(SimpleHost::new(ws));
        assert_eq!(
            rt.font_families(),
            ("Inter", "ui-monospace"),
            "defaults keep Rune's own families"
        );

        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut host = SimpleHost::new(ws);
        host.set_view_prefs(ViewPrefs {
            mono_family: "JetBrainsMono Nerd Font".into(),
            ui_family: "IBM Plex Sans".into(),
            ..ViewPrefs::default()
        });
        let rt = runtime(host);
        assert_eq!(
            rt.font_families(),
            (
                "\"IBM Plex Sans\", Inter",
                "\"JetBrainsMono Nerd Font\", ui-monospace"
            ),
            "launch families come from the prefs"
        );

        // A family picked in the studio reaches Rune on the next poll.
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut v = settings_view(EditorConfig::default());
        v.resolved_mono = String::new();
        let mut rt = runtime(settings_host(v));
        settle(&mut rt);
        rt.click("setting-font-font_family-1");
        settle(&mut rt);
        assert_eq!(rt.font_families().1, "\"Fira Code\", ui-monospace");
        rt.click("setting-font-font_family-auto");
        settle(&mut rt);
        assert_eq!(
            rt.font_families().1,
            "ui-monospace",
            "auto restores the default"
        );
    }
}

// One changed word is a one-range list, not a range to expand.
#[allow(clippy::single_range_in_vec_init)]
mod wave7b {
    use super::*;
    use zeile_display::DisplayFace;
    use zeile_ui_rune::{
        GitDiffHunkView, GitDiffLine, GitDiffLineKind, GitReviewCheckView, GitReviewCommentView,
        GitReviewDetailView, GitReviewFilter, GitReviewSummaryView, GitWorkbenchCmd,
        GitWorkbenchTab, GitWorkbenchView,
    };

    fn line(
        kind: GitDiffLineKind,
        (old, new): (Option<u32>, Option<u32>),
        text: &str,
        runs: Vec<(std::ops::Range<usize>, DisplayFace)>,
        emphasis: Vec<std::ops::Range<usize>>,
    ) -> GitDiffLine {
        GitDiffLine {
            kind,
            old_line: old,
            new_line: new,
            text: text.to_owned(),
            runs,
            emphasis,
        }
    }

    fn summary(number: u64, title: &str) -> GitReviewSummaryView {
        GitReviewSummaryView {
            number,
            title: title.to_owned(),
            author: "ada".into(),
            head_branch: format!("feature-{number}"),
            base_branch: "main".into(),
            additions: 128,
            deletions: 34,
            updated_at: "2 hours ago".into(),
            ..GitReviewSummaryView::default()
        }
    }

    fn check(name: &str, conclusion: &str) -> GitReviewCheckView {
        GitReviewCheckView {
            name: name.to_owned(),
            status: if conclusion.is_empty() {
                "in_progress".into()
            } else {
                "completed".into()
            },
            conclusion: conclusion.to_owned(),
        }
    }

    fn comment(author: &str, body: &str, location: Option<&str>) -> GitReviewCommentView {
        GitReviewCommentView {
            author: author.to_owned(),
            body: body.to_owned(),
            created_at: "1 hour ago".into(),
            location: location.map(str::to_owned),
        }
    }

    /// Pull request #42 selected: two files, three hunks numbered across them, syntax runs,
    /// changed-word emphasis, a tab, and deliberately malformed ranges.
    fn review_workbench() -> GitWorkbenchView {
        use DisplayFace::{Keyword, Operator, String as Str};
        use GitDiffLineKind::{Added, Context, Removed};
        let rs = |old, new| (Some(old), Some(new));
        GitWorkbenchView {
            branch: "feature-42".into(),
            tab: GitWorkbenchTab::Reviews,
            forge_label: "GitHub (gh)".into(),
            forge_review_noun: "Pull Requests".into(),
            forge_ready: true,
            reviews: vec![
                GitReviewSummaryView {
                    is_mine: true,
                    review_decision: "approved".into(),
                    checks: "pass".into(),
                    comments_count: 3,
                    ..summary(42, "Add the Reviews tab")
                },
                GitReviewSummaryView {
                    draft: true,
                    review_requested: true,
                    checks: "fail".into(),
                    review_decision: "changes_requested".into(),
                    ..summary(7, "Fix the parser")
                },
                GitReviewSummaryView {
                    checks: "pending".into(),
                    ..summary(9, "Bump deps")
                },
            ],
            review_detail: Some(GitReviewDetailView {
                number: 42,
                body: "Adds the Reviews tab.\n\n\n\nIt lists pull requests.".into(),
                checks: vec![
                    check("clippy", "success"),
                    check("tests", "failure"),
                    check("docs", ""),
                ],
                comments: vec![
                    comment("bob", "First!", None),
                    comment("cy", "Looks good.", None),
                    comment("dee", "Rename this?", Some("src/git_workbench.rs:12")),
                ],
                files_count: 2,
            }),
            diff_title: "#42 · 2 files".into(),
            diff_hunks: vec![
                GitDiffHunkView {
                    index: 0,
                    file_path: Some("src/git_workbench.rs".into()),
                    header: "@@ -10,2 +10,2 @@ fn view()".into(),
                    added: 1,
                    removed: 1,
                    lines: vec![
                        line(
                            Removed,
                            (Some(10), None),
                            "let a = b -> c;",
                            vec![(0..3, Keyword), (10..12, Operator)],
                            vec![8..9],
                        ),
                        line(
                            Added,
                            (None, Some(10)),
                            "let a = d -> c;",
                            vec![(0..3, Keyword), (10..12, Operator)],
                            vec![8..9],
                        ),
                        line(
                            Context,
                            rs(11, 11),
                            "\tlet s = \"x\";",
                            vec![(1..4, Keyword), (9..12, Str)],
                            Vec::new(),
                        ),
                    ],
                },
                GitDiffHunkView {
                    index: 1,
                    file_path: Some("src/git_workbench.rs".into()),
                    header: "@@ -40,1 +40,2 @@".into(),
                    added: 1,
                    removed: 0,
                    lines: vec![line(
                        Added,
                        (None, Some(41)),
                        "// new",
                        Vec::new(),
                        Vec::new(),
                    )],
                },
                GitDiffHunkView {
                    index: 2,
                    file_path: Some("README.md".into()),
                    header: "@@ -1 +1 @@".into(),
                    added: 1,
                    removed: 0,
                    lines: vec![line(
                        Added,
                        (None, Some(1)),
                        "grüße → ok",
                        // Off char boundaries, inverted, and past the end: clamped, never a panic.
                        vec![(3..4, Keyword), (100..200, Str)],
                        vec![std::ops::Range { start: 9, end: 8 }, 0..1000],
                    )],
                },
            ],
            ..GitWorkbenchView::default()
        }
    }

    fn reviews_host(view: GitWorkbenchView) -> SimpleHost {
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut host = SimpleHost::new(ws);
        host.set_branch("feature-42", false);
        host.set_git_workbench(Some(view));
        host
    }

    fn view(rt: &Runtime<UiState>) -> GitWorkbenchView {
        host(rt)
            .git_workbench()
            .cloned()
            .expect("the workbench is open")
    }

    fn git_cmds(rt: &Runtime<UiState>) -> Vec<GitWorkbenchCmd> {
        host_cmds(rt)
            .into_iter()
            .filter_map(|c| match c {
                UiCommand::Git(g) => Some(g),
                _ => None,
            })
            .collect()
    }

    fn text_of(rt: &Runtime<UiState>, key: &str) -> String {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .and_then(|e| e.text)
            .unwrap_or_else(|| panic!("{key} shows text"))
    }

    fn shows_text(rt: &Runtime<UiState>, text: &str) -> bool {
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.text.as_deref() == Some(text))
    }

    fn press_mods(rt: &mut Runtime<UiState>, key: Key, mods: Mods) {
        rt.key(KeyEvent { key, mods });
        rt.frame(1.0 / 60.0);
    }

    fn ctrl() -> Mods {
        Mods {
            ctrl: true,
            cmd: true,
            ..Mods::default()
        }
    }

    #[test]
    fn reviews_tab_renders_the_list_card_checks_comments_and_a_multi_file_diff() {
        let mut rt = runtime(reviews_host(review_workbench()));
        settle(&mut rt);
        for key in [
            "git-tab-reviews",
            "git-review-header",
            "git-forge-badge",
            "git-review-new",
            "git-review-filters",
            "git-review-filter-all",
            "git-review-filter-mine",
            "git-review-filter-to-review",
            "git-review-filter-ci-failed",
            "git-review-0",
            "git-review-1",
            "git-review-2",
            "git-review-status-0",
            "git-review-draft-1",
            "git-review-card",
            "git-review-card-head",
            "git-review-card-base",
            "git-review-actions",
            "git-review-approve",
            "git-review-review",
            "git-review-checkout",
            "git-review-merge",
            "git-review-checks",
            "git-review-check-0",
            "git-review-check-1",
            "git-review-check-2",
            "git-review-body",
            "git-review-comments",
            "git-review-comment-1",
            "git-review-comment-2",
            "git-diff-header",
            "git-diff-files",
            "git-file-banner-0",
            "git-file-banner-2",
            "git-hunk-header-0",
            "git-hunk-header-1",
            "git-hunk-header-2",
            "git-keybar",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        assert_eq!(text_of(&rt, "git-tab-title-reviews"), "Pull Requests");
        assert_eq!(text_of(&rt, "git-reviews-title"), "Pull Requests");
        assert_eq!(text_of(&rt, "git-forge-label"), "GitHub (gh)");
        assert_eq!(text_of(&rt, "git-review-title-0"), "Add the Reviews tab");
        assert_eq!(text_of(&rt, "git-review-ci-0"), "CI ✓");
        assert_eq!(text_of(&rt, "git-review-ci-1"), "CI ✗");
        assert_eq!(text_of(&rt, "git-review-card-number"), "#42");
        assert_eq!(text_of(&rt, "git-review-card-state"), "Approved");
        assert_eq!(text_of(&rt, "git-diff-files"), "2 files");
        assert_eq!(text_of(&rt, "git-file-banner-name-2"), "README.md");
        assert_eq!(
            text_of(&rt, "git-review-body"),
            "Adds the Reviews tab.\n\nIt lists pull requests.",
            "blank-line runs fold in the card"
        );
        assert!(
            rt.find("git-review-comment-0").is_none(),
            "only the latest comments show"
        );
        assert!(
            rt.find("git-file-banner-1").is_none(),
            "no banner between hunks of one file"
        );
        // Diff text draws whole (tabs as spaces), syntax spans and malformed ranges alike.
        assert!(shows_text(&rt, "let a = d -> c;"));
        assert!(shows_text(&rt, "    let s = \"x\";"));
        assert!(shows_text(&rt, "grüße → ok"));

        let [list_x, _, list_w, _] = rect_of(&rt, "git-list");
        let [diff_x, _, diff_w, _] = rect_of(&rt, "git-diff");
        assert!(
            list_x < diff_x && list_w < diff_w,
            "35% list beside a 65% diff"
        );
        let [card_x, card_y, card_w, card_h] = rect_of(&rt, "git-review-card");
        assert!(card_x >= diff_x && card_x + card_w <= diff_x + diff_w + 0.5);
        let [_, banner_y, _, _] = rect_of(&rt, "git-file-banner-0");
        assert!(
            banner_y >= card_y + card_h,
            "the diff follows the summary card"
        );
    }

    #[test]
    fn reviews_clicks_and_filters_reach_the_host() {
        let mut rt = runtime(reviews_host(review_workbench()));
        settle(&mut rt);
        rt.click("git-review-approve");
        rt.click("git-review-checkout");
        rt.click("git-review-merge");
        rt.frame(1.0 / 60.0);
        let cmds = git_cmds(&rt);
        for want in [
            GitWorkbenchCmd::ApproveReview(42),
            GitWorkbenchCmd::CheckoutReview(42),
            GitWorkbenchCmd::MergeReview {
                number: 42,
                squash: false,
            },
        ] {
            assert!(cmds.contains(&want), "{want:?} in {cmds:?}");
        }
        rt.click("git-review-review");
        settle(&mut rt);
        assert!(
            rt.find("git-submit-review").is_some(),
            "Review opens the verdict composer"
        );
        rt.click("git-submit-review-cancel");
        settle(&mut rt);
        assert!(rt.find("git-submit-review").is_none());

        rt.click("git-review-filter-ci-failed");
        settle(&mut rt);
        assert!(
            git_cmds(&rt).contains(&GitWorkbenchCmd::SetReviewFilter(GitReviewFilter::CiFailed))
        );
        assert_eq!(view(&rt).review_filter, GitReviewFilter::CiFailed);
        assert_eq!(
            text_of(&rt, "git-review-title-0"),
            "Fix the parser",
            "the list shows only failing CI"
        );
        assert!(rt.find("git-review-1").is_none());
        assert_eq!(text_of(&rt, "git-review-card-number"), "#7");
        assert!(
            rt.find("git-review-loading").is_some(),
            "#42's detail never shows on #7"
        );

        rt.click("git-review-filter-mine");
        settle(&mut rt);
        rt.click("git-review-new");
        settle(&mut rt);
        assert!(
            rt.find("git-create-review").is_some(),
            "+ New opens the composer"
        );
    }

    #[test]
    fn review_composers_take_keys_and_ime_without_touching_the_buffer() {
        let mut start = review_workbench();
        start.tab = GitWorkbenchTab::Status;
        let mut rt = runtime(reviews_host(start));
        settle(&mut rt);
        let before = active_text(&rt);

        press(&mut rt, Key::Text("5".into()));
        settle(&mut rt);
        assert_eq!(view(&rt).tab, GitWorkbenchTab::Reviews, "5 opens Reviews");
        assert!(rt.find("git-review-card").is_some());

        press(&mut rt, Key::Text("n".into()));
        settle(&mut rt);
        assert!(
            rt.find("git-create-review").is_some(),
            "n opens the composer"
        );
        assert_eq!(
            text_of(&rt, "git-create-review-heading"),
            "New Pull Request"
        );
        type_text(&mut rt, "Add tab");
        rt.ime(Ime::Commit(" ✓".into()));
        rt.frame(1.0 / 60.0);
        assert_eq!(view(&rt).create_review.unwrap().title, "Add tab ✓");
        press(&mut rt, Key::Tab);
        type_text(&mut rt, "release 1");
        assert_eq!(
            view(&rt).create_review.unwrap().base,
            "release-1",
            "the base field types spaces as dashes"
        );
        press(&mut rt, Key::Enter);
        type_text(&mut rt, "why");
        press(&mut rt, Key::Enter);
        rt.ime(Ime::Commit("ok".into()));
        rt.frame(1.0 / 60.0);
        let c = view(&rt).create_review.unwrap();
        assert_eq!(c.body, "why\nok");
        assert_eq!(c.focus_field, 2);
        rt.click("git-create-review-draft");
        rt.frame(1.0 / 60.0);
        assert!(view(&rt).create_review.unwrap().draft);
        rt.click("git-create-review-title");
        rt.frame(1.0 / 60.0);
        assert_eq!(view(&rt).create_review.unwrap().focus_field, 0);
        press_mods(&mut rt, Key::Enter, ctrl());
        assert!(git_cmds(&rt).contains(&GitWorkbenchCmd::CreateReviewSubmit));
        assert!(view(&rt).create_review.is_none(), "ctrl+enter creates");

        press(&mut rt, Key::Text("r".into()));
        settle(&mut rt);
        assert!(rt.find("git-submit-review").is_some(), "r opens a review");
        assert_eq!(text_of(&rt, "git-submit-review-heading"), "Review #42");
        type_text(&mut rt, "Nice ");
        rt.ime(Ime::Commit("work".into()));
        rt.frame(1.0 / 60.0);
        assert_eq!(view(&rt).submit_review.unwrap().body, "Nice work");
        press(&mut rt, Key::Tab);
        assert_eq!(
            view(&rt).submit_review.unwrap().verdict,
            "approve",
            "tab cycles comment → approve"
        );
        rt.click("git-verdict-request-changes");
        rt.frame(1.0 / 60.0);
        assert_eq!(view(&rt).submit_review.unwrap().verdict, "request_changes");
        press_mods(&mut rt, Key::Enter, ctrl());
        assert!(git_cmds(&rt).contains(&GitWorkbenchCmd::SubmitReviewSubmit));
        assert!(view(&rt).submit_review.is_none());

        // Keys on the tab reach the host; IME text with no field open is dropped.
        for k in ["a", "o", "M", "R", "]"] {
            press(&mut rt, Key::Text(k.into()));
        }
        let cmds = git_cmds(&rt);
        for want in [
            GitWorkbenchCmd::ApproveReview(42),
            GitWorkbenchCmd::CheckoutReview(42),
            GitWorkbenchCmd::MergeReview {
                number: 42,
                squash: false,
            },
            GitWorkbenchCmd::RefreshReviews,
            GitWorkbenchCmd::SetReviewFilter(GitReviewFilter::Mine),
        ] {
            assert!(cmds.contains(&want), "{want:?} in {cmds:?}");
        }
        press(&mut rt, Key::Text("?".into()));
        settle(&mut rt);
        assert_eq!(text_of(&rt, "git-help-title"), "Pull Requests keys");
        press(&mut rt, Key::Escape);
        rt.ime(Ime::Commit("ß".into()));
        rt.frame(1.0 / 60.0);
        assert_eq!(active_text(&rt), before, "nothing reached the buffer");
    }

    #[test]
    fn without_a_forge_the_reviews_tab_is_a_calm_empty_state() {
        let mut rt = runtime(reviews_host(GitWorkbenchView {
            tab: GitWorkbenchTab::Reviews,
            forge_label: "GitHub (gh)".into(),
            forge_review_noun: "Pull Requests".into(),
            forge_hint: "Install gh or glab and sign in".into(),
            ..GitWorkbenchView::default()
        }));
        settle(&mut rt);
        assert!(rt.find("git-reviews-unavailable").is_some());
        assert!(rt.find("git-review-empty").is_some());
        assert!(shows_text(&rt, "Install gh or glab and sign in"));
        assert!(rt.find("git-review-new").is_none(), "nothing to create on");
        assert!(rt.find("git-review-filters").is_none());
        press(&mut rt, Key::Text("n".into()));
        settle(&mut rt);
        assert!(rt.find("git-create-review").is_none());
    }

    #[test]
    fn the_rail_switcher_opens_pull_requests() {
        let mut ws = Workspace::new();
        ws.open_document(doc_with_path(RUST, "main.rs"));
        let mut host = SimpleHost::new(ws);
        host.set_sidebar(vec![SidebarPanel {
            plugin: "outline".into(),
            title: "Outline".into(),
            document: UiDocument::default(),
        }]);
        let mut rt = runtime(host);
        settle(&mut rt);
        let [sx, _, sw, _] = rect_of(&rt, "sidebar");
        for key in ["rail-files", "rail-reviews", "rail-wrapped"] {
            let [x, _, w, _] = rect_of(&rt, key);
            assert!(x >= sx && x + w <= sx + sw + 0.5, "{key} fits the rail");
        }
        rt.click("rail-reviews");
        settle(&mut rt);
        assert!(host_cmds(&rt).contains(&UiCommand::RunCommand(CommandId::OpenReviews)));
        assert_eq!(view(&rt).tab, GitWorkbenchTab::Reviews);
        assert!(rt.find("git-workbench").is_some());
    }
}

// ----- v0.6.0 wave 2: VS Code and Zed homes, the Agent Studio ---------------------------

mod wave2_v060 {
    use super::*;
    use zeile_core::{Keymap, KeymapPreset};
    use zeile_ui_rune::{
        AgentApprovalView, AgentComposer, AgentFilePill, AgentProjectGroup, AgentProviderView,
        AgentRole, AgentStudioCmd, AgentStudioView, AgentThreadDetail, AgentThreadRow,
        AgentThreadState, AgentToolCallView, AgentTurnView,
    };

    fn texts(rt: &Runtime<UiState>) -> Vec<String> {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| e.text)
            .collect()
    }

    fn agent_cmds(rt: &Runtime<UiState>) -> Vec<AgentStudioCmd> {
        host_cmds(rt)
            .into_iter()
            .filter_map(|c| match c {
                UiCommand::Agent(a) => Some(a),
                _ => None,
            })
            .collect()
    }

    fn click(rt: &mut Runtime<UiState>, key: &str) {
        assert!(rt.find(key).is_some(), "{key} is laid out");
        rt.click(key);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
    }

    fn provider(id: &str, name: &str, compliance: &str, available: bool) -> AgentProviderView {
        AgentProviderView {
            id: id.into(),
            name: name.into(),
            short: name.split(' ').next().unwrap_or(name).into(),
            compliance: compliance.into(),
            available,
            detail: if available { "ready" } else { "not installed" }.into(),
            models: if id == "claude" {
                vec!["sonnet".into(), "opus".into()]
            } else {
                Vec::new()
            },
        }
    }

    fn studio() -> AgentStudioView {
        let providers = vec![
            provider("claude", "Claude Code", "Official CLI", true),
            provider("codex", "Codex CLI", "Official CLI", true),
            provider("gemini", "Gemini CLI", "Official CLI", false),
            provider("opencode", "OpenCode", "Open ACP", true),
            provider("pi", "Pi", "Official CLI", true),
            provider("acp", "Custom ACP", "Open ACP", false),
            provider("anthropic-api", "Anthropic API", "Official API", true),
            provider("openai-api", "OpenAI API", "Official API", false),
            provider("gemini-api", "Gemini API", "Official API", false),
            provider("openrouter", "OpenRouter", "Official API", false),
            provider("ollama", "Ollama", "Local", true),
        ];
        AgentStudioView {
            projects: vec![
                AgentProjectGroup {
                    name: "zeile".into(),
                    path: "/src/zeile".into(),
                    active: true,
                    threads: vec![
                        AgentThreadRow {
                            id: "th-1".into(),
                            title: "Refactor the config parser".into(),
                            state: AgentThreadState::Approval,
                            provider: "Claude".into(),
                            branch: "zeile/refactor-config".into(),
                            when: "2m".into(),
                            selected: true,
                        },
                        AgentThreadRow {
                            id: "th-2".into(),
                            title: "Zed keymap".into(),
                            state: AgentThreadState::Done,
                            provider: "Codex".into(),
                            branch: String::new(),
                            when: "1h".into(),
                            selected: false,
                        },
                    ],
                },
                AgentProjectGroup {
                    name: "morrow".into(),
                    path: "/src/morrow".into(),
                    active: false,
                    threads: vec![AgentThreadRow {
                        id: "th-3".into(),
                        title: "Profile vtables".into(),
                        state: AgentThreadState::Working,
                        provider: "ACP".into(),
                        branch: "zeile/vtables".into(),
                        when: "now".into(),
                        selected: false,
                    }],
                },
            ],
            thread: Some(AgentThreadDetail {
                id: "th-1".into(),
                title: "Refactor the config parser".into(),
                project: "zeile".into(),
                branch: "zeile/refactor-config".into(),
                worktree: true,
                provider: "Claude Code".into(),
                compliance: "Official CLI".into(),
                model: "sonnet".into(),
                state: AgentThreadState::Approval,
                turns: vec![
                    AgentTurnView {
                        role: AgentRole::User,
                        text: "Split the parser into modules".into(),
                        ..AgentTurnView::default()
                    },
                    AgentTurnView {
                        role: AgentRole::Assistant,
                        text: "I moved the lexer out.".into(),
                        tool_calls: vec![AgentToolCallView {
                            name: "Edit".into(),
                            summary: "src/lexer.rs".into(),
                            file_path: "src/lexer.rs".into(),
                            status: "done".into(),
                            duration_ms: 120,
                            output: "File updated".into(),
                        }],
                        streaming: true,
                        ..AgentTurnView::default()
                    },
                ],
                files: vec![AgentFilePill {
                    path: "src/lexer.rs".into(),
                    added: 40,
                    removed: 12,
                }],
                pending_approval: Some(AgentApprovalView {
                    id: "ap-1".into(),
                    summary: "Run the tests".into(),
                    command_or_path: "cargo test -p zeile-config".into(),
                }),
            }),
            providers,
            composer: AgentComposer {
                text: String::new(),
                provider_id: "claude".into(),
                model: "sonnet".into(),
                ..AgentComposer::default()
            },
            ..AgentStudioView::default()
        }
    }

    fn studio_runtime() -> Runtime<UiState> {
        runtime_with(studio())
    }

    fn runtime_with(view: AgentStudioView) -> Runtime<UiState> {
        let mut host = SimpleHost::new(Workspace::with_text(RUST));
        host.set_agent_studio(Some(view));
        let mut rt = runtime(host);
        settle(&mut rt);
        rt
    }

    #[test]
    fn start_page_offers_six_homes_in_a_three_by_two_grid() {
        let mut host = SimpleHost::new(Workspace::with_text(RUST));
        host.set_start_page(Some(StartPage {
            no_folder: false,
            palettes: Default::default(),
            design: None,
            sandbox: false,
            recent: Vec::new(),
            keymap: "helix".into(),
            theme: "zeile-dark".into(),
        }));
        let mut rt = runtime(host);
        let homes = ["helix", "neovim", "doom", "emacs", "vscode", "zed"];
        for id in homes {
            assert!(rt.find(&format!("start-keymap-{id}")).is_some(), "{id}");
        }
        // Two rows of three cards each.
        let rows: Vec<f32> = homes
            .iter()
            .map(|id| rect_of(&rt, &format!("start-keymap-{id}"))[1])
            .collect();
        assert!(
            rows[..3].iter().all(|y| (y - rows[0]).abs() < 0.5),
            "{rows:?}"
        );
        assert!(
            rows[3..].iter().all(|y| (y - rows[3]).abs() < 0.5),
            "{rows:?}"
        );
        assert!(rows[3] > rows[0], "{rows:?}");
        let shown = texts(&rt);
        assert!(
            shown
                .iter()
                .any(|t| t == "Modeless · Ctrl/Cmd+P, Ctrl/Cmd+S"),
            "{shown:?}"
        );
        assert!(
            shown
                .iter()
                .any(|t| t == "Modeless · Ctrl/Cmd+P, Ctrl/Cmd+J"),
            "{shown:?}"
        );

        click(&mut rt, "start-keymap-vscode");
        click(&mut rt, "start-keymap-zed");
        let cmds = host_cmds(&rt);
        assert!(
            cmds.contains(&UiCommand::SelectKeymap("vscode".into())),
            "{cmds:?}"
        );
        assert!(
            cmds.contains(&UiCommand::SelectKeymap("zed".into())),
            "{cmds:?}"
        );
    }

    #[test]
    fn vscode_and_zed_show_their_name_in_the_mode_pill() {
        for (preset, badge) in [
            (KeymapPreset::VsCode, "VS CODE"),
            (KeymapPreset::Zed, "ZED"),
        ] {
            let mut ws = Workspace::with_text(RUST);
            ws.set_keymap(Keymap::for_preset(preset));
            assert_eq!(ws.mode(), Mode::Insert);
            let rt = runtime(SimpleHost::new(ws));
            assert!(rt.find("mode-pill").is_some());
            let shown = texts(&rt);
            assert!(shown.iter().any(|t| t == badge), "{badge}: {shown:?}");
            assert!(!shown.iter().any(|t| t == "INSERT"), "{shown:?}");
        }
        // Helix still names its modes.
        let mut ws = Workspace::with_text(RUST);
        ws.set_keymap(Keymap::for_preset(KeymapPreset::Helix));
        let rt = runtime(SimpleHost::new(ws));
        assert!(texts(&rt).iter().any(|t| t == "NORMAL"));
    }

    #[test]
    fn agent_studio_renders_the_rail_turns_approval_and_composer() {
        let rt = studio_runtime();
        for key in [
            "agent-studio",
            "agent-rail",
            "agent-new-thread",
            "agent-project-0",
            "agent-project-1",
            "agent-thread-th-1",
            "agent-thread-th-1-dot",
            "agent-thread-th-1-branch",
            "agent-thread-th-3",
            "agent-header",
            "agent-title",
            "agent-branch-pill",
            "agent-compliance",
            "agent-follow",
            "agent-turn-0",
            "agent-turn-1",
            "agent-turn-1-streaming",
            "agent-tool-1-0",
            "agent-file-0",
            "agent-approval",
            "agent-approve",
            "agent-deny",
            "agent-composer",
            "agent-provider-pill",
            "agent-model-pill",
            "agent-runtime-pill",
            "agent-stop",
        ] {
            assert!(rt.find(key).is_some(), "{key} is laid out");
        }
        // A thread that waits on you offers Stop, not Send.
        assert!(rt.find("agent-send").is_none());
        // The studio replaces the panes; the buffer is not drawn underneath.
        assert!(rt.find("agent-providers").is_none());
        let shown = texts(&rt);
        assert!(
            shown
                .iter()
                .any(|t| t.contains("cargo test -p zeile-config")),
            "{shown:?}"
        );
        assert!(
            shown.iter().any(|t| t.contains("Official CLI")),
            "{shown:?}"
        );
    }

    #[test]
    fn agent_studio_clicks_reach_the_host() {
        // Approve and Deny each answer the pending card (which then goes away).
        for (key, want) in [
            ("agent-approve", AgentStudioCmd::Approve),
            ("agent-deny", AgentStudioCmd::Deny),
        ] {
            let mut rt = studio_runtime();
            click(&mut rt, key);
            settle(&mut rt);
            assert!(agent_cmds(&rt).contains(&want), "{want:?}");
            assert!(rt.find("agent-approval").is_none(), "{key} clears the card");
        }

        let mut rt = studio_runtime();
        for key in [
            "agent-stop",
            "agent-provider-pill",
            "agent-thread-th-3",
            "agent-file-0",
        ] {
            click(&mut rt, key);
        }
        settle(&mut rt);
        let cmds = agent_cmds(&rt);
        for want in [
            AgentStudioCmd::StopThread,
            AgentStudioCmd::ToggleProviderMenu,
            AgentStudioCmd::SelectThread("th-3".into()),
            AgentStudioCmd::OpenFile("src/lexer.rs".into()),
        ] {
            assert!(cmds.contains(&want), "{want:?} in {cmds:?}");
        }
        assert!(rt.find("agent-worktree-toggle").is_none());
        let mut draft = studio();
        draft.thread = None;
        let mut new_rt = runtime_with(draft);
        click(&mut new_rt, "agent-worktree-toggle");
        assert!(agent_cmds(&new_rt).contains(&AgentStudioCmd::ToggleWorktree));
        assert!(host(&new_rt).agent_studio_view().unwrap().composer.worktree);

        // The provider menu lists the ready providers; picking one reaches the host.
        settle(&mut rt);
        if rt.find("agent-provider-menu").is_none() {
            click(&mut rt, "agent-provider-pill");
            settle(&mut rt);
        }
        click(&mut rt, "agent-provider-codex");
        assert!(
            agent_cmds(&rt).contains(&AgentStudioCmd::SelectProvider("codex".into())),
            "{:?}",
            agent_cmds(&rt)
        );

        // An idle thread offers Send, which goes out with the composer's text.
        let mut view = studio();
        if let Some(t) = view.thread.as_mut() {
            t.state = AgentThreadState::Done;
            t.pending_approval = None;
        }
        let mut rt = runtime_with(view);
        type_text(&mut rt, "go");
        click(&mut rt, "agent-send");
        assert!(agent_cmds(&rt).contains(&AgentStudioCmd::SendPrompt));
        assert!(
            self::host(&rt)
                .agent_studio_view()
                .unwrap()
                .composer
                .text
                .is_empty(),
            "sending clears the composer"
        );
    }

    #[test]
    fn agent_follow_pauses_during_review_and_resumes_at_latest() {
        let mut view = studio();
        view.thread.as_mut().unwrap().turns[1].text = "Long reply.\n\n".repeat(55);
        let mut rt = runtime_with(view);
        let area = rect_of(&rt, "agent-turns-th-1");
        let offset = |r: &Runtime<UiState>| r.scroll_offset_f64("agent-turns-th-1").unwrap().1;
        let bottom = offset(&rt);
        assert!(bottom > 100., "starts at latest {bottom}");
        rt.wheel(area[0] + 30., area[1] + 50., 280.);
        settle(&mut rt);
        assert!(offset(&rt) < bottom - 35.);
        // `Runtime::click` first fast-forwards all motion, which returns a list that sticks to
        // its end back to the end. A person's pointer does not.
        let (x, y) = rt.find("agent-latest").expect("agent-latest is laid out");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert!(offset(&rt) >= bottom - 1.);
    }

    #[test]
    fn agent_studio_keeps_approval_and_input_visible_on_small_windows() {
        for size in [(700., 580.), (1024., 640.), (1440., 900.)] {
            let mut view = studio();
            view.peers = vec![("two".into(), "Zeile · Review".into())];
            let mut h = SimpleHost::new(Workspace::with_text(RUST));
            h.set_agent_studio(Some(view));
            let mut rt = zeile_ui_rune::build_app(Box::new(h), LaunchSpec::default())
                .headless_runtime(size, Env::new(true, 1.));
            settle(&mut rt);
            click(&mut rt, "agent-stats");
            for k in [
                "agent-usage",
                "agent-approve",
                "agent-deny",
                "agent-composer-text",
                "agent-stop",
            ] {
                let [x, y, w, h] = rect_of(&rt, k);
                assert!(
                    x >= 0.
                        && y >= 0.
                        && w > 0.
                        && h > 0.
                        && x + w <= size.0 + 1.
                        && y + h <= size.1 + 1.,
                    "{size:?} {k} at {:?}",
                    [x, y, w, h]
                );
            }
            click(&mut rt, "agent-stats-close");
            click(&mut rt, "agent-tools");
            click(&mut rt, "agent-connect");
            click(&mut rt, "agent-read-0");
            assert!(agent_cmds(&rt).contains(&AgentStudioCmd::Local("/read two".into())));
        }
    }

    #[test]
    fn agent_picker_reveals_keyboard_selection_and_preserves_a_private_draft() {
        let mut v = studio();
        v.composer.text = "private draft".into();
        v.providers[0].models = (0..1000).map(|i| format!("family/model-{i:03}")).collect();
        let mut rt = runtime_with(v);
        click(&mut rt, "agent-model-pill");
        settle(&mut rt);
        assert!(rt.find("agent-model-family/model-999").is_none());
        press(&mut rt, Key::End);
        settle(&mut rt);
        let [_, top, _, h] = rect_of(&rt, "agent-model-scroll");
        let [_, y, _, row_h] = rect_of(&rt, "agent-model-family/model-999");
        assert!(
            y >= top - 1. && y + row_h <= top + h + 1.,
            "{y} in {top}..{}",
            top + h
        );
        type_text(&mut rt, "family 087");
        settle(&mut rt);
        assert!(rt.find("agent-model-family/model-087").is_some());
        press(&mut rt, Key::Enter);
        let view = host(&rt).agent_studio_view().unwrap();
        assert_eq!(view.composer.model, "family/model-087");
        assert_eq!(view.composer.text, "private draft");
        assert!(!agent_cmds(&rt).contains(&AgentStudioCmd::SendPrompt));
    }

    #[test]
    fn agent_queue_controls_and_attention_are_visible() {
        let mut v = studio();
        v.unread.insert("th-3".into());
        v.queued = Some(("Run checks".into(), false));
        let mut rt = runtime_with(v);
        for key in [
            "agent-attention-th-1",
            "agent-attention-th-3",
            "agent-queued",
            "agent-stop",
        ] {
            assert!(rt.find(key).is_some(), "{key}");
        }
        click(&mut rt, "agent-edit-queued");
        click(&mut rt, "agent-remove-queued");
        assert!(agent_cmds(&rt).contains(&AgentStudioCmd::EditQueued));
        assert!(agent_cmds(&rt).contains(&AgentStudioCmd::RemoveQueued));
        let mut rt = studio_runtime();
        type_text(&mut rt, "next");
        click(&mut rt, "agent-queue");
        assert!(agent_cmds(&rt).contains(&AgentStudioCmd::SendPrompt));
    }

    #[test]
    fn multiline_tool_commands_never_escape_the_collapsed_row() {
        let mut view = studio();
        let th = view.thread.as_mut().unwrap();
        th.pending_approval = None;
        let tool = &mut th.turns[1].tool_calls[0];
        tool.summary = "async function example() {\n    await step()\n}\n".repeat(90);
        tool.output = "ok\n".repeat(200);
        let mut rt = runtime_with(view);
        let [_, y, _, h] = rect_of(&rt, "agent-tool-1-0");
        let [_, sy, _, sh] = rect_of(&rt, "agent-tool-summary-1-0");
        assert!(sh > 0. && sy >= y && sy + sh <= y + h, "{sy} {sh} {y} {h}");
        click(&mut rt, "agent-tool-1-0");
        for k in [
            "agent-copy-command-1-0",
            "agent-copy-output-1-0",
            "agent-copy-1-0",
        ] {
            assert!(rt.find(k).is_some());
        }
        assert!(rect_of(&rt, "agent-output-1-0")[3] <= 231.);
    }
    #[test]
    fn agent_editing_and_inspection_are_interactive() {
        let mut view = studio();
        let th = view.thread.as_mut().unwrap();
        th.pending_approval = None;
        th.state = AgentThreadState::Done;
        th.turns[1].text = "## Test **report**\n\n```morrow\nimport editor\n```".into();
        th.turns[1].streaming = false;
        let mut rt = runtime_with(view);
        assert!(rt.find("agent-turn-1-text-preview-0").is_some());
        click(&mut rt, "agent-tool-1-0");
        assert!(rt.find("agent-output-1-0").is_some());
        click(&mut rt, "agent-tool-1-0");
        assert!(rt.find("agent-output-1-0").is_none());
        click(&mut rt, "agent-stats");
        assert!(rt.find("agent-usage").is_some());
        click(&mut rt, "agent-stats-close");
        click(&mut rt, "agent-composer-input");
        type_text(&mut rt, "ab");
        press(&mut rt, Key::Left);
        type_text(&mut rt, "c");
        assert_eq!(host(&rt).agent_studio_view().unwrap().composer.text, "acb");
        assert!(rt.find("agent-typing").is_some());
        click(&mut rt, "agent-format");
        click(&mut rt, "agent-format-bold");
        type_text(&mut rt, "é");
        assert_eq!(
            host(&rt).agent_studio_view().unwrap().composer.text,
            "ac**é**b"
        );
        click(&mut rt, "agent-preview");
        assert!(rt.find("agent-draft-preview").is_some());
        click(&mut rt, "agent-attach");
        assert!(agent_cmds(&rt).contains(&AgentStudioCmd::BeginField(
            zeile_ui_rune::AgentField::Attachment
        )));
    }

    #[test]
    fn typing_in_the_studio_edits_the_composer_not_the_buffer() {
        let mut rt = studio_runtime();
        let before = active_text(&rt);
        type_text(&mut rt, "ihello world");
        rt.ime(Ime::Commit("ünï".into()));
        rt.frame(1.0 / 60.0);
        press(&mut rt, Key::Backspace);
        assert_eq!(active_text(&rt), before, "the buffer is untouched");
        let composer = &self::host(&rt).agent_studio_view().unwrap().composer.text;
        assert_eq!(composer, "ihello worldün");
        assert!(rt.find("agent-typing").is_some());
        press(&mut rt, Key::Left);
        type_text(&mut rt, "!");
        assert_eq!(
            host(&rt).agent_studio_view().unwrap().composer.text,
            "ihello worldü!n"
        );
        // First Escape leaves the field, second closes Studio.
        press(&mut rt, Key::Escape);
        settle(&mut rt);
        assert!(rt.find("agent-studio").is_some());
        press(&mut rt, Key::Escape);
        settle(&mut rt);
        assert!(agent_cmds(&rt).contains(&AgentStudioCmd::Close));
        assert!(rt.find("agent-studio").is_none());
    }

    #[test]
    fn agent_setup_and_organization_buttons_reach_the_host() {
        use AgentStudioCmd::*;
        let mut v = studio();
        let t = v.thread.as_mut().unwrap();
        t.pending_approval = None;
        t.state = AgentThreadState::Done;
        let id = t.id.clone();
        let mut rt = runtime_with(v);
        for (key, cmd) in [
            ("agent-group-recent", GroupByProject(false)),
            ("agent-settle", Settle(id)),
            ("agent-settled", ShowSettled(true)),
            ("agent-project-0-toggle", ToggleProject("/src/zeile".into())),
            ("agent-tab-providers", ToggleProviders),
            ("agent-rescan", RefreshProviders),
            ("agent-repot", ToggleRepot),
            ("agent-use-opencode", SelectProvider("opencode".into())),
            (
                "agent-path-pi",
                BeginField(zeile_ui_rune::AgentField::Executable("pi".into())),
            ),
        ] {
            click(&mut rt, key);
            settle(&mut rt);
            assert!(agent_cmds(&rt).contains(&cmd), "{key}");
        }
        press(&mut rt, Key::Text("a".into()));
        settle(&mut rt);
        assert!(agent_cmds(&rt).contains(&EditField("a".into())));
        press(&mut rt, Key::Escape);
        settle(&mut rt);
        assert!(agent_cmds(&rt).contains(&CancelField));
        assert!(
            self::host(&rt)
                .agent_studio_view()
                .unwrap()
                .composer
                .text
                .is_empty()
        );
    }

    #[test]
    fn the_providers_tab_lists_all_supported_providers() {
        let mut rt = studio_runtime();
        click(&mut rt, "agent-tab-providers");
        settle(&mut rt);
        for id in [
            "claude",
            "codex",
            "gemini",
            "opencode",
            "pi",
            "acp",
            "anthropic-api",
            "openai-api",
            "gemini-api",
            "openrouter",
            "ollama",
        ] {
            assert!(
                rt.find(&format!("agent-provider-row-{id}")).is_some(),
                "{id}"
            );
        }
        let shown = texts(&rt);
        for lane in ["Official CLI", "Open ACP", "Official API", "Local"] {
            assert!(shown.iter().any(|t| t.contains(lane)), "{lane}: {shown:?}");
        }
    }
}

#[test]
fn tool_and_plugin_pickers_show_their_own_title_without_palette_prefixes() {
    for kind in [PickerKind::Choices, PickerKind::Buffers] {
        let mut h = SimpleHost::new(Workspace::with_text(RUST));
        h.set_overlay(Some(UiOverlay::Picker(PickerOverlay {
            kind,
            title: "My files".into(),
            query: "foo".into(),
            rows: vec![PickerRow {
                label: "foo".into(),
                ..PickerRow::default()
            }],
            selected: 0,
            status: "1 item".into(),
            preview: None,
        })));
        let mut rt = runtime(h);
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("My files"))
        );
        assert!(rt.find("palette-prefixes").is_none());
        rt.click("picker-row-0");
        rt.frame(2.0 / 60.0);
        assert!(host(&rt).commands().contains(&UiCommand::OverlayPick(0)));
    }
}
