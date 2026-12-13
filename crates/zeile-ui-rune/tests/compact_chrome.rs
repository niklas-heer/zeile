//! Headless tests for compact editor chrome: exact pixel heights, vertical canvas savings,
//! discoverable top-bar toggling, preserved navigation controls, and compatibility with full,
//! minimal, and zen chrome modes.

use std::path::PathBuf;

use rune::{Env, Runtime};
use zeile_core::{CommandId, DocumentText, ProjectionKind, TextDocument, Workspace};
use zeile_protocol::{NodeKind, UiDocument, UiNode};
use zeile_ui_rune::{EditorHost, LaunchSpec, SidebarPanel, SimpleHost, UiCommand, UiState};

const SIZE: (f32, f32) = (1280.0, 800.0);

const RUST: &str = "fn main() {\n    println!(\"hello zeile\");\n}\n";
const MARKDOWN: &str = "# Compact Chrome\n\nMore room for code and notes.\n";

fn doc_with_path(source: &str, path: &str) -> TextDocument {
    let mut text = DocumentText::from(source);
    text.set_path(Some(PathBuf::from(path)));
    TextDocument::new(text)
}

fn runtime(host: SimpleHost) -> Runtime<UiState> {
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

fn host(rt: &Runtime<UiState>) -> &SimpleHost {
    rt.state.host_as::<SimpleHost>().expect("SimpleHost")
}

fn host_mut(rt: &mut Runtime<UiState>) -> &mut SimpleHost {
    rt.state.host_as_mut::<SimpleHost>().expect("SimpleHost")
}

fn rect_of(rt: &Runtime<UiState>, key: &str) -> [f32; 4] {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("{key} is laid out"))
}

fn assert_near(actual: f32, expected: f32, label: &str) {
    assert!(
        (actual - expected).abs() < 0.5,
        "{label}: expected {expected}pt, got {actual}pt"
    );
}

#[test]
fn top_bar_toggle_switches_between_full_and_compact_chrome_with_real_height_savings() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(RUST, "src/editor/pane.rs"));
    ws.open_document(doc_with_path(MARKDOWN, "docs/notes.md"));
    let pane = ws.active_pane().id;
    let shown = ws.active_pane().buffer_id;

    let mut h = SimpleHost::new(ws);
    h.set_branch("main", false);
    h.set_active_symbol("fn render_pane");
    let mut rt = runtime(h);

    let header_key = format!("pane-header-{}", pane.0);
    let tab_key = format!("tab-{}-{}", pane.0, shown.0);
    let crumb_key = format!("crumb-{}", pane.0);
    let compact_crumb_key = format!("compact-crumb-{}", pane.0);
    let body_key = format!("pane-body-{}", pane.0);

    // Full mode: 34pt top bar + 32pt tab strip + 22pt breadcrumb + 24pt status bar.
    assert!(!host(&rt).chrome().compact_chrome);
    assert!(
        rt.find("btn-compact").is_some(),
        "compact toggle is discoverable in top bar"
    );
    let [_, _, top_w, full_top_h] = rect_of(&rt, "top-bar");
    assert_near(top_w, SIZE.0, "full top-bar width");
    assert_near(full_top_h, 34.0, "full top-bar height");
    assert_near(rect_of(&rt, &header_key)[3], 32.0, "full tab strip height");
    assert_near(rect_of(&rt, &tab_key)[3], 32.0, "full tab height");
    assert_near(rect_of(&rt, &crumb_key)[3], 22.0, "full breadcrumb height");
    assert!(
        rt.find(&compact_crumb_key).is_none(),
        "no inline crumb in full mode"
    );
    assert_near(
        rect_of(&rt, "status-bar")[3],
        24.0,
        "full status bar height",
    );
    let full_body_h = rect_of(&rt, &body_key)[3];

    // Click the top-bar compact toggle -> enters compact chrome.
    rt.click("btn-compact");
    settle(&mut rt);
    assert!(
        host(&rt)
            .commands()
            .contains(&UiCommand::ToggleCompactChrome),
        "clicking btn-compact emits ToggleCompactChrome: {:?}",
        host(&rt).commands()
    );
    assert!(host(&rt).chrome().compact_chrome);

    // Compact mode: 26pt top bar + 26pt tab strip (breadcrumb folded inline) + 24pt status bar.
    let [_, _, compact_top_w, compact_top_h] = rect_of(&rt, "top-bar");
    assert_near(compact_top_w, SIZE.0, "compact top-bar width");
    assert_near(compact_top_h, 26.0, "compact top-bar height");
    let header_rect = rect_of(&rt, &header_key);
    assert_near(header_rect[3], 26.0, "compact tab strip height");
    assert_near(rect_of(&rt, &tab_key)[3], 26.0, "compact tab height");
    assert!(
        rt.find(&crumb_key).is_none(),
        "dedicated breadcrumb row collapses in compact mode"
    );
    let inline_rect = rect_of(&rt, &compact_crumb_key);
    assert!(
        inline_rect[1] >= header_rect[1] - 0.5
            && inline_rect[1] + inline_rect[3] <= header_rect[1] + header_rect[3] + 0.5,
        "inline compact crumb sits inside the 26pt tab strip: inline={inline_rect:?}, header={header_rect:?}"
    );
    assert_near(
        rect_of(&rt, "status-bar")[3],
        24.0,
        "compact status bar height",
    );

    let compact_body_h = rect_of(&rt, &body_key)[3];
    assert_near(
        compact_body_h - full_body_h,
        36.0,
        "single-pane vertical canvas gain (8pt top + 6pt tabs + 22pt breadcrumb)",
    );

    // Clicking the toggle again returns cleanly to full mode.
    rt.click("btn-compact");
    settle(&mut rt);
    assert!(!host(&rt).chrome().compact_chrome);
    assert_near(
        rect_of(&rt, "top-bar")[3],
        34.0,
        "restored full top-bar height",
    );
    assert_near(
        rect_of(&rt, &header_key)[3],
        32.0,
        "restored full tab strip height",
    );
    assert_near(
        rect_of(&rt, &crumb_key)[3],
        22.0,
        "restored full breadcrumb height",
    );
    assert!(
        rt.find(&compact_crumb_key).is_none(),
        "inline crumb hides in full mode"
    );
    assert_near(
        rect_of(&rt, &body_key)[3],
        full_body_h,
        "restored full body height",
    );
}

