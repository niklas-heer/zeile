//! Headless tests for `layout.sidebar`: the rail docks to every window edge or floats over
//! the panes, the floating panel moves by its header and stays reachable, and the resize
//! grips change the rail size for the session without leaving the window.

use std::path::PathBuf;

use rune::{Env, Runtime};
use zeile_core::{DocumentText, TextDocument, Workspace};
use zeile_protocol::{EditorLayout, NodeKind, SidebarSide, UiDocument, UiNode};
use zeile_ui_rune::{LaunchSpec, SidebarPanel, SimpleHost, UiState};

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
