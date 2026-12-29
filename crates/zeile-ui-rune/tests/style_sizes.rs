//! Headless tests for large and strong style rules: whatever a rule sets, nothing overflows,
//! vanishes or gets cut.

use std::collections::BTreeMap;
use std::sync::Arc;

use rune::{Color, ElementInfo, Env, Runtime};
use zeile_core::{KeyInput, Workspace};
use zeile_protocol::{Action, NodeKind, StyleRule, StyleSheet, UiDocument, UiNode};
use zeile_ui_rune::{
    AgentApprovalView, AgentComposer, AgentProjectGroup, AgentStudioView, AgentThreadDetail,
    AgentThreadRow, AgentThreadState, EditorHost, GitSectionKind, GitStatusItem, GitWorkbenchView,
    LaunchSpec, PickerKind, PickerOverlay, PickerRow, RecentProject, SettingsView, SidebarPanel,
    SimpleHost, StartPage, StyleLayer, StyleOwner, UiOverlay, UiState,
};

fn frames(rt: &mut Runtime<UiState>, n: usize) {
    for _ in 0..n {
        rt.frame(1.0 / 60.0);
    }
}

fn host() -> SimpleHost {
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_branch("main", false);
    host
}

fn runtime(mut host: SimpleHost, rules: Vec<StyleRule>, size: (f32, f32)) -> Runtime<UiState> {
    if !rules.is_empty() {
        let sheet = StyleSheet {
            tokens: BTreeMap::new(),
            rules,
        };
        sheet.validate().expect("the test's own sheet is valid");
        host.set_style(vec![StyleLayer {
            owner: StyleOwner::Config,
            sheet: Arc::new(sheet),
        }]);
    }
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(size, Env::new(true, 2.0));
    rt.frame(0.0);
    frames(&mut rt, 40);
    rt
}

const WINDOW: (f32, f32) = (1280.0, 800.0);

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

/// Everything large at once: thick borders, wide padding and big text.
fn large() -> Vec<StyleRule> {
    vec![
        rule("button", |r| {
            (r.height, r.pad_x, r.size) = (42, 18, 17);
            (r.border_width, r.border) = (4, "#06e5a8".to_owned());
        }),
        rule("input", |r| {
            (r.height, r.pad_x, r.size, r.border_width) = (44, 16, 18, 4);
        }),
        rule("badge", |r| {
            (r.size, r.border_width, r.pad_x) = (15, 3, 9);
        }),
        rule("key", |r| {
            (r.size, r.border_width, r.pad_x) = (16, 3, 9);
        }),
        rule("toolbar", |r| r.border_width = 5),
    ]
}

fn element(rt: &Runtime<UiState>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("{key} is laid out"))
}

