//! The full-canvas Agent Studio (`space A`, `Ctrl+Shift+A`): projects and their agent
//! threads on the left, the selected thread's conversation in the middle, and a composer
//! that picks a terms-of-service-safe provider, a model, a runtime mode, and an isolated
//! worktree.
//!
//! Like the Git Workbench, it replaces the panes and the sidebar while open and owns the
//! keyboard: typing goes to the composer and never reaches the buffer underneath.
//! Everything here is plain data from the host; actions go back as
//! [`UiCommand::Agent`] commands.

use rune::tok::TextStyle;
use rune::{Color, El, ScrollSpec, Transition, col, el, row, text};
use zeile_core::{KeyInput, LogicalKey};

use crate::host::UiCommand;
use crate::icons;
use crate::metrics::STRIP_H;
use crate::motion;
use crate::state::UiState;
use crate::theme::Theme;

/// Width of the projects and threads rail.
pub(crate) const RAIL_W: f32 = 240.0;
/// Scroll container of the turn stream.
pub(crate) const TURNS_SCROLL: &str = "agent-turns";

/// Where a thread stands, as its status dot shows it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AgentThreadState {
    #[default]
    Idle,
    /// A turn is streaming.
    Working,
    /// The agent waits for the user to approve a command or an edit.
    Approval,
    Done,
    Failed,
}

impl AgentThreadState {
    /// `Working`, `Approval`, ...
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Working => "Working",
            Self::Approval => "Approval",
            Self::Done => "Done",
            Self::Failed => "Failed",
        }
    }

    fn tone(self, t: &Theme) -> Color {
        match self {
            Self::Idle => t.dim,
            Self::Working => t.caret,
            Self::Approval => t.warning,
            Self::Done => t.success,
            Self::Failed => t.error,
        }
    }
}

/// How much the agent may do without asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AgentRuntimeMode {
    /// Every command and edit waits for approval.
    #[default]
    Approval,
    /// Edits apply; commands still ask.
    AutoEdit,
    /// The agent runs without asking.
    Full,
}

impl AgentRuntimeMode {
    /// `Approval`, `Auto-Edit`, `Full`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Approval => "Approval",
            Self::AutoEdit => "Auto-Edit",
            Self::Full => "Full",
        }
    }

    /// The next mode the runtime pill cycles to.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Approval => Self::AutoEdit,
            Self::AutoEdit => Self::Full,
            Self::Full => Self::Approval,
        }
    }
}

/// One thread in the rail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentThreadRow {
    pub id: String,
    pub title: String,
    pub state: AgentThreadState,
    /// Short provider badge: `Claude`, `Codex`, `Gemini`, `ACP`, `OpenRouter`, `Ollama`.
    pub provider: String,
    /// The worktree branch (`zeile/fix-login`), empty when it works in the checkout.
    pub branch: String,
    /// When it last changed, e.g. `2m`.
    pub when: String,
    pub selected: bool,
}

/// A project and its threads in the rail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentProjectGroup {
    pub name: String,
    /// Absolute path; [`AgentStudioCmd::NewThreadIn`] carries it back.
    pub path: String,
    /// The workspace the editor has open.
    pub active: bool,
    pub threads: Vec<AgentThreadRow>,
}

/// A tool call inside a turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentToolCallView {
    pub name: String,
    /// One line on what it did, e.g. `cargo test -p zeile-core`.
    pub summary: String,
    /// The workspace-relative file it touched, empty for none.
    pub file_path: String,
    /// `running`, `done`, `failed`, or `pending`.
    pub status: String,
    pub duration_ms: u64,
}

/// Who spoke in a turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AgentRole {
    User,
    #[default]
    Assistant,
    System,
}

/// One turn of the conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentTurnView {
    pub role: AgentRole,
    pub text: String,
    pub tool_calls: Vec<AgentToolCallView>,
    /// The assistant is still writing this turn.
    pub streaming: bool,
    pub error: Option<String>,
    /// e.g. `14s`, empty while streaming.
    pub duration: String,
}

/// A file the thread changed; clicking it opens the file in the editor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentFilePill {
    pub path: String,
    pub added: usize,
    pub removed: usize,
}

/// A command or edit the agent waits on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentApprovalView {
    pub id: String,
    pub summary: String,
    /// The exact command or path, shown in mono.
    pub command_or_path: String,
}

/// The selected thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentThreadDetail {
    pub id: String,
    pub title: String,
    pub project: String,
    /// The worktree branch, or the project's branch when it works in the checkout.
    pub branch: String,
    /// It works in an isolated `zeile/...` worktree.
    pub worktree: bool,
    pub provider: String,
    /// `Official CLI`, `Open ACP`, `Official API`, or `Local`.
    pub compliance: String,
    pub model: String,
    pub state: AgentThreadState,
    pub turns: Vec<AgentTurnView>,
    pub files: Vec<AgentFilePill>,
    pub pending_approval: Option<AgentApprovalView>,
}

/// A provider in the composer menu and the Providers tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentProviderView {
    pub id: String,
    pub name: String,
    /// Short badge for the rail: `Claude`, `Codex`, ...
    pub short: String,
    /// `Official CLI`, `Open ACP`, `Official API`, or `Local`.
    pub compliance: String,
    pub available: bool,
    /// A version, the binary path, or a setup hint such as `Set ANTHROPIC_API_KEY`.
    pub detail: String,
    pub models: Vec<String>,
}

/// The composer at the bottom of the conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentComposer {
    pub text: String,
    pub provider_id: String,
    pub model: String,
    pub runtime: AgentRuntimeMode,
    /// New threads start in an isolated `zeile/...` worktree.
    pub worktree: bool,
}

