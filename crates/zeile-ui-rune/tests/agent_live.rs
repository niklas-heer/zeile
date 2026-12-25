//! Headless tests of the Live switch in the Agent Studio's composer.

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::Workspace;
use zeile_protocol::live::LiveScope;
use zeile_ui_rune::{
    AgentComposer, AgentLive, AgentProviderView, AgentStudioCmd, AgentStudioView,
    AgentThreadDetail, LaunchSpec, SimpleHost, UiCommand, UiState,
};

fn view(live: AgentLive) -> AgentStudioView {
    AgentStudioView {
        providers: vec![AgentProviderView {
            id: "claude".into(),
            name: "Claude Code".into(),
            short: "Claude".into(),
            compliance: "Official CLI".into(),
            available: true,
            ..AgentProviderView::default()
        }],
        composer: AgentComposer {
            provider_id: "claude".into(),
            ..AgentComposer::default()
        },
        thread: Some(AgentThreadDetail {
            id: "th".into(),
            title: "Status bar".into(),
            ..AgentThreadDetail::default()
        }),
        live,
        ..AgentStudioView::default()
    }
}

fn runtime(live: AgentLive, size: (f32, f32)) -> Runtime<UiState> {
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_agent_studio(Some(view(live)));
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(size, Env::new(true, 2.0));
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

fn commands(rt: &Runtime<UiState>) -> Vec<AgentStudioCmd> {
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

fn alt_e(rt: &mut Runtime<UiState>) {
    rt.key(KeyEvent {
        key: Key::Text("e".into()),
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

const WIDE: (f32, f32) = (1280.0, 800.0);

#[test]
fn every_choice_says_what_it_allows_before_it_is_made() {
    for size in [WIDE, (720.0, 560.0)] {
        let mut rt = runtime(
            AgentLive {
                menu: true,
                ..AgentLive::default()
            },
            size,
        );
        let shown = texts(&rt);
        for want in [
            "Live off",
            "Your text stays as it is.",
            "edit open files, when you press them",
            "It must ask you first to run commands",
            "Live ends when you turn it off, settle the thread or quit.",
        ] {
            assert!(shown.contains(want), "{want} in\n{shown}");
        }
        assert!(rt.find("agent-live-reminder").is_none());
        click(&mut rt, "agent-live-1");
        assert_eq!(
            commands(&rt),
            [
                AgentStudioCmd::SetLive(Some(LiveScope::Interface)),
                AgentStudioCmd::CloseMenus
            ]
        );
    }
}

#[test]
fn a_grant_stays_in_view_and_can_be_taken_back_there() {
    let mut rt = runtime(
        AgentLive {
            scope: Some(LiveScope::Edit),
            next_turn: true,
            ..AgentLive::default()
        },
        WIDE,
    );
    let shown = texts(&rt);
    assert!(shown.contains("Live: window and text"), "{shown}");
    assert!(
        shown.contains("Claude Code may change this window. Its buttons may edit open files"),
        "{shown}"
    );
    assert!(shown.contains("Starts with your next message."), "{shown}");
    click(&mut rt, "agent-live-off");
    assert_eq!(commands(&rt), [AgentStudioCmd::SetLive(None)]);
}

#[test]
fn alt_e_moves_through_the_choices_and_explains_when_there_are_none() {
    for (scope, next) in [
        (None, Some(LiveScope::Interface)),
        (Some(LiveScope::Interface), Some(LiveScope::Edit)),
        (Some(LiveScope::Edit), None),
    ] {
        let mut rt = runtime(
            AgentLive {
                scope,
                ..AgentLive::default()
            },
            WIDE,
        );
        alt_e(&mut rt);
        assert_eq!(commands(&rt), [AgentStudioCmd::SetLive(next)]);
    }
    let unavailable = AgentLive {
        unavailable: "Gemini CLI cannot load Zeile’s tools for one conversation".into(),
        ..AgentLive::default()
    };
    let mut rt = runtime(unavailable.clone(), WIDE);
    alt_e(&mut rt);
    assert_eq!(commands(&rt), [AgentStudioCmd::ToggleLiveMenu]);
    let rt = runtime(
        AgentLive {
            menu: true,
            ..unavailable
        },
        WIDE,
    );
    assert!(rt.find("agent-live-1").is_none());
    assert!(texts(&rt).contains("Claude Code, Codex, Pi and ACP agents can change this window."));
}
