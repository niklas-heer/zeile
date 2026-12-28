//! Previews of the live session controls, over a small host with no services.
//!
//! `cargo run -p zeile-ui-rune --example live_ui -- SCENE [light] [RUNE FLAGS...]`, for
//! example `... -- card light --snap card.png --size 1280x800 --scale 2 --settle`. Scenes:
//! `bar`, `idle`, `card`, `paused`, `ask`, `eval`, `grant`, `waiting`, `approve`,
//! `answering`, `keep`, `replace`, `pulse`, `follow`, `edit`, `conflict`, `quit`, `first`, `nobody`, `working`,
//! `news`, `question`, `failed`, `start`, `permission`, `stopped`.

use std::path::PathBuf;

use zeile_core::{DocumentText, TextDocument, Workspace};
use zeile_display::{BufferDecorations, DisplayFace};
use zeile_protocol::live::LIVE_PREFIX;
use zeile_protocol::{Action, Face, NodeKind, UiDocument, UiNode, UiToast};
use zeile_ui_rune::{
    AgentFollowBanner, CapabilityAsk, CapabilityPrompt, ConflictBanner, LaunchSpec, LiveAgent,
    LiveChangeState, LiveChangeView, LiveClientView, LiveEvalView, LiveGrantPrompt, LiveNeed,
    LiveNews, LivePermission, LivePulse, LivePulseTarget, LiveUi, QuitConfirm, SidebarPanel,
    SimpleHost, StartPage, SurfaceItem, ThemePalette,
};

const SOURCE: &str = r#"//! Session bookkeeping for the focus timer.

use std::time::{Duration, Instant};

/// One stretch of work, counted down.
pub struct Session {
    started: Instant,
    length: Duration,
    paused_for: Duration,
}

impl Session {
    pub fn new(length: Duration) -> Self {
        Self {
            started: Instant::now(),
            length,
            paused_for: Duration::ZERO,
        }
    }

    /// Time left, never negative.
    pub fn remaining(&self) -> Duration {
        let worked = self.started.elapsed() - self.paused_for;
        self.length.saturating_sub(worked)
    }

    pub fn is_over(&self) -> bool {
        self.remaining().is_zero()
    }
}

// TODO: keep the last ten sessions
pub fn summary(done: &[Session]) -> String {
    let minutes: u64 = done.iter().map(|s| s.length.as_secs() / 60).sum();
    format!("{minutes} min focused")
}
"#;

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let scene = if args.first().is_some_and(|a| !a.starts_with('-')) {
        args.remove(0)
    } else {
        "bar".to_owned()
    };
    let light = args.first().is_some_and(|a| a == "light");
    if light {
        args.remove(0);
    }
    let mut host = host(light);
    stage(&mut host, &scene);
    zeile_ui_rune::run(
        Box::new(host),
        LaunchSpec {
            size: (1280.0, 800.0),
            rune_args: Some(args),
            ..LaunchSpec::default()
        },
    );
}

fn host(light: bool) -> SimpleHost {
    let mut text = DocumentText::from(SOURCE);
    text.set_path(Some(PathBuf::from("src/session.rs")));
    let mut ws = Workspace::new();
    let buffer = ws.open_document(TextDocument::new(text));
    let mut host = SimpleHost::new(ws);
    host.set_decorations(
        buffer,
        BufferDecorations {
            syntax_runs_by_line: SOURCE.lines().map(highlight).enumerate().collect(),
            ..BufferDecorations::default()
        },
    );
    if light {
        host.set_theme(ThemePalette::light(), "Zeile Light");
    }
    host.set_branch("main", false);
    host.set_sidebar(vec![timer_panel()]);
    let chip = |slot: &str, id: &str, text: &str, icon: &str, line| SurfaceItem {
        plugin: format!("{LIVE_PREFIX}timer"),
        slot: slot.to_owned(),
        node: UiNode::list_item(id, text, "")
            .with_icon(icon)
            .with_action(Action::new("open")),
        line,
    };
    host.set_surface_items(vec![
        chip(SurfaceItem::STATUS, "left", "24:10", "clock", None),
        chip(SurfaceItem::TOOLBAR, "focus", "Focus", "circle-dot", None),
        chip(SurfaceItem::INLINE, "note", "2 sessions today", "", Some(5)),
        chip(SurfaceItem::GUTTER, "todo", "Todo", "check", Some(31)),
        SurfaceItem {
            plugin: "word_count".to_owned(),
            slot: SurfaceItem::STATUS.to_owned(),
            node: UiNode::list_item("words", "162 words", ""),
            line: None,
        },
    ]);
    host
}

