//! Headless tests for the live session controls: they never disturb typing, the connection
//! prompt can only be answered on purpose, and the way out always works.

use rune::{ElementInfo, Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::{Mode, TextDocument, Workspace};
use zeile_protocol::live::LiveScope;
use zeile_protocol::{Action, NodeKind, UiDocument, UiNode};
use zeile_ui_rune::{
    AgentStudioView, CapabilityPrompt, EditorHost, LaunchSpec, LiveChangeView, LiveClientView,
    LiveCmd, LiveEvalView, LiveGrantPrompt, LiveLayoutRequest, LivePulse, LivePulseTarget, LiveUi,
    SidebarPanel, SimpleHost, SurfaceItem, ThemePalette, UiCommand, UiState,
};

const SIZE: (f32, f32) = (1280.0, 800.0);
const DT: f64 = 1.0 / 60.0;

fn workspace() -> Workspace {
    let mut ws = Workspace::new();
    ws.open_document(TextDocument::new("one\ntwo\nthree\n".into()));
    ws
}

fn runtime_at(
    live: LiveUi,
    size: (f32, f32),
    edit: impl FnOnce(&mut SimpleHost),
) -> Runtime<UiState> {
    let mut host = SimpleHost::new(workspace());
    host.set_live(Some(live));
    edit(&mut host);
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(size, Env::new(true, 2.0));
    rt.frame(0.0);
    wait(&mut rt, 0.4);
    rt
}

fn runtime(live: LiveUi) -> Runtime<UiState> {
    runtime_at(live, SIZE, |_| {})
}

fn wait(rt: &mut Runtime<UiState>, secs: f64) {
    for _ in 0..(secs / DT).ceil() as usize {
        rt.frame(DT);
    }
}

fn host(rt: &Runtime<UiState>) -> &SimpleHost {
    rt.state.host_as::<SimpleHost>().expect("simple host")
}

fn change_live(rt: &mut Runtime<UiState>, f: impl FnOnce(&mut LiveUi)) {
    let mut live = host(rt).live().cloned().unwrap_or_default();
    f(&mut live);
    rt.state
        .host_as_mut::<SimpleHost>()
        .expect("simple host")
        .set_live(Some(live));
}

fn find(rt: &Runtime<UiState>, key: &str) -> Option<ElementInfo> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn focused(rt: &Runtime<UiState>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused)?.key
}

fn el(rt: &Runtime<UiState>, key: &str) -> ElementInfo {
    find(rt, key).unwrap_or_else(|| panic!("{key} is laid out"))
}

fn chord(rt: &mut Runtime<UiState>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(DT);
}

fn press(rt: &mut Runtime<UiState>, key: Key) {
    chord(rt, key, Mods::default());
}

fn type_text(rt: &mut Runtime<UiState>, text: &str) {
    for c in text.chars() {
        press(rt, Key::Text(c.to_string()));
    }
}

const NO_MODS: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};
const CTRL_ALT: Mods = Mods {
    ctrl: true,
    cmd: true,
    alt: true,
    ..NO_MODS
};

fn way_out(rt: &mut Runtime<UiState>) {
    chord(rt, Key::Escape, CTRL_ALT);
}

fn open_ask(rt: &mut Runtime<UiState>) {
    chord(rt, Key::Command(' '), CTRL_ALT);
}

