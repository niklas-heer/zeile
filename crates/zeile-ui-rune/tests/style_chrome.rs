//! Headless tests for style rules on the window's bars, its panes and the panels in it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use rune::{Color, ElementInfo, Env, Runtime};
use zeile_core::{BufferId, CommandId, DocumentText, Mode, PaneId, TextDocument, Workspace};
use zeile_protocol::{Action, Face, NodeKind, StyleRule, StyleSheet, UiDocument, UiNode};
use zeile_ui_rune::{
    EditorHost, LaunchSpec, RecentProject, SidebarPanel, SimpleHost, StartPage, StyleLayer,
    StyleOwner, UiState,
};

const SIZE: (f32, f32) = (1280.0, 800.0);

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

/// A workspace with `n` files of forty lines.
fn workspace(n: usize) -> (Workspace, PaneId, Vec<BufferId>) {
    let mut ws = Workspace::new();
    let buffers = (0..n)
        .map(|i| {
            let source: String = (0..40).map(|line| format!("line {line}\n")).collect();
            let mut text = DocumentText::from(source.as_str());
            text.set_path(Some(PathBuf::from(format!("src/file{i}.rs"))));
            ws.open_document(TextDocument::new(text));
            ws.active_buffer_id()
        })
        .collect();
    let pane = ws.active_pane().id;
    (ws, pane, buffers)
}

/// `part` or `part:state` with the properties `set` writes.
fn rule(name: &str, set: impl FnOnce(&mut StyleRule)) -> StyleRule {
    let (part, state) = name.split_once(':').unwrap_or((name, ""));
    let mut rule = StyleRule {
        part: part.to_owned(),
        state: state.to_owned(),
        ..StyleRule::default()
    };
    set(&mut rule);
    rule
}

fn bg(name: &str, color: &str) -> StyleRule {
    rule(name, |r| r.bg = color.to_owned())
}

fn layers(rules: Vec<StyleRule>) -> Vec<StyleLayer> {
    let sheet = StyleSheet {
        tokens: BTreeMap::new(),
        rules,
    };
    sheet.validate().expect("the test's own sheet is valid");
    vec![StyleLayer {
        owner: StyleOwner::Config,
        sheet: Arc::new(sheet),
    }]
}

fn styled(mut host: SimpleHost, rules: Vec<StyleRule>) -> Runtime<UiState> {
    host.set_style(layers(rules));
    runtime(host)
}

fn element(rt: &Runtime<UiState>, key: &str) -> ElementInfo {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .cloned()
        .unwrap_or_else(|| panic!("{key} is laid out"))
}