/// Enough colour to judge contrast over real code.
fn highlight(line: &str) -> Vec<(usize, usize, DisplayFace)> {
    if let Some(at) = line.find("//") {
        return vec![(at, line.len(), DisplayFace::Comment)];
    }
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in line.char_indices().chain([(line.len(), ' ')]) {
        if c.is_alphanumeric() || c == '_' {
            start.get_or_insert(i);
        } else if let Some(from) = start.take() {
            let word = &line[from..i];
            let face = match word {
                "use" | "pub" | "struct" | "impl" | "fn" | "let" | "self" => DisplayFace::Keyword,
                w if w.starts_with(char::is_uppercase) => DisplayFace::Type,
                w if w.starts_with(|c: char| c.is_ascii_digit()) => DisplayFace::Number,
                _ if c == '(' => DisplayFace::Function,
                _ => continue,
            };
            out.push((from, i, face));
        }
    }
    out
}

fn timer_panel() -> SidebarPanel {
    let node = |id: &str, kind, text: &str| {
        let mut n = UiNode::new(id, kind);
        n.text = text.to_owned();
        n
    };
    let mut left = node("left", NodeKind::Metric, "24:10");
    left.detail = "left in this session".to_owned();
    left.face = Face::Accent;
    let mut done = node("done", NodeKind::Progress, "Today");
    (done.value, done.max) = (2, 6);
    let start = node("start", NodeKind::Button, "Pause timer")
        .with_icon("pause")
        .with_action(Action::new("pause"));
    let next = UiNode::list_item("next", "Long break", "after 2 more")
        .with_icon("bell")
        .with_action(Action::new("next"));
    let nodes = vec![
        node("title", NodeKind::Header, "Focus timer"),
        left,
        done,
        start,
        next,
    ];
    SidebarPanel {
        plugin: format!("{LIVE_PREFIX}timer"),
        title: "Focus timer".to_owned(),
        document: UiDocument {
            roots: (0..nodes.len()).collect(),
            nodes,
            ..UiDocument::default()
        },
    }
}

fn change(id: u64, module: &str, note: &str) -> LiveChangeView {
    LiveChangeView {
        id,
        module: if module.is_empty() {
            String::new()
        } else {
            format!("{LIVE_PREFIX}{module}")
        },
        client: "Claude".to_owned(),
        note: note.to_owned(),
        generation: id,
        state: LiveChangeState::Applied,
        yours: false,
    }
}

