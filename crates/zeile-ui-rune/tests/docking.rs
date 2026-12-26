//! Headless tests for `layout.sidebar`: the rail docks to every window edge or floats over
//! the panes, the floating panel moves by its header and stays reachable, and the resize
//! grips change the rail size for the session without leaving the window.

use std::path::PathBuf;

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::{DocumentText, Mode, TextDocument, Workspace};
use zeile_protocol::{Action, EditorLayout, NodeKind, SidebarSide, UiDocument, UiNode};
use zeile_ui_rune::{EditorHost, LaunchSpec, SidebarPanel, SimpleHost, UiCommand, UiState};

const SIZE: (f32, f32) = (1280.0, 800.0);

fn runtime(side: SidebarSide) -> Runtime<UiState> {
    let mut text = DocumentText::from("fn main() {\n    println!(\"dock\");\n}\n");
    text.set_path(Some(PathBuf::from("src/main.rs")));
    let mut ws = Workspace::new();
    ws.open_document(TextDocument::new(text));
    let mut host = SimpleHost::new(ws);
    host.set_layout(EditorLayout {
        sidebar: side,
        ..EditorLayout::default()
    });
    host.set_sidebar(vec![SidebarPanel {
        plugin: "outline".to_owned(),
        title: "Outline".to_owned(),
        document: UiDocument {
            roots: vec![0],
            nodes: vec![UiNode::new("outline-root", NodeKind::Col)],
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
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

fn rect_of(rt: &Runtime<UiState>, key: &str) -> [f32; 4] {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("{key} is laid out"))
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1.0
}

/// Drags from the centre of `key` by `(dx, dy)` in small steps.
fn drag(rt: &mut Runtime<UiState>, key: &str, dx: f32, dy: f32) {
    let [x, y, w, h] = rect_of(rt, key);
    let (x0, y0) = (x + w / 2.0, y + h / 2.0);
    rt.pointer_move(x0, y0);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x0, y0);
    rt.frame(1.0 / 60.0);
    for i in 1..=8 {
        let f = i as f32 / 8.0;
        rt.pointer_move(x0 + dx * f, y0 + dy * f);
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_up(x0 + dx, y0 + dy);
    settle(rt);
}

#[test]
fn left_and_right_rails_keep_their_classic_place() {
    for (side, left) in [(SidebarSide::Right, false), (SidebarSide::Left, true)] {
        let rt = runtime(side);
        let [sx, _, sw, sh] = rect_of(&rt, "sidebar");
        let [px, _, pw, _] = rect_of(&rt, "panes");
        assert!(near(sw, 316.0), "{side:?}: rail width {sw}");
        if left {
            assert!(sx + sw <= px + 0.5, "the left rail sits before the panes");
        } else {
            assert!(px + pw <= sx + 0.5, "the right rail sits after the panes");
        }
        let [_, _, _, ph] = rect_of(&rt, "panes");
        assert!(near(sh, ph), "the rail is as tall as the panes");
    }
}

#[test]
fn top_and_bottom_strips_span_the_window_above_or_below_the_panes() {
    for (side, top) in [(SidebarSide::Top, true), (SidebarSide::Bottom, false)] {
        let rt = runtime(side);
        let [sx, sy, sw, sh] = rect_of(&rt, "sidebar");
        let [px, py, pw, ph] = rect_of(&rt, "panes");
        assert!(near(sh, 260.0), "{side:?}: strip height {sh}");
        assert!(
            near(sw, SIZE.0) && near(sx, 0.0),
            "{side:?}: strip spans the width"
        );
        assert!(
            near(pw, SIZE.0) && near(px, 0.0),
            "{side:?}: panes span the width"
        );
        if top {
            assert!(sy + sh <= py + 0.5, "the top strip sits above the panes");
        } else {
            assert!(py + ph <= sy + 0.5, "the bottom strip sits below the panes");
        }
        assert!(
            sy + sh <= SIZE.1 + 0.5,
            "{side:?}: strip stays in the window"
        );
    }
}

#[test]
fn the_floating_panel_overlays_the_panes_and_moves_by_its_header() {
    let mut rt = runtime(SidebarSide::Floating);
    let [fx, fy, fw, fh] = rect_of(&rt, "sidebar");
    let [px, _, pw, _] = rect_of(&rt, "panes");
    assert!(
        near(pw, SIZE.0) && near(px, 0.0),
        "panes keep the full width"
    );
    assert!(
        near(fw, 316.0) && near(fh, 260.0),
        "floating size {fw}x{fh}"
    );
    assert!(
        fx + fw <= SIZE.0 && fx > SIZE.0 / 2.0,
        "starts at the right"
    );

    drag(&mut rt, "sidebar-move", -400.0, 120.0);
    let [mx, my, _, _] = rect_of(&rt, "sidebar");
    assert!(near(mx, fx - 400.0), "moved left: {fx} -> {mx}");
    assert!(near(my, fy + 120.0), "moved down: {fy} -> {my}");

    // Dragged far past the edges, the header stays on screen to grab again.
    drag(&mut rt, "sidebar-move", -5000.0, -5000.0);
    let [x, y, w, _] = rect_of(&rt, "sidebar");
    assert!(x + w >= 40.0 && y >= 0.0, "still reachable at {x},{y}");
    let [bx, by, bw, bh] = rect_of(&rt, "body");
    drag(&mut rt, "sidebar-move", 9000.0, 9000.0);
    let [x, y, _, _] = rect_of(&rt, "sidebar");
    assert!(
        x <= bx + bw - 40.0 && y <= by + bh,
        "still reachable at {x},{y}"
    );
}

#[test]
fn resize_grips_change_the_rail_size_within_its_limits() {
    let mut rt = runtime(SidebarSide::Right);
    drag(&mut rt, "sidebar-resize", -60.0, 0.0);
    let [_, _, w, _] = rect_of(&rt, "sidebar");
    assert!(
        near(w, 376.0),
        "dragging the right rail's edge left widens it: {w}"
    );
    drag(&mut rt, "sidebar-resize", 2000.0, 0.0);
    let [_, _, w, _] = rect_of(&rt, "sidebar");
    assert!(near(w, 220.0), "never narrower than the minimum: {w}");

    let mut rt = runtime(SidebarSide::Bottom);
    drag(&mut rt, "sidebar-resize", 0.0, -80.0);
    let [_, _, _, h] = rect_of(&rt, "sidebar");
    assert!(
        near(h, 340.0),
        "dragging the bottom strip's edge up raises it: {h}"
    );

    let mut rt = runtime(SidebarSide::Floating);
    drag(&mut rt, "sidebar-resize", -50.0, 40.0);
    let [_, _, w, h] = rect_of(&rt, "sidebar");
    assert!(
        near(w, 266.0) && near(h, 300.0),
        "the corner resizes both: {w}x{h}"
    );
}

/// A panel with a field to type into and a button.
fn panel(name: &str) -> SidebarPanel {
    let mut field = UiNode::new("field", NodeKind::TextInput).with_action(Action::new("typed"));
    field.text = "Search".to_owned();
    let mut run = UiNode::new("run", NodeKind::Button).with_action(Action::new("run"));
    run.text = "Run".to_owned();
    SidebarPanel {
        plugin: name.to_owned(),
        title: name.to_owned(),
        document: UiDocument {
            roots: vec![0, 1],
            nodes: vec![field, run],
            ..UiDocument::default()
        },
    }
}

/// Few long frames, for a test that lays out many windows.
fn relax(rt: &mut Runtime<UiState>) {
    for _ in 0..4 {
        rt.frame(0.2);
    }
}

/// A window with a long file, `panels` at their edges and the sidebar when `rail`.
fn window(
    size: (f32, f32),
    panels: &[(&str, SidebarSide)],
    rail: Option<SidebarSide>,
) -> Runtime<UiState> {
    let line = "0123456789".repeat(8) + "\n";
    let mut ws = Workspace::new();
    ws.open_document(TextDocument::new(line.repeat(60).as_str().into()));
    let mut host = SimpleHost::new(ws);
    host.set_layout(EditorLayout {
        sidebar: rail.unwrap_or_default(),
        panels: panels.iter().map(|&(n, s)| (n.to_owned(), s)).collect(),
        ..EditorLayout::default()
    });
    host.set_docks(panels.iter().map(|(n, _)| panel(n)).collect());
    if rail.is_some() {
        host.set_sidebar(vec![panel("files")]);
    }
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(size, Env::new(true, 1.0));
    rt.frame(0.0);
    relax(&mut rt);
    rt
}

fn shows(rt: &Runtime<UiState>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn focused(rt: &Runtime<UiState>) -> Option<String> {
    let all = rt.elements();
    all.iter().find(|e| e.focused).and_then(|e| e.key.clone())
}

fn press(rt: &mut Runtime<UiState>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

fn commands(rt: &Runtime<UiState>) -> &[UiCommand] {
    rt.state.host_as::<SimpleHost>().unwrap().commands()
}

fn ask_for(rt: &mut Runtime<UiState>, plugin: &str) {
    let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
    host.request_panel(plugin);
    settle(rt);
}

const RIGHT: [(&str, SidebarSide); 4] = [
    ("a", SidebarSide::Right),
    ("b", SidebarSide::Right),
    ("c", SidebarSide::Right),
    ("d", SidebarSide::Right),
];

#[test]
fn the_code_stays_readable_at_every_size() {
    use SidebarSide::{Bottom, Left, Right, Top};
    let mixed = [("a", Left), ("b", Right), ("c", Bottom), ("d", Top)];
    let sizes = [
        (420.0, 400.0),
        (700.0, 500.0),
        (900.0, 600.0),
        (1100.0, 420.0),
        (1440.0, 900.0),
    ];
    for n in 0..=4 {
        for (panels, rail) in [
            (&RIGHT[..n], None),
            (&RIGHT[..n], Some(Right)),
            (&mixed[..n], Some(Left)),
        ] {
            // One window that someone resizes.
            let mut rt = window(sizes[0], panels, rail);
            for size in sizes {
                rt.set_viewport(size, 1.0);
                relax(&mut rt);
                let what = format!("{size:?} {panels:?} {rail:?}");
                let [x, y, w, h] = rect_of(&rt, "panes");
                assert!(w >= size.0.min(500.0) - 0.5, "{what}: {w} wide");
                assert!(h >= 200.0, "{what}: {h} high");
                assert!(x >= 0.0 && x + w <= size.0 + 0.5, "{what}");
                assert!(y >= 0.0 && y + h <= size.1 + 0.5, "{what}");
                // Each panel is in view, has a tab, or waits in the bar.
                let ids = (0..n).map(|i| format!("dock-{i}-"));
                for id in ids {
                    let parts = ["sidebar", "tab", "folded"];
                    let found = parts.iter().any(|part| shows(&rt, &format!("{id}{part}")));
                    assert!(found, "{what}: {id}");
                }
                let parts = ["sidebar", "dock-sidebar-tab", "dock-sidebar-folded"];
                assert!(
                    rail.is_none() || parts.iter().any(|k| shows(&rt, k)),
                    "{what}"
                );
                // Whatever is on screen is inside the window.
                for e in rt.elements() {
                    let key = e.key.as_deref().unwrap_or_default();
                    if key.starts_with("dock-") || key == "sidebar" {
                        let [x, y, w, h] = e.rect;
                        assert!(x >= -0.5 && x + w <= size.0 + 0.5, "{what}: {key}");
                        assert!(y >= -0.5 && y + h <= size.1 + 0.5, "{what}: {key}");
                    }
                }
            }
        }
    }
}

#[test]
fn panels_stack_in_one_column_and_become_tabs_with_the_newest_in_front() {
    let rt = window((900.0, 600.0), &RIGHT[..3], None);
    let rects = [0, 1, 2].map(|i| rect_of(&rt, &format!("dock-{i}-sidebar")));
    for pair in rects.windows(2) {
        assert!(near(pair[0][0], pair[1][0]), "one column: {rects:?}");
        assert!(pair[0][1] + pair[0][3] <= pair[1][1] + 0.5, "{rects:?}");
    }

    let mut rt = window((900.0, 600.0), &RIGHT, None);
    let front = |rt: &Runtime<UiState>| {
        let shown = |i: &i32| shows(rt, &format!("dock-{i}-sidebar"));
        (0..4).filter(shown).collect::<Vec<_>>()
    };
    assert_eq!(front(&rt), [3]);
    rt.click("dock-1-tab");
    settle(&mut rt);
    assert_eq!(front(&rt), [1]);
    // The keyboard walks the tabs too.
    press(&mut rt, Key::Function(6));
    assert_eq!(focused(&rt).as_deref(), Some("dock-0-tab"));
    press(&mut rt, Key::Enter);
    assert_eq!(front(&rt), [0]);
    ask_for(&mut rt, "c");
    assert_eq!(front(&rt), [2]);
    // One that comes back is the newest.
    rt.click("dock-2-close");
    settle(&mut rt);
    ask_for(&mut rt, "c");
    assert_eq!(front(&rt), [2]);
}

#[test]
fn what_someone_typed_survives_behind_a_tab_and_in_the_bar() {
    let text = |rt: &mut Runtime<UiState>| {
        rt.click("c:field");
        settle(rt);
        press(rt, Key::Text("!".into()));
        let shown = rt.elements().into_iter().filter_map(|e| e.text);
        shown.filter(|t| t.contains('!')).collect::<String>()
    };
    for size in [(900.0, 600.0), (600.0, 600.0)] {
        let mut rt = window(size, &RIGHT, None);
        ask_for(&mut rt, "c");
        let first = text(&mut rt);
        ask_for(&mut rt, "a");
        assert!(!shows(&rt, "c:field"));
        ask_for(&mut rt, "c");
        let second = text(&mut rt);
        assert_eq!(second.matches('!').count(), 2, "{first} {second}");
    }
}

#[test]
fn a_panel_closes_with_the_mouse_and_the_keyboard() {
    let close = |rt: &Runtime<UiState>, name: &str| {
        let closed = UiCommand::ClosePanel(name.to_owned());
        commands(rt).contains(&closed)
    };
    let mut rt = window((900.0, 600.0), &RIGHT[..2], None);
    rt.click("dock-1-close");
    settle(&mut rt);
    assert!(close(&rt, "b") && !shows(&rt, "dock-1-sidebar"));
    assert!(shows(&rt, "dock-0-sidebar"), "the other one stays");

    press(&mut rt, Key::Function(6));
    for _ in 0..2 {
        press(&mut rt, Key::Tab);
    }
    assert_eq!(focused(&rt).as_deref(), Some("dock-0-close"));
    press(&mut rt, Key::Enter);
    assert!(close(&rt, "a") && !shows(&rt, "dock-0-sidebar"));
    assert_eq!(focused(&rt), None, "the keyboard is back in the text");
    assert!(near(rect_of(&rt, "panes")[2], 900.0));

    // So does one that floats, and one in the bar.
    let mut rt = window((900.0, 600.0), &[("a", SidebarSide::Floating)], None);
    rt.click("dock-0-close");
    settle(&mut rt);
    assert!(close(&rt, "a") && !shows(&rt, "dock-0-sidebar"));
    let mut rt = window((420.0, 400.0), &RIGHT[..2], None);
    rt.click("dock-0-folded");
    settle(&mut rt);
    rt.click("dock-0-close");
    settle(&mut rt);
    assert!(close(&rt, "a") && !shows(&rt, "dock-0-folded"));
    assert!(shows(&rt, "dock-1-folded"));
}

#[test]
fn a_folded_panel_opens_over_the_code_and_folds_again() {
    let mut rt = window((420.0, 400.0), &RIGHT[..2], None);
    let panes = rect_of(&rt, "panes");
    assert!(near(panes[2], 420.0));
    assert!(!shows(&rt, "dock-0-sidebar"));

    // By mouse: the bar opens it, a click beside it folds it.
    rt.click("dock-0-folded");
    settle(&mut rt);
    let [x, _, w, _] = rect_of(&rt, "dock-0-sidebar");
    assert!(
        x >= 48.0 && near(x + w, 420.0),
        "some code shows beside it: {x}"
    );
    assert_eq!(rect_of(&rt, "panes"), panes, "the editor stays as it is");
    rt.pointer_move(20.0, 200.0);
    rt.pointer_down(20.0, 200.0);
    rt.pointer_up(20.0, 200.0);
    settle(&mut rt);
    assert!(!shows(&rt, "dock-0-sidebar"));

    // By keyboard: F6, Enter, and Escape goes back to the text.
    press(&mut rt, Key::Function(6));
    assert_eq!(focused(&rt).as_deref(), Some("dock-0-folded"));
    press(&mut rt, Key::Tab);
    press(&mut rt, Key::Enter);
    assert!(shows(&rt, "dock-1-sidebar"));
    assert_eq!(focused(&rt).as_deref(), Some("dock-1-placement"));
    press(&mut rt, Key::Escape);
    assert!(!shows(&rt, "dock-1-sidebar"));
    assert_eq!(focused(&rt), None);

    // Nobody types into a file they cannot see.
    rt.click("dock-0-folded");
    settle(&mut rt);
    press(&mut rt, Key::Text("i".into()));
    assert!(!shows(&rt, "dock-0-sidebar"));
    let host = rt.state.host_as::<SimpleHost>().unwrap();
    assert_eq!(host.workspace().mode(), Mode::Insert, "the key arrived");
}

#[test]
fn a_sidebar_that_someone_opens_in_a_narrow_window_comes_over_the_code() {
    let mut rt = window((600.0, 500.0), &RIGHT[..1], None);
    let sidebar = |rt: &mut Runtime<UiState>, panels| {
        let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
        host.set_sidebar(panels);
        settle(rt);
    };
    sidebar(&mut rt, vec![panel("files")]);
    assert!(shows(&rt, "sidebar"));
    press(&mut rt, Key::Escape);
    assert!(!shows(&rt, "sidebar") && shows(&rt, "dock-sidebar-folded"));
    // What an agent puts there does not cover the code.
    sidebar(&mut rt, vec![panel("live_files")]);
    assert!(!shows(&rt, "sidebar"));
    sidebar(&mut rt, Vec::new());
    assert!(!shows(&rt, "dock-sidebar-folded") && shows(&rt, "dock-0-folded"));
}

/// The next version of `plugin` runs in its place as `other`, or the plugin is back.
fn stand_in(rt: &mut Runtime<UiState>, panels: &[(&str, SidebarSide)]) {
    let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
    for name in ["a", "b", "c", "d"] {
        host.set_stand_in(&format!("live_{name}"), name);
    }
    show(rt, panels);
}

/// These plugins have panels now.
fn show(rt: &mut Runtime<UiState>, panels: &[(&str, SidebarSide)]) {
    let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
    host.set_layout(EditorLayout {
        panels: panels.iter().map(|&(n, s)| (n.to_owned(), s)).collect(),
        ..EditorLayout::default()
    });
    host.set_docks(panels.iter().map(|(n, _)| panel(n)).collect());
    settle(rt);
}

fn count(rt: &Runtime<UiState>, what: &str) -> usize {
    let keys = |i: &i32| shows(rt, &format!("dock-{i}-{what}"));
    (0..4).filter(keys).count()
}

#[test]
fn a_live_change_of_a_kept_panel_has_its_tab_and_its_place_in_the_bar() {
    let right = |names: [&'static str; 4]| names.map(|n| (n, SidebarSide::Right));
    let kept = right(["a", "b", "c", "d"]);
    let mut rt = window((900.0, 600.0), &kept, None);
    assert!(shows(&rt, "d:field"));
    // Behind a tab it stays there, and in front it stays in front.
    for (panels, front) in [
        (right(["a", "live_b", "c", "d"]), "d:field"),
        (kept, "d:field"),
        (right(["a", "b", "c", "live_d"]), "live_d:field"),
        (kept, "d:field"),
    ] {
        stand_in(&mut rt, &panels);
        assert!(shows(&rt, front), "{panels:?}");
        assert_eq!((count(&rt, "tab"), count(&rt, "sidebar")), (4, 1));
    }

    // One that is open over the code stays open, and one in the bar stays there.
    let two = [("a", SidebarSide::Right), ("b", SidebarSide::Right)];
    let live = [("live_a", SidebarSide::Right), ("b", SidebarSide::Right)];
    let mut rt = window((420.0, 400.0), &two, None);
    rt.click("dock-0-folded");
    settle(&mut rt);
    for (panels, front) in [(live, "live_a:field"), (two, "a:field")] {
        stand_in(&mut rt, &panels);
        assert!(shows(&rt, front), "{panels:?}");
        assert_eq!((count(&rt, "folded"), count(&rt, "sidebar")), (2, 1));
    }
    press(&mut rt, Key::Escape);
    for panels in [live, two] {
        stand_in(&mut rt, &panels);
        assert_eq!((count(&rt, "folded"), count(&rt, "sidebar")), (2, 0));
    }
}

#[test]
fn a_kept_sidebar_that_comes_back_does_not_cover_the_code() {
    let mut rt = window((600.0, 500.0), &[], Some(SidebarSide::Right));
    assert!(!shows(&rt, "sidebar"));
    for name in ["live_files", "files"] {
        let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
        host.set_stand_in("live_files", "files");
        host.set_sidebar(vec![panel(name)]);
        settle(&mut rt);
        assert!(!shows(&rt, "sidebar"), "{name}");
    }
}

#[test]
fn typing_in_a_kept_panel_goes_on_when_a_change_takes_its_place() {
    let kept = [("a", SidebarSide::Right)];
    let live = [("live_a", SidebarSide::Right)];
    let mut rt = window((900.0, 600.0), &kept, None);
    rt.click("a:field");
    settle(&mut rt);
    for (panels, key) in [(live, "live_a:field:input"), (kept, "a:field:input")] {
        press(&mut rt, Key::Text("!".into()));
        stand_in(&mut rt, &panels);
        assert_eq!(focused(&rt).as_deref(), Some(key));
    }
    press(&mut rt, Key::Text("!".into()));
    let shown = rt.elements().into_iter().filter_map(|e| e.text);
    let marks: usize = shown.map(|t| t.matches('!').count()).sum();
    assert_eq!(marks, 3, "nothing typed is lost");
}

#[test]
fn a_live_module_with_the_name_of_a_plugin_is_a_panel_of_its_own() {
    let right = |name| [(name, SidebarSide::Right)];
    let mut rt = window((900.0, 600.0), &right("a"), None);
    rt.click("a:field");
    settle(&mut rt);
    press(&mut rt, Key::Text("!".into()));
    // `a` closes and an agent has a module `a`, which has nothing to do with it.
    show(&mut rt, &right("live_a"));
    assert!(shows(&rt, "live_a:field"));
    assert_ne!(focused(&rt).as_deref(), Some("live_a:field:input"));
    let typed = |rt: &Runtime<UiState>| {
        let mut all = rt.elements().into_iter();
        all.any(|e| e.text.is_some_and(|t| t.contains('!')))
    };
    assert!(!typed(&rt), "what someone typed goes to nobody else");
}

/// The panels whose documents the next drawn frames read.
fn documents(rt: &mut Runtime<UiState>) -> Vec<String> {
    let host = |rt: &Runtime<UiState>| {
        let host = rt.state.host_as::<SimpleHost>().unwrap();
        host.take_documents_read()
    };
    host(rt);
    press(rt, Key::Text("j".into()));
    host(rt)
}

#[test]
fn only_panels_in_view_have_their_documents_read() {
    let mut rt = window((900.0, 600.0), &RIGHT[..3], None);
    assert_eq!(documents(&mut rt), ["a", "b", "c"]);
    let mut rt = window((900.0, 600.0), &RIGHT, None);
    assert_eq!(documents(&mut rt), ["d"], "the front tab");
    rt.click("dock-1-tab");
    settle(&mut rt);
    assert_eq!(documents(&mut rt), ["b"]);

    // Nothing docked is in view while Agent Studio fills the window.
    let studio = |rt: &mut Runtime<UiState>, open: bool| {
        let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
        host.set_agent_studio(open.then(Default::default));
        settle(rt);
    };
    studio(&mut rt, true);
    assert_eq!(documents(&mut rt), [""; 0]);
    studio(&mut rt, false);
    assert_eq!(documents(&mut rt), ["b"], "the same tab is in front");

    let mut rt = window((420.0, 400.0), &RIGHT, None);
    assert_eq!(documents(&mut rt), [""; 0], "all in the bar");
    rt.click("dock-2-folded");
    settle(&mut rt);
    assert!(shows(&rt, "c:field"));
    let host = rt.state.host_as::<SimpleHost>().unwrap();
    host.take_documents_read();
    press(&mut rt, Key::Function(6));
    let host = rt.state.host_as::<SimpleHost>().unwrap();
    assert_eq!(host.take_documents_read(), ["c"], "only the open one");
    // Escape belongs to the studio while that is what someone sees.
    studio(&mut rt, true);
    press(&mut rt, Key::Escape);
    studio(&mut rt, false);
    assert!(shows(&rt, "c:field"), "the panel is still open");
}

/// Resizes the window as a drag of its edge does.
fn resize(rt: &mut Runtime<UiState>, size: (f32, f32)) {
    rt.set_viewport(size, 1.0);
    relax(rt);
}

/// Whether the panels are stacked, tabs, or in the bar.
fn arranged(rt: &Runtime<UiState>) -> [usize; 3] {
    ["sidebar", "tab", "folded"].map(|what| count(rt, what))
}

#[test]
fn a_window_that_trembles_at_a_border_changes_nothing() {
    const FOLDED: [usize; 3] = [0, 0, 2];
    // Narrower, until the column folds. One panel is open over the code then.
    let mut rt = window((760.0, 600.0), &RIGHT[..2], None);
    let stacked = arranged(&rt);
    let mut w = 760.0;
    while arranged(&rt) != FOLDED {
        w -= 1.0;
        resize(&mut rt, (w, 600.0));
        assert!(w > 700.0, "it folds");
        assert!(rect_of(&rt, "panes")[2] >= 500.0, "{w}");
    }
    rt.click("dock-1-folded");
    settle(&mut rt);
    for d in [1.0, 0.0, 15.0, -1.0, 1.0] {
        resize(&mut rt, (w + d, 600.0));
        assert!(shows(&rt, "dock-drawer"), "still open at {}", w + d);
        assert_eq!(arranged(&rt), [1, 0, 2]);
    }
    // With clearly more room the column is back, and stays when a little goes again.
    resize(&mut rt, (w + 24.0, 600.0));
    assert_eq!(arranged(&rt), stacked);
    resize(&mut rt, (w + 1.0, 600.0));
    assert_eq!(arranged(&rt), stacked);

    // The same for tabs, when the window gets lower.
    let mut rt = window((900.0, 600.0), &RIGHT[..3], None);
    let mut h = 600.0;
    while arranged(&rt) != [1, 3, 0] {
        h -= 1.0;
        resize(&mut rt, (900.0, h));
        assert!(h > 540.0, "they become tabs");
    }
    for d in [1.0, 0.0, 15.0, -1.0, 1.0] {
        resize(&mut rt, (900.0, h + d));
        assert_eq!(arranged(&rt), [1, 3, 0], "{}", h + d);
    }
    resize(&mut rt, (900.0, h + 24.0));
    assert_eq!(arranged(&rt), [3, 0, 0]);
    resize(&mut rt, (900.0, h + 1.0));
    assert_eq!(arranged(&rt), [3, 0, 0]);
}