/// The Agent Studio as the host shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentStudioView {
    pub projects: Vec<AgentProjectGroup>,
    pub thread: Option<AgentThreadDetail>,
    pub providers: Vec<AgentProviderView>,
    pub composer: AgentComposer,
    /// The editor follows the agent's edits (the Follow Agent HUD).
    pub follow_enabled: bool,
    /// The Providers tab instead of the conversation.
    pub show_providers: bool,
    pub provider_menu: bool,
    pub model_menu: bool,
}

impl AgentStudioView {
    /// The selected thread's turn is in flight (streaming, or waiting on an approval).
    #[must_use]
    pub fn working(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| {
            matches!(
                t.state,
                AgentThreadState::Working | AgentThreadState::Approval
            )
        })
    }

    /// Thread ids in rail order.
    #[must_use]
    pub fn thread_ids(&self) -> Vec<&str> {
        self.projects
            .iter()
            .flat_map(|p| p.threads.iter().map(|t| t.id.as_str()))
            .collect()
    }

    fn provider(&self, id: &str) -> Option<&AgentProviderView> {
        self.providers.iter().find(|p| p.id == id)
    }
}

/// Actions in the Agent Studio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentStudioCmd {
    SelectThread(String),
    /// A new thread in the active project.
    NewThread,
    /// A new thread in the project at this path.
    NewThreadIn(String),
    DeleteThread(String),
    /// Send the composer's text (to the selected thread, or a new one).
    SendPrompt,
    /// Stop the selected thread's turn.
    StopThread,
    SelectProvider(String),
    SelectModel(String),
    CycleRuntimeMode,
    ToggleWorktree,
    /// Answer the selected thread's pending approval.
    Approve,
    Deny,
    /// Open a file the agent touched in the editor.
    OpenFile(String),
    ToggleFollow,
    /// Replace the composer's text.
    ComposerEdit(String),
    /// Show or hide the Providers tab.
    ToggleProviders,
    ToggleProviderMenu,
    ToggleModelMenu,
    /// Close the provider and model menus.
    CloseMenus,
    /// Select the thread `delta` rows away in the rail.
    MoveThread(i32),
    /// Back to the code.
    Close,
}

fn agent(cmd: AgentStudioCmd) -> Option<UiCommand> {
    Some(UiCommand::Agent(cmd))
}

/// The command a key press runs while the Agent Studio is open, `None` when it claims
/// nothing (chords with Ctrl or Super then reach the editor's global commands).
#[must_use]
pub fn agent_key(v: &AgentStudioView, key: KeyInput) -> Option<UiCommand> {
    let menus = v.provider_menu || v.model_menu;
    if key.alt && !key.ctrl && !key.super_key {
        return match key.key {
            LogicalKey::Up | LogicalKey::Char('k') => agent(AgentStudioCmd::MoveThread(-1)),
            LogicalKey::Down | LogicalKey::Char('j') => agent(AgentStudioCmd::MoveThread(1)),
            LogicalKey::Char('n') => agent(AgentStudioCmd::NewThread),
            LogicalKey::Char('m') => agent(AgentStudioCmd::CycleRuntimeMode),
            LogicalKey::Char('w') => agent(AgentStudioCmd::ToggleWorktree),
            LogicalKey::Char('p') => agent(AgentStudioCmd::ToggleProviders),
            LogicalKey::Char('f') => agent(AgentStudioCmd::ToggleFollow),
            LogicalKey::Char('s') => agent(AgentStudioCmd::StopThread),
            LogicalKey::Char('a') if pending(v) => agent(AgentStudioCmd::Approve),
            LogicalKey::Char('d') if pending(v) => agent(AgentStudioCmd::Deny),
            _ => None,
        };
    }
    let text = &v.composer.text;
    if (key.ctrl || key.super_key) && key.key == LogicalKey::Enter {
        return agent(AgentStudioCmd::SendPrompt);
    }
    if key.ctrl && matches!(key.key, LogicalKey::Char('u' | 'U')) {
        return agent(AgentStudioCmd::ComposerEdit(String::new()));
    }
    if key.ctrl || key.alt || key.super_key {
        return None;
    }
    match key.key {
        LogicalKey::Escape if menus || v.show_providers => agent(if menus {
            AgentStudioCmd::CloseMenus
        } else {
            AgentStudioCmd::ToggleProviders
        }),
        LogicalKey::Escape => agent(AgentStudioCmd::Close),
        LogicalKey::Enter if key.shift => agent(AgentStudioCmd::ComposerEdit(format!("{text}\n"))),
        LogicalKey::Enter => agent(AgentStudioCmd::SendPrompt),
        LogicalKey::Backspace => {
            let mut t = text.clone();
            t.pop();
            agent(AgentStudioCmd::ComposerEdit(t))
        }
        LogicalKey::Tab => agent(AgentStudioCmd::CycleRuntimeMode),
        _ => key
            .printable_char()
            .and_then(|ch| agent(AgentStudioCmd::ComposerEdit(format!("{text}{ch}")))),
    }
}

/// Text an input method committed while the Agent Studio is open: it lands in the composer.
#[must_use]
pub fn agent_text(v: &AgentStudioView, committed: &str) -> Option<UiCommand> {
    if committed.is_empty() {
        return None;
    }
    agent(AgentStudioCmd::ComposerEdit(format!(
        "{}{committed}",
        v.composer.text
    )))
}

fn pending(v: &AgentStudioView) -> bool {
    v.thread
        .as_ref()
        .is_some_and(|t| t.pending_approval.is_some())
}

// ----- view ----------------------------------------------------------------------------

/// The canvas.
pub(crate) fn agent_studio(t: &Theme, v: &AgentStudioView) -> El {
    let main = if v.show_providers {
        providers_tab(t, v)
    } else {
        conversation(t, v)
    };
    col()
        .key("agent-studio")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.bg)
        .transition(Transition::opacity())
        .child(top_strip(t, v))
        .child(
            row()
                .key("agent-body")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(rail(t, v))
                .child(hairline_v(t, "agent-split"))
                .child(main),
        )
}