/// The texts drawn inside `key`.
fn texts(rt: &Runtime<UiState>, key: &str) -> Vec<ElementInfo> {
    let all = rt.elements();
    let top = all
        .iter()
        .position(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{key} is laid out"));
    let inside = |mut at: usize| {
        while let Some(parent) = all[at].parent {
            if parent == top {
                return true;
            }
            at = parent;
        }
        at == top
    };
    all.iter()
        .enumerate()
        .filter(|(i, e)| e.text.is_some() && inside(*i))
        .map(|(_, e)| e.clone())
        .collect()
}

/// The colour that shows behind `key`: the nearest one around it.
fn behind(rt: &Runtime<UiState>, key: &str) -> Option<Color> {
    let all = rt.elements();
    let mut at = all.iter().position(|e| e.key.as_deref() == Some(key));
    std::iter::from_fn(|| {
        let e = &all[at?];
        at = e.parent;
        Some(e.effective_fill)
    })
    .flatten()
    .next()
}

fn hex(rgb: u32) -> Color {
    let channel = |shift: u32| {
        let s = ((rgb >> shift) & 0xff) as f32 / 255.0;
        if s <= 0.040_45 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    Color {
        r: channel(16),
        g: channel(8),
        b: channel(0),
        a: 1.0,
    }
}

#[track_caller]
fn assert_color(actual: Option<Color>, expected: u32, what: &str) {
    let want = hex(expected);
    let near = |a: f32, b: f32| (a - b).abs() < 0.004;
    assert!(
        actual.is_some_and(|c| near(c.r, want.r)
            && near(c.g, want.g)
            && near(c.b, want.b)
            && near(c.a, want.a)),
        "{what}: expected #{expected:06x} ({want:?}), got {actual:?}"
    );
}

#[track_caller]
fn assert_near(actual: f32, expected: f32, what: &str) {
    assert!(
        (actual - expected).abs() < 0.6,
        "{what}: expected {expected}pt, got {actual}pt"
    );
}

fn centre(rt: &Runtime<UiState>, key: &str) -> (f32, f32) {
    let [x, y, w, h] = element(rt, key).rect;
    (x + w / 2.0, y + h / 2.0)
}

fn point_at(rt: &mut Runtime<UiState>, key: &str) {
    let (x, y) = centre(rt, key);
    rt.pointer_move(x, y);
    settle(rt);
}

#[test]
fn a_tab_follows_its_rules_at_rest_under_the_pointer_pressed_and_chosen() {
    let (ws, pane, buffers) = workspace(2);
    let mut rt = styled(
        SimpleHost::new(ws),
        vec![
            rule("tabs.tab", |r| {
                (r.bg, r.fg) = ("#102030".to_owned(), "#a0b0c0".to_owned());
                (r.size, r.radius) = (15, 5);
            }),
            rule("tabs.tab:hover", |r| {
                (r.bg, r.fg) = ("#204060".to_owned(), "#ffffff".to_owned());
            }),
            bg("tabs.tab:pressed", "#306090"),
            rule("tabs.tab:selected", |r| {
                (r.bg, r.weight) = ("#803010".to_owned(), 800);
            }),
        ],
    );
    let rest = format!("tab-{}-{}", pane.0, buffers[0].0);
    let chosen = format!("tab-{}-{}", pane.0, buffers[1].0);
    let name = |rt: &Runtime<UiState>, key: &str| texts(rt, key).remove(0);

    assert_color(element(&rt, &rest).effective_fill, 0x0010_2030, "at rest");
    assert_near(element(&rt, &rest).radius, 5.0, "its corners");
    assert_color(name(&rt, &rest).text_color, 0x00a0_b0c0, "its name");
    let font = name(&rt, &rest).text_style.expect("a text has a font");
    assert_near(font.size, 15.0, "the size of its name");
    assert_color(element(&rt, &chosen).effective_fill, 0x0080_3010, "chosen");
    let font = name(&rt, &chosen).text_style.expect("a text has a font");
    assert_near(font.weight, 800.0, "the weight of the chosen name");

    point_at(&mut rt, &rest);
    assert_color(element(&rt, &rest).effective_fill, 0x0020_4060, "hovered");
    assert_color(name(&rt, &rest).text_color, 0x00ff_ffff, "hovered name");

    let (x, y) = centre(&rt, &rest);
    rt.pointer_down(x, y);
    settle(&mut rt);
    assert_color(element(&rt, &rest).effective_fill, 0x0030_6090, "pressed");
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert_eq!(host(&rt).workspace().active_pane().buffer_id, buffers[0]);

    // The one that is chosen now keeps its own look, also under the pointer.
    assert_color(
        element(&rt, &rest).effective_fill,
        0x0080_3010,
        "chosen now",
    );
}

#[test]
fn the_open_tab_of_a_window_without_the_keyboard_can_look_different() {
    let (mut ws, _, buffers) = workspace(1);
    let _ = ws.execute_command(CommandId::SplitVertical);
    let active = ws.active_pane().id;
    let other = ws
        .layout()
        .panes()
        .into_iter()
        .find(|p| *p != active)
        .expect("a split has two panes");
    let rt = styled(
        SimpleHost::new(ws),
        vec![
            rule("tabs.tab:selected", |r| {
                (r.bg, r.weight) = ("#803010".to_owned(), 800);
            }),
            bg("tabs.tab:inactive", "#202020"),
        ],
    );
    let tab = |pane: PaneId| format!("tab-{}-{}", pane.0, buffers[0].0);
    assert_color(
        element(&rt, &tab(active)).effective_fill,
        0x0080_3010,
        "here",
    );
    assert_color(
        element(&rt, &tab(other)).effective_fill,
        0x0020_2020,
        "there",
    );
    let font = texts(&rt, &tab(other)).remove(0).text_style;
    assert_near(
        font.expect("a text has a font").weight,
        800.0,
        "what the inactive rule leaves alone comes from the chosen tab",
    );
}

#[test]
fn every_mode_has_its_own_colour_in_the_status_line() {
    let (ws, _, _) = workspace(1);
    let mut rt = styled(
        SimpleHost::new(ws),
        vec![
            rule("status.mode", |r| r.fg = "#ffffff".to_owned()),
            bg("status.mode:normal", "#114477"),
            bg("status.mode:insert", "#771144"),
            bg("status.mode:select", "#447711"),
        ],
    );
    for (mode, color) in [
        (Mode::Normal, 0x0011_4477),
        (Mode::Insert, 0x0077_1144),
        (Mode::Select, 0x0044_7711),
    ] {
        let command = match mode {
            Mode::Insert => CommandId::InsertBefore,
            Mode::Select => CommandId::SelectMode,
            _ => CommandId::NormalMode,
        };
        let ws = host_mut(&mut rt).workspace_mut();
        let _ = ws.execute_command(CommandId::NormalMode);
        let _ = ws.execute_command(command);
        settle(&mut rt);
        let pill = element(&rt, "mode-pill");
        assert_color(pill.effective_fill, color, &format!("{mode:?}"));
        let label = texts(&rt, "mode-pill").remove(0);
        assert_color(label.text_color, 0x00ff_ffff, &format!("{mode:?} label"));
    }
}

#[test]
fn text_in_a_light_status_line_and_toolbar_takes_the_bars_text_colour() {
    let (ws, _, _) = workspace(1);
    let light = |name: &str| {
        rule(name, |r| {
            (r.bg, r.fg) = ("#f4f0e0".to_owned(), "#202020".to_owned());
        })
    };
    let rt = styled(
        SimpleHost::new(ws),
        vec![
            light("status"),
            light("toolbar"),
            bg("status.item:hover", "#ffffff"),
        ],
    );
    for bar in ["status-bar", "top-bar"] {
        assert_color(element(&rt, bar).effective_fill, 0x00f4_f0e0, bar);
        let drawn = texts(&rt, bar);
        assert!(drawn.len() > 2, "{bar} shows texts");
        for text in drawn {
            let c = text.text_color.expect("a text has a colour");
            let ink = hex(0x0020_2020);
            // Some of it is quieter, none of it keeps the light grey of the dark theme.
            assert!(
                (c.r - ink.r).abs() < 0.01 && c.a > 0.6,
                "{bar}: {:?} is readable: {c:?}",
                text.text
            );
        }
    }
}

/// The caret lands on the line that was clicked.
fn click_lands_on_its_line(rt: &mut Runtime<UiState>, line: usize) {
    let pane = host(rt).workspace().active_pane().id;
    let (x, y) = centre(rt, &format!("row-txt-{}-{line}", pane.0));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
    let ws = host(rt).workspace();
    let text = ws.active_text().expect("a text is open");
    let head = ws.selections().primary().head;
    let source = text.slice_str(zeile_core::ByteOffset(0), head);
    assert_eq!(source.matches('\n').count(), line, "the clicked line");
}

#[test]
fn taller_bars_take_their_room_from_the_text_and_clicks_stay_right() {
    let (ws, pane, _) = workspace(1);
    let body = format!("pane-body-{}", pane.0);
    let plain = runtime(SimpleHost::new(workspace(1).0));
    let was = element(&plain, &body).rect;

    let tall = |name: &str, height: i64| rule(name, |r| r.height = height);
    let mut rt = styled(
        SimpleHost::new(ws),
        vec![
            tall("status", 40),
            tall("tabs", 50),
            tall("breadcrumb", 34),
            tall("toolbar", 60),
        ],
    );
    for (key, height) in [
        ("status-bar".to_owned(), 40.0),
        ("top-bar".to_owned(), 60.0),
        (format!("pane-header-{}", pane.0), 50.0),
        (format!("crumb-{}", pane.0), 34.0),
    ] {
        assert_near(element(&rt, &key).rect[3], height, &key);
    }
    let now = element(&rt, &body).rect;
    let bars = |rt: &Runtime<UiState>| {
        ["status-bar", "top-bar"]
            .map(str::to_owned)
            .into_iter()
            .chain([
                format!("pane-header-{}", pane.0),
                format!("crumb-{}", pane.0),
            ])
            .map(|key| element(rt, &key).rect[3])
            .sum::<f32>()
    };
    let grown = bars(&rt) - bars(&plain);
    assert_near(was[3] - now[3], grown, "the text gives the room");
    assert_near(
        now[1] + now[3] + 40.0,
        SIZE.1,
        "the text ends at the status line",
    );
    click_lands_on_its_line(&mut rt, 7);
}

#[test]
fn a_bar_grows_with_text_that_is_too_large_for_it() {
    let (ws, pane, _) = workspace(1);
    let rt = styled(
        SimpleHost::new(ws),
        vec![
            rule("status", |r| r.size = 24),
            rule("tabs.tab", |r| r.size = 30),
        ],
    );
    let status = element(&rt, "status-bar").rect;
    assert!(status[3] >= 30.0, "the status line grew: {status:?}");
    let header = element(&rt, &format!("pane-header-{}", pane.0)).rect;
    assert!(header[3] >= 40.0, "the tab strip grew: {header:?}");
    for text in texts(&rt, "status-bar") {
        let [_, y, _, h] = text.rect;
        assert!(
            y >= status[1] - 0.5 && y + h <= status[1] + status[3] + 0.5,
            "{:?} fits the status line",
            text.text
        );
    }
}

#[test]
fn the_background_of_a_pane_shows_behind_its_code() {
    let fill = |rules: Vec<StyleRule>, row: usize| {
        let (ws, pane, _) = workspace(1);
        let rt = styled(SimpleHost::new(ws), rules);
        behind(&rt, &format!("row-txt-{}-{row}", pane.0))
    };
    let painted = || bg("pane", "#203040");
    assert_color(fill(vec![painted()], 3), 0x0020_3040, "a line of the pane");
    let text = bg("editor", "#402030");
    assert_color(
        fill(vec![painted(), text], 3),
        0x0040_2030,
        "the text area wins",
    );
}

#[test]
fn panes_with_a_frame_and_a_wide_divider_keep_their_text_in_place() {
    let (mut ws, first, _) = workspace(1);
    let _ = ws.execute_command(CommandId::SplitVertical);
    let active = ws.active_pane().id;
    let mut rt = styled(
        SimpleHost::new(ws),
        vec![
            rule("pane", |r| {
                (r.border, r.border_width) = ("#444444".to_owned(), 2);
                (r.radius, r.gap, r.bg) = (8, 6, "#101418".to_owned());
            }),
            rule("pane:focused", |r| r.border = "#ff8800".to_owned()),
            rule("pane.divider", |r| {
                (r.width, r.bg) = (10, "#335577".to_owned());
            }),
        ],
    );
    let left = element(&rt, &format!("pane-{}", first.0)).rect;
    let right = element(&rt, &format!("pane-{}", active.0)).rect;
    // Two frames of 2 + 6 points and the divider lie between them.
    assert_near(right[0] - (left[0] + left[2]), 26.0, "the space between");
    let border = |pane: PaneId| {
        let all = rt.elements();
        let at = all
            .iter()
            .position(|e| e.key.as_deref() == Some(&format!("pane-{}", pane.0)))
            .expect("the pane is laid out");
        all[all[at].parent.expect("a frame lies around it")].border_color
    };
    assert_color(border(active), 0x00ff_8800, "the frame with the keyboard");
    assert_color(border(first), 0x0044_4444, "the frame without it");
    let fill = behind(&rt, &format!("row-txt-{}-5", first.0));
    assert_color(fill, 0x0010_1418, "the pane's background behind its text");
    click_lands_on_its_line(&mut rt, 5);
}

fn node(id: &str, kind: NodeKind, text: &str) -> UiNode {
    let mut node = UiNode::new(id, kind);
    node.text = text.to_owned();
    node
}

fn panel_host() -> SimpleHost {
    let (ws, _, _) = workspace(1);
    let mut host = SimpleHost::new(ws);
    let mut chosen = node("chosen", NodeKind::ListItem, "Chosen").with_action(Action::new("open"));
    chosen.active = true;
    let mut good = node("good", NodeKind::Badge, "Passed");
    good.face = Face::Success;
    let nodes = vec![
        node("title", NodeKind::Header, "Tasks"),
        node("row", NodeKind::ListItem, "Open me").with_action(Action::new("open")),
        chosen,
        node("run", NodeKind::Button, "Run").with_action(Action::new("run")),
        node("plain", NodeKind::Badge, "Draft"),
        good,
        node("field", NodeKind::TextInput, "typed").with_action(Action::new("typed")),
        node("note", NodeKind::Text, "Some words"),
    ];
    host.set_sidebar(vec![SidebarPanel {
        plugin: "tasks".to_owned(),
        title: "Tasks".to_owned(),
        document: UiDocument {
            roots: (0..nodes.len()).collect(),
            nodes,
            ..UiDocument::default()
        },
    }]);
    host
}

#[test]
fn the_rows_and_controls_of_a_plugin_panel_follow() {
    let mut rt = styled(
        panel_host(),
        vec![
            rule("panel", |r| (r.fg, r.size) = ("#dddddd".to_owned(), 14)),
            rule("panel.title", |r| {
                (r.fg, r.size, r.weight) = ("#ffcc00".to_owned(), 20, 800);
            }),
            rule("panel.row", |r| (r.height, r.radius) = (40, 0)),
            bg("panel.row:hover", "#224466"),
            rule("panel.row:selected", |r| {
                (r.bg, r.fg) = ("#ffcc00".to_owned(), "#101010".to_owned());
            }),
            rule("button", |r| {
                (r.bg, r.fg) = ("#114411".to_owned(), "#ccffcc".to_owned());
                (r.radius, r.border, r.border_width) = (12, "#33aa33".to_owned(), 2);
            }),
            bg("button:hover", "#226622"),
            rule("badge", |r| r.fg = "#eeeeee".to_owned()),
            rule("input", |r| {
                (r.bg, r.fg, r.height) = ("#000044".to_owned(), "#ddddff".to_owned(), 36);
            }),
        ],
    );
    let row = element(&rt, "tasks:row");
    assert_near(row.rect[3], 40.0, "a row's height");
    assert_near(row.radius, 0.0, "a row's corners");
    assert_color(
        element(&rt, "tasks:chosen").effective_fill,
        0x00ff_cc00,
        "the chosen row",
    );
    let first = |rt: &Runtime<UiState>, key: &str| texts(rt, key).remove(0);
    let label = first(&rt, "tasks:chosen");
    assert_color(label.text_color, 0x0010_1010, "the chosen label");
    let words = first(&rt, "tasks:row");
    assert_color(words.text_color, 0x00dd_dddd, "a label at rest");
    assert_near(
        words.text_style.expect("a text has a font").size,
        14.0,
        "the panel's text size",
    );

    let title = first(&rt, "tasks:title");
    assert_color(title.text_color, 0x00ff_cc00, "the title");
    assert_near(
        title.text_style.expect("a text has a font").size,
        20.0,
        "the title's size",
    );

    let button = element(&rt, "tasks:run");
    assert_color(button.effective_fill, 0x0011_4411, "the button");
    assert_color(button.border_color, 0x0033_aa33, "its border");
    assert_near(button.radius, 12.0, "its corners");
    assert_color(first(&rt, "tasks:run").text_color, 0x00cc_ffcc, "its label");

    let plain = first(&rt, "tasks:plain").text_color;
    assert_color(plain, 0x00ee_eeee, "a plain badge");
    assert_ne!(
        first(&rt, "tasks:good").text_color,
        plain,
        "a badge that says good keeps its colour"
    );
    let field = element(&rt, "tasks:field");
    assert_color(field.effective_fill, 0x0000_0044, "the field");
    assert_near(field.rect[3], 36.0, "the field's height");

    point_at(&mut rt, "tasks:row");
    assert_color(
        element(&rt, "tasks:row").effective_fill,
        0x0022_4466,
        "the row under the pointer",
    );
    // Rune lightens the button a little on top of the rule's own colour.
    let rest = element(&rt, "tasks:run").effective_fill;
    point_at(&mut rt, "tasks:run");
    assert_ne!(element(&rt, "tasks:run").effective_fill, rest, "it answers");
    rt.click("tasks:run");
    settle(&mut rt);
    assert!(
        host(&rt)
            .commands()
            .iter()
            .any(|c| format!("{c:?}").contains("run")),
        "the button still works"
    );
}

#[test]
fn a_badge_with_a_background_of_its_own_stays_readable() {
    let rt = styled(
        panel_host(),
        vec![rule("badge", |r| {
            (r.bg, r.fg) = ("#208040".to_owned(), "#eeeeee".to_owned());
        })],
    );
    for key in ["tasks:plain", "tasks:good"] {
        assert_color(texts(&rt, key).remove(0).text_color, 0x00ee_eeee, key);
    }
}

#[test]
fn a_sidebar_panel_fits_the_rail_whatever_width_a_rule_asks_for() {
    let rt = styled(
        panel_host(),
        vec![
            bg("sidebar", "#0a1a2a"),
            rule("panel", |r| (r.width, r.pad_x) = (900, 12)),
        ],
    );
    let rail = element(&rt, "sidebar").rect;
    let row = element(&rt, "tasks:row").rect;
    assert!(
        row[0] >= rail[0] && row[0] + row[2] <= rail[0] + rail[2] + 0.5,
        "{row:?} lies in {rail:?}"
    );
}

#[test]
fn the_start_page_follows_through_the_shared_button_and_row() {
    let (ws, _, _) = workspace(1);
    let mut host = SimpleHost::new(ws);
    host.set_start_page(Some(StartPage {
        recent: vec![RecentProject {
            name: "zeile".to_owned(),
            path: "~/Projects/zeile".to_owned(),
            when: "today".to_owned(),
        }],
        ..StartPage::default()
    }));
    let rt = styled(
        host,
        vec![
            bg("button", "#114411"),
            rule("panel", |r| r.fg = "#501830".to_owned()),
            rule("panel.row", |r| {
                (r.bg, r.height) = ("#ffd0e0".to_owned(), 20);
            }),
        ],
    );
    assert_color(
        element(&rt, "start-tour").effective_fill,
        0x0011_4411,
        "a start button",
    );
    // The row holds two lines, so a small height does not cut them off.
    let row = element(&rt, "start-recent-0");
    assert!(row.rect[3] > 30.0, "both lines fit: {:?}", row.rect);
    let name = texts(&rt, "start-recent-0").remove(0);
    assert_color(name.text_color, 0x0050_1830, "readable on the row");
}

#[test]
fn a_coloured_row_of_a_plugin_stays_readable_on_a_background_of_the_rule() {
    let host = || {
        let (ws, _, _) = workspace(1);
        let mut host = SimpleHost::new(ws);
        let mut late = node("late", NodeKind::ListItem, "Overdue");
        late.face = Face::Warning;
        host.set_sidebar(vec![SidebarPanel {
            plugin: "tasks".to_owned(),
            title: "Tasks".to_owned(),
            document: UiDocument {
                roots: vec![0],
                nodes: vec![late],
                ..UiDocument::default()
            },
        }]);
        host
    };
    let label = |sheets| {
        texts(&styled(host(), sheets), "tasks:late")
            .remove(0)
            .text_color
    };
    let ink = || rule("panel", |r| r.fg = "#501830".to_owned());

    let built_in = label(Vec::new());
    assert_eq!(built_in, label(vec![ink()]), "a warning keeps its colour");
    let on_pink = label(vec![ink(), bg("panel.row", "#ffd0e0")]);
    assert_color(
        on_pink,
        0x0050_1830,
        "the panel's text on the rule's background",
    );
}

/// Everything the window draws that a style could change.
fn drawn(rt: &Runtime<UiState>) -> Vec<String> {
    rt.elements()
        .iter()
        .map(|e| {
            format!(
                "{} {:?} {:?} {:?} {:?} {:?} {:?} {} {}",
                e.path,
                e.rect,
                e.effective_fill,
                e.border_color,
                e.text_color,
                e.text_style,
                e.inset,
                e.radius,
                e.opacity
            )
        })
        .collect()
}

#[test]
fn without_layers_and_with_rules_for_other_parts_nothing_moves() {
    let plain = drawn(&runtime(panel_host()));
    assert_eq!(plain, drawn(&styled(panel_host(), Vec::new())));
    let other = vec![
        bg("completion.row", "#ff0000"),
        rule("palette", |r| (r.radius, r.width) = (30, 900)),
    ];
    assert_eq!(plain, drawn(&styled(panel_host(), other)));

    // Taking a sheet away brings the built-in look back.
    let mut rt = styled(
        panel_host(),
        vec![
            rule("status", |r| r.height = 60),
            bg("button", "#ff0000"),
            rule("pane", |r| (r.gap, r.radius) = (10, 10)),
        ],
    );
    assert_ne!(plain, drawn(&rt));
    host_mut(&mut rt).set_style(Vec::new());
    settle(&mut rt);
    settle(&mut rt);
    assert_eq!(plain, drawn(&rt));
}

#[test]
fn a_bar_with_only_a_background_keeps_its_text_and_warnings_readable() {
    for fill in ["$warning", "$warning/99", "$warning/80"] {
        let mut ws = Workspace::with_text("abc");
        ws.set_status(zeile_core::Severity::Warning, "warning");
        let rt = styled(SimpleHost::new(ws), vec![bg("status", fill)]);
        let warning = element(&rt, "status-message").text_color.unwrap();
        let behind = element(&rt, "status-bar").fill;
        let light = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b + 0.05;
        let (a, b) = (light(warning), light(behind) * behind.a.max(0.8));
        assert!(
            a.max(b) / a.min(b) > 2.5,
            "{fill}: {warning:?} on {behind:?}"
        );
    }
}

#[test]
fn a_wide_divider_stays_under_the_pointer() {
    let (mut ws, _, _) = workspace(1);
    let _ = ws.execute_command(CommandId::SplitVertical);
    let mut rt = styled(
        SimpleHost::new(ws),
        vec![rule("pane.divider", |r| r.width = 320)],
    );
    let id = rt
        .elements()
        .iter()
        .filter_map(|e| e.key.as_ref())
        .find(|k| k.starts_with("divider-v-"))
        .unwrap()
        .clone();
    let (x, y) = rt.find(&id).unwrap();
    rt.pointer_down(x, y);
    rt.frame(1. / 60.);
    rt.pointer_move(x + 120., y);
    rt.frame(1. / 60.);
    rt.pointer_up(x + 120., y);
    settle(&mut rt);
    let moved = rt.find(&id).unwrap().0 - x;
    assert!((moved - 120.).abs() < 2., "moved by {moved}");
}