#[test]
fn compact_chrome_preserves_navigation_controls_and_projection_switch() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(RUST, "src/main.rs"));
    ws.open_document(doc_with_path(MARKDOWN, "docs/guide.md"));
    ws.active_pane_mut().projection = ProjectionKind::MarkdownRich;

    let pane = ws.active_pane().id;
    let md_buf = ws.active_pane().buffer_id;

    let mut h = SimpleHost::new(ws);
    h.set_compact_chrome(true);
    h.set_branch("main", true);
    h.set_active_symbol("Compact Chrome");
    let tabs = h.tabs(pane);
    let rust_buf = tabs
        .iter()
        .find(|t| t.buffer != md_buf)
        .expect("second tab")
        .buffer;
    let mut rt = runtime(h);

    let top = rect_of(&rt, "top-bar");
    assert_near(top[3], 26.0, "compact top bar");

    // All key navigation controls remain laid out inside the compact top bar.
    for key in [
        "brand-mark",
        "project-selector",
        "project-branch-button",
        "palette-launcher",
        "btn-split",
        "btn-terminal",
        "btn-git",
        "btn-agent",
        "btn-compact",
        "btn-zen",
        "btn-sidebar",
        "btn-settings",
    ] {
        let r = rect_of(&rt, key);
        assert!(
            r[1] >= top[1] - 0.5 && r[1] + r[3] <= top[1] + top[3] + 0.5,
            "{key} fits vertically inside compact top bar: {r:?} vs {top:?}"
        );
    }

    // Markdown projection switch still fits cleanly inside the 26pt compact tab strip.
    let header = rect_of(&rt, &format!("pane-header-{}", pane.0));
    let proj = rect_of(&rt, &format!("proj-switch-{}", pane.0));
    assert!(
        proj[1] >= header[1] - 0.5 && proj[1] + proj[3] <= header[1] + header[3] + 0.5,
        "projection switch fits inside compact tab strip: {proj:?} vs {header:?}"
    );

    // Inline compact crumb opens the file picker for quick navigation.
    rt.click(&format!("compact-crumb-{}", pane.0));
    settle(&mut rt);
    assert!(
        host(&rt).commands().contains(&UiCommand::OpenFilePicker),
        "compact-crumb opens file picker: {:?}",
        host(&rt).commands()
    );

    // Top-bar palette launcher and project selector stay clickable.
    rt.click("palette-launcher");
    rt.click("project-selector");
    settle(&mut rt);
    assert!(
        host(&rt)
            .commands()
            .contains(&UiCommand::OpenCommandPalette)
    );
    assert!(host(&rt).commands().contains(&UiCommand::OpenProjects));

    // Clicking the other tab switches buffers cleanly.
    rt.click(&format!("tab-{}-{}", pane.0, rust_buf.0));
    settle(&mut rt);
    assert_eq!(host(&rt).workspace().active_pane().buffer_id, rust_buf);
}