fn hairline_v(t: &Theme, key: &str) -> El {
    el().key(key.to_owned())
        .w(1.0)
        .h_full()
        .shrink_by(0.0)
        .fill(t.hairline)
}

fn small(label: impl Into<String>, color: Color) -> El {
    text(label.into())
        .font(TextStyle::new(11.0, 500.0))
        .color(color)
        .nowrap()
}

fn mono(label: impl Into<String>, color: Color) -> El {
    text(label.into())
        .font(TextStyle::new(11.0, 550.0).mono())
        .color(color)
        .nowrap()
}

/// A quiet bordered pill with an optional icon.
fn pill(t: &Theme, key: String, icon: Option<&str>, label: String, tone: Color) -> El {
    let mut r = row()
        .key(key)
        .h(22.0)
        .px(8.0)
        .gap(5.0)
        .radius(6.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.raised)
        .border(1.0, t.hairline);
    if let Some(i) = icon {
        r = r.child(icons::glyph(i, 12.0, tone));
    }
    r.child(
        text(label)
            .font(TextStyle::new(11.0, 600.0))
            .color(tone)
            .max_w(220.0)
            .truncate(),
    )
}

/// A pressable pill that sends `cmd`.
fn button_pill(
    t: &Theme,
    key: &str,
    icon: Option<&str>,
    label: String,
    help: &str,
    on: bool,
    cmd: AgentStudioCmd,
) -> El {
    motion::quick(
        pill(
            t,
            key.to_owned(),
            icon,
            label,
            if on { t.accent } else { t.muted },
        )
        .fill(if on { t.accent_soft } else { t.raised })
        .border(1.0, if on { t.accent } else { t.hairline })
        .hover_border(t.hairline_strong)
        .press_scale(0.97)
        .label(help.to_owned())
        .help(help.to_owned())
        .on_press(move |s: &mut UiState| s.host.command(UiCommand::Agent(cmd.clone()))),
    )
}

/// The TOS-safe lane as a coloured badge.
fn compliance_badge(t: &Theme, key: &str, lane: &str) -> El {
    let tone = match lane {
        "Official CLI" => t.success,
        "Open ACP" => t.info,
        "Official API" => t.accent,
        "Local" => t.keyword,
        _ => t.muted,
    };
    row()
        .key(key.to_owned())
        .h(20.0)
        .px(7.0)
        .gap(4.0)
        .radius(5.0)
        .center_y()
        .shrink_by(0.0)
        .border(1.0, tone.alpha(0.55))
        .help("Runs through the provider's own terms-of-service-safe channel")
        .child(icons::glyph("check", 11.0, tone))
        .child(
            text(lane.to_owned())
                .font(TextStyle::new(10.5, 650.0))
                .color(tone)
                .nowrap(),
        )
}

fn status_dot(t: &Theme, key: String, state: AgentThreadState) -> El {
    let c = state.tone(t);
    let mut dot = el()
        .key(key)
        .size(7.0, 7.0)
        .radius(3.5)
        .shrink_by(0.0)
        .fill(c);
    if matches!(
        state,
        AgentThreadState::Working | AgentThreadState::Approval
    ) {
        dot = dot.shadow(0.0, 6.0, c.alpha(0.6));
    }
    dot.help(state.label())
}

// ----- top strip -------------------------------------------------------------------------

fn top_strip(t: &Theme, v: &AgentStudioView) -> El {
    let threads: usize = v.projects.iter().map(|p| p.threads.len()).sum();
    let working = v
        .projects
        .iter()
        .flat_map(|p| &p.threads)
        .filter(|r| r.state == AgentThreadState::Working)
        .count();
    let left = row()
        .key("agent-head")
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            el().size(26.0, 26.0)
                .radius(7.0)
                .center()
                .shrink_by(0.0)
                .fill(t.accent_soft)
                .child(icons::glyph("bot", 14.0, t.accent)),
        )
        .child(
            text("Agent Studio")
                .font(TextStyle::new(14.0, 700.0))
                .color(t.text)
                .nowrap(),
        )
        .child(small(
            format!(
                "{threads} thread{} · {working} working",
                if threads == 1 { "" } else { "s" }
            ),
            t.dim,
        ));
    let tabs = row()
        .key("agent-tabs")
        .gap(1.0)
        .padding(2.0)
        .radius(8.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.raised)
        .child(tab(t, "agent-tab-threads", "Threads", !v.show_providers))
        .child(tab(t, "agent-tab-providers", "Providers", v.show_providers));
    let right = row()
        .key("agent-actions")
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .justify_end()
        .child(follow_toggle(t, v.follow_enabled))
        .child(motion::quick(
            el().key("agent-close")
                .size(26.0, 26.0)
                .radius(6.0)
                .center()
                .hover_fill(t.raised)
                .label("Close Agent Studio")
                .help("Back to code")
                .help_keys(vec!["esc".to_owned()])
                .on_press(|s: &mut UiState| {
                    s.host.command(UiCommand::Agent(AgentStudioCmd::Close));
                })
                .child(icons::glyph("x", 14.0, t.muted)),
        ));
    row()
        .key("agent-top")
        .w_full()
        .h(STRIP_H)
        .shrink_by(0.0)
        .px(14.0)
        .gap(12.0)
        .center_y()
        .fill(t.chrome)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(left)
        .child(tabs)
        .child(right)
}

