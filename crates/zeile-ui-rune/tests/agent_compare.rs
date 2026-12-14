//! Headless tests of the Agent Studio's side-by-side thread comparison.

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::Workspace;
use zeile_ui_rune::{
    AgentApprovalView, AgentCompareView, AgentFilePill, AgentRole, AgentStudioCmd, AgentStudioView,
    AgentThreadDetail, AgentThreadState, AgentTurnView, LaunchSpec, SimpleHost, UiCommand, UiState,
};

fn detail(id: &str, provider: &str, state: AgentThreadState, reply: &str) -> AgentThreadDetail {
    AgentThreadDetail {
        id: id.into(),
        title: format!("Refactor via {provider}"),
        project: "zeile".into(),
        branch: format!("zeile/{id}"),
        worktree: true,
        provider: provider.into(),
        compliance: "Official CLI".into(),
        model: "default".into(),
        state,
        turns: vec![
            AgentTurnView {
                role: AgentRole::User,
                text: "Split the parser".into(),
                ..AgentTurnView::default()
            },
            AgentTurnView {
                role: AgentRole::Assistant,
                text: reply.into(),
                streaming: state == AgentThreadState::Working,
                duration: "14s".into(),
                ..AgentTurnView::default()
            },
        ],
        files: vec![AgentFilePill {
            path: format!("src/{id}.rs"),
            added: 10,
            removed: 2,
        }],
        pending_approval: None,
    }
}

fn demo() -> AgentStudioView {
    AgentStudioView::compare_demo(
        detail(
            "base",
            "Claude Code",
            AgentThreadState::Done,
            "Moved the lexer out.",
        ),
        detail(
            "other",
            "Codex CLI",
            AgentThreadState::Failed,
            "Tests fail.",
        ),
    )
}

fn runtime_with(view: AgentStudioView) -> Runtime<UiState> {
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_agent_studio(Some(view));
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime((1280.0, 800.0), Env::new(true, 2.0));
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

fn agent_cmds(rt: &Runtime<UiState>) -> Vec<AgentStudioCmd> {
    rt.state
        .host_as::<SimpleHost>()
        .expect("simple host")
        .commands()
        .iter()
        .filter_map(|c| match c {
            UiCommand::Agent(a) => Some(a.clone()),
            _ => None,
        })
        .collect()
}

fn texts(rt: &Runtime<UiState>) -> String {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn click(rt: &mut Runtime<UiState>, key: &str) {
    assert!(rt.find(key).is_some(), "{key} is laid out");
    rt.click(key);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn both_threads_render_side_by_side_without_the_composer() {
    let rt = runtime_with(demo());
    for key in [
        "agent-compare",
        "agent-compare-header",
        "agent-compare-diffs",
        "agent-compare-baseline",
        "agent-compare-other",
        "agent-compare-baseline-reply",
        "agent-compare-other-reply",
        "agent-compare-files",
        "agent-compare-swap",
        "agent-thread-base-base",
    ] {
        assert!(rt.find(key).is_some(), "{key} is laid out");
    }
    for key in [
        "agent-composer-input",
        "agent-approval",
        "agent-turns-other",
    ] {
        assert!(rt.find(key).is_none(), "{key} stays hidden while comparing");
    }
    let shown = texts(&rt);
    for want in [
        "Moved the lexer out.",
        "Tests fail.",
        "Status: Done vs Failed",
        "Provider: Claude Code · default vs Codex CLI · default",
        "src/base.rs",
        "baseline only",
        "other only",
    ] {
        assert!(shown.contains(want), "{want} in\n{shown}");
    }
    let (bx, by) = rt.find("agent-compare-baseline").unwrap();
    let (ox, oy) = rt.find("agent-compare-other").unwrap();
    assert!(ox > bx, "the compared column sits right of the baseline");
    assert!((oy - by).abs() < 200.0, "side by side, not stacked");
}

#[test]
fn buttons_and_rail_navigate_the_comparison() {
    let mut rt = runtime_with(demo());
    click(&mut rt, "agent-compare-swap");
    click(&mut rt, "agent-compare-next");
    click(&mut rt, "agent-compare-prev");
    click(&mut rt, "agent-compare-other-open");
    click(&mut rt, "agent-compare-close");
    // The baseline row is not a compare target; the other row is.
    click(&mut rt, "agent-thread-base");
    click(&mut rt, "agent-thread-other");
    assert_eq!(
        agent_cmds(&rt),
        [
            AgentStudioCmd::SwapCompare,
            AgentStudioCmd::CompareMove(1),
            AgentStudioCmd::CompareMove(-1),
            AgentStudioCmd::CompareOpen("other".into()),
            AgentStudioCmd::CloseCompare,
            AgentStudioCmd::CompareWith("other".into()),
        ]
    );
}

#[test]
fn keys_drive_the_comparison_and_typing_writes_nothing() {
    let mut rt = runtime_with(demo());
    for key in [
        Key::Text("j".into()),
        Key::Text("x".into()),
        Key::Text("z".into()),
        Key::Enter,
        Key::Escape,
    ] {
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(
        agent_cmds(&rt),
        [
            AgentStudioCmd::CompareMove(1),
            AgentStudioCmd::SwapCompare,
            AgentStudioCmd::CompareOpen("other".into()),
            AgentStudioCmd::CloseCompare,
        ]
    );
}

#[test]
fn picking_deleted_and_streaming_states_render() {
    let base = detail("base", "Claude Code", AgentThreadState::Done, "Done.");
    let mut picking = demo();
    picking.compare = Some(AgentCompareView::new("base", Some(&base), "", None));
    let rt = runtime_with(picking);
    assert!(rt.find("agent-compare-other-empty").is_some());
    assert!(
        rt.find("agent-compare-swap").is_none(),
        "nothing to swap yet"
    );
    assert!(rt.find("agent-compare-diffs").is_none());
    assert!(texts(&rt).contains("Pick a thread to compare"));

    let mut deleted = demo();
    deleted.compare = Some(AgentCompareView::new("gone", None, "base", Some(&base)));
    let rt = runtime_with(deleted);
    assert!(rt.find("agent-compare-baseline-empty").is_some());
    assert!(texts(&rt).contains("This thread was deleted"));

    let mut live = detail("other", "Codex CLI", AgentThreadState::Approval, "");
    live.pending_approval = Some(AgentApprovalView {
        id: "ap".into(),
        summary: "Run tests".into(),
        command_or_path: "cargo test".into(),
    });
    let rt = runtime_with(AgentStudioView::compare_demo(base, live));
    assert!(rt.find("agent-compare-other-streaming").is_some());
    assert!(
        rt.find("agent-approve").is_none(),
        "approvals stay in the conversation"
    );
    let shown = texts(&rt);
    assert!(shown.contains("Waiting on an approval"), "{shown}");
    assert!(
        shown.contains("Still running: these results may change"),
        "{shown}"
    );
}
