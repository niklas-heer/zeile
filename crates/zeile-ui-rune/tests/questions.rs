//! Headless tests for Zeile's own questions: whatever a style or a small window does, the
//! person reads what they answer.

use std::collections::BTreeMap;
use std::sync::Arc;

use rune::{ElementInfo, Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::Workspace;
use zeile_protocol::{StyleRule, StyleSheet, UiToast};
use zeile_ui_rune::{
    AgentApprovalView, AgentStudioCmd, AgentStudioView, AgentThreadDetail, AgentThreadState,
    LaunchSpec, SimpleHost, StyleLayer, StyleOwner, UiCommand, UiState,
};

const WINDOW: (f32, f32) = (1280.0, 800.0);

fn settle(rt: &mut Runtime<UiState>) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

fn open(mut host: SimpleHost, rules: Vec<StyleRule>, size: (f32, f32)) -> Runtime<UiState> {
    let sheet = StyleSheet {
        tokens: BTreeMap::new(),
        rules,
    };
    sheet.validate().expect("the test's own sheet is valid");
    host.set_style(vec![StyleLayer {
        owner: StyleOwner::Config,
        sheet: Arc::new(sheet),
    }]);
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(size, Env::new(true, 2.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn rule(part: &str, set: impl FnOnce(&mut StyleRule)) -> StyleRule {
    let mut rule = StyleRule {
        part: part.to_owned(),
        ..StyleRule::default()
    };
    set(&mut rule);
    rule
}

fn el(rt: &Runtime<UiState>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("{key} is laid out"))
}

fn commands(rt: &Runtime<UiState>) -> &[UiCommand] {
    let host = rt.state.host_as::<SimpleHost>().expect("simple host");
    host.commands()
}

const COMMAND: &str = "rm -rf build && ./deploy.sh production";

fn studio() -> AgentStudioView {
    AgentStudioView {
        thread: Some(AgentThreadDetail {
            id: "one".into(),
            title: "Ship it".into(),
            state: AgentThreadState::Approval,
            pending_approval: Some(AgentApprovalView {
                id: "ask-1".into(),
                summary: "Run a command outside of the sandbox, with your own rights".into(),
                command_or_path: COMMAND.into(),
            }),
            ..AgentThreadDetail::default()
        }),
        ..AgentStudioView::default()
    }
}

fn agent(view: AgentStudioView, rules: Vec<StyleRule>, size: (f32, f32)) -> Runtime<UiState> {
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_agent_studio(Some(view));
    open(host, rules, size)
}

fn alt_a(rt: &mut Runtime<UiState>) {
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    rt.key(KeyEvent {
        key: Key::Text("a".into()),
        mods: alt,
    });
    settle(rt);
}

fn approved(rt: &Runtime<UiState>) -> bool {
    commands(rt).contains(&UiCommand::Agent(AgentStudioCmd::Approve))
}

/// The question lies in the window, wide enough to read, and nothing is drawn over it.
fn assert_readable(rt: &Runtime<UiState>, size: (f32, f32), what: &str) {
    let summary = el(rt, "agent-approval-summary").rect;
    let command = el(rt, "agent-approval-command").rect;
    for (name, [x, y, w, h]) in [
        ("summary", summary),
        ("command", command),
        ("deny", el(rt, "agent-deny").rect),
        ("approve", el(rt, "agent-approve").rect),
    ] {
        assert!(
            x >= 0.0 && y >= 0.0 && x + w <= size.0 && y + h <= size.1,
            "{what}: {name} at {:?}",
            [x, y, w, h]
        );
        let top = rt.elements_at(x + 2.0, y + h / 2.0);
        let top = top.first().map(|e| format!("{e:?}")).unwrap_or_default();
        assert!(
            top.contains("agent-approval"),
            "{what}: {name} is under {top}"
        );
    }
    for [_, _, w, h] in [summary, command] {
        assert!(w >= 120.0 && h >= 12.0, "{what}: {w}x{h} is no room");
    }
}

#[test]
fn nothing_pushes_the_question_of_an_agent_away() {
    let tall = |part: &str| vec![rule(part, |r| r.height = 400)];
    for (what, rules, size) in [
        ("tall buttons", tall("button"), WINDOW),
        ("a tall field", tall("input"), (900.0, 500.0)),
        (
            "wide buttons",
            vec![rule("button", |r| r.pad_x = 64)],
            (700.0, 500.0),
        ),
        ("a narrow window", vec![], (240.0, 570.0)),
        ("a low window", vec![], (900.0, 180.0)),
        ("a tiny window", tall("button"), (240.0, 200.0)),
        ("a normal window", vec![], WINDOW),
    ] {
        let mut rt = agent(studio(), rules, size);
        assert_readable(&rt, size, what);
        alt_a(&mut rt);
        assert!(approved(&rt), "{what}: the shortcut answers");
    }
}

/// Notices come up at any time, and a plugin may draw them.
#[test]
fn a_question_under_something_else_is_not_answered() {
    let size = (700.0, 500.0);
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_agent_studio(Some(studio()));
    host.set_toasts(vec![
        UiToast {
            severity: "info".into(),
            title: "Saved".into(),
            detail: "All of it".into(),
            action_cmd: String::new(),
        };
        5
    ]);
    let mut rt = open(host, vec![], size);
    let [x, y, w, _] = el(&rt, "agent-approval-summary").rect;
    let top = rt.elements_at(x + w - 20.0, y + 8.0);
    assert!(format!("{:?}", top[0]).contains("toast"), "{:?}", top[0]);
    alt_a(&mut rt);
    assert!(!approved(&rt), "a notice lies over the question");
    assert_readable(&rt, size, "after the key");
    alt_a(&mut rt);
    assert!(approved(&rt));
}
