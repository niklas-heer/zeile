//! Headless tests for third-party plugin contributions on the editor surfaces: status line,
//! toolbar, tab strip, gutter, inline chips, and the editor context menu.

use rune::{ElementInfo, Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::{SplitAxis, Workspace};
use zeile_protocol::{Action, Face, UiNode};
use zeile_ui_rune::{EditorHost, LaunchSpec, SimpleHost, SurfaceItem, UiCommand, UiState};

const RUST: &str = "fn main() {\n    let answer = 42;\n    println!(\"{answer}\");\n}\n";

fn runtime_sized(host: SimpleHost, size: (f32, f32)) -> Runtime<UiState> {
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(size, Env::new(true, 2.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<UiState>) {
    for _ in 0..20 {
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

fn item(plugin: &str, slot: &str, node: UiNode, line: Option<usize>) -> SurfaceItem {
    SurfaceItem {
        plugin: plugin.into(),
        slot: slot.into(),
        node,
        line,
    }
}

fn node(id: &str, text: &str, icon: &str, action: Option<&str>) -> UiNode {
    let mut n = UiNode::list_item(id, text, "from acme").with_icon(icon);
    n.face = Face::Accent;
    if let Some(a) = action {
        n = n.with_action(Action::new(a));
    }
    n
}

fn sample_items() -> Vec<SurfaceItem> {
    vec![
        item(
            "acme",
            SurfaceItem::STATUS,
            node("lint", "2 lint", "alert", Some("lint.open")),
            None,
        ),
        item(
            "acme",
            SurfaceItem::TOOLBAR,
            node("run", "Run", "terminal", Some("run.start")),
            None,
        ),
        item(
            "acme",
            SurfaceItem::TAB,
            node("owner", "owned by core", "", Some("owner.show")),
            None,
        ),
        item(
            "acme",
            SurfaceItem::GUTTER,
            node("bp", "Breakpoint", "", Some("bp.toggle")),
            Some(1),
        ),
        item(
            "acme",
            SurfaceItem::INLINE,
            node("blame", "you, 2 days ago", "", Some("blame.show")),
            Some(2),
        ),
        item(
            "acme",
            SurfaceItem::CONTEXT,
            node("explain", "Explain selection", "", Some("ctx.explain")),
            None,
        ),
        item(
            "other",
            SurfaceItem::CONTEXT,
            node("passive", "Nothing to run", "", None),
            None,
        ),
    ]
}

fn sample_host(ws: Workspace) -> SimpleHost {
    let mut h = SimpleHost::new(ws);
    h.set_surface_items(sample_items());
    h
}

fn ran(rt: &Runtime<UiState>, plugin: &str, action: &str) -> bool {
    host(rt).commands().iter().any(|c| {
        matches!(c, UiCommand::PluginAction { plugin: p, action: a }
            if p == plugin && a.name == action)
    })
}

fn inspected(rt: &Runtime<UiState>, plugin: &str, node: &str) -> bool {
    host(rt).commands().contains(&UiCommand::InspectPlugin {
        plugin: plugin.into(),
        node: node.into(),
    })
}

fn center(e: &ElementInfo) -> (f32, f32) {
    let [x, y, w, h] = e.rect;
    (x + w * 0.5, y + h * 0.5)
}

fn secondary_click(rt: &mut Runtime<UiState>, (x, y): (f32, f32)) {
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn every_slot_renders_with_provenance_and_dispatches_its_action() {
    let ws = Workspace::with_text(RUST);
    let pane = ws.active_pane_id();
    let mut rt = runtime_sized(sample_host(ws), (1280.0, 800.0));

    let keys = [
        ("surface-status-acme-lint", "lint", "lint.open"),
        ("surface-toolbar-acme-run", "run", "run.start"),
        ("surface-tab-acme-owner", "owner", "owner.show"),
        ("surface-gutter-acme-bp-1", "bp", "bp.toggle"),
        ("surface-inline-acme-blame-2", "blame", "blame.show"),
    ];
    for (key, id, action) in keys {
        let e = el(&rt, key);
        let help = e.help.clone().unwrap_or_default();
        assert_eq!(
            help, "from acme\nPlugin acme\nClick to run · right-click to inspect",
            "{key} tooltip names the plugin and leaves out the node ID"
        );
        rt.click(key);
        rt.frame(1.0 / 60.0);
        assert!(ran(&rt, "acme", action), "{key} dispatches {action}");
        let at = center(&el(&rt, key));
        secondary_click(&mut rt, at);
        assert!(inspected(&rt, "acme", id), "{key} secondary press inspects");
        assert!(
            find(&rt, "surface-context-menu").is_none(),
            "inspecting {key} opens no menu"
        );
    }
    assert!(find(&rt, &format!("surface-tab-{}", pane.0)).is_some());
    // Lines without contributions draw none.
    assert!(find(&rt, "surface-gutter-acme-bp-0").is_none());
    assert!(find(&rt, "surface-inline-acme-blame-1").is_none());
}

#[test]
fn right_click_in_the_editor_opens_the_plugin_context_menu() {
    let ws = Workspace::with_text(RUST);
    let pane = ws.active_pane_id();
    let mut rt = runtime_sized(sample_host(ws), (1280.0, 800.0));
    assert!(find(&rt, "surface-context-menu").is_none());

    let body = el(&rt, &format!("pane-body-{}", pane.0));
    let (x, y) = center(&body);
    secondary_click(&mut rt, (x, y));
    let menu = el(&rt, "surface-context-menu");
    assert!(
        (menu.rect[0] - x).abs() < 1.0 && (menu.rect[1] - y).abs() < 1.0,
        "menu opens at the pointer: {:?} vs {x},{y}",
        menu.rect
    );
    let passive = el(&rt, "surface-context-other-passive");
    assert!(
        passive.help.unwrap_or_default().contains("other"),
        "provenance for every row"
    );

    // A passive row does nothing and keeps the menu open.
    rt.click("surface-context-other-passive");
    rt.frame(1.0 / 60.0);
    assert!(find(&rt, "surface-context-menu").is_some());

    rt.click("surface-context-acme-explain");
    rt.frame(1.0 / 60.0);
    settle(&mut rt);
    assert!(ran(&rt, "acme", "ctx.explain"));
    assert!(
        find(&rt, "surface-context-menu").is_none(),
        "a pick closes it"
    );

    // Escape closes the menu without reaching the editor.
    secondary_click(&mut rt, (x, y));
    assert!(find(&rt, "surface-context-menu").is_some());
    let mode = host(&rt).workspace().mode();
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(find(&rt, "surface-context-menu").is_none());
    assert_eq!(host(&rt).workspace().mode(), mode);

    // Secondary click on a row inspects it.
    secondary_click(&mut rt, (x, y));
    let row = el(&rt, "surface-context-acme-explain");
    secondary_click(&mut rt, center(&row));
    assert!(inspected(&rt, "acme", "explain"));

    // Near the bottom-right corner it stays inside the window.
    let [bx, by, bw, bh] = body.rect;
    secondary_click(&mut rt, (bx + bw - 2.0, by + bh - 2.0));
    settle(&mut rt);
    let [mx, my, mw, mh] = el(&rt, "surface-context-menu").rect;
    assert!(mx + mw <= 1280.0 && my + mh <= 800.0, "{mx} {my} {mw} {mh}");
}

#[test]
fn no_context_items_means_no_menu() {
    let ws = Workspace::with_text(RUST);
    let pane = ws.active_pane_id();
    let mut h = SimpleHost::new(ws);
    h.set_surface_items(
        sample_items()
            .into_iter()
            .filter(|i| i.slot != SurfaceItem::CONTEXT)
            .collect(),
    );
    let mut rt = runtime_sized(h, (1280.0, 800.0));
    let body = el(&rt, &format!("pane-body-{}", pane.0));
    secondary_click(&mut rt, center(&body));
    assert!(find(&rt, "surface-context-menu").is_none());
}

#[test]
fn line_items_show_on_the_active_source_pane_only() {
    let mut ws = Workspace::with_text(RUST);
    let first = ws.active_pane_id();
    ws.split_pane(first, SplitAxis::Vertical, 0.5)
        .expect("split");
    let active = ws.active_pane_id();
    let panes: Vec<_> = ws.panes().map(|p| p.id).collect();
    assert_eq!(panes.len(), 2);
    let rt = runtime_sized(sample_host(ws), (1280.0, 800.0));
    let count = |rt: &Runtime<UiState>, key: &str| {
        rt.elements()
            .iter()
            .filter(|e| e.key.as_deref() == Some(key))
            .count()
    };
    assert_eq!(count(&rt, "surface-gutter-acme-bp-1"), 1, "one gutter mark");
    assert_eq!(
        count(&rt, "surface-inline-acme-blame-2"),
        1,
        "one inline chip"
    );
    let mark = el(&rt, "surface-gutter-acme-bp-1");
    let active_body = el(&rt, &format!("pane-body-{}", active.0)).rect;
    assert!(
        mark.rect[0] >= active_body[0] && mark.rect[0] < active_body[0] + active_body[2],
        "the mark sits in the active pane"
    );
    assert_eq!(count(&rt, "surface-tab-acme-owner"), 1, "tab items once");
}

#[test]
fn narrow_windows_and_floods_stay_bounded() {
    let ws = Workspace::with_text(RUST);
    let mut h = SimpleHost::new(ws);
    let long = "an extremely long plugin label that keeps going ".repeat(20);
    let mut items = Vec::new();
    for slot in [
        SurfaceItem::STATUS,
        SurfaceItem::TOOLBAR,
        SurfaceItem::TAB,
        SurfaceItem::CONTEXT,
    ] {
        for i in 0..40 {
            items.push(item(
                "flood",
                slot,
                node(&format!("n{i}"), &long, "", Some("x")),
                None,
            ));
        }
    }
    for i in 0..10 {
        items.push(item(
            "flood",
            SurfaceItem::INLINE,
            node(&format!("i{i}"), &long, "", Some("x")),
            Some(0),
        ));
    }
    h.set_surface_items(items);
    let (w, hgt) = (560.0, 420.0);
    let rt = runtime_sized(h, (w, hgt));
    let keyed = |prefix: &str| {
        rt.elements()
            .into_iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(prefix)))
            .collect::<Vec<_>>()
    };
    assert!(keyed("surface-status-flood-").len() <= 6);
    assert!(keyed("surface-toolbar-flood-").len() <= 6);
    assert!(keyed("surface-tab-flood-").len() <= 4);
    assert!(keyed("surface-inline-flood-").len() <= 2);
    for group in ["surface-status", "surface-toolbar"] {
        let [x, _, gw, _] = el(&rt, group).rect;
        assert!(x >= -0.5 && x + gw <= w + 0.5, "{group} fits: {x} {gw}");
    }
    // The built-in controls keep their place at the far right.
    for key in ["btn-settings", "status-right"] {
        let [x, _, bw, _] = el(&rt, key).rect;
        assert!(x + bw <= w + 0.5, "{key} stays in the window: {x} {bw}");
    }
    for chip in keyed("surface-inline-flood-") {
        assert!(
            chip.rect[2] <= 260.0,
            "inline chips are bounded: {:?}",
            chip.rect
        );
    }
}

#[test]
fn rich_notes_keep_gutter_and_inline_actions_on_their_source_lines() {
    let mut ws = Workspace::new();
    ws.open_scratch(
        "plan.md",
        "# Plan\n- [ ] Ship\n- [ ] Review\n",
        zeile_core::LanguageId::Markdown,
    );
    assert!(ws.active_pane().projection.is_rich());
    let mut rt = runtime_sized(sample_host(ws), (960.0, 640.0));
    for (key, action) in [
        ("surface-inline-acme-blame-2", "blame.show"),
        ("surface-gutter-acme-bp-1", "bp.toggle"),
    ] {
        assert!(el(&rt, key).rect[2] > 0.0);
        rt.click(key);
        rt.frame(1.0 / 60.0);
        assert!(ran(&rt, "acme", action));
    }
}

#[test]
fn native_controls_keep_keystrokes_and_dispatch_inspection_in_the_editor() {
    let mut h = SimpleHost::new(Workspace::with_text(RUST));
    h.set_sidebar(vec![zeile_ui_rune::SidebarPanel {
        plugin: "demo".into(),
        title: "Tools".into(),
        document: zeile_protocol::UiDocument {
            roots: vec![0, 1],
            nodes: vec![
                UiNode::text_input("task", "", "Add task").with_action(Action::new("add")),
                UiNode::slider("amount", "Limit", 5, 10, Face::Accent)
                    .with_action(Action::new("set")),
            ],
            ..Default::default()
        },
    }]);
    let mut rt = runtime_sized(h, (1050., 640.));
    rt.click("demo:task");
    for key in [
        Key::Text("i".into()),
        Key::Text("x".into()),
        Key::Enter,
        Key::Escape,
    ] {
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        rt.frame(1. / 60.);
    }
    assert!(host(&rt).commands().iter().any(|c| matches!(c,UiCommand::PluginAction{action,..} if action.name=="add" && action.text_arg=="ix")));
    rt.update(|_, tx| tx.focus("demo:amount", true));
    rt.frame(1. / 60.);
    rt.key(KeyEvent {
        key: Key::Right,
        mods: Mods::default(),
    });
    rt.frame(1. / 60.);
    assert!(host(&rt).commands().iter().any(|c| matches!(c,UiCommand::PluginAction{action,..} if action.name=="set" && action.int_arg==6)));
    let point = center(&el(&rt, "demo:task"));
    secondary_click(&mut rt, point);
    assert!(inspected(&rt, "demo", "task"));
    assert_eq!(
        host(&rt)
            .workspace()
            .active_document()
            .unwrap()
            .text()
            .to_string(),
        RUST
    );
}

#[test]
fn repeated_source_panels_keep_independent_keys_and_dispatch_to_the_owner() {
    use zeile_display::{BufferDecorations, IslandKind, PluginProjection};
    use zeile_protocol::UiDocument;
    let ws = Workspace::with_text("title\none\ntwo\n");
    let buffer = ws.active_buffer_id();
    let revision = ws.active_document().unwrap().revision();
    let pane = ws.active_pane_id();
    let mut h = SimpleHost::new(ws);
    let mut view = PluginProjection {
        revision,
        ..Default::default()
    };
    for line in 1..=2 {
        let id = format!("task:{line}");
        view.blocks.push(IslandKind::PluginBlock {
            plugin: "tasks".into(),
            id: id.clone(),
            start_line: line,
            end_line: line,
        });
        h.set_source_panel(
            buffer,
            "tasks",
            &id,
            UiDocument {
                roots: vec![0],
                nodes: vec![node("go", "Mark done", "", Some(&id))],
                ..Default::default()
            },
        );
    }
    h.set_decorations(
        buffer,
        BufferDecorations {
            plugin: Some(view),
            ..Default::default()
        },
    );
    let mut rt = runtime_sized(h, (750.0, 620.0));
    for key in [Key::Function(6), Key::Enter, Key::Escape] {
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        settle(&mut rt);
    }
    assert!(ran(&rt, "tasks", "task:1"));
    for line in 1..=2 {
        let key = format!("@{}:{}:tasks:6:task:{line}:go", buffer.0, revision.0);
        let at = center(&el(&rt, &key));
        rt.click(&key);
        settle(&mut rt);
        assert!(ran(&rt, "tasks", &format!("task:{line}")));
        secondary_click(&mut rt, at);
        assert!(inspected(&rt, "tasks", "go"));
    }
    rt.click(&format!("source-{}-1", pane.0));
    settle(&mut rt);
    assert!(find(&rt, &format!("source-{}-1", pane.0)).is_none());
    assert!(find(&rt, &format!("source-{}-2", pane.0)).is_some());
}

fn chrome_items() -> Vec<SurfaceItem> {
    let mut items = vec![
        item(
            "bar",
            SurfaceItem::STATUS,
            node("pos", "Ln 1", "", Some("bar.pos")),
            None,
        ),
        item(
            "bar",
            SurfaceItem::TOOLBAR,
            node("build", "Build", "terminal", Some("bar.build")),
            None,
        ),
        item(
            "acme",
            SurfaceItem::STATUS,
            node("lint", "2 lint", "alert", Some("lint.open")),
            None,
        ),
    ];
    // A flood of long labels must stay bounded inside the replaced bars.
    for i in 0..30 {
        items.push(item(
            "bar",
            SurfaceItem::STATUS,
            node(&format!("flood-{i}"), &"wide ".repeat(40), "", None),
            None,
        ));
    }
    items
}

#[test]
fn a_replacement_draws_the_status_line_and_toolbar_in_place_and_dispatches() {
    let mut h = SimpleHost::new(Workspace::with_text(RUST));
    h.set_surface_items(chrome_items());
    h.set_chrome_replacements(Some("bar"), Some("bar"));
    let mut rt = runtime_sized(h, (900.0, 600.0));

    // The plugin's items fill the bars; the built-in sections give way.
    assert!(find(&rt, "replacement-status").is_some());
    assert!(find(&rt, "replacement-toolbar").is_some());
    assert!(find(&rt, "status-left").is_none());
    assert!(find(&rt, "btn-git").is_none());
    assert!(find(&rt, "project-selector").is_none());
    // The host keeps the mode, the palette launcher, the inspect toggle, other plugins'
    // items, and the restore buttons.
    assert!(find(&rt, "mode-pill").is_some());
    assert!(find(&rt, "palette-launcher").is_some());
    assert!(find(&rt, "surface-status-acme-lint").is_some());
    assert!(find(&rt, "surface-status-bar-pos").is_some());
    assert!(find(&rt, "surface-toolbar-bar-build").is_some());

    // Bounded: everything stays inside the bar, and no group collapses to zero width.
    let [bx, _, bw, _] = el(&rt, "status-bar").rect;
    for key in [
        "replacement-status",
        "restore-status_line",
        "mode-pill",
        "surface-status-acme-lint",
    ] {
        let [x, _, w, _] = el(&rt, key).rect;
        assert!(w > 0.0, "{key} has width");
        assert!(
            x >= bx - 0.5 && x + w <= bx + bw + 0.5,
            "{key} inside the bar"
        );
    }
    let [tx, _, tw, _] = el(&rt, "top-bar").rect;
    for key in ["replacement-toolbar", "restore-toolbar"] {
        let [x, _, w, _] = el(&rt, key).rect;
        assert!(w > 0.0, "{key} has width");
        assert!(
            x >= tx - 0.5 && x + w <= tx + tw + 0.5,
            "{key} inside the strip"
        );
    }

    // Plugin actions reach the plugin; the restore buttons reach the host.
    rt.click("surface-status-bar-pos");
    rt.click("surface-toolbar-bar-build");
    rt.click("restore-status_line");
    rt.click("restore-toolbar");
    settle(&mut rt);
    let sent: Vec<(String, String)> = host(&rt)
        .commands()
        .iter()
        .filter_map(|c| match c {
            UiCommand::PluginAction { plugin, action } => {
                Some((plugin.clone(), action.name.clone()))
            }
            _ => None,
        })
        .collect();
    for want in [
        ("bar", "bar.pos"),
        ("bar", "bar.build"),
        ("inspector", "inspector:restore_tool:status_line"),
        ("inspector", "inspector:restore_tool:toolbar"),
    ] {
        assert!(
            sent.iter().any(|(p, a)| p == want.0 && a == want.1),
            "{want:?} in {sent:?}"
        );
    }
}

#[test]
fn a_replacement_with_nothing_to_draw_keeps_the_built_in_chrome() {
    let mut h = SimpleHost::new(Workspace::with_text(RUST));
    h.set_surface_items(sample_items());
    h.set_chrome_replacements(Some("silent"), Some("silent"));
    let rt = runtime_sized(h, (900.0, 600.0));
    assert!(find(&rt, "replacement-status").is_none());
    assert!(find(&rt, "status-left").is_some());
    assert!(find(&rt, "btn-git").is_some());
    assert!(find(&rt, "restore-status_line").is_none());
}

#[test]
fn active_pane_bars_can_be_replaced_and_restored() {
    let mut h = SimpleHost::new(Workspace::with_text(RUST));
    h.set_pane_replacement("mine");
    h.set_surface_items(
        ["tab", "breadcrumb"]
            .into_iter()
            .map(|slot| item("mine", slot, node("go", "Go", "", Some("run")), None))
            .collect(),
    );
    let mut rt = runtime_sized(h, (900., 600.));
    for (slot, target) in [("tab", "tabs"), ("breadcrumb", "breadcrumb")] {
        assert!(find(&rt, &format!("replacement-{slot}")).is_some());
        rt.click(&format!("surface-{slot}-mine-go"));
        rt.click(&format!("restore-{target}"));
    }
}

#[test]
fn keyboard_context_menu_runs_the_focused_action() {
    let mut rt = runtime_sized(sample_host(Workspace::with_text(RUST)), (1050., 640.));
    rt.key(KeyEvent {
        key: Key::Function(10),
        mods: Mods {
            shift: true,
            ..Default::default()
        },
    });
    settle(&mut rt);
    assert!(el(&rt, "surface-context-acme-explain").focused);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(ran(&rt, "acme", "ctx.explain"));
    assert!(find(&rt, "surface-context-menu").is_none());
}