/// What lies inside `key`, itself included.
fn inside(rt: &Runtime<UiState>, key: &str) -> Vec<ElementInfo> {
    let all = rt.elements();
    let top = all
        .iter()
        .position(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{key} is laid out"));
    (0..all.len())
        .filter(|&i| std::iter::successors(Some(i), |&at| all[at].parent).any(|at| at == top))
        .map(|i| all[i].clone())
        .collect()
}

/// Nothing inside `key` reaches above or below what holds it.
fn assert_fits(rt: &Runtime<UiState>, key: &str) {
    let all = rt.elements();
    let top = all
        .iter()
        .position(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{key} is laid out"));
    let mut seen = 0;
    for (i, e) in all.iter().enumerate() {
        if e.text.is_none() || i == top {
            continue;
        }
        let around: Vec<usize> = std::iter::successors(e.parent, |&at| all[at].parent).collect();
        let Some(end) = around.iter().position(|&at| at == top) else {
            continue;
        };
        seen += 1;
        for &at in &around[..=end] {
            let ([_, y, _, h], [_, top, _, tall]) = (e.rect, all[at].rect);
            assert!(
                y >= top - 0.6 && y + h <= top + tall + 0.6,
                "{:?} of {key} at {y}+{h} is cut by {:?} at {top}+{tall}",
                e.text,
                all[at].key,
            );
        }
    }
    assert!(seen > 0, "{key} holds text");
}

/// `inner` lies inside `outer`.
fn assert_within(rt: &Runtime<UiState>, inner: &str, outer: &str) {
    let (i, o) = (element(rt, inner).rect, element(rt, outer).rect);
    assert!(
        i[0] >= o[0] - 0.6
            && i[1] >= o[1] - 0.6
            && i[0] + i[2] <= o[0] + o[2] + 0.6
            && i[1] + i[3] <= o[1] + o[3] + 0.6,
        "{inner} {i:?} lies inside {outer} {o:?}"
    );
}

fn contrast(a: Color, b: Color) -> f32 {
    let light = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b + 0.05;
    light(a).max(light(b)) / light(a).min(light(b))
}

fn studio() -> AgentStudioView {
    let row = |id: &str, selected| AgentThreadRow {
        id: id.into(),
        title: "Refactor the parser".into(),
        state: AgentThreadState::Approval,
        provider: "Claude".into(),
        branch: "main".into(),
        selected,
        ..AgentThreadRow::default()
    };
    AgentStudioView {
        composer: AgentComposer {
            text: "Then update the docs".into(),
            ..AgentComposer::default()
        },
        projects: vec![AgentProjectGroup {
            name: "zeile".into(),
            active: true,
            threads: vec![row("one", true), row("two", false)],
            ..AgentProjectGroup::default()
        }],
        thread: Some(AgentThreadDetail {
            id: "one".into(),
            title: "Refactor the parser".into(),
            state: AgentThreadState::Approval,
            pending_approval: Some(AgentApprovalView {
                summary: "Run the tests".into(),
                command_or_path: "cargo test".into(),
                ..AgentApprovalView::default()
            }),
            ..AgentThreadDetail::default()
        }),
        ..AgentStudioView::default()
    }
}

fn agent(rules: Vec<StyleRule>) -> Runtime<UiState> {
    let mut host = host();
    host.set_agent_studio(Some(studio()));
    runtime(host, rules, WINDOW)
}

fn git(rules: Vec<StyleRule>, width: f32) -> Runtime<UiState> {
    let item = |path: &str, section| GitStatusItem {
        path: path.into(),
        status: "M".into(),
        section,
        added: Some(3),
        removed: Some(1),
    };
    let mut host = host();
    host.set_git_workbench(Some(GitWorkbenchView {
        branch: "feature".into(),
        upstream: Some("origin/feature".into()),
        ahead: 2,
        head_short: "1c75a8f".into(),
        status_items: vec![
            item("src/host.rs", GitSectionKind::Staged),
            item("src/pane.rs", GitSectionKind::Unstaged),
        ],
        ..GitWorkbenchView::default()
    }));
    runtime(host, rules, (width, 800.0))
}

#[test]
fn a_height_is_only_the_least_the_message_field_takes() {
    let rt = agent(vec![rule("input", |r| r.height = 44)]);
    let plain = agent(Vec::new());
    assert!(element(&rt, "agent-composer").rect[3] >= element(&plain, "agent-composer").rect[3]);
    for key in ["agent-composer-text", "agent-composer-controls"] {
        assert!(element(&rt, key).rect[3] > 10.0, "{key} shows");
        assert_within(&rt, key, "agent-composer");
    }
}

#[test]
fn everything_in_a_painted_chosen_row_is_readable() {
    for bg in ["#ff6e33", "#101418", "#fff4d6"] {
        let paint = || {
            vec![rule("panel.row:selected", |r| {
                r.bg = bg.to_owned();
            })]
        };
        for (rt, key) in [
            (agent(paint()), "agent-thread-one"),
            (git(paint(), 1280.0), "git-file-0"),
        ] {
            for e in inside(&rt, key) {
                let (Some(ink), Some(text)) = (e.text_color, &e.text) else {
                    continue;
                };
                let row = element(&rt, key).effective_fill.expect("a painted row");
                assert!(
                    contrast(ink, row) >= 2.5,
                    "{text:?} on {bg} in {key}: {:.2}",
                    contrast(ink, row)
                );
            }
        }
    }
}

#[test]
fn headers_and_rails_hold_large_buttons() {
    let rt = agent(large());
    for key in ["agent-top", "agent-rail", "agent-composer", "top-bar"] {
        assert_fits(&rt, key);
    }
    assert_within(&rt, "agent-search", "agent-rail");

    for width in [1000.0, 1280.0, 1600.0] {
        let rt = git(large(), width);
        for key in ["git-top", "git-list-header", "top-bar"] {
            assert_fits(&rt, key);
        }
        for key in ["git-fetch", "git-commit", "git-close"] {
            assert_within(&rt, key, "git-top");
        }
        let branch = element(&rt, "git-branch-name").rect;
        assert!(branch[2] > 40.0, "the branch at {width}: {branch:?}");
    }

    let mut host = host();
    host.set_settings_view(Some(SettingsView::default()));
    let rt = runtime(host, large(), WINDOW);
    assert_fits(&rt, "settings-top");
    assert_within(&rt, "settings-close", "settings-top");
}

#[test]
fn a_thick_line_of_a_bar_runs_beside_its_buttons() {
    let rt = runtime(host(), large(), WINDOW);
    let bar = element(&rt, "top-bar").rect;
    for key in ["btn-shortcuts", "btn-settings", "palette-launcher"] {
        let e = element(&rt, key).rect;
        assert!(
            e[1] >= bar[1] && e[1] + e[3] <= bar[1] + bar[3] - 5.0 + 0.6,
            "{key} {e:?} ends above the line of {bar:?}"
        );
    }
}

#[test]
fn a_tiny_height_of_a_bar_cuts_nothing() {
    for line in [0, 6] {
        let low = ["toolbar", "tabs", "breadcrumb", "status"]
            .map(|bar| rule(bar, |r| (r.height, r.border_width) = (4, line)));
        let host = host();
        let pane = host.workspace().active_pane_id().0;
        let rt = runtime(host, low.into(), WINDOW);
        for key in ["top-bar", "status-bar"] {
            assert_fits(&rt, key);
        }
        for bar in ["pane-header", "crumb"] {
            assert_fits(&rt, &format!("{bar}-{pane}"));
        }
    }
}

#[test]
fn the_question_mark_sits_in_the_middle_of_its_button() {
    let rt = runtime(host(), large(), WINDOW);
    let button = element(&rt, "btn-shortcuts").rect;
    let mark = inside(&rt, "btn-shortcuts")
        .into_iter()
        .find(|e| e.text.as_deref() == Some("?") && e.key.is_none())
        .expect("the question mark");
    let middle = |r: [f32; 4]| r[1] + r[3] / 2.0;
    assert!(
        (middle(button) - middle(mark.rect)).abs() < 1.5,
        "{:?} in {button:?}",
        mark.rect
    );
}

/// The key hints after space.
fn hints(rules: Vec<StyleRule>) -> Runtime<UiState> {
    let mut host = host();
    host.handle_key(KeyInput::char(' '));
    let mut rt = runtime(host, rules, WINDOW);
    // The sheet waits for a moment.
    frames(&mut rt, 120);
    rt
}

/// The box around the hint with `label`.
fn hint(rt: &Runtime<UiState>, label: &str) -> (ElementInfo, ElementInfo) {
    let all = rt.elements();
    let text = all
        .iter()
        .find(|e| e.text.as_deref() == Some(label))
        .unwrap_or_else(|| panic!("{label} shows"));
    (text.clone(), all[text.parent.expect("a row")].clone())
}

#[test]
fn the_columns_of_key_hints_grow_with_their_text() {
    const LONG: &str = "Open pull / merge requests";
    let plain = hints(Vec::new());
    let (was, column) = hint(&plain, LONG);
    assert!((column.rect[2] - 212.0).abs() < 0.6, "{:?}", column.rect);

    let mut rules = large();
    rules.push(rule("popup.row", |r| {
        (r.size, r.pad_x, r.border_width) = (18, 14, 2);
        r.border = "#33508a".to_owned();
    }));
    let rt = hints(rules);
    let (label, _) = hint(&rt, LONG);
    assert!(
        label.rect[2] >= was.rect[2] * 1.4,
        "the whole label shows: {:?} after {:?}",
        label.rect,
        was.rect
    );
    let sheet = element(&rt, "pending-infobox").rect;
    assert!(
        sheet[1] >= 0.0 && sheet[1] + sheet[3] <= WINDOW.1,
        "{sheet:?}"
    );

    let rt = hints(vec![rule("which_key.row", |r| r.width = 300)]);
    assert!((hint(&rt, LONG).1.rect[2] - 300.0).abs() < 0.6);
}

#[test]
fn the_start_page_wears_panels_badges_and_buttons() {
    let mut host = host();
    host.set_start_page(Some(StartPage {
        recent: vec![RecentProject {
            name: "zeile".into(),
            path: "~/zeile".into(),
            when: "today".into(),
        }],
        ..StartPage::default()
    }));
    let mut rules = large();
    rules.push(rule("panel", |r| {
        (r.bg, r.fg) = ("#1b2747".to_owned(), "#ffffff".to_owned());
        r.radius = 16;
    }));
    let rt = runtime(host, rules, WINDOW);
    let navy = element(&rt, "start-hero").effective_fill;
    for key in ["start-keymap-helix", "start-keymap-zed", "start-recents"] {
        assert_eq!(element(&rt, key).effective_fill, navy, "{key}");
        assert_fits(&rt, key);
    }
    let theme = element(&rt, "start-theme-zeile-dark").rect;
    assert!(theme[3] >= 42.0, "a theme is a button: {theme:?}");
    assert_ne!(
        element(&rt, "start-theme-zeile-light").effective_fill,
        element(&rt, "start-theme-zeile-dark").effective_fill,
        "each still shows its own colours"
    );
}

#[test]
fn palette_rows_grow_with_their_pills_and_keys_and_stay_in_the_window() {
    let rows = (0..40)
        .map(|i| PickerRow {
            label: format!("Command {i}"),
            category: "Debug".into(),
            hint: "space h".into(),
            ..PickerRow::default()
        })
        .collect();
    let mut host = host();
    host.set_overlay(Some(UiOverlay::Picker(PickerOverlay {
        kind: PickerKind::Commands,
        title: "Commands".into(),
        query: String::new(),
        rows,
        selected: 30,
        status: String::new(),
        preview: None,
    })));
    let mut rules = large();
    rules.push(rule("badge", |r| r.bg = "#ff4d94".to_owned()));
    let rt = runtime(host, rules, (1280.0, 640.0));
    assert_fits(&rt, "picker-row-30");
    let card = element(&rt, "picker-card").rect;
    assert!(
        card[1] + card[3] <= 640.0,
        "the card ends in the window: {card:?}"
    );
    let pill = inside(&rt, "picker-row-30")
        .into_iter()
        .find(|e| e.text.as_deref() == Some("Debug"))
        .expect("the pill");
    assert!(
        pill.rect[3] >= 15.0,
        "the pill has large text: {:?}",
        pill.rect
    );
}

#[test]
fn a_question_of_the_agent_is_never_restyled() {
    let mut rules = large();
    rules.push(rule("button", |r| {
        (r.bg, r.fg) = ("#101010".to_owned(), "#111111".to_owned());
    }));
    let look = |rt: &Runtime<UiState>| -> Vec<_> {
        inside(rt, "agent-approval")
            .into_iter()
            .map(|e| (e.text, e.text_color, e.effective_fill, e.rect[2], e.rect[3]))
            .collect()
    };
    let (plain, styled) = (agent(Vec::new()), agent(rules));
    assert_eq!(look(&plain), look(&styled));
}

/// A panel with a row of buttons.
fn buttons(labels: &[(&str, &str)]) -> SimpleHost {
    let node = |id: &str, kind, label: &str| UiNode {
        text: label.into(),
        ..UiNode::new(id, kind)
    };
    let mut line = node("row", NodeKind::Row, "");
    line.children = (1..=labels.len()).collect();
    let mut nodes = vec![line];
    nodes.extend(
        labels
            .iter()
            .map(|(id, label)| node(id, NodeKind::Button, label).with_action(Action::new(*id))),
    );
    let mut host = host();
    host.set_sidebar(vec![SidebarPanel {
        plugin: "notes".into(),
        document: UiDocument {
            nodes,
            roots: vec![0],
            ..UiDocument::default()
        },
        ..SidebarPanel::default()
    }]);
    host
}

#[test]
fn buttons_of_a_panel_use_more_lines_before_a_label_is_cut() {
    let host = buttons(&[("a", "Everything"), ("b", "Headings"), ("c", "Open tasks")]);
    let rt = runtime(host, large(), WINDOW);
    for label in ["Everything", "Headings", "Open tasks"] {
        let all = rt.elements();
        let e = all
            .iter()
            .find(|e| e.text.as_deref() == Some(label))
            .expect("the label");
        assert!(
            e.rect[2] >= label.len() as f32 * 17.0 * 0.45,
            "{label} is whole: {:?}",
            e.rect
        );
    }
}

/// The element around the button text `label`.
fn button(rt: &Runtime<UiState>, label: &str) -> [f32; 4] {
    let all = rt.elements();
    let i = all
        .iter()
        .position(|e| e.text.as_deref() == Some(label))
        .expect("the label");
    all[all[i].parent.expect("a box around it")].rect
}

fn middle([x, y, w, h]: [f32; 4]) -> (f32, f32) {
    (x + w / 2.0, y + h / 2.0)
}

fn point(rt: &mut Runtime<UiState>, (x, y): (f32, f32)) {
    rt.pointer_move(x, y);
    frames(rt, 40);
}

#[test]
fn a_button_grows_under_the_pointer_and_goes_back() {
    let rules = vec![rule("button:hover", |r| {
        (r.height, r.border_width, r.border) = (60, 5, "#06e5a8".to_owned());
    })];
    let mut rt = runtime(
        buttons(&[("a", "Everything"), ("b", "Headings")]),
        rules,
        WINDOW,
    );
    let rest = button(&rt, "Everything");
    point(&mut rt, middle(rest));
    assert_eq!(button(&rt, "Everything")[3], 60.0);
    // On its last points it still has the pointer, and the other one is as before.
    point(&mut rt, (rest[0] + 4.0, rest[1] + 55.0));
    assert_eq!(button(&rt, "Everything")[3], 60.0);
    // A press lands on the same button, at the same size.
    let (x, y) = middle(button(&rt, "Everything"));
    rt.pointer_down(x, y);
    frames(&mut rt, 10);
    // It only gives way a little.
    assert!(button(&rt, "Everything")[3] > 57.0);
    rt.pointer_up(x, y);
    frames(&mut rt, 10);
    point(&mut rt, (900.0, 500.0));
    assert_eq!(button(&rt, "Everything"), rest);
}

#[test]
fn a_hover_rule_never_makes_a_part_smaller() {
    let rules = vec![
        rule("button", |r| (r.height, r.pad_x) = (44, 20)),
        rule("button:hover", |r| (r.height, r.pad_x) = (12, 1)),
    ];
    let mut rt = runtime(buttons(&[("a", "Everything")]), rules, WINDOW);
    let rest = button(&rt, "Everything");
    point(&mut rt, middle(rest));
    assert_eq!(button(&rt, "Everything"), rest);
}

#[test]
fn a_button_that_grows_away_from_the_pointer_settles() {
    // The second button only fits beside the first one while neither grows.
    let rules = vec![rule("button:hover", |r| r.pad_x = 60)];
    let labels = [("a", "One more"), ("b", "Headings"), ("c", "Open tasks")];
    let mut host = buttons(&labels);
    host.set_overlay(None);
    let mut rt = runtime(host, rules, WINDOW);
    for (_, label) in labels {
        let [x, y, w, h] = button(&rt, label);
        for at in [x + 2.0, x + w / 2.0, x + w - 2.0] {
            rt.pointer_move(at, y + h / 2.0);
            frames(&mut rt, 50);
            let mut seen = Vec::new();
            for _ in 0..30 {
                rt.frame(1.0 / 60.0);
                let now = labels.map(|(_, label)| button(&rt, label));
                if seen.last() != Some(&now) {
                    seen.push(now);
                }
            }
            assert_eq!(seen.len(), 1, "{label} at {at} keeps moving: {seen:?}");
            point(&mut rt, (900.0, 500.0));
        }
    }
}

#[test]
fn the_bars_keep_room_for_what_grows_in_them() {
    let rules = vec![
        rule("status.item:hover", |r| {
            (r.border_width, r.border) = (8, "#06e5a8".to_owned());
        }),
        rule("status.item", |r| r.border_width = 1),
        rule("tabs.tab:hover", |r| r.height = 50),
    ];
    let mut rt = runtime(host(), rules, WINDOW);
    let tab = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref().is_some_and(|k| k.starts_with("tab-")))
        .expect("a tab");
    let key = tab.key.clone().unwrap();
    let body = |rt: &Runtime<UiState>| {
        let all = rt.elements();
        let e = all.iter().find(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("pane-scroll-"))
        });
        e.expect("the text").rect
    };
    let before = body(&rt);
    point(&mut rt, middle(tab.rect));
    assert!(element(&rt, &key).rect[3] >= 50.0);
    assert_eq!(body(&rt), before);
    assert!(element(&rt, "status-bar").rect[3] >= 32.0);
}

#[test]
fn a_row_of_the_palette_grows_under_the_pointer_and_the_chosen_one_does_not() {
    let rows = (0..4)
        .map(|i| PickerRow {
            label: format!("Command {i}"),
            ..PickerRow::default()
        })
        .collect();
    let mut host = host();
    host.set_overlay(Some(UiOverlay::Picker(PickerOverlay {
        kind: PickerKind::Commands,
        title: "Commands".into(),
        query: String::new(),
        rows,
        selected: 0,
        status: String::new(),
        preview: None,
    })));
    let rules = vec![rule("palette.row:hover", |r| r.height = 52)];
    let mut rt = runtime(host, rules, WINDOW);
    let (chosen, other) = (
        element(&rt, "picker-row-0").rect,
        element(&rt, "picker-row-2").rect,
    );
    point(&mut rt, middle(other));
    assert_eq!(element(&rt, "picker-row-2").rect[3], 52.0);
    point(&mut rt, middle(chosen));
    assert_eq!(element(&rt, "picker-row-0").rect, chosen);
    assert_eq!(element(&rt, "picker-row-2").rect, other);
}