fn tab(t: &Theme, key: &'static str, label: &'static str, on: bool) -> El {
    motion::quick(
        el().key(key)
            .h(22.0)
            .px(10.0)
            .radius(6.0)
            .center()
            .fill(if on { t.float } else { Color::TRANSPARENT })
            .hover_fill(t.float)
            .label(label)
            .on_press(move |s: &mut UiState| {
                let showing = s.host.agent_studio().is_some_and(|v| v.show_providers);
                if showing != (label == "Providers") {
                    s.host
                        .command(UiCommand::Agent(AgentStudioCmd::ToggleProviders));
                }
            })
            .child(
                text(label)
                    .font(TextStyle::new(11.5, if on { 650.0 } else { 500.0 }))
                    .color(if on { t.text } else { t.muted }),
            ),
    )
}

fn follow_toggle(t: &Theme, on: bool) -> El {
    motion::quick(
        row()
            .key("agent-follow")
            .h(24.0)
            .px(9.0)
            .gap(6.0)
            .radius(6.0)
            .center_y()
            .shrink_by(0.0)
            .fill(if on { t.agent.alpha(0.16) } else { t.raised })
            .border(1.0, if on { t.agent } else { t.hairline })
            .hover_border(t.hairline_strong)
            .label("Follow Agent")
            .help(if on {
                "The editor follows the agent's edits"
            } else {
                "Follow the agent's edits live"
            })
            .on_press(|s: &mut UiState| {
                s.host
                    .command(UiCommand::Agent(AgentStudioCmd::ToggleFollow));
            })
            .child(
                el().size(6.0, 6.0)
                    .radius(3.0)
                    .fill(if on { t.agent } else { t.dim }),
            )
            .child(small("Follow Agent", if on { t.text } else { t.muted })),
    )
}

// ----- rail ------------------------------------------------------------------------------

