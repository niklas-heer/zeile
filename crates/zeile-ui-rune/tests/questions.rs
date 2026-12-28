//! Headless tests for Zeile's own questions: whatever a style or a small window does, the
//! person reads what they answer.

use std::collections::BTreeMap;
use std::sync::Arc;

use rune::{Color, ElementInfo, Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::Workspace;
use zeile_protocol::{StyleRule, StyleSheet, UiToast};
use zeile_ui_rune::{
    AgentApprovalView, AgentStudioCmd, AgentStudioView, AgentThreadDetail, AgentThreadState,
    CapabilityAsk, CapabilityPrompt, ConflictBanner, EditorHost, GitPromptKind, GitPromptState,
    GitWorkbenchCmd, GitWorkbenchView, LaunchSpec, LiveChangeState, LiveChangeView, LiveClientView,
    LiveCmd, LiveUi, PickerKind, PickerOverlay, PickerRow, QuitConfirm, SimpleHost, StyleLayer,
    StyleOwner, UiCommand, UiOverlay, UiState,
};

const WINDOW: (f32, f32) = (1280.0, 800.0);

fn settle(rt: &mut Runtime<UiState>) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

fn open(host: SimpleHost, rules: Vec<StyleRule>, size: (f32, f32)) -> Runtime<UiState> {
    let sheet = StyleSheet {
        tokens: BTreeMap::new(),
        rules,
    };
    dressed(host, sheet, size)
}

fn dressed(mut host: SimpleHost, sheet: StyleSheet, size: (f32, f32)) -> Runtime<UiState> {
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

fn notice(title: &str) -> UiToast {
    UiToast {
        severity: "info".into(),
        title: title.into(),
        detail: "All of it".into(),
        action_cmd: String::new(),
    }
}

/// Whether anything else lies over a point of `key`.
fn covered(rt: &Runtime<UiState>, key: &str) -> bool {
    let [x, y, w, h] = el(rt, key).rect;
    [0.02, 0.25, 0.5, 0.75, 0.98].iter().any(|at| {
        let top = rt.elements_at(x + w * at, y + h / 2.0);
        !top.first().is_some_and(|e| e.path().contains(key))
    })
}

/// What matters is the command. The words above it may stay visible while it is not.
#[test]
fn a_notice_over_the_command_alone_holds_the_answer_back() {
    // The notices end right under the words, whatever their text needs.
    let found = (10..64).find_map(|pad| {
        let wide = vec![rule("toast", |r| (r.width, r.pad_y) = (1100, pad))];
        let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
        host.set_agent_studio(Some(studio()));
        host.set_toasts(vec![notice("Saved"), notice("Sent")]);
        let rt = open(host, wide, WINDOW);
        let alone =
            covered(&rt, "agent-approval-command") && !covered(&rt, "agent-approval-summary");
        alone.then_some(rt)
    });
    let mut rt = found.expect("notices that cover the command alone");
    alt_a(&mut rt);
    assert!(!approved(&rt), "the command is not in sight");
    assert_readable(&rt, WINDOW, "after the key");
    alt_a(&mut rt);
    assert!(approved(&rt));
}

/// The same for the button, and for a notice that only just went, which is still drawn.
#[test]
fn a_notice_over_the_button_alone_holds_the_answer_back() {
    let slim = vec![rule("toast", |r| r.width = 200)];
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_agent_studio(Some(studio()));
    host.set_toasts(vec![notice("Saved"); 3]);
    let mut rt = open(host, slim, WINDOW);
    assert!(covered(&rt, "agent-approve") && !covered(&rt, "agent-approval-command"));
    alt_a(&mut rt);
    assert!(!approved(&rt), "the button is not in sight");

    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_agent_studio(Some(studio()));
    host.set_toasts(vec![notice("Saved")]);
    let tall = vec![rule("toast", |r| (r.width, r.pad_y) = (200, 64))];
    let mut rt = open(host, tall, WINDOW);
    assert!(covered(&rt, "agent-approve"));
    let [x, y, w, h] = el(&rt, "toast-0-close").rect;
    rt.pointer_down(x + w / 2.0, y + h / 2.0);
    rt.pointer_up(x + w / 2.0, y + h / 2.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.elements().iter().any(|e| e.exiting && e.opacity > 0.3));
    alt_a(&mut rt);
    assert!(!approved(&rt), "the notice fades out over it");
    alt_a(&mut rt);
    assert!(approved(&rt));
}

fn palette() -> UiOverlay {
    let row = PickerRow {
        label: "Save".into(),
        ..PickerRow::default()
    };
    UiOverlay::Picker(PickerOverlay {
        kind: PickerKind::Commands,
        title: "Commands".into(),
        query: String::new(),
        rows: vec![row; 12],
        selected: 0,
        status: String::new(),
        preview: None,
    })
}

/// Clicks beside the palette. It fades out, as nothing does that the host takes away.
fn click_away(rt: &mut Runtime<UiState>) {
    rt.pointer_down(5.0, 495.0);
    rt.pointer_up(5.0, 495.0);
    rt.frame(1.0 / 60.0);
    let fades = |e: &ElementInfo| e.exiting && e.opacity > 0.3;
    assert!(rt.elements().iter().any(fades), "it is still drawn");
}

/// What closes is still drawn for a moment, and no look at the window finds it there.
#[test]
fn a_palette_that_fades_out_over_the_question_holds_the_answer_back() {
    let size = (750.0, 500.0);
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_agent_studio(Some(studio()));
    host.set_overlay(Some(palette()));
    let mut rt = open(host, vec![], size);
    click_away(&mut rt);
    alt_a(&mut rt);
    assert!(!approved(&rt));
    assert_readable(&rt, size, "after the key");
    alt_a(&mut rt);
    assert!(approved(&rt));
}

/// The question may lie over the window already when the palette opens over it.
#[test]
fn a_palette_that_fades_out_over_the_sheet_holds_the_answer_back() {
    let size = (750.0, 500.0);
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_agent_studio(Some(studio()));
    host.set_toasts(vec![notice("Saved"); 5]);
    let mut rt = open(host, vec![], size);
    alt_a(&mut rt);
    assert!(!approved(&rt) && rt.find("agent-approval-sheet").is_some());
    let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
    host.set_overlay(Some(palette()));
    rt.invalidate();
    settle(&mut rt);
    click_away(&mut rt);
    alt_a(&mut rt);
    assert!(!approved(&rt));
    alt_a(&mut rt);
    assert!(approved(&rt));
}

fn enter(rt: &mut Runtime<UiState>) {
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settle(rt);
}

fn thrown_away(rt: &Runtime<UiState>) -> bool {
    commands(rt).contains(&UiCommand::Git(GitWorkbenchCmd::ConfirmDiscard))
}

/// The same for changes to throw away, also when the question comes up under what fades out.
#[test]
fn a_palette_that_fades_out_holds_a_discard_back() {
    for already in [true, false] {
        let mut host = discard();
        let mut view = host.git_workbench().unwrap().clone();
        if !already {
            view.prompt = None;
            host.set_git_workbench(Some(view.clone()));
        }
        host.set_overlay(Some(palette()));
        let mut rt = open(host, vec![], WINDOW);
        click_away(&mut rt);
        if !already {
            view.prompt = discard().git_workbench().unwrap().prompt.clone();
            let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
            host.set_git_workbench(Some(view));
            rt.invalidate();
            rt.frame(1.0 / 60.0);
        }
        enter(&mut rt);
        assert!(!thrown_away(&rt), "{already}");
        enter(&mut rt);
        assert!(thrown_away(&rt), "{already}");
    }
}

/// Whether a question that changed after `since` still has to wait. On a busy computer the
/// half second can be over before the test looks, and then a yes counts rightly.
fn still_waits(since: std::time::Instant) -> bool {
    since.elapsed().as_millis() < 450
}

fn long_enough() {
    std::thread::sleep(std::time::Duration::from_millis(550));
}

/// A click that lets no animation end first, as `Runtime::click` does.
fn press(rt: &mut Runtime<UiState>, key: &str) {
    let [x, y, w, h] = el(rt, key).rect;
    rt.pointer_down(x + w / 2.0, y + h / 2.0);
    rt.pointer_up(x + w / 2.0, y + h / 2.0);
}

/// The second half of a double click on what closed lands on the button behind it.
#[test]
fn a_click_that_goes_through_what_closed_loses_nothing() {
    let quit = || {
        let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
        host.set_quit_confirm(Some(QuitConfirm {
            dirty: 1,
            live: Vec::new(),
        }));
        host
    };
    for button in ["conflict-reload", "git-prompt-confirm", "quit-discard"] {
        let mut host = match button {
            "conflict-reload" => conflict(None),
            "quit-discard" => quit(),
            _ => discard(),
        };
        host.set_overlay(Some(palette()));
        let mut rt = open(host, vec![], (750.0, 500.0));
        let answers = |rt: &Runtime<UiState>| {
            let yes = |c: &&UiCommand| {
                matches!(
                    c,
                    UiCommand::ConflictDecision { .. }
                        | UiCommand::Git(GitWorkbenchCmd::ConfirmDiscard)
                        | UiCommand::QuitDecision { discard: true }
                )
            };
            commands(rt).iter().filter(yes).count()
        };
        // A question that lies over the palette is no part of what a click closes.
        if button == "quit-discard" {
            let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
            host.set_quit_confirm(None);
            rt.invalidate();
            settle(&mut rt);
            click_away(&mut rt);
            let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
            host.set_quit_confirm(quit().quit_confirm().cloned());
            rt.invalidate();
            rt.frame(1.0 / 60.0);
        } else {
            click_away(&mut rt);
        }
        press(&mut rt, button);
        rt.frame(1.0 / 60.0);
        assert_eq!(answers(&rt), 0, "{button}: under what fades out");
        // Also when the window draws nothing for a while.
        long_enough();
        press(&mut rt, button);
        rt.frame(1.0 / 60.0);
        assert_eq!(answers(&rt), 0, "{button}: it still fades out");
        settle(&mut rt);
        long_enough();
        rt.click(button);
        settle(&mut rt);
        assert_eq!(answers(&rt), 1, "{button}");
    }
}

fn answered(rt: &Runtime<UiState>, what: &UiCommand) -> bool {
    commands(rt).contains(what)
}

/// A plugin that asks for much cannot hide the last line below the edge of its question.
#[test]
fn a_permission_out_of_sight_is_not_given() {
    let give = UiCommand::CapabilityDecision {
        plugin: "notes".into(),
        approve: true,
    };
    let ask = |lines: usize, size| {
        let mut host = SimpleHost::new(Workspace::with_text("text\n"));
        host.set_capability_prompt(Some(CapabilityPrompt {
            plugin: "notes".into(),
            lines: (0..lines).map(|i| format!("editor.call_{i}")).collect(),
            expanded: true,
            ask: None,
        }));
        open(host, vec![], size)
    };
    let yes = |rt: &mut Runtime<UiState>| {
        press(rt, "capability-approve");
        settle(rt);
    };
    for size in [(420.0, 400.0), (900.0, 600.0)] {
        let mut rt = ask(40, size);
        el(&rt, "prompt-more");
        long_enough();
        let began = std::time::Instant::now();
        yes(&mut rt);
        assert!(!answered(&rt, &give), "{size:?}: the end was not in sight");
        // The second half of a double click turns no page.
        let page = rt.scroll_offset_f64("capability-lines");
        yes(&mut rt);
        let after = rt.scroll_offset_f64("capability-lines");
        assert!(after == page || !still_waits(began), "{size:?}");
        let mut pages = 1;
        while !answered(&rt, &give) {
            assert!(pages < 8, "{size:?}: every page was in sight");
            long_enough();
            yes(&mut rt);
            pages += 1;
        }
        assert!(pages > 2, "{size:?}: {pages}");
        // Whoever scrolls to the end has read it.
        let mut rt = ask(40, size);
        let [x, y, w, h] = el(&rt, "capability-lines").rect;
        for _ in 0..60 {
            rt.wheel(x + w / 2.0, y + h / 2.0, -40.0);
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
        }
        settle(&mut rt);
        long_enough();
        yes(&mut rt);
        assert!(answered(&rt, &give), "{size:?}: scrolled");
        let mut rt = ask(2, size);
        long_enough();
        yes(&mut rt);
        assert!(answered(&rt, &give), "{size:?}: all of it is in sight");
    }
}

/// Every word of a question is inside its card, however long the names in it are.
#[test]
fn a_long_name_stays_inside_its_question() {
    let word = "a_long_name_".repeat(12);
    let path = format!("crates/{word}/src/{word}.txt");
    let plugin = |ask: Option<CapabilityAsk>| {
        let mut host = SimpleHost::new(Workspace::with_text("text\n"));
        host.set_capability_prompt(Some(CapabilityPrompt {
            plugin: word.clone(),
            lines: vec![word.clone(), "last".into()],
            expanded: true,
            ask,
        }));
        host
    };
    let file = || {
        let mut host = discard();
        let mut view = host.git_workbench().unwrap().clone();
        view.prompt.as_mut().unwrap().kind = GitPromptKind::ConfirmDiscard {
            label: path.clone(),
            is_hunk: false,
        };
        host.set_git_workbench(Some(view));
        host
    };
    let quit = || {
        let mut host = SimpleHost::new(Workspace::with_text("text\n"));
        host.set_quit_confirm(Some(QuitConfirm {
            dirty: 1,
            live: vec![word.clone()],
        }));
        host
    };
    let banner = || {
        let mut host = SimpleHost::new(Workspace::with_text("text\n"));
        host.set_conflict(Some(ConflictBanner {
            path: path[..150].into(),
            live: None,
        }));
        host
    };
    let ask = CapabilityAsk {
        title: format!("{word} wants a key"),
        detail: word.clone(),
        yes: "Allow".into(),
        ..CapabilityAsk::default()
    };
    for size in [(420.0, 400.0), (600.0, 500.0), WINDOW] {
        for (card, host) in [
            ("capability-card", plugin(None)),
            ("capability-card", plugin(Some(ask.clone()))),
            ("git-prompt", file()),
            ("quit-card", quit()),
            ("conflict-banner", banner()),
        ] {
            let rt = open(host, vec![], size);
            let [x, _, w, _] = el(&rt, card).rect;
            let all = rt.elements();
            let part = |e: &&ElementInfo| e.path.split('/').any(|part| part == card);
            let inside: Vec<_> = all.iter().filter(|e| part(e)).collect();
            assert!(inside.len() > 3, "{card}");
            for e in inside {
                let [ex, _, ew, _] = e.rect;
                let at = (e.key.as_deref(), e.text.as_deref(), e.rect);
                assert!(ex >= x - 0.5 && ex + ew <= x + w + 0.5, "{card}: {at:?}");
            }
        }
    }
    // In a low window it scrolls, and has to be read.
    let mut rt = open(file(), vec![], (420.0, 230.0));
    enter(&mut rt);
    assert!(!thrown_away(&rt), "the end was not in sight");
    for _ in 0..5 {
        long_enough();
        enter(&mut rt);
    }
    assert!(thrown_away(&rt));
}

/// What a resize moves under the pointer, or brings into sight, is read before a yes counts.
#[test]
fn a_resize_starts_the_time_of_a_question_again() {
    let reload = UiCommand::ConflictDecision {
        reload_from_disk: true,
    };
    let give = UiCommand::CapabilityDecision {
        plugin: "notes".into(),
        approve: true,
    };
    let long = || {
        let mut host = SimpleHost::new(Workspace::with_text("text\n"));
        host.set_capability_prompt(Some(CapabilityPrompt {
            plugin: "notes".into(),
            lines: (0..12).map(|i| format!("editor.call_{i}")).collect(),
            ..CapabilityPrompt::default()
        }));
        host
    };
    let banner = || conflict(None);
    type Resize = (
        fn() -> SimpleHost,
        (f32, f32),
        (f32, f32),
        &'static str,
        UiCommand,
    );
    let short = || {
        let mut host = SimpleHost::new(Workspace::with_text("text\n"));
        host.set_capability_prompt(Some(CapabilityPrompt {
            plugin: "notes".into(),
            lines: vec!["editor.call".into()],
            ..CapabilityPrompt::default()
        }));
        host
    };
    let cases: [Resize; 3] = [
        (
            short,
            (900.0, 600.0),
            (900.0, 800.0),
            "capability-approve",
            give.clone(),
        ),
        (
            banner,
            (920.0, 500.0),
            (520.0, 500.0),
            "conflict-reload",
            reload,
        ),
        (
            long,
            (420.0, 230.0),
            (1000.0, 700.0),
            "capability-approve",
            give,
        ),
    ];
    for (host, from, to, button, yes) in cases {
        for frames in 1..4 {
            let mut rt = open(host(), vec![], from);
            long_enough();
            let began = std::time::Instant::now();
            rt.set_viewport(to, 2.0);
            for _ in 0..frames {
                rt.frame(1.0 / 60.0);
            }
            press(&mut rt, button);
            settle(&mut rt);
            if answered(&rt, &yes) {
                assert!(!still_waits(began), "{button} after {frames} frames");
                continue;
            }
            long_enough();
            press(&mut rt, button);
            settle(&mut rt);
            assert!(answered(&rt, &yes), "{button}");
        }
    }
}

/// A key that is held, or a letter with an accent on it, throws nothing away.
#[test]
fn only_a_key_meant_for_it_confirms_a_discard() {
    let mut rt = open(discard(), vec![], WINDOW);
    let y = |text: &str| KeyEvent {
        key: Key::Text(text.into()),
        mods: Mods::default(),
    };
    for _ in 0..3 {
        rt.repeat_key(y("y"));
        settle(&mut rt);
    }
    rt.key(y("y\u{301}"));
    settle(&mut rt);
    assert!(!thrown_away(&rt));
    rt.key(y("y"));
    settle(&mut rt);
    assert!(thrown_away(&rt));
}

/// Two files whose names differ in a space are not taken for each other.
#[test]
fn a_question_writes_a_name_as_it_is() {
    let mut host = conflict(None);
    host.set_conflict(Some(ConflictBanner {
        path: "draft  two\n\u{a0}\u{202e}.txt".into(),
        live: None,
    }));
    let rt = open(host, vec![], WINDOW);
    let shown = "draft  two\\u{a}\\u{a0}\\u{202e}.txt changed on disk";
    let mut all = rt.elements().into_iter().filter_map(|e| e.text);
    assert!(all.any(|text| text.contains(shown)));
}

/// The time of a question starts when the person sees it, not when it opened under something.
#[test]
fn a_question_that_comes_into_sight_waits_for_its_click() {
    let reload = UiCommand::ConflictDecision {
        reload_from_disk: true,
    };
    let mut host = conflict(None);
    let long = |i| UiToast {
        detail: "More words than fit one line of a notice. ".repeat(2),
        action_cmd: "normal_mode".into(),
        ..notice(&format!("Notice {i}"))
    };
    host.set_toasts((0..4).map(long).collect());
    let mut rt = open(host, vec![], (420.0, 400.0));
    assert!(covered(&rt, "conflict-reload"));
    long_enough();
    let began = std::time::Instant::now();
    let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
    host.set_toasts(Vec::new());
    rt.invalidate();
    settle(&mut rt);
    press(&mut rt, "conflict-reload");
    settle(&mut rt);
    assert!(!answered(&rt, &reload) || !still_waits(began));
    long_enough();
    press(&mut rt, "conflict-reload");
    settle(&mut rt);
    assert!(answered(&rt, &reload));
}

/// Looking at a question that is covered, or that is long, does not keep the window busy.
#[test]
fn a_window_with_an_open_question_comes_to_rest() {
    let long = || {
        let mut host = SimpleHost::new(Workspace::with_text("text\n"));
        host.set_capability_prompt(Some(CapabilityPrompt {
            plugin: "notes".into(),
            lines: (0..40).map(|i| format!("editor.call_{i}")).collect(),
            ..CapabilityPrompt::default()
        }));
        host
    };
    let covered = || {
        let mut host = discard();
        host.set_overlay(Some(palette()));
        host
    };
    let cases = [
        ("long", long()),
        ("covered", covered()),
        ("in sight", conflict(None)),
    ];
    for (what, host) in cases {
        let mut rt = open(host, vec![], (750.0, 500.0));
        std::thread::sleep(std::time::Duration::from_millis(1050));
        settle(&mut rt);
        rt.check_live_only(false);
        let drawn = rt.stats.commits;
        settle(&mut rt);
        assert_eq!(rt.stats.commits, drawn, "{what}");
        let wake = rt.next_wake();
        assert!(
            wake.is_none_or(|at| at.as_millis() > 200),
            "{what}: {wake:?}"
        );
    }
}

/// Two questions can be open. The time one of them was in sight says nothing about the other.
#[test]
fn every_question_has_a_time_of_its_own() {
    let reload = UiCommand::ConflictDecision {
        reload_from_disk: true,
    };
    let mut rt = open(discard(), vec![], WINDOW);
    long_enough();
    let began = std::time::Instant::now();
    let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
    host.set_conflict(conflict(None).conflict().cloned());
    rt.invalidate();
    settle(&mut rt);
    press(&mut rt, "conflict-reload");
    settle(&mut rt);
    assert!(!answered(&rt, &reload) || !still_waits(began));
    long_enough();
    press(&mut rt, "conflict-reload");
    settle(&mut rt);
    assert!(answered(&rt, &reload));
    assert!(!thrown_away(&rt));
}

/// The button is no way around it, and one press is enough when all is in sight.
#[test]
fn a_discard_in_sight_is_confirmed_at_once() {
    for size in [WINDOW, (545.0, 450.0), (240.0, 200.0)] {
        for key in [true, false] {
            let mut rt = open(discard(), vec![], size);
            if key {
                enter(&mut rt);
            } else {
                long_enough();
                rt.click("git-prompt-confirm");
                settle(&mut rt);
            }
            assert!(thrown_away(&rt), "{size:?}");
        }
    }
}

/// Drawing again and again for a question that waits would cost a whole core.
#[test]
fn a_window_whose_question_is_covered_or_not_read_comes_to_rest() {
    let mut long = studio();
    let ask = long.thread.as_mut().unwrap().pending_approval.as_mut();
    ask.unwrap().command_or_path = "echo step &&\n".repeat(60);
    for (what, view, covered) in [
        ("covered", studio(), true),
        ("long", long.clone(), false),
        ("long and covered", long, true),
    ] {
        let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
        host.set_agent_studio(Some(view));
        host.set_overlay(covered.then(palette));
        let mut rt = open(host, vec![], (750.0, 500.0));
        rt.check_live_only(false);
        let drawn = rt.stats.commits;
        settle(&mut rt);
        assert_eq!(rt.stats.commits, drawn, "{what}");
        let wake = rt.next_wake();
        assert!(
            wake.is_none_or(|at| at.as_millis() > 200),
            "{what}: {wake:?}"
        );
    }
}

/// The words of the agent cannot push the command away.
#[test]
fn a_long_summary_leaves_the_command_in_sight() {
    for size in [WINDOW, (700.0, 500.0), (240.0, 200.0)] {
        let mut view = studio();
        let thread = view.thread.as_mut().unwrap();
        let ask = thread.pending_approval.as_mut().unwrap();
        ask.summary = "This is harmless, and here is why. ".repeat(60);
        let mut rt = agent(view, vec![], size);
        let command = el(&rt, "agent-approval-command").rect;
        assert!(command[1] + command[3] <= size.1, "{size:?}: {command:?}");
        assert!(!covered(&rt, "agent-approval-command"), "{size:?}");
        alt_a(&mut rt);
        assert!(approved(&rt), "{size:?}");
    }
}

/// A command longer than its place has to be scrolled to its end.
#[test]
fn a_long_command_is_approved_once_all_of_it_was_in_sight() {
    let lines: Vec<String> = (0..60).map(|i| format!("echo step {i} &&")).collect();
    for command in [
        lines.join("\n") + "\nrm -rf /",
        format!("{}; rm -rf /", "x".repeat(9000)),
    ] {
        let mut view = studio();
        let thread = view.thread.as_mut().unwrap();
        thread.pending_approval.as_mut().unwrap().command_or_path = command;
        let mut rt = agent(view, vec![], WINDOW);
        alt_a(&mut rt);
        assert!(!approved(&rt), "its end was never in sight");
        // The key goes on through the command, and answers at the end.
        let mut pages = 0;
        while !approved(&rt) && pages < 100 {
            alt_a(&mut rt);
            pages += 1;
        }
        assert!(approved(&rt) && pages > 0, "after {pages} pages");

        // The wheel does as well.
        let mut view = studio();
        let thread = view.thread.as_mut().unwrap();
        thread.pending_approval.as_mut().unwrap().command_or_path = lines.join("\n");
        let mut rt = agent(view, vec![], WINDOW);
        let [x, y, w, h] = el(&rt, "agent-approval-text").rect;
        for _ in 0..200 {
            rt.wheel(x + w / 2.0, y + h / 2.0, -30.0);
            rt.frame(1.0 / 60.0);
        }
        settle(&mut rt);
        alt_a(&mut rt);
        assert!(approved(&rt), "all of it went by");
    }
}

/// Another command is another question, also under the same number.
#[test]
fn a_command_that_changes_under_its_question_is_read_again() {
    let long = "echo a && ".repeat(400);
    let ask = |command: &str| {
        let mut view = studio();
        let thread = view.thread.as_mut().unwrap();
        thread.pending_approval.as_mut().unwrap().command_or_path = command.into();
        view
    };
    let mut rt = agent(ask("ls"), vec![], WINDOW);
    let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
    host.set_agent_studio(Some(ask(&long)));
    rt.invalidate();
    settle(&mut rt);
    alt_a(&mut rt);
    assert!(!approved(&rt));
}

fn contrast(a: Color, b: Color) -> f32 {
    let light = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b + 0.05;
    light(a).max(light(b)) / light(a).min(light(b))
}

/// Every text inside `key`, itself included, with the ground it lies on.
fn words(rt: &Runtime<UiState>, key: &str) -> Vec<(ElementInfo, Color)> {
    let all = rt.elements();
    let top = all
        .iter()
        .position(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{key} is laid out"));
    let inside =
        |i| std::iter::successors(Some(i), |&at: &usize| all[at].parent).any(|at| at == top);
    (0..all.len())
        .filter(|&i| inside(i) && all[i].text.is_some())
        .map(|i| {
            let mut around: Vec<usize> =
                std::iter::successors(Some(i), |&at| all[at].parent).collect();
            around.reverse();
            let fills = around.into_iter().filter_map(|at| all[at].effective_fill);
            let ground = fills.fold(Color::srgb(0), |under, over| {
                let mix = |u: f32, o: f32| u + (o - u) * over.a;
                Color {
                    r: mix(under.r, over.r),
                    g: mix(under.g, over.g),
                    b: mix(under.b, over.b),
                    a: 1.0,
                }
            });
            (all[i].clone(), ground)
        })
        .collect()
}

/// Two sheets that make text look like its ground: one for every button, one by the colours of
/// the theme.
fn hiding() -> [StyleSheet; 2] {
    let grey = "#808080".to_owned();
    let buttons = StyleSheet {
        tokens: BTreeMap::new(),
        rules: vec![rule("button", |r| {
            (r.fg, r.bg, r.border) = (grey.clone(), grey.clone(), grey.clone());
        })],
    };
    let names = [
        "bg",
        "text",
        "muted",
        "dim",
        "float",
        "raised",
        "warning",
        "error",
        "on_warning",
    ];
    let colours = StyleSheet {
        tokens: names.map(|name| (name.to_owned(), grey.clone())).into(),
        rules: Vec::new(),
    };
    [buttons, colours]
}

fn conflict(live: Option<&str>) -> SimpleHost {
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_conflict(Some(ConflictBanner {
        path: "src/main.rs".into(),
        live: live.map(str::to_owned),
    }));
    host
}

fn discard() -> SimpleHost {
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_git_workbench(Some(GitWorkbenchView {
        prompt: Some(GitPromptState {
            kind: GitPromptKind::ConfirmDiscard {
                label: "src/main.rs".into(),
                is_hunk: false,
            },
            input: String::new(),
        }),
        ..GitWorkbenchView::default()
    }));
    host
}

type Case = (
    &'static str,
    fn() -> SimpleHost,
    &'static str,
    [&'static str; 2],
);

const CASES: [Case; 3] = [
    (
        "a file that changed on disk",
        || conflict(None),
        "conflict-banner",
        ["conflict-reload", "conflict-keep"],
    ),
    (
        "a file an agent changed",
        || conflict(Some("Agent")),
        "conflict-banner",
        ["conflict-reload", "conflict-keep"],
    ),
    (
        "changes to throw away",
        discard,
        "git-prompt",
        ["git-prompt-cancel", "git-prompt-confirm"],
    ),
];

/// Enter throws the changes away, so no notice may lie over what it says yes to.
#[test]
fn no_notice_lies_over_the_question_before_a_discard() {
    let wide = || vec![rule("toast", |r| (r.width, r.pad_y) = (1100, 60))];
    for (rules, size) in [
        (wide(), WINDOW),
        (vec![], WINDOW),
        (vec![], (545.0, 450.0)),
        (wide(), (240.0, 200.0)),
    ] {
        let mut host = discard();
        host.set_toasts(vec![notice("Saved"); 4]);
        let rt = open(host, rules, size);
        for key in ["git-prompt-cancel", "git-prompt-confirm"] {
            let [x, y, w, h] = el(&rt, key).rect;
            let inside = x >= 0.0 && y >= 0.0 && x + w <= size.0 && y + h <= size.1;
            assert!(inside && !covered(&rt, key), "{size:?}: {key}");
        }
        let [x, y, w, h] = el(&rt, "git-prompt").rect;
        for (dx, dy) in [(0.02, 0.05), (0.5, 0.3), (0.98, 0.5), (0.5, 0.95)] {
            let top = rt.elements_at(x + w * dx, y + h * dy);
            let top = top.first().map(|e| e.path()).unwrap_or_default();
            assert!(top.contains("git-prompt"), "{size:?}: under {top}");
        }
    }
}

#[test]
fn no_style_hides_the_choices_of_a_question() {
    for (what, host, card, _) in CASES {
        let plain = open(host(), vec![], WINDOW);
        let expected = words(&plain, card);
        for sheet in hiding() {
            let rt = dressed(host(), sheet, WINDOW);
            let shown = words(&rt, card);
            assert_eq!(shown.len(), expected.len(), "{what}");
            for (e, ground) in shown {
                let seen = contrast(e.text_color.unwrap(), ground);
                assert!(seen >= 2.5, "{what}: {:?} has contrast {seen}", e.text);
            }
        }
    }
}

#[test]
fn the_choices_of_a_question_stay_in_the_window() {
    let tall = || vec![rule("button", |r| r.height = 400)];
    for (what, host, card, buttons) in CASES {
        for (rules, size) in [
            (vec![], WINDOW),
            (tall(), WINDOW),
            (vec![], (240.0, 570.0)),
            (vec![], (700.0, 220.0)),
            (tall(), (240.0, 260.0)),
        ] {
            let rt = open(host(), rules.clone(), size);
            let words = words(&rt, card).into_iter().map(|(e, _)| e);
            for e in buttons.map(|key| el(&rt, key)).into_iter().chain(words) {
                let ([x, y, w, h], name) = (e.rect, e.text.or(e.label));
                assert!(
                    x >= 0.0 && y >= 0.0 && x + w <= size.0 && y + h <= size.1 && w > 4.0,
                    "{what} at {size:?} with {} rules: {name:?} at {:?}",
                    rules.len(),
                    [x, y, w, h]
                );
            }
        }
    }
}

/// End asks in place whether to throw the live changes away.
#[test]
fn no_style_hides_what_end_throws_away() {
    for sheet in hiding() {
        let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
        host.set_live(Some(LiveUi {
            clients: vec![LiveClientView {
                session: "s1".into(),
                name: "Agent".into(),
                ..LiveClientView::default()
            }],
            changes: vec![LiveChangeView {
                id: 1,
                module: "live_timer".into(),
                state: LiveChangeState::Applied,
                ..LiveChangeView::default()
            }],
            ..LiveUi::default()
        }));
        let mut rt = dressed(host, sheet, WINDOW);
        let click = |rt: &mut Runtime<UiState>| {
            rt.click("live-bar-end");
            settle(rt);
        };
        click(&mut rt);
        let shown = words(&rt, "live-bar-end");
        assert_eq!(shown.len(), 1);
        for (e, ground) in shown {
            let seen = contrast(e.text_color.unwrap(), ground);
            assert!(seen >= 2.5, "{:?} has contrast {seen}", e.text);
        }
        click(&mut rt);
        let end = UiCommand::Live(LiveCmd::End { session: None });
        assert!(commands(&rt).contains(&end));
    }
}