fn click(rt: &mut Runtime<UiState>, key: &str) {
    let [x, y, w, h] = el(rt, key).rect;
    let (x, y) = (x + w * 0.5, y + h * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(DT);
}

fn text(rt: &Runtime<UiState>) -> String {
    host(rt)
        .workspace()
        .active_text()
        .map(ToString::to_string)
        .unwrap_or_default()
}

fn live_commands(rt: &Runtime<UiState>) -> Vec<LiveCmd> {
    host(rt)
        .commands()
        .iter()
        .filter_map(|c| match c {
            UiCommand::Live(cmd) => Some(cmd.clone()),
            _ => None,
        })
        .collect()
}

fn change(id: u64) -> LiveChangeView {
    LiveChangeView {
        id,
        module: "live_timer".into(),
        client: "Claude".into(),
        note: format!("Change number {id}"),
        generation: id,
        ..LiveChangeView::default()
    }
}

fn connected(changes: u64) -> LiveUi {
    LiveUi {
        clients: vec![LiveClientView {
            session: "s1".into(),
            name: "Claude".into(),
            activity: "is changing timer".into(),
            working: true,
        }],
        changes: (1..=changes).map(change).collect(),
        ..LiveUi::default()
    }
}

fn asking() -> LiveUi {
    LiveUi {
        grant: Some(LiveGrantPrompt {
            id: 7,
            client: "Claude\u{202e} Code".into(),
            code: "K7-WREN".into(),
        }),
        ..LiveUi::default()
    }
}

fn panel() -> SidebarPanel {
    let mut go = UiNode::new("go", NodeKind::Button).with_action(Action::new("go"));
    go.text = "Go".into();
    let mut title = UiNode::new("title", NodeKind::Header);
    title.text = "Timer".into();
    SidebarPanel {
        plugin: "live_timer".into(),
        title: "Timer".into(),
        document: UiDocument {
            nodes: vec![title, go],
            roots: vec![0, 1],
            ..UiDocument::default()
        },
    }
}

#[test]
fn the_bar_floats_over_panes_without_moving_them() {
    let mut rt = runtime(LiveUi::default());
    assert!(find(&rt, "live-bar").is_none(), "nothing to say yet");
    let before = el(&rt, "panes").rect;
    change_live(&mut rt, |l| *l = connected(3));
    wait(&mut rt, 0.6);
    assert_eq!(el(&rt, "panes").rect, before);
    let bar = el(&rt, "live-bar");
    assert_eq!(bar.role, "toolbar");
    assert!((bar.rect[0] + bar.rect[2] * 0.5 - SIZE.0 * 0.5).abs() < 1.0);
    assert!(focused(&rt).is_none(), "a change never takes focus");
}

#[test]
fn the_bar_fits_a_narrow_window() {
    for width in [360.0, 520.0, 720.0, 960.0, 1280.0] {
        let mut rt = runtime_at(connected(4), (width, 700.0), |_| {});
        for key in [
            "live-bar",
            "live-bar-pause",
            "live-bar-end",
            "live-bar-undo",
            "live-bar-keep",
        ] {
            let [x, _, w, _] = el(&rt, key).rect;
            assert!(x >= 0.0 && x + w <= width, "{key} at {width}: {x} {w}");
        }
        let bar = el(&rt, "live-bar").rect;
        let end = el(&rt, "live-bar-end").rect;
        assert!(
            end[0] + end[2] <= bar[0] + bar[2] + 0.5,
            "buttons stay in the bar at {width}"
        );
        click(&mut rt, "live-bar-end");
        wait(&mut rt, 0.4);
        let bar = el(&rt, "live-bar").rect;
        let sure = el(&rt, "live-bar-end").rect;
        assert!(sure[2] > end[2]);
        assert!(
            bar[0] >= 0.0 && sure[0] + sure[2] <= bar[0] + bar[2] + 0.5,
            "at {width}"
        );
    }
}

#[test]
fn a_click_on_the_bar_leaves_typing_alone() {
    let mut rt = runtime(connected(2));
    press(&mut rt, Key::Text("i".into()));
    assert_eq!(host(&rt).workspace().mode(), Mode::Insert);
    type_text(&mut rt, "ab");
    click(&mut rt, "live-bar-undo");
    assert_eq!(live_commands(&rt), [LiveCmd::Undo { to: None }]);
    click(&mut rt, "live-chip-1");
    wait(&mut rt, 0.3);
    assert!(find(&rt, "live-card").is_some());
    type_text(&mut rt, "cd");
    assert!(text(&rt).starts_with("abcd"), "{}", text(&rt));
    wait(&mut rt, 0.3);
    assert!(
        find(&rt, "live-card").is_none(),
        "typing puts the card away"
    );
}

#[test]
fn a_change_offers_to_undo_what_came_after_it() {
    let mut rt = runtime(connected(3));
    click(&mut rt, "live-chip-1");
    wait(&mut rt, 0.3);
    click(&mut rt, "live-change-1-undo");
    assert_eq!(live_commands(&rt), [LiveCmd::Undo { to: Some(1) }]);
    click(&mut rt, "live-chip-1");
    wait(&mut rt, 0.3);
    click(&mut rt, "live-change-1-keep");
    let kept = LiveCmd::Keep {
        module: Some("live_timer".into()),
    };
    assert_eq!(live_commands(&rt).last(), Some(&kept));
}

#[test]
fn end_asks_once_more_when_changes_would_be_lost() {
    let mut rt = runtime(connected(2));
    click(&mut rt, "live-bar-end");
    assert!(live_commands(&rt).is_empty());
    wait(&mut rt, 4.5);
    click(&mut rt, "live-bar-end");
    assert!(live_commands(&rt).is_empty(), "the question expired");
    click(&mut rt, "live-bar-end");
    assert_eq!(live_commands(&rt), [LiveCmd::End { session: None }]);
    let mut rt = runtime(connected(0));
    click(&mut rt, "live-bar-end");
    assert_eq!(live_commands(&rt), [LiveCmd::End { session: None }]);
}

#[test]
fn the_way_out_pauses_and_never_resumes() {
    let mut rt = runtime(connected(1));
    way_out(&mut rt);
    way_out(&mut rt);
    assert_eq!(live_commands(&rt), [LiveCmd::Pause]);
    assert_eq!(text(&rt), "one\ntwo\nthree\n");
    wait(&mut rt, 0.3);
    click(&mut rt, "live-bar-resume");
    assert_eq!(live_commands(&rt).last(), Some(&LiveCmd::Resume));
}

#[test]
fn the_way_out_works_from_a_plugin_control_and_from_the_ask_field() {
    let mut rt = runtime_at(connected(1), SIZE, |h| h.set_sidebar(vec![panel()]));
    press(&mut rt, Key::Function(6));
    wait(&mut rt, 0.1);
    assert!(focused(&rt).is_some());
    way_out(&mut rt);
    assert_eq!(live_commands(&rt), [LiveCmd::Pause]);
    let mut rt = runtime(connected(1));
    open_ask(&mut rt);
    wait(&mut rt, 0.2);
    way_out(&mut rt);
    assert_eq!(live_commands(&rt), [LiveCmd::Pause]);
}

#[test]
fn without_live_sessions_the_keys_stay_ordinary() {
    let mut rt = runtime_at(LiveUi::default(), SIZE, |h| h.set_live(None));
    open_ask(&mut rt);
    way_out(&mut rt);
    wait(&mut rt, 0.2);
    assert!(find(&rt, "live-ask").is_none());
    assert!(live_commands(&rt).is_empty());
}

#[test]
fn the_ask_field_takes_only_its_own_typing_and_hands_focus_back() {
    let mut rt = runtime(connected(0));
    press(&mut rt, Key::Text("i".into()));
    type_text(&mut rt, "x");
    let before = el(&rt, "panes").rect;
    // The first letters come before focus has reached the field.
    rt.key(KeyEvent {
        key: Key::Command(' '),
        mods: CTRL_ALT,
    });
    type_text(&mut rt, "bigger timer");
    wait(&mut rt, 0.3);
    assert_eq!(el(&rt, "panes").rect, before);
    press(&mut rt, Key::Enter);
    assert_eq!(live_commands(&rt), [LiveCmd::Ask("bigger timer".into())]);
    // The very next key is the document's again.
    type_text(&mut rt, "yz");
    wait(&mut rt, 0.3);
    assert!(find(&rt, "live-ask").is_none());
    assert!(text(&rt).starts_with("xyz"), "{}", text(&rt));
}

#[test]
fn escape_closes_the_ask_field_and_returns_to_the_control_it_came_from() {
    let mut rt = runtime_at(connected(0), SIZE, |h| h.set_sidebar(vec![panel()]));
    press(&mut rt, Key::Function(6));
    wait(&mut rt, 0.1);
    let from = focused(&rt);
    assert!(from.is_some());
    open_ask(&mut rt);
    wait(&mut rt, 0.2);
    assert_eq!(focused(&rt).as_deref(), Some("live-ask-field"));
    press(&mut rt, Key::Escape);
    wait(&mut rt, 0.2);
    assert_eq!(focused(&rt), from);
    assert!(live_commands(&rt).is_empty());
}

#[test]
fn the_palette_can_open_the_ask_field() {
    let mut rt = runtime(connected(0));
    rt.state
        .host_as_mut::<SimpleHost>()
        .unwrap()
        .request_live_ask();
    wait(&mut rt, 0.3);
    assert_eq!(focused(&rt).as_deref(), Some("live-ask-field"));
}

#[test]
fn a_leading_equals_sign_evaluates_in_place() {
    let mut rt = runtime(connected(0));
    open_ask(&mut rt);
    wait(&mut rt, 0.2);
    type_text(&mut rt, "= 1 + 2");
    press(&mut rt, Key::Enter);
    assert_eq!(live_commands(&rt), [LiveCmd::Eval("1 + 2".into())]);
    change_live(&mut rt, |l| {
        l.eval = Some(LiveEvalView {
            expression: "1 + 2".into(),
            result: Some(Ok("3".into())),
        });
    });
    wait(&mut rt, 0.3);
    assert_eq!(el(&rt, "live-ask-result").text.as_deref(), Some("3"));
    assert_eq!(
        focused(&rt).as_deref(),
        Some("live-ask-field"),
        "ready for the next one"
    );
    type_text(&mut rt, "0");
    wait(&mut rt, 0.1);
    assert_ne!(
        el(&rt, "live-ask-result").text.as_deref(),
        Some("3"),
        "a stale answer never sits under another expression"
    );
}

#[test]
fn the_connection_prompt_waits_for_a_pause_in_typing() {
    let mut rt = runtime(LiveUi::default());
    press(&mut rt, Key::Text("i".into()));
    type_text(&mut rt, "a");
    change_live(&mut rt, |l| *l = asking());
    for _ in 0..6 {
        type_text(&mut rt, "b ");
        press(&mut rt, Key::Enter);
        wait(&mut rt, 0.2);
        assert!(find(&rt, "live-grant-card").is_none());
        assert!(
            find(&rt, "live-bar-review").is_some(),
            "the bar says who waits"
        );
    }
    assert!(text(&rt).starts_with("ab \nb \n"));
    wait(&mut rt, 1.0);
    assert!(find(&rt, "live-grant-card").is_some());
    assert_eq!(focused(&rt).as_deref(), Some("live-grant-deny"));
}

#[test]
fn stray_typing_can_not_answer_the_connection_prompt() {
    let mut rt = runtime(asking());
    wait(&mut rt, 0.2);
    assert!(find(&rt, "live-grant-card").is_some());
    press(&mut rt, Key::Text("i".into()));
    type_text(&mut rt, "some words, \u{20}and more ");
    press(&mut rt, Key::Enter);
    assert!(live_commands(&rt).is_empty());
    assert_eq!(text(&rt), "one\ntwo\nthree\n");
    // Enter on its own, after a quiet moment, answers what has focus: Deny.
    wait(&mut rt, 0.7);
    press(&mut rt, Key::Enter);
    assert_eq!(live_commands(&rt), [LiveCmd::Deny { id: 7 }]);
}

#[test]
fn each_scope_has_its_own_button() {
    for (key, scope) in [
        ("live-grant-interface", LiveScope::Interface),
        ("live-grant-edit", LiveScope::Edit),
    ] {
        let mut rt = runtime(asking());
        change_live(&mut rt, |l| {
            l.grant = Some(LiveGrantPrompt {
                id: 8,
                ..l.grant.clone().unwrap()
            })
        });
        wait(&mut rt, 0.05);
        click(&mut rt, key);
        assert!(live_commands(&rt).is_empty(), "too early to be on purpose");
        wait(&mut rt, 0.7);
        click(&mut rt, key);
        assert_eq!(live_commands(&rt), [LiveCmd::Grant { id: 8, scope }]);
        wait(&mut rt, 0.5);
        assert!(find(&rt, "live-grant-card").is_none());
    }
    // The keyboard gets there too.
    let mut rt = runtime(asking());
    wait(&mut rt, 0.7);
    press(&mut rt, Key::Tab);
    press(&mut rt, Key::Enter);
    assert!(
        live_commands(&rt).is_empty(),
        "Tab and Enter typed in passing"
    );
    wait(&mut rt, 0.7);
    press(&mut rt, Key::Enter);
    let granted = LiveCmd::Grant {
        id: 7,
        scope: LiveScope::Interface,
    };
    assert_eq!(live_commands(&rt), [granted]);
}

#[test]
fn a_held_key_never_answers() {
    // Down since before the prompt could take an answer.
    let mut rt = runtime(asking());
    press(&mut rt, Key::Tab);
    for _ in 0..60 {
        press(&mut rt, Key::Enter);
    }
    assert!(live_commands(&rt).is_empty());
}

#[test]
fn nothing_covers_the_connection_prompt() {
    let mut rt = runtime_at(asking(), SIZE, |h| {
        h.set_sidebar(vec![panel()]);
        h.set_surface_items(vec![SurfaceItem {
            plugin: "live_timer".into(),
            slot: SurfaceItem::STATUS.into(),
            node: UiNode::list_item("a", "Allow", "").with_action(Action::new("go")),
            line: None,
        }]);
    });
    wait(&mut rt, 0.6);
    let name = el(&rt, "live-grant-client").text.unwrap_or_default();
    assert_eq!(name, "Claude Code", "no direction tricks in the name");
    // Inspect mode, the guide, the Ask field, and plugin controls all stay away.
    let shift = Mods {
        ctrl: true,
        shift: true,
        ..NO_MODS
    };
    chord(&mut rt, Key::Command('i'), shift);
    chord(
        &mut rt,
        Key::Function(1),
        Mods {
            shift: true,
            ..NO_MODS
        },
    );
    open_ask(&mut rt);
    press(&mut rt, Key::Function(6));
    wait(&mut rt, 0.2);
    for key in ["inspect-shield", "guide", "live-ask"] {
        assert!(find(&rt, key).is_none(), "{key}");
    }
    assert!(focused(&rt).is_some_and(|k| k.starts_with("live-grant-")));
    click(&mut rt, "live_timer:go");
    assert!(
        !host(&rt)
            .commands()
            .iter()
            .any(|c| matches!(c, UiCommand::PluginAction { .. })),
        "the scrim keeps presses from plugins"
    );
}

#[test]
fn an_approval_comes_before_the_connection_prompt() {
    let mut rt = runtime_at(asking(), SIZE, |h| {
        h.set_capability_prompt(Some(CapabilityPrompt {
            plugin: "acme".into(),
            ..CapabilityPrompt::default()
        }));
    });
    wait(&mut rt, 1.2);
    assert!(find(&rt, "live-grant-card").is_none());
}

#[test]
fn the_way_out_also_turns_the_client_away() {
    let mut rt = runtime(asking());
    wait(&mut rt, 0.2);
    way_out(&mut rt);
    assert_eq!(
        live_commands(&rt),
        [LiveCmd::Deny { id: 7 }, LiveCmd::Pause]
    );
}

#[test]
fn a_pulse_shows_once_and_lets_presses_through() {
    let mut rt = runtime_at(connected(1), SIZE, |h| h.set_sidebar(vec![panel()]));
    change_live(&mut rt, |l| {
        l.pulses = vec![LivePulse {
            id: 5,
            target: LivePulseTarget::Module("live_timer".into()),
            client: "Claude".into(),
        }];
    });
    wait(&mut rt, 0.3);
    let outline = el(&rt, "live-pulse-5-0").rect;
    let panel = el(&rt, "sidebar-live_timer").rect;
    assert!(outline[0] <= panel[0] && outline[1] <= panel[1]);
    assert!(find(&rt, "live-pulse-5-tag").is_some());
    click(&mut rt, "live_timer:go");
    assert!(matches!(
        host(&rt).commands().last(),
        Some(UiCommand::PluginAction { .. })
    ));
    wait(&mut rt, 1.6);
    assert!(find(&rt, "live-pulse-5-0").is_none());
    change_live(&mut rt, |l| l.changes.push(change(2)));
    wait(&mut rt, 0.2);
    assert!(
        find(&rt, "live-pulse-5-0").is_none(),
        "the same id never shows again"
    );
}

#[test]
fn live_parts_are_marked_and_installed_ones_are_not() {
    let item = |plugin: &str| SurfaceItem {
        plugin: plugin.into(),
        slot: SurfaceItem::STATUS.into(),
        node: UiNode::list_item("a", "Text", "").with_action(Action::new("go")),
        line: None,
    };
    let mut installed = panel();
    installed.plugin = "acme".into();
    let rt = runtime_at(connected(1), SIZE, |h| {
        h.set_sidebar(vec![panel(), installed]);
        h.set_surface_items(vec![item("live_timer"), item("acme")]);
    });
    let byline = el(&rt, "live-byline-live_timer").label.unwrap_or_default();
    assert_eq!(byline, "Live change: timer, by Claude");
    assert!(find(&rt, "live-byline-acme").is_none());
    let live = el(&rt, "surface-status-live_timer-a");
    let other = el(&rt, "surface-status-acme-a");
    assert!(live.rect[2] > other.rect[2] + 6.0, "room for the mark");
    assert!(
        live.label
            .unwrap_or_default()
            .contains("Live change “timer”")
    );
}

#[test]
fn a_layout_request_reports_painted_nodes_once() {
    let mut rt = runtime_at(connected(1), SIZE, |h| h.set_sidebar(vec![panel()]));
    change_live(&mut rt, |l| {
        l.layout_request = Some(LiveLayoutRequest {
            id: 1,
            modules: vec!["live_timer".into(), "live_gone".into()],
        });
    });
    wait(&mut rt, 1.0);
    let layouts = host(&rt).live_layouts();
    assert_eq!(layouts.len(), 1);
    let (id, modules) = &layouts[0];
    assert_eq!(*id, 1);
    let of = |name: &str| &modules.iter().find(|m| m.module == name).unwrap().rects;
    assert!(of("live_gone").is_empty());
    let go = of("live_timer").iter().find(|r| r.node == "go").unwrap();
    let [x, y, w, h] = el(&rt, "live_timer:go").rect;
    assert_eq!([go.x, go.y, go.w, go.h], [x, y, w, h]);
    assert!(!go.clipped);
    change_live(&mut rt, |l| {
        l.layout_request = Some(LiveLayoutRequest {
            id: 2,
            modules: Vec::new(),
        });
    });
    wait(&mut rt, 1.0);
    let (_, regions) = &host(&rt).live_layouts()[1];
    assert!(regions[0].rects.iter().any(|r| r.node == "status"));
}

#[test]
fn light_and_reduced_motion_draw_the_same_controls() {
    let mut rt = runtime_at(connected(2), SIZE, |h| {
        h.set_theme(ThemePalette::light(), "Zeile Light");
    });
    rt.set_system_reduced_motion(true);
    change_live(&mut rt, |l| {
        l.pulses = vec![LivePulse {
            id: 1,
            target: LivePulseTarget::Surface("status_line".into()),
            client: "Claude".into(),
        }];
    });
    wait(&mut rt, 0.1);
    assert!(find(&rt, "live-pulse-1-0").is_some());
    assert!(find(&rt, "live-bar").is_some());
}

#[test]
fn the_bar_stays_clear_of_the_agent_composer_and_f6_reaches_it() {
    let mut rt = runtime_at(connected(1), SIZE, |h| {
        h.set_agent_studio(Some(AgentStudioView::default()));
    });
    let bar = el(&rt, "live-bar").rect;
    let composer = el(&rt, "agent-composer-dock").rect;
    assert!(bar[1] + bar[3] <= composer[1], "{bar:?} {composer:?}");
    press(&mut rt, Key::Function(6));
    wait(&mut rt, 0.1);
    assert!(focused(&rt).is_some_and(|k| k.starts_with("live-")));
    press(&mut rt, Key::Function(6));
    wait(&mut rt, 0.1);
    assert!(focused(&rt).is_none());
}

#[test]
fn the_keyboard_opens_and_leaves_a_change() {
    let mut rt = runtime(connected(1));
    press(&mut rt, Key::Function(6));
    wait(&mut rt, 0.1);
    assert_eq!(focused(&rt).as_deref(), Some("live-chip-1"));
    press(&mut rt, Key::Enter);
    wait(&mut rt, 0.4);
    assert!(focused(&rt).is_some_and(|k| k.starts_with("live-change-")));
    press(&mut rt, Key::Escape);
    wait(&mut rt, 0.4);
    assert!(find(&rt, "live-card").is_none());
    press(&mut rt, Key::Escape);
    wait(&mut rt, 0.1);
    assert!(focused(&rt).is_none(), "back in the text");
}