fn rail(t: &Theme, v: &AgentStudioView) -> El {
    let mut list = col().w_full().min_w(0.0).gap(2.0).px(8.0).py(8.0);
    list = list.child(motion::quick(
        row()
            .key("agent-new-thread")
            .w_full()
            .h(30.0)
            .px(10.0)
            .gap(8.0)
            .radius(7.0)
            .center_y()
            .fill(t.raised)
            .border(1.0, t.hairline)
            .hover_border(t.hairline_strong)
            .press_scale(0.98)
            .label("New Thread")
            .help("New thread in this project")
            .help_keys(vec!["alt".to_owned(), "n".to_owned()])
            .on_press(|s: &mut UiState| {
                s.host.command(UiCommand::Agent(AgentStudioCmd::NewThread));
            })
            .child(icons::glyph("plus", 13.0, t.caret))
            .child(
                text("New Thread")
                    .font(TextStyle::new(12.0, 600.0))
                    .color(t.text),
            ),
    ));
    if v.projects.is_empty() {
        list = list.child(
            text("No projects yet")
                .key("agent-rail-empty")
                .font(TextStyle::new(11.5, 450.0))
                .color(t.dim)
                .py(10.0),
        );
    }
    for (i, p) in v.projects.iter().enumerate() {
        list = list.child(project_header(t, i, p));
        for r in &p.threads {
            list = list.child(thread_row(t, r));
        }
    }
    col()
        .key("agent-rail")
        .w(RAIL_W)
        .h_full()
        .shrink_by(0.0)
        .min_h(0.0)
        .fill(t.chrome)
        .child(
            col()
                .key("agent-rail-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

fn project_header(t: &Theme, i: usize, p: &AgentProjectGroup) -> El {
    let path = p.path.clone();
    row()
        .key(format!("agent-project-{i}"))
        .w_full()
        .min_w(0.0)
        .pt(12.0)
        .pb(4.0)
        .px(4.0)
        .gap(6.0)
        .center_y()
        .help(p.path.clone())
        .child(icons::glyph(
            "folder",
            12.0,
            if p.active { t.accent } else { t.dim },
        ))
        .child(
            text(p.name.to_uppercase())
                .font(TextStyle::new(10.5, 700.0))
                .color(if p.active { t.muted } else { t.dim })
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(motion::quick(
            el().key(format!("agent-project-{i}-new"))
                .size(18.0, 18.0)
                .radius(5.0)
                .center()
                .hover_fill(t.raised)
                .label(format!("New thread in {}", p.name))
                .on_press(move |s: &mut UiState| {
                    s.host
                        .command(UiCommand::Agent(AgentStudioCmd::NewThreadIn(path.clone())));
                })
                .child(icons::glyph("plus", 11.0, t.dim)),
        ))
}

fn thread_row(t: &Theme, r: &AgentThreadRow) -> El {
    let id = r.id.clone();
    let mut meta = row().gap(5.0).center_y().min_w(0.0).child(
        el().px(5.0)
            .h(15.0)
            .radius(4.0)
            .center()
            .shrink_by(0.0)
            .border(1.0, t.hairline_strong)
            .child(
                text(r.provider.clone())
                    .font(TextStyle::new(9.5, 650.0))
                    .color(t.muted)
                    .nowrap(),
            ),
    );
    if !r.branch.is_empty() {
        meta = meta.child(
            row()
                .key(format!("agent-thread-{}-branch", r.id))
                .h(15.0)
                .px(4.0)
                .gap(3.0)
                .radius(4.0)
                .center_y()
                .min_w(0.0)
                .shrink()
                .fill(t.raised)
                .child(icons::glyph("git-branch", 9.5, t.dim))
                .child(
                    text(r.branch.clone())
                        .font(TextStyle::new(9.5, 550.0).mono())
                        .color(t.dim)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    if !r.when.is_empty() {
        meta = meta.child(small(r.when.clone(), t.dim));
    }
    motion::quick(
        row()
            .key(format!("agent-thread-{}", r.id))
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(6.0)
            .gap(8.0)
            .radius(7.0)
            .items_start()
            .fill(if r.selected {
                t.accent_soft
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(if r.selected { t.accent_soft } else { t.raised })
            .label(format!("Thread {} ({})", r.title, r.state.label()))
            .on_press(move |s: &mut UiState| {
                s.host
                    .command(UiCommand::Agent(AgentStudioCmd::SelectThread(id.clone())));
            })
            .child(
                el().pt(5.0)
                    .child(status_dot(t, format!("agent-thread-{}-dot", r.id), r.state)),
            )
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(4.0)
                    .child(
                        text(r.title.clone())
                            .font(TextStyle::new(12.0, if r.selected { 650.0 } else { 500.0 }))
                            .color(if r.selected { t.text } else { t.muted })
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(meta),
            ),
    )
}

// ----- conversation ----------------------------------------------------------------------

fn conversation(t: &Theme, v: &AgentStudioView) -> El {
    let mut main = col()
        .key("agent-main")
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0);
    match &v.thread {
        Some(th) => {
            main = main.child(thread_header(t, th)).child(turn_stream(t, th));
            if let Some(a) = &th.pending_approval {
                main = main.child(approval_card(t, a));
            }
        }
        None => main = main.child(empty_state(t)),
    }
    main = main.child(composer(t, v));
    main
}

fn thread_header(t: &Theme, th: &AgentThreadDetail) -> El {
    let branch = if th.branch.is_empty() {
        th.project.clone()
    } else {
        format!("{} · {}", th.project, th.branch)
    };
    row()
        .key("agent-header")
        .w_full()
        .h(44.0)
        .shrink_by(0.0)
        .px(18.0)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(status_dot(t, "agent-header-dot".into(), th.state))
        .child(
            text(th.title.clone())
                .key("agent-title")
                .font(TextStyle::new(14.0, 650.0))
                .color(t.text)
                .min_w(0.0)
                .shrink()
                .truncate(),
        )
        .child(pill(
            t,
            "agent-branch-pill".into(),
            Some(if th.worktree { "git-branch" } else { "folder" }),
            branch,
            if th.worktree { t.caret } else { t.muted },
        ))
        .child(el().grow(1.0))
        .child(pill(
            t,
            "agent-provider-badge".into(),
            Some("bot"),
            if th.model.is_empty() {
                th.provider.clone()
            } else {
                format!("{} · {}", th.provider, th.model)
            },
            t.muted,
        ))
        .child(compliance_badge(t, "agent-compliance", &th.compliance))
}

fn empty_state(t: &Theme) -> El {
    col()
        .key("agent-empty")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .center()
        .child(icons::glyph("bot", 28.0, t.dim))
        .child(
            text("Start a thread")
                .font(TextStyle::new(15.0, 650.0))
                .color(t.text),
        )
        .child(
            text("Describe the task below. Agents run through official CLIs, open ACP, your own API keys, or local models.")
                .font(TextStyle::new(12.0, 450.0))
                .color(t.muted)
                .max_w(460.0)
                .wrap(),
        )
}

fn turn_stream(t: &Theme, th: &AgentThreadDetail) -> El {
    let mut stream = col()
        .w_full()
        .min_w(0.0)
        .max_w(860.0)
        .gap(14.0)
        .px(24.0)
        .py(18.0);
    for (i, turn) in th.turns.iter().enumerate() {
        stream = stream.child(turn_card(t, i, turn));
    }
    if !th.files.is_empty() {
        let mut files = row()
            .key("agent-files")
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .flex_wrap()
            .gaps(6.0, 6.0)
            .child(small("Changed", t.dim));
        for (k, f) in th.files.iter().enumerate() {
            files = files.child(file_pill(t, k, f));
        }
        stream = stream.child(files);
    }
    col()
        .key(TURNS_SCROLL)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .items_start()
        .child(row().w_full().justify_center().child(stream))
}

fn turn_card(t: &Theme, i: usize, turn: &AgentTurnView) -> El {
    let (who, tone) = match turn.role {
        AgentRole::User => ("You", t.caret),
        AgentRole::Assistant => ("Agent", t.agent),
        AgentRole::System => ("System", t.dim),
    };
    let mut head = row()
        .gap(6.0)
        .center_y()
        .child(el().size(6.0, 6.0).radius(3.0).fill(tone))
        .child(text(who).font(TextStyle::new(11.0, 700.0)).color(t.muted));
    if turn.streaming {
        head = head.child(
            row()
                .key(format!("agent-turn-{i}-streaming"))
                .gap(4.0)
                .center_y()
                .child(el().size(5.0, 5.0).radius(2.5).fill(t.caret))
                .child(small("streaming", t.caret)),
        );
    } else if !turn.duration.is_empty() {
        head = head.child(small(turn.duration.clone(), t.dim));
    }
    let mut body = col()
        .key(format!("agent-turn-{i}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(head);
    if !turn.text.is_empty() || turn.streaming {
        let shown = if turn.streaming {
            format!("{}▍", turn.text)
        } else {
            turn.text.clone()
        };
        let txt = text(shown)
            .key(format!("agent-turn-{i}-text"))
            .font(TextStyle::new(13.0, 450.0))
            .color(t.text)
            .min_w(0.0)
            .wrap();
        body = body.child(if turn.role == AgentRole::User {
            el().w_full()
                .px(12.0)
                .py(10.0)
                .radius(9.0)
                .fill(t.raised)
                .border(1.0, t.hairline)
                .child(txt)
        } else {
            txt
        });
    }
    for (j, call) in turn.tool_calls.iter().enumerate() {
        body = body.child(tool_card(t, i, j, call));
    }
    if let Some(e) = &turn.error {
        body = body.child(
            row()
                .key(format!("agent-turn-{i}-error"))
                .gap(6.0)
                .center_y()
                .child(icons::glyph("circle-x", 12.0, t.error))
                .child(
                    text(e.clone())
                        .font(TextStyle::new(12.0, 500.0))
                        .color(t.error)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }
    body
}

fn tool_card(t: &Theme, i: usize, j: usize, call: &AgentToolCallView) -> El {
    let (icon, tone) = match call.status.as_str() {
        "done" => ("circle-check", t.success),
        "failed" => ("circle-x", t.error),
        "pending" => ("clock", t.warning),
        _ => ("circle-dot", t.caret),
    };
    let mut r = row()
        .key(format!("agent-tool-{i}-{j}"))
        .w_full()
        .min_w(0.0)
        .h(30.0)
        .px(10.0)
        .gap(8.0)
        .radius(7.0)
        .center_y()
        .fill(t.chrome)
        .border(1.0, t.hairline)
        .child(icons::glyph(icon, 12.0, tone))
        .child(mono(call.name.clone(), t.text))
        .child(
            text(call.summary.clone())
                .font(TextStyle::new(11.5, 450.0))
                .color(t.muted)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    if !call.file_path.is_empty() {
        let path = call.file_path.clone();
        r = r.child(motion::quick(
            row()
                .key(format!("agent-tool-{i}-{j}-file"))
                .h(20.0)
                .px(6.0)
                .gap(4.0)
                .radius(5.0)
                .center_y()
                .min_w(0.0)
                .shrink()
                .hover_fill(t.raised)
                .label(format!("Open {}", call.file_path))
                .on_press(move |s: &mut UiState| {
                    s.host
                        .command(UiCommand::Agent(AgentStudioCmd::OpenFile(path.clone())));
                })
                .child(icons::glyph(
                    icons::file_icon(&call.file_path),
                    11.0,
                    t.accent,
                ))
                .child(
                    text(call.file_path.clone())
                        .font(TextStyle::new(10.5, 550.0).mono())
                        .color(t.accent)
                        .min_w(0.0)
                        .truncate_head(),
                ),
        ));
    }
    if call.duration_ms > 0 {
        r = r.child(mono(duration(call.duration_ms), t.dim));
    }
    r
}

/// `850ms`, `3.2s`, `1m 4s`.
pub(crate) fn duration(ms: u64) -> String {
    match ms {
        0..1_000 => format!("{ms}ms"),
        1_000..60_000 => format!("{:.1}s", ms as f64 / 1e3),
        _ => format!("{}m {}s", ms / 60_000, (ms % 60_000) / 1_000),
    }
}

fn file_pill(t: &Theme, k: usize, f: &AgentFilePill) -> El {
    let path = f.path.clone();
    motion::quick(
        row()
            .key(format!("agent-file-{k}"))
            .h(22.0)
            .px(8.0)
            .gap(5.0)
            .radius(6.0)
            .center_y()
            .fill(t.raised)
            .border(1.0, t.hairline)
            .hover_border(t.accent)
            .press_scale(0.97)
            .label(format!("Open {}", f.path))
            .help("Open in the editor")
            .on_press(move |s: &mut UiState| {
                s.host
                    .command(UiCommand::Agent(AgentStudioCmd::OpenFile(path.clone())));
            })
            .child(icons::glyph(icons::file_icon(&f.path), 11.0, t.accent))
            .child(
                text(f.path.clone())
                    .font(TextStyle::new(11.0, 550.0).mono())
                    .color(t.text)
                    .max_w(260.0)
                    .truncate_head(),
            )
            .child(mono(format!("+{}", f.added), t.success))
            .child(mono(format!("-{}", f.removed), t.error)),
    )
}

fn approval_card(t: &Theme, a: &AgentApprovalView) -> El {
    let button = |key: &'static str, label: &'static str, primary: bool, cmd: AgentStudioCmd| {
        motion::quick(
            el().key(key)
                .h(26.0)
                .px(12.0)
                .radius(6.0)
                .center()
                .fill(if primary { t.caret } else { t.raised })
                .border(1.0, if primary { t.caret } else { t.hairline_strong })
                .press_scale(0.97)
                .label(label)
                .on_press(move |s: &mut UiState| s.host.command(UiCommand::Agent(cmd.clone())))
                .child(
                    text(label)
                        .font(TextStyle::new(12.0, 650.0))
                        .color(if primary { t.on_caret } else { t.text }),
                ),
        )
    };
    row()
        .key("agent-approval")
        .w_full()
        .shrink_by(0.0)
        .px(18.0)
        .py(8.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .px(14.0)
                .py(10.0)
                .gap(12.0)
                .radius(9.0)
                .center_y()
                .fill(t.warning.alpha(0.08))
                .border(1.0, t.warning)
                .child(icons::glyph("alert", 15.0, t.warning))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(3.0)
                        .child(
                            text(a.summary.clone())
                                .key("agent-approval-summary")
                                .font(TextStyle::new(12.5, 650.0))
                                .color(t.text)
                                .min_w(0.0)
                                .truncate(),
                        )
                        .child(
                            text(a.command_or_path.clone())
                                .key("agent-approval-command")
                                .font(TextStyle::new(11.5, 550.0).mono())
                                .color(t.muted)
                                .min_w(0.0)
                                .truncate(),
                        ),
                )
                .child(button("agent-deny", "Deny", false, AgentStudioCmd::Deny))
                .child(button(
                    "agent-approve",
                    "Approve",
                    true,
                    AgentStudioCmd::Approve,
                )),
        )
}

fn composer(t: &Theme, v: &AgentStudioView) -> El {
    let c = &v.composer;
    let working = v.working();
    let provider = v.provider(&c.provider_id);
    let provider_label = provider.map_or_else(|| c.provider_id.clone(), |p| p.name.clone());
    let input_text = if c.text.is_empty() {
        text(if v.thread.is_some() {
            "Reply to the agent…"
        } else {
            "Describe a task for a new thread…"
        })
        .font(TextStyle::new(13.0, 450.0))
        .color(t.dim)
    } else {
        text(format!("{}▏", c.text))
            .font(TextStyle::new(13.0, 450.0))
            .color(t.text)
            .min_w(0.0)
            .wrap()
    };
    let input = el()
        .key("agent-composer-input")
        .w_full()
        .min_w(0.0)
        .min_h(40.0)
        .max_h(140.0)
        .px(12.0)
        .py(10.0)
        .child(input_text.key("agent-composer-text"));
    let send: El = if working {
        motion::quick(
            row()
                .key("agent-stop")
                .h(28.0)
                .px(12.0)
                .gap(6.0)
                .radius(7.0)
                .center_y()
                .fill(t.raised)
                .border(1.0, t.error)
                .press_scale(0.97)
                .label("Stop")
                .help_keys(vec!["alt".to_owned(), "s".to_owned()])
                .on_press(|s: &mut UiState| {
                    s.host.command(UiCommand::Agent(AgentStudioCmd::StopThread));
                })
                .child(icons::glyph("pause", 12.0, t.error))
                .child(small("Stop", t.error)),
        )
    } else {
        let ready = !c.text.trim().is_empty();
        motion::quick(
            row()
                .key("agent-send")
                .h(28.0)
                .px(12.0)
                .gap(6.0)
                .radius(7.0)
                .center_y()
                .fill(if ready { t.caret } else { t.raised })
                .border(1.0, if ready { t.caret } else { t.hairline })
                .press_scale(0.97)
                .label("Send")
                .help_keys(vec!["enter".to_owned()])
                .on_press(|s: &mut UiState| {
                    s.host.command(UiCommand::Agent(AgentStudioCmd::SendPrompt));
                })
                .child(icons::glyph(
                    "arrow-up-right",
                    12.0,
                    if ready { t.on_caret } else { t.dim },
                ))
                .child(
                    text("Send")
                        .font(TextStyle::new(12.0, 650.0))
                        .color(if ready { t.on_caret } else { t.dim }),
                ),
        )
    };
    let controls = row()
        .key("agent-composer-controls")
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .pb(8.0)
        .gap(6.0)
        .center_y()
        .child(button_pill(
            t,
            "agent-provider-pill",
            Some("bot"),
            provider_label,
            "Provider",
            v.provider_menu,
            AgentStudioCmd::ToggleProviderMenu,
        ))
        .child(button_pill(
            t,
            "agent-model-pill",
            None,
            if c.model.is_empty() {
                "default model".to_owned()
            } else {
                c.model.clone()
            },
            "Model",
            v.model_menu,
            AgentStudioCmd::ToggleModelMenu,
        ))
        .child(button_pill(
            t,
            "agent-runtime-pill",
            Some(match c.runtime {
                AgentRuntimeMode::Approval => "circle-help",
                AgentRuntimeMode::AutoEdit => "pencil",
                AgentRuntimeMode::Full => "sparkles",
            }),
            c.runtime.label().to_owned(),
            "Runtime mode (Tab)",
            c.runtime == AgentRuntimeMode::Full,
            AgentStudioCmd::CycleRuntimeMode,
        ))
        .child(button_pill(
            t,
            "agent-worktree-toggle",
            Some("git-branch"),
            "Isolated worktree".to_owned(),
            "Run new threads in their own zeile/… worktree",
            c.worktree,
            AgentStudioCmd::ToggleWorktree,
        ))
        .child(el().grow(1.0))
        .child(send);
    let mut box_ = col()
        .key("agent-composer")
        .w_full()
        .max_w(860.0)
        .min_w(0.0)
        .radius(10.0)
        .fill(t.raised)
        .border(1.0, t.hairline_strong)
        .child(input)
        .child(controls);
    if v.provider_menu {
        box_ = box_.child(provider_menu(t, v));
    } else if v.model_menu {
        box_ = box_.child(model_menu(t, v));
    }
    row()
        .key("agent-composer-dock")
        .w_full()
        .shrink_by(0.0)
        .px(24.0)
        .pt(8.0)
        .pb(14.0)
        .justify_center()
        .child(box_)
}

fn menu_item(
    t: &Theme,
    key: String,
    label: String,
    detail: String,
    on: bool,
    enabled: bool,
    cmd: AgentStudioCmd,
) -> El {
    let mut r = row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .px(10.0)
        .gap(8.0)
        .radius(6.0)
        .center_y()
        .fill(if on {
            t.accent_soft
        } else {
            Color::TRANSPARENT
        })
        .child(icons::glyph(
            if on { "check" } else { "dot" },
            12.0,
            if on { t.accent } else { t.dim },
        ))
        .child(
            text(label)
                .font(TextStyle::new(12.0, 600.0))
                .color(if enabled { t.text } else { t.dim })
                .shrink_by(0.0)
                .nowrap(),
        )
        .child(
            text(detail)
                .font(TextStyle::new(11.0, 450.0))
                .color(t.dim)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    if enabled {
        r = r
            .hover_fill(t.float)
            .on_press(move |s: &mut UiState| s.host.command(UiCommand::Agent(cmd.clone())));
    }
    r
}

fn provider_menu(t: &Theme, v: &AgentStudioView) -> El {
    let mut m = col()
        .key("agent-provider-menu")
        .w_full()
        .px(6.0)
        .pb(6.0)
        .gap(1.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline);
    for p in &v.providers {
        m = m.child(menu_item(
            t,
            format!("agent-provider-{}", p.id),
            p.name.clone(),
            format!("{} · {}", p.compliance, p.detail),
            p.id == v.composer.provider_id,
            p.available,
            AgentStudioCmd::SelectProvider(p.id.clone()),
        ));
    }
    m
}

fn model_menu(t: &Theme, v: &AgentStudioView) -> El {
    let mut m = col()
        .key("agent-model-menu")
        .w_full()
        .px(6.0)
        .pb(6.0)
        .gap(1.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline);
    let models = v
        .provider(&v.composer.provider_id)
        .map(|p| p.models.clone())
        .unwrap_or_default();
    if models.is_empty() {
        m = m.child(
            text("This provider picks its own default model")
                .key("agent-model-none")
                .font(TextStyle::new(11.5, 450.0))
                .color(t.dim)
                .px(10.0)
                .py(6.0),
        );
    }
    for model in models {
        m = m.child(menu_item(
            t,
            format!("agent-model-{model}"),
            model.clone(),
            String::new(),
            model == v.composer.model,
            true,
            AgentStudioCmd::SelectModel(model.clone()),
        ));
    }
    m
}

// ----- providers tab ---------------------------------------------------------------------

fn providers_tab(t: &Theme, v: &AgentStudioView) -> El {
    let ready = v.providers.iter().filter(|p| p.available).count();
    let mut list = col()
        .w_full()
        .max_w(860.0)
        .min_w(0.0)
        .px(24.0)
        .py(18.0)
        .gap(8.0)
        .child(
            text("Providers")
                .font(TextStyle::new(15.0, 700.0))
                .color(t.text),
        )
        .child(
            text(format!(
                "{ready} of {} ready. Zeile only drives agents through official CLIs, open ACP adapters, your own API keys, or local models. It never reuses a subscription session outside its own app.",
                v.providers.len()
            ))
            .key("agent-providers-summary")
            .font(TextStyle::new(12.0, 450.0))
            .color(t.muted)
            .min_w(0.0)
            .wrap(),
        );
    for p in &v.providers {
        list = list.child(
            row()
                .key(format!("agent-provider-row-{}", p.id))
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(9.0)
                .gap(10.0)
                .radius(8.0)
                .center_y()
                .fill(t.raised)
                .border(1.0, t.hairline)
                .child(
                    el().size(7.0, 7.0)
                        .radius(3.5)
                        .shrink_by(0.0)
                        .fill(if p.available { t.success } else { t.dim }),
                )
                .child(
                    text(p.name.clone())
                        .font(TextStyle::new(12.5, 650.0))
                        .color(t.text)
                        .w(150.0)
                        .shrink_by(0.0)
                        .truncate(),
                )
                .child(compliance_badge(
                    t,
                    &format!("agent-provider-row-{}-lane", p.id),
                    &p.compliance,
                ))
                .child(
                    text(p.detail.clone())
                        .font(TextStyle::new(11.5, 450.0).mono())
                        .color(if p.available { t.muted } else { t.warning })
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    col()
        .key("agent-providers")
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .items_center()
        .child(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> AgentStudioView {
        AgentStudioView {
            projects: vec![AgentProjectGroup {
                name: "zeile".into(),
                path: "/src/zeile".into(),
                active: true,
                threads: vec![
                    AgentThreadRow {
                        id: "a".into(),
                        selected: true,
                        ..AgentThreadRow::default()
                    },
                    AgentThreadRow {
                        id: "b".into(),
                        ..AgentThreadRow::default()
                    },
                ],
            }],
            composer: AgentComposer {
                text: "fix".into(),
                ..AgentComposer::default()
            },
            ..AgentStudioView::default()
        }
    }

    #[test]
    fn typing_edits_only_the_composer() {
        let v = view();
        assert_eq!(
            agent_key(&v, KeyInput::char('x')),
            Some(UiCommand::Agent(AgentStudioCmd::ComposerEdit(
                "fixx".into()
            )))
        );
        assert_eq!(
            agent_key(&v, KeyInput::new(LogicalKey::Backspace)),
            Some(UiCommand::Agent(AgentStudioCmd::ComposerEdit("fi".into())))
        );
        assert_eq!(
            agent_key(&v, KeyInput::new(LogicalKey::Enter)),
            Some(UiCommand::Agent(AgentStudioCmd::SendPrompt))
        );
        let shift_enter = KeyInput {
            shift: true,
            ..KeyInput::new(LogicalKey::Enter)
        };
        assert_eq!(
            agent_key(&v, shift_enter),
            Some(UiCommand::Agent(AgentStudioCmd::ComposerEdit(
                "fix\n".into()
            )))
        );
        assert_eq!(
            agent_key(&v, KeyInput::new(LogicalKey::Escape)),
            Some(UiCommand::Agent(AgentStudioCmd::Close))
        );
        assert_eq!(
            agent_key(&v, KeyInput::ctrl('p')),
            None,
            "global chords pass"
        );
        assert_eq!(
            agent_text(&v, "ü"),
            Some(UiCommand::Agent(AgentStudioCmd::ComposerEdit(
                "fixü".into()
            )))
        );
        let menus = AgentStudioView {
            provider_menu: true,
            ..view()
        };
        assert_eq!(
            agent_key(&menus, KeyInput::new(LogicalKey::Escape)),
            Some(UiCommand::Agent(AgentStudioCmd::CloseMenus))
        );
    }

    #[test]
    fn runtime_modes_cycle_and_durations_read_short() {
        let mut m = AgentRuntimeMode::Approval;
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.push(m.label());
            m = m.next();
        }
        assert_eq!(seen, ["Approval", "Auto-Edit", "Full"]);
        assert_eq!(m, AgentRuntimeMode::Approval);
        assert_eq!(duration(850), "850ms");
        assert_eq!(duration(3_200), "3.2s");
        assert_eq!(duration(64_000), "1m 4s");
        assert_eq!(view().thread_ids(), ["a", "b"]);
    }
}