fn stage(host: &mut SimpleHost, scene: &str) {
    let claude = LiveClientView {
        session: "s1".to_owned(),
        name: "Claude".to_owned(),
        activity: "is changing timer".to_owned(),
        working: true,
        can_stop: true,
    };
    let mut live = LiveUi {
        clients: vec![claude.clone()],
        changes: vec![
            change(1, "timer", "Focus timer in the sidebar"),
            change(2, "", "Softer status line"),
            change(3, "timer", "Count sessions of today"),
            change(
                4,
                "timer",
                "Bigger digits, so they read from across the room",
            ),
        ],
        ask_to: Some("Claude".to_owned()),
        ask_agents: ["Claude", "Codex", "Pi"]
            .map(|name| LiveAgent {
                id: name.to_lowercase(),
                name: name.to_owned(),
                next: name == "Claude",
            })
            .to_vec(),
        ..LiveUi::default()
    };
    match scene {
        "idle" => {
            live.changes.clear();
            live.clients[0].activity.clear();
            live.clients[0].working = false;
            live.clients[0].can_stop = false;
        }
        "card" => {
            live.changes[1].state = LiveChangeState::RolledBack("it failed five times".into());
            live.changes[2].state = LiveChangeState::Waiting;
        }
        "first" | "nobody" => {
            live.clients.clear();
            live.changes.clear();
            if scene == "nobody" {
                live.ask_to = None;
                live.ask_agents.clear();
                live.ask_refusal = Some(
                    "Install Claude Code, Codex or Pi, and Zeile can ask it for changes".into(),
                );
            }
        }
        "working" => {
            live.changes.clear();
            live.clients[0].activity = "is working on “Add a focus timer”".to_owned();
        }
        "news" | "question" | "failed" => {
            live.clients.clear();
            live.changes.truncate(1);
            let (asks, failed) = (scene == "question", scene == "failed");
            live.news = Some(LiveNews {
                id: 1,
                thread: "t1".to_owned(),
                client: "Claude".to_owned(),
                text: if asks {
                    "The timer is in the sidebar. Should it ring when it ends?"
                } else if failed {
                    "You have reached your usage limit. It resets at 14:00."
                } else {
                    "A focus timer is in the sidebar on the right, with Start and Pause."
                }
                .to_owned(),
                wish: "Add a focus timer".to_owned(),
                asks,
                failed,
                modules: if failed {
                    Vec::new()
                } else {
                    vec![format!("{LIVE_PREFIX}timer")]
                },
                ..LiveNews::default()
            });
        }
        "edit" | "conflict" | "quit" => {
            let mine = change(5, "timer", "You edited the code");
            live.changes.push(LiveChangeView {
                client: "You".to_owned(),
                yours: true,
                ..mine
            });
            if scene == "conflict" {
                host.set_conflict(Some(ConflictBanner {
                    path: "timer".to_owned(),
                    live: Some("Claude".to_owned()),
                }));
            }
            if scene == "quit" {
                host.set_quit_confirm(Some(QuitConfirm {
                    dirty: 0,
                    live: vec!["timer".to_owned()],
                }));
            }
        }
        "paused" => live.paused = true,
        "stopped" => {
            live.news = Some(LiveNews {
                id: 1,
                thread: "t1".to_owned(),
                client: "Claude".to_owned(),
                text: "It did not get to “Make the digits bigger”.".to_owned(),
                wish: "Make the digits bigger".to_owned(),
                stopped: true,
                ..LiveNews::default()
            });
        }
        "permission" => {
            live.changes[3].state = LiveChangeState::Waiting;
            live.permission = Some(LivePermission {
                module: format!("{LIVE_PREFIX}timer"),
                client: "Claude Code".to_owned(),
            });
            live.news = Some(LiveNews {
                id: 1,
                thread: "t1".to_owned(),
                client: "Claude Code".to_owned(),
                needs: Some(LiveNeed {
                    module: format!("{LIVE_PREFIX}timer"),
                    question: "Claude Code wants its timer panel to change your text".to_owned(),
                }),
                modules: vec![format!("{LIVE_PREFIX}timer")],
                ..LiveNews::default()
            });
        }
        "start" => {
            live.clients.clear();
            live.changes.clear();
            host.set_sidebar(Vec::new());
            host.set_start_page(Some(StartPage {
                no_folder: false,
                palettes: Default::default(),
                design: None,
                sandbox: false,
                recent: Vec::new(),
                keymap: "helix".to_owned(),
                theme: "zeile-dark".to_owned(),
            }));
        }
        "eval" => {
            live.eval = Some(LiveEvalView {
                expression: "ctx.buffer.lines |> list.length".to_owned(),
                result: Some(Ok("37".to_owned())),
            });
        }
        "grant" | "waiting" => {
            live.clients.clear();
            live.changes.clear();
            live.grant = Some(LiveGrantPrompt {
                id: 1,
                client: "Claude Code".to_owned(),
                code: "K7-WREN".to_owned(),
                continues: vec![format!("{LIVE_PREFIX}timer")],
                keeps: vec![(
                    "change your text".to_owned(),
                    vec![format!("{LIVE_PREFIX}timer")],
                )],
            });
        }
        "approve" | "answering" => host.set_capability_prompt(Some(CapabilityPrompt {
            plugin: format!("{LIVE_PREFIX}timer"),
            lines: vec!["Change the text of the open file in one undoable step".to_owned()],
            ask: Some(CapabilityAsk {
                title: "Claude Code wants its timer panel to change your text".to_owned(),
                detail: "Your yes holds until you remove it. It may then:".to_owned(),
                yes: "Allow".to_owned(),
                ready: true,
                can_wait: true,
                entered: scene == "answering",
                ..CapabilityAsk::default()
            }),
            ..CapabilityPrompt::default()
        })),
        "keep" => host.set_capability_prompt(Some(CapabilityPrompt {
            plugin: "timer".to_owned(),
            ask: Some(CapabilityAsk {
                title: "Keep the timer panel?".to_owned(),
                detail: "Zeile installs it, so it is there next time. It reads and changes \
                         nothing in the editor."
                    .to_owned(),
                yes: "Keep".to_owned(),
                on_yes: true,
                ready: true,
                ..CapabilityAsk::default()
            }),
            ..CapabilityPrompt::default()
        })),
        "replace" => host.set_capability_prompt(Some(CapabilityPrompt {
            plugin: "timer".to_owned(),
            lines: vec!["Store data of its own".to_owned()],
            ask: Some(CapabilityAsk {
                title: "Replace the timer panel you kept?".to_owned(),
                detail: "The live version takes its place, also next time. From then on it may:"
                    .to_owned(),
                yes: "Replace".to_owned(),
                on_yes: true,
                ready: true,
                ..CapabilityAsk::default()
            }),
            ..CapabilityPrompt::default()
        })),
        "pulse" => {
            for (id, target) in [
                LivePulseTarget::Module(format!("{LIVE_PREFIX}timer")),
                LivePulseTarget::Surface("breadcrumb".to_owned()),
            ]
            .into_iter()
            .enumerate()
            {
                live.pulses.push(LivePulse {
                    id: id as u64 + 1,
                    target,
                    client: "Claude".to_owned(),
                });
            }
        }
        "follow" => {
            live.clients.push(LiveClientView {
                name: "zeile live".to_owned(),
                ..claude
            });
            host.set_agent_follow(Some(AgentFollowBanner {
                active: true,
                agent_name: "Claude Code".to_owned(),
                task_title: "Store finished sessions".to_owned(),
                summary: "+18 -4".to_owned(),
                ..AgentFollowBanner::default()
            }));
            host.set_toasts(vec![UiToast {
                title: "Saved session.rs".to_owned(),
                severity: "success".to_owned(),
                ..UiToast::default()
            }]);
        }
        _ => {}
    }
    if matches!(scene, "ask" | "eval" | "first" | "nobody") {
        host.request_live_ask();
    }
    host.set_live(Some(live));
}