#[test]
fn compact_chrome_retains_minimal_and_zen_modes() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(RUST, "src/lib.rs"));
    let pane = ws.active_pane().id;

    let mut h = SimpleHost::new(ws);
    h.set_compact_chrome(true);
    let mut rt = runtime(h);

    let header_key = format!("pane-header-{}", pane.0);
    let crumb_key = format!("crumb-{}", pane.0);
    let compact_crumb_key = format!("compact-crumb-{}", pane.0);
    let body_key = format!("pane-body-{}", pane.0);

    // From compact mode, click Zen -> Zen takes precedence and hides all chrome.
    rt.click("btn-zen");
    settle(&mut rt);
    assert!(host(&rt).chrome().zen_mode);
    assert!(rt.find("top-bar").is_none(), "zen hides top bar");
    assert!(rt.find(&header_key).is_none(), "zen hides tab strip");
    assert!(rt.find("status-bar").is_none(), "zen hides status bar");
    assert!(rt.find("zen-hint").is_some(), "zen hint renders");

    // Exiting Zen restores compact chrome.
    host_mut(&mut rt).set_chrome_modes(false, false);
    settle(&mut rt);
    assert!(host(&rt).chrome().compact_chrome);
    assert_near(
        rect_of(&rt, "top-bar")[3],
        26.0,
        "compact top bar restored after zen",
    );
    assert_near(
        rect_of(&rt, &header_key)[3],
        26.0,
        "compact tab strip restored after zen",
    );

    // Minimal mode with compact off keeps 32pt tabs and hides top bar + breadcrumb.
    host_mut(&mut rt).set_compact_chrome(false);
    host_mut(&mut rt).set_chrome_modes(false, true);
    settle(&mut rt);
    assert!(rt.find("top-bar").is_none(), "minimal hides top bar");
    assert!(rt.find(&crumb_key).is_none(), "minimal hides breadcrumb");
    assert!(
        rt.find(&compact_crumb_key).is_none(),
        "minimal+full has no compact crumb"
    );
    assert_near(
        rect_of(&rt, &header_key)[3],
        32.0,
        "minimal+full tab strip height",
    );
    assert_near(
        rect_of(&rt, "status-bar")[3],
        24.0,
        "minimal keeps status bar",
    );
    let minimal_full_body_h = rect_of(&rt, &body_key)[3];

    // Minimal mode with compact on further tightens tabs to 26pt and keeps inline context.
    host_mut(&mut rt).set_compact_chrome(true);
    settle(&mut rt);
    assert!(
        rt.find("top-bar").is_none(),
        "minimal+compact still hides top bar"
    );
    assert!(
        rt.find(&crumb_key).is_none(),
        "minimal+compact hides full breadcrumb"
    );
    assert!(
        rt.find(&compact_crumb_key).is_some(),
        "minimal+compact keeps inline context"
    );
    assert_near(
        rect_of(&rt, &header_key)[3],
        26.0,
        "minimal+compact tab strip height",
    );
    assert_near(
        rect_of(&rt, &body_key)[3] - minimal_full_body_h,
        6.0,
        "minimal+compact gains 6pt from compact tab strip",
    );
}

#[test]
fn compact_chrome_compounds_savings_in_horizontal_split_and_aligns_sidebar() {
    let mut ws = Workspace::new();
    ws.open_document(doc_with_path(RUST, "src/top.rs"));
    let _ = ws.execute_command(CommandId::SplitHorizontal);
    let panes: Vec<_> = ws.layout().panes();
    assert_eq!(panes.len(), 2);

    let mut h = SimpleHost::new(ws);
    h.set_sidebar(vec![SidebarPanel {
        plugin: "outline".to_owned(),
        title: "Outline".to_owned(),
        document: UiDocument {
            roots: vec![0],
            nodes: vec![UiNode::new("outline-root", NodeKind::Col)],
            ..UiDocument::default()
        },
    }]);
    let mut rt = runtime(h);

    let full_total_body_h: f32 = panes
        .iter()
        .map(|p| rect_of(&rt, &format!("pane-body-{}", p.0))[3])
        .sum();
    assert_near(
        rect_of(&rt, "sidebar-tabs")[3],
        34.0,
        "full sidebar switcher height",
    );

    rt.click("btn-compact");
    settle(&mut rt);

    let compact_total_body_h: f32 = panes
        .iter()
        .map(|p| rect_of(&rt, &format!("pane-body-{}", p.0))[3])
        .sum();
    // 8pt top bar + 2 × (6pt tab strip + 22pt collapsed breadcrumb) = 64pt saved!
    assert_near(
        compact_total_body_h - full_total_body_h,
        64.0,
        "two vertically stacked panes gain 64pt of canvas height in compact chrome",
    );
    assert_near(
        rect_of(&rt, "sidebar-tabs")[3],
        26.0,
        "compact sidebar switcher aligns with 26pt compact chrome",
    );
}
