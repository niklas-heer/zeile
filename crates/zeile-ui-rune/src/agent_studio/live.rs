//! The composer's Live switch: whether this thread's agent may change the window.
//!
//! Turning it on is the person's grant, so everything it allows is written out here, and
//! stays in view above the message field for as long as it is on.

use super::*;
use zeile_protocol::live::LiveScope;

/// The switch as the host knows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentLive {
    /// What the person allowed, `None` while it is off.
    pub scope: Option<LiveScope>,
    /// Why this provider cannot do it, empty when it can.
    pub unavailable: String,
    /// The running turn started before this was switched on.
    pub next_turn: bool,
    /// The choices are open.
    pub menu: bool,
}

const CHOICES: [(Option<LiveScope>, &str, &str); 3] = [
    (
        None,
        "Off",
        "The agent works on your project and leaves this window alone.",
    ),
    (
        Some(LiveScope::Interface),
        "Window",
        "It may add and restyle panels, buttons and commands, move around, and read the \
         open file and its folder’s file names. Your text stays as it is.",
    ),
    (
        Some(LiveScope::Edit),
        "Window and text",
        "Its buttons may also edit open files, when you press them.",
    ),
];

/// The scope `Alt+E` switches to.
pub(super) const fn next(scope: Option<LiveScope>) -> Option<LiveScope> {
    match scope {
        None => Some(LiveScope::Interface),
        Some(LiveScope::Interface) => Some(LiveScope::Edit),
        Some(LiveScope::Edit) => None,
    }
}

pub(super) fn switch(t: &Theme, v: &AgentStudioView) -> El {
    let label = match v.live.scope {
        None => "Live off",
        Some(LiveScope::Interface) => "Live: window",
        Some(LiveScope::Edit) => "Live: window and text",
    };
    button_pill(
        t,
        "agent-live-pill",
        Some("sparkles"),
        label.to_owned(),
        "Let this agent change the window while you work",
        v.live.scope.is_some() || v.live.menu,
        AgentStudioCmd::ToggleLiveMenu,
    )
    .help_keys(crate::option_key::alt_keys("e"))
}

fn note(content: impl Into<String>, color: Color) -> El {
    small(content, color).wrap().w_full().min_w(0.)
}

/// The three choices with what each one allows, or why there are none.
pub(super) fn menu(t: &Theme, v: &AgentStudioView) -> El {
    let mut m = col()
        .key("agent-live-menu")
        .max_h(245.0)
        .scroll(ScrollSpec::default())
        .w_full()
        .min_w(0.)
        .px(6.0)
        .py(6.0)
        .gap(2.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline);
    if !v.live.unavailable.is_empty() {
        return m.child(
            note(
                format!(
                    "{}. Claude Code, Codex, Pi and ACP agents can change this window.",
                    v.live.unavailable
                ),
                t.warning,
            )
            .key("agent-live-unavailable")
            .px(10.)
            .py(4.),
        );
    }
    for (i, (scope, name, detail)) in CHOICES.into_iter().enumerate() {
        let on = v.live.scope == scope;
        let look = t.row_look(on).lines();
        m = m.child(
            row()
                .key(format!("agent-live-{i}"))
                .role("radio")
                .label(format!("{name}. {detail}"))
                .w_full()
                .min_w(0.)
                .px(10.)
                .py(5.)
                .gap(8.)
                .radius(6.)
                .fill(if on {
                    t.accent_soft
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.float)
                .wear(&look)
                .child(icons::glyph(
                    if on { "check" } else { "dot" },
                    12.,
                    if on { t.accent } else { t.dim },
                ))
                .child(
                    col()
                        .grow(1.)
                        .w(0.)
                        .min_w(0.)
                        .gap(2.)
                        .child(
                            text(name)
                                .font(look.font(TextStyle::new(12., 600.)))
                                .color(t.text)
                                .ink(&look),
                        )
                        .child(note(detail, t.muted).ink(&look)),
                )
                .on_press(move |s: &mut UiState| {
                    s.host
                        .command(UiCommand::Agent(AgentStudioCmd::SetLive(scope)));
                    s.host.command(UiCommand::Agent(AgentStudioCmd::CloseMenus));
                }),
        );
    }
    m.child(
        note(
            "It must ask you first to run commands, read other files, use Git, or go online \
             from inside the window. Live ends when you turn it off, settle the thread or quit.",
            t.dim,
        )
        .px(10.)
        .pt(4.),
    )
}

/// Stays above the message field while the grant holds.
pub(super) fn reminder(t: &Theme, v: &AgentStudioView) -> Option<El> {
    let scope = v.live.scope?;
    let agent = v
        .provider(&v.composer.provider_id)
        .map_or("This agent", |p| p.name.as_str());
    let may = match scope {
        LiveScope::Interface => "may change this window. Your text stays as it is.",
        LiveScope::Edit => {
            "may change this window. Its buttons may edit open files, when you press them."
        }
    };
    let from = if v.live.next_turn {
        " Starts with your next message."
    } else {
        ""
    };
    Some(
        row()
            .key("agent-live-reminder")
            .w_full()
            .min_w(0.)
            .gap(6.)
            .center_y()
            .px(10.)
            .py(5.)
            .child(small("Live", t.accent))
            .child(note(format!("{agent} {may}{from}"), t.text).w(0.).grow(1.))
            .child(
                input::control(t, "agent-live-off", "Turn off", false).on_press(
                    |s: &mut UiState| {
                        s.host
                            .command(UiCommand::Agent(AgentStudioCmd::SetLive(None)));
                    },
                ),
            ),
    )
}
