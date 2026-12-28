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
use zeile_protocol::{Part, PartState};

use crate::host::UiCommand;
use crate::icons;
use crate::metrics::STRIP_H;
use crate::motion;
use crate::option_key;
use crate::state::UiState;
use crate::style::{Look, Wear};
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
    pub output: String,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentField {
    Attachment,
    Search,
    /// Empty id adds a standalone ACP executable.
    Executable(String),
    Model,
    Project,
}

/// The Agent Studio as the host shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentStudioView {
    /// Short preview and whether automatic delivery has been paused.
    pub queued: Option<(String, bool)>,
    pub unread: std::collections::BTreeSet<String>,
    pub following_file: Option<String>,
    pub peers: Vec<(String, String)>,
    pub local_result: String,
    pub attachments: Vec<String>,
    pub stats: Vec<(String, String)>,
    pub catalog: ModelPicker,
    pub recent_first: bool,
    pub settled: bool,
    pub settled_count: usize,
    pub active_count: usize,
    pub collapsed: Vec<String>,
    pub hide_repot: bool,
    pub repot_count: usize,
    pub overrides: Vec<String>,
    pub field: Option<AgentField>,
    pub input: String,
    pub query: String,
    pub notice: String,
    pub draft_path: String,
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
    /// Whether the agent of this thread, or of the next one, may change the window.
    pub live: AgentLive,
    /// Side-by-side comparison of two threads, replacing the conversation while open.
    pub compare: Option<AgentCompareView>,
}

// ----- comparison model ------------------------------------------------------------------

/// One thread as a column of the comparison: read-only facts, no actions on the thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentCompareSide {
    pub id: String,
    pub title: String,
    pub project: String,
    pub branch: String,
    pub worktree: bool,
    pub provider: String,
    pub model: String,
    pub compliance: String,
    pub state: AgentThreadState,
    /// The newest assistant turn's text, empty when the agent has not replied.
    pub reply: String,
    /// That reply is still being written, so it may change.
    pub reply_streaming: bool,
    /// The newest error any turn reported.
    pub error: Option<String>,
    /// The newest assistant turn's duration, e.g. `14s`.
    pub duration: String,
    pub turns: usize,
    pub tool_calls: usize,
    pub failed_tools: usize,
    pub files: Vec<AgentFilePill>,
    pub added: usize,
    pub removed: usize,
    /// It waits on an approval (shown only; the comparison never answers it).
    pub pending_approval: bool,
}

impl AgentCompareSide {
    /// The column for `th`.
    #[must_use]
    pub fn from_detail(th: &AgentThreadDetail) -> Self {
        let last = th
            .turns
            .iter()
            .rposition(|x| x.role == AgentRole::Assistant);
        let reply_turn = last.map(|i| &th.turns[i]);
        let tool_calls = th.turns.iter().map(|x| x.tool_calls.len()).sum();
        let failed_tools = th
            .turns
            .iter()
            .flat_map(|x| &x.tool_calls)
            .filter(|c| c.status == "failed")
            .count();
        Self {
            id: th.id.clone(),
            title: th.title.clone(),
            project: th.project.clone(),
            branch: th.branch.clone(),
            worktree: th.worktree,
            provider: th.provider.clone(),
            model: th.model.clone(),
            compliance: th.compliance.clone(),
            state: th.state,
            reply: reply_turn
                .map(|x| x.text.trim().to_owned())
                .unwrap_or_default(),
            reply_streaming: reply_turn.is_some_and(|x| x.streaming)
                || matches!(th.state, AgentThreadState::Working),
            error: th.turns.iter().rev().find_map(|x| x.error.clone()),
            duration: reply_turn.map(|x| x.duration.clone()).unwrap_or_default(),
            turns: th.turns.len(),
            tool_calls,
            failed_tools,
            files: th.files.clone(),
            added: th.files.iter().map(|f| f.added).sum(),
            removed: th.files.iter().map(|f| f.removed).sum(),
            pending_approval: th.pending_approval.is_some(),
        }
    }

    /// `Claude Code · sonnet`.
    #[must_use]
    pub fn provider_label(&self) -> String {
        if self.model.is_empty() {
            self.provider.clone()
        } else {
            format!("{} · {}", self.provider, self.model)
        }
    }

    /// Still running: its reply and changes may move.
    #[must_use]
    pub fn in_flight(&self) -> bool {
        self.reply_streaming
            || matches!(
                self.state,
                AgentThreadState::Working | AgentThreadState::Approval
            )
    }
}

/// How a changed file differs between the two threads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AgentCompareChange {
    /// Both changed it by the same line counts.
    #[default]
    Same,
    /// Both changed it, by different line counts.
    Different,
    OnlyBaseline,
    OnlyOther,
}

impl AgentCompareChange {
    /// Compare edit counts only. Matching totals do not establish patch equality.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Same => "equal counts",
            Self::Different => "counts differ",
            Self::OnlyBaseline => "baseline only",
            Self::OnlyOther => "other only",
        }
    }
}

/// A file either thread changed, with each side's `(added, removed)` lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentCompareFile {
    pub path: String,
    pub baseline: Option<(usize, usize)>,
    pub other: Option<(usize, usize)>,
    pub change: AgentCompareChange,
}

/// Two threads side by side: a baseline and the thread compared against it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentCompareView {
    /// The baseline thread's id; set while its column is `None` it was deleted.
    pub baseline_id: String,
    /// The compared thread's id, empty until one is picked; set while its column is `None`
    /// it was deleted.
    pub other_id: String,
    pub baseline: Option<AgentCompareSide>,
    pub other: Option<AgentCompareSide>,
    /// Files either side changed, differing ones first, then by path.
    pub files: Vec<AgentCompareFile>,
    /// One line per meaningful difference, most important first.
    pub differences: Vec<String>,
}

impl AgentCompareView {
    /// A comparison of `baseline` (id `baseline_id`) and `other` (id `other_id`); a `None`
    /// detail with a non-empty id reads as a deleted thread.
    #[must_use]
    pub fn new(
        baseline_id: &str,
        baseline: Option<&AgentThreadDetail>,
        other_id: &str,
        other: Option<&AgentThreadDetail>,
    ) -> Self {
        let baseline = baseline.map(AgentCompareSide::from_detail);
        let other = other.map(AgentCompareSide::from_detail);
        let (files, differences) = match (&baseline, &other) {
            (Some(a), Some(b)) => {
                let files = compare_files(a, b);
                let differences = differences(a, b, &files);
                (files, differences)
            }
            _ => (Vec::new(), Vec::new()),
        };
        Self {
            baseline_id: baseline_id.to_owned(),
            other_id: other_id.to_owned(),
            baseline,
            other,
            files,
            differences,
        }
    }

    /// Both columns are present.
    #[must_use]
    pub fn ready(&self) -> bool {
        self.baseline.is_some() && self.other.is_some()
    }
}

fn compare_files(a: &AgentCompareSide, b: &AgentCompareSide) -> Vec<AgentCompareFile> {
    let mut counts = std::collections::BTreeMap::new();
    for file in &a.files {
        counts.entry(&file.path).or_insert((None, None)).0 = Some((file.added, file.removed));
    }
    for file in &b.files {
        counts.entry(&file.path).or_insert((None, None)).1 = Some((file.added, file.removed));
    }
    let mut files: Vec<AgentCompareFile> = counts
        .into_iter()
        .map(|(p, (x, y))| {
            let change = match (x, y) {
                (Some(x), Some(y)) if x == y => AgentCompareChange::Same,
                (Some(_), Some(_)) => AgentCompareChange::Different,
                (Some(_), None) => AgentCompareChange::OnlyBaseline,
                _ => AgentCompareChange::OnlyOther,
            };
            AgentCompareFile {
                path: p.to_owned(),
                baseline: x,
                other: y,
                change,
            }
        })
        .collect();
    files.sort_by_key(|f| f.change == AgentCompareChange::Same);
    files
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

fn differences(
    a: &AgentCompareSide,
    b: &AgentCompareSide,
    files: &[AgentCompareFile],
) -> Vec<String> {
    let mut out = Vec::new();
    if a.state != b.state {
        out.push(format!(
            "Status: {} vs {}",
            a.state.label(),
            b.state.label()
        ));
    }
    if a.provider_label() != b.provider_label() {
        out.push(format!(
            "Provider: {} vs {}",
            a.provider_label(),
            b.provider_label()
        ));
    }
    if a.error != b.error {
        match (&a.error, &b.error) {
            (Some(e), None) => out.push(format!("Only the baseline failed: {e}")),
            (None, Some(e)) => out.push(format!("Only the other thread failed: {e}")),
            _ => out.push("Both failed, with different errors".to_owned()),
        }
    }
    let ra: Vec<&str> = a
        .reply
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let rb: Vec<&str> = b
        .reply
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if a.reply.is_empty() != b.reply.is_empty() {
        out.push(if a.reply.is_empty() {
            "Only the other thread has a reply".to_owned()
        } else {
            "Only the baseline has a reply".to_owned()
        });
    } else if a.reply != b.reply {
        let mut available = std::collections::HashMap::new();
        for line in &rb {
            *available.entry(*line).or_insert(0usize) += 1;
        }
        let mut shared = 0;
        for line in &ra {
            if let Some(count) = available.get_mut(line)
                && *count > 0
            {
                *count -= 1;
                shared += 1;
            }
        }
        out.push(format!(
            "Replies differ: {} vs {}, {shared} shared",
            plural(ra.len(), "line"),
            plural(rb.len(), "line")
        ));
    }
    let count = |change| files.iter().filter(|f| f.change == change).count();
    let oa = count(AgentCompareChange::OnlyBaseline);
    let ob = count(AgentCompareChange::OnlyOther);
    if count(AgentCompareChange::Different) > 0 && (a.added, a.removed) == (b.added, b.removed) {
        out.push("Line counts differ by file".into());
    }
    if oa > 0 {
        out.push(format!("Only the baseline changed {}", plural(oa, "file")));
    }
    if ob > 0 {
        out.push(format!(
            "Only the other thread changed {}",
            plural(ob, "file")
        ));
    }
    if (a.added, a.removed) != (b.added, b.removed) {
        out.push(format!(
            "Lines: +{} -{} vs +{} -{}",
            a.added, a.removed, b.added, b.removed
        ));
    }
    if a.tool_calls != b.tool_calls {
        out.push(format!("Tool calls: {} vs {}", a.tool_calls, b.tool_calls));
    }
    if a.in_flight() || b.in_flight() {
        out.push("Still running: these results may change".to_owned());
    }
    if out.is_empty() {
        out.push("Replies and change counts match".to_owned());
    }
    out
}

impl AgentStudioView {
    /// A studio showing only `baseline` compared with `other`, for scenes and demos.
    #[must_use]
    pub fn compare_demo(baseline: AgentThreadDetail, other: AgentThreadDetail) -> Self {
        let row = |th: &AgentThreadDetail, selected: bool| AgentThreadRow {
            id: th.id.clone(),
            title: th.title.clone(),
            state: th.state,
            provider: th.provider.split(' ').next().unwrap_or_default().to_owned(),
            branch: if th.worktree {
                th.branch.clone()
            } else {
                String::new()
            },
            when: String::new(),
            selected,
        };
        let project = if baseline.project.is_empty() {
            "project".to_owned()
        } else {
            baseline.project.clone()
        };
        Self {
            projects: vec![AgentProjectGroup {
                name: project,
                path: String::new(),
                active: true,
                threads: vec![row(&baseline, false), row(&other, true)],
            }],
            compare: Some(AgentCompareView::new(
                &baseline.id,
                Some(&baseline),
                &other.id,
                Some(&other),
            )),
            thread: Some(other),
            ..Self::default()
        }
    }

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
    AttachFiles(Vec<std::path::PathBuf>),
    PasteImage(std::sync::Arc<[u8]>),
    RemoveAttachment(usize),
    InsertDraft(String),
    SuggestAction(String),
    PreviewCode(String),
    Local(String),
    GroupByProject(bool),
    ShowSettled(bool),
    Settle(String),
    ToggleProject(String),
    RefreshProviders,
    ToggleRepot,
    BeginField(AgentField),
    EditField(String),
    SubmitField,
    CancelField,
    ResetPath(String),
    SelectThread(String),
    /// A new thread in the active project.
    NewThread,
    /// A new thread in the project at this path.
    NewThreadIn(String),
    DeleteThread(String),
    /// Send the composer's text (to the selected thread, or a new one).
    SendPrompt,
    Steer,
    EditQueued,
    RemoveQueued,
    /// Stop the selected thread's turn.
    StopThread,
    SelectProvider(String),
    SelectModel(String),
    RefreshModels(bool),
    MarkModel(String),
    PrepareTrial(String),
    CycleEffort(String),
    DefaultModel(Option<String>),
    MoveModel(i32),
    FilterModels(String),
    ToggleFocusOnly,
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
    /// Let the agent of this thread, or of the next one, change the window, or stop it.
    SetLive(Option<zeile_protocol::live::LiveScope>),
    ToggleLiveMenu,
    /// Close the provider, model and Live menus.
    CloseMenus,
    /// Select the thread `delta` rows away in the rail.
    MoveThread(i32),
    /// Open the comparison with the selected thread as the baseline, or close it.
    ToggleCompare,
    /// Compare this thread against the baseline.
    CompareWith(String),
    /// Compare the thread `delta` rows away in the rail (skipping the baseline).
    CompareMove(i32),
    /// Make the compared thread the baseline and the baseline the compared one.
    SwapCompare,
    /// Close the comparison and open this thread's conversation.
    CompareOpen(String),
    /// Close the comparison and go back to the conversation.
    CloseCompare,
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
    if let Some(c) = &v.compare {
        return compare_key(c, key);
    }
    if v.field.is_some() {
        let mut input = v.input.clone();
        return match key.key {
            LogicalKey::Escape => agent(AgentStudioCmd::CancelField),
            LogicalKey::Enter => agent(AgentStudioCmd::SubmitField),
            LogicalKey::Backspace => {
                input.pop();
                agent(AgentStudioCmd::EditField(input))
            }
            LogicalKey::Char('u' | 'U') if key.ctrl => {
                agent(AgentStudioCmd::EditField(String::new()))
            }
            _ if key.ctrl || key.super_key || key.alt => None,
            _ => key
                .printable_char()
                .and_then(|ch| agent(AgentStudioCmd::EditField(format!("{input}{ch}")))),
        };
    }
    if v.model_menu && !key.ctrl && !key.super_key && !key.alt {
        use AgentStudioCmd::*;
        let mut q = v.catalog.query.clone();
        return match key.key {
            LogicalKey::Escape => agent(CloseMenus),
            LogicalKey::Up => agent(MoveModel(-1)),
            LogicalKey::Down => agent(MoveModel(1)),
            LogicalKey::PageUp => agent(MoveModel(-8)),
            LogicalKey::PageDown => agent(MoveModel(8)),
            LogicalKey::Home => agent(MoveModel(i32::MIN)),
            LogicalKey::End => agent(MoveModel(i32::MAX)),
            LogicalKey::Enter => {
                let rows = v.model_choices();
                rows.get(v.catalog.index.min(rows.len().saturating_sub(1)))
                    .map(|id| UiCommand::Agent(SelectModel(id.clone())))
            }
            LogicalKey::Backspace => {
                q.pop();
                agent(FilterModels(q))
            }
            _ => key
                .printable_char()
                .and_then(|c| agent(FilterModels(format!("{q}{c}")))),
        };
    }
    let menus = v.provider_menu || v.model_menu || v.live.menu;
    if key.alt && !key.ctrl && !key.super_key {
        return match key.key {
            LogicalKey::Char('m' | 'w' | 'a' | 'd' | 's' | 'e')
                if v.settled || v.show_providers =>
            {
                None
            }
            LogicalKey::Up | LogicalKey::Char('k') => agent(AgentStudioCmd::MoveThread(-1)),
            LogicalKey::Down | LogicalKey::Char('j') => agent(AgentStudioCmd::MoveThread(1)),
            LogicalKey::Char('r') if !v.show_providers && !v.settled => {
                agent(AgentStudioCmd::CycleEffort(v.composer.model.clone()))
            }
            LogicalKey::Char('l') if !v.show_providers && !v.settled => {
                agent(AgentStudioCmd::ToggleModelMenu)
            }
            LogicalKey::Enter if v.working() => agent(AgentStudioCmd::Steer),
            LogicalKey::Char('n') => agent(AgentStudioCmd::NewThread),
            LogicalKey::Char('/') => agent(AgentStudioCmd::BeginField(AgentField::Search)),
            LogicalKey::Char('x') if !v.show_providers => v
                .thread
                .as_ref()
                .and_then(|t| agent(AgentStudioCmd::Settle(t.id.clone()))),
            LogicalKey::Char('m') => agent(AgentStudioCmd::CycleRuntimeMode),
            LogicalKey::Char('e') if v.live.unavailable.is_empty() => {
                agent(AgentStudioCmd::SetLive(live::next(v.live.scope)))
            }
            // Opens the explanation.
            LogicalKey::Char('e') => agent(AgentStudioCmd::ToggleLiveMenu),
            LogicalKey::Char('w') if v.thread.is_none() => agent(AgentStudioCmd::ToggleWorktree),
            LogicalKey::Char('p') => agent(AgentStudioCmd::ToggleProviders),
            LogicalKey::Char('f') => agent(AgentStudioCmd::ToggleFollow),
            LogicalKey::Char('c') if !v.show_providers && v.thread.is_some() => {
                agent(AgentStudioCmd::ToggleCompare)
            }
            LogicalKey::Char('s') => agent(AgentStudioCmd::StopThread),
            LogicalKey::Char('a') if pending(v) => agent(AgentStudioCmd::Approve),
            LogicalKey::Char('d') if pending(v) => agent(AgentStudioCmd::Deny),
            _ => None,
        };
    }
    if (v.show_providers || v.settled) && key.key != LogicalKey::Escape {
        return None;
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

/// Keys while the comparison is open. It is read-only: nothing here edits the composer,
/// sends a prompt, or answers an approval.
fn compare_key(c: &AgentCompareView, key: KeyInput) -> Option<UiCommand> {
    if key.ctrl || key.super_key {
        return None;
    }
    let step = |d| agent(AgentStudioCmd::CompareMove(d));
    if key.alt {
        return match key.key {
            LogicalKey::Up | LogicalKey::Char('k') => step(-1),
            LogicalKey::Down | LogicalKey::Char('j') => step(1),
            LogicalKey::Char('c') => agent(AgentStudioCmd::CloseCompare),
            LogicalKey::Char('x') if c.ready() => agent(AgentStudioCmd::SwapCompare),
            _ => None,
        };
    }
    match key.key {
        LogicalKey::Escape | LogicalKey::Char('q') => agent(AgentStudioCmd::CloseCompare),
        LogicalKey::Up | LogicalKey::Char('k') | LogicalKey::Left | LogicalKey::Char('h') => {
            step(-1)
        }
        LogicalKey::Down | LogicalKey::Char('j') | LogicalKey::Right | LogicalKey::Char('l') => {
            step(1)
        }
        LogicalKey::Char('x' | 's') if c.ready() => agent(AgentStudioCmd::SwapCompare),
        LogicalKey::Enter | LogicalKey::Char('o') if c.other.is_some() => {
            agent(AgentStudioCmd::CompareOpen(c.other_id.clone()))
        }
        LogicalKey::Char('b') if c.baseline.is_some() => {
            agent(AgentStudioCmd::CompareOpen(c.baseline_id.clone()))
        }
        _ => None,
    }
}

/// Text an input method committed while the Agent Studio is open: it lands in the composer
/// (never while the read-only comparison is open).
#[must_use]
pub fn agent_text(v: &AgentStudioView, committed: &str) -> Option<UiCommand> {
    if committed.is_empty() || v.compare.is_some() {
        return None;
    }
    if v.field.is_some() {
        return agent(AgentStudioCmd::EditField(format!("{}{committed}", v.input)));
    }
    if v.model_menu {
        return agent(AgentStudioCmd::FilterModels(format!(
            "{}{committed}",
            v.catalog.query
        )));
    }
    if v.show_providers || v.settled {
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

mod input;
mod live;
mod markdown;
pub(crate) use input::pasted;
pub use live::AgentLive;

#[derive(Default)]
pub(crate) struct StudioUi {
    copy_source: Option<(String, String)>,
    pub(crate) phase: usize,
    edit: std::cell::RefCell<(String, rune::TextEdit)>,
    expanded: std::collections::BTreeSet<(String, usize, usize)>,
    stats: bool,
    formatting: bool,
    preview: bool,
    tools: bool,
    away: std::collections::BTreeSet<String>,
    show_peer_list: bool,
    show_rail: Option<bool>,
    replies: std::cell::RefCell<Replies>,
    /// The height the live bar takes above the composer.
    pub(crate) bar_room: std::cell::Cell<f32>,
}

/// The parsed messages of the thread on screen, by turn.
#[derive(Default)]
struct Replies {
    thread: String,
    turns: std::collections::BTreeMap<usize, markdown::Stream>,
}

/// Rows that take their place at once, unlike Rune's default easing.
fn still_rows() -> rune::GrowthSpec {
    rune::GrowthSpec {
        spring: rune::Spring::NONE,
        ..Default::default()
    }
}

impl Replies {
    /// The message of turn `i`. Rune asks for its groups as they come near the viewport.
    fn message(&mut self, t: &Theme, thread: &str, i: usize, source: &str, complete: bool) -> El {
        if self.thread != thread {
            self.thread = thread.to_owned();
            self.turns.clear();
        }
        let groups = self.turns.entry(i).or_default().groups(source);
        let key = format!("agent-turn-{i}-text");
        let (t, id) = (t.clone(), key.clone());
        let rows: std::rc::Rc<[(usize, f32)]> = groups.into();
        let (names, heights) = (rows.clone(), rows.clone());
        col()
            .key(key.clone())
            .w_full()
            .min_w(0.)
            .gap(7.)
            .growth(still_rows())
            .virtual_rows(
                rows.len(),
                120.,
                move |_: &UiState, n| format!("{id}-{}", names[n].0).into(),
                move |s: &UiState, n| {
                    let replies = s.studio_ui.replies.borrow();
                    match replies.turns.get(&i) {
                        Some(stream) => stream.group(&t, rows[n].0, &key, complete),
                        None => el(),
                    }
                    .arrives_whole()
                },
            )
            .virtual_row_estimates(move |_: &UiState, n| heights[n].1)
            .virtual_overscan(1.0, 0.5)
    }
}

fn offer_copy(s: &mut UiState, source: &str) {
    if let Some(thread) = s.host.agent_studio().and_then(|v| v.thread.as_ref()) {
        s.studio_ui.copy_source = Some((thread.id.clone(), source.to_owned()));
    }
}

/// `plain` is the theme without any rule, for questions of permission.
pub(crate) fn agent_studio(
    t: &Theme,
    plain: &Theme,
    v: &AgentStudioView,
    ui: &StudioUi,
    size: (f32, f32),
) -> El {
    let rail_visible = ui
        .show_rail
        .unwrap_or(size.0 >= if ui.stats { 1020. } else { 800. })
        || v.field == Some(AgentField::Search);

    let main = if v.show_providers {
        providers_tab(t, v)
    } else if let Some(c) = &v.compare {
        compare_canvas(t, c)
    } else {
        conversation(t, plain, v, ui, size.1)
    };
    col()
        .key("agent-studio")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.bg)
        .transition(Transition::opacity())
        .child(top_strip(t, v, rail_visible))
        .child(studio_input(t, v))
        .child(
            row()
                .key("agent-body")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .children(if rail_visible {
                    vec![rail(t, v), hairline_v(t, "agent-split")]
                } else {
                    vec![]
                })
                .child(main),
        )
}

fn studio_input(t: &Theme, v: &AgentStudioView) -> El {
    use AgentStudioCmd::*;
    let mut bar = col().w_full().shrink_by(0.0).fill(t.chrome);
    let input = t.look(Part::Input, Some(PartState::Focused));
    if let Some(field) = &v.field {
        let (hint, submit) = match field {
            AgentField::Attachment => ("Full path to an image, document or media file", "Attach"),
            AgentField::Search => ("Find a project, thread, branch or agent", "Filter"),
            AgentField::Model => ("Model ID, or leave empty for the default", "Use model"),
            AgentField::Project => ("Full path to a project folder", "New thread"),
            AgentField::Executable(id) if id.is_empty() => (
                "Trusted ACP executable name or full path, without arguments",
                "Add ACP",
            ),
            AgentField::Executable(_) => (
                "Agent executable name or full path, without arguments",
                "Save path",
            ),
        };
        bar = bar.child(
            row()
                .w_full()
                .px(14.0)
                .py(8.0)
                .center_y()
                .gap(8.0)
                .child(
                    row()
                        .key("agent-field")
                        .label(hint)
                        .role("textbox")
                        .min_w(0.0)
                        .grow(1.0)
                        .tall(30.0, &input)
                        .px(10.0)
                        .center_y()
                        .radius(6.0)
                        .border(1.0, t.accent)
                        .fill(t.bg)
                        .wear(&input)
                        .child(if v.input.is_empty() {
                            small(hint, t.muted).truncate()
                        } else {
                            mono(format!("{}▏", v.input), t.text).truncate().ink(&input)
                        }),
                )
                .child(button_pill(
                    t,
                    "agent-field-submit",
                    None,
                    submit.into(),
                    "Enter to confirm",
                    true,
                    SubmitField,
                ))
                .child(button_pill(
                    t,
                    "agent-field-cancel",
                    None,
                    "Cancel".into(),
                    "Escape to cancel",
                    false,
                    CancelField,
                )),
        );
    }
    if !v.notice.is_empty() {
        bar = bar.child(
            small(v.notice.clone(), t.warning)
                .px(14.0)
                .py(6.0)
                .truncate(),
        );
    }
    bar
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
    let look = t.look(Part::Badge, None);
    pill_in(t, key, icon, label, tone, &look).wear(&look)
}

/// The box and the words of a pill, before it wears `look`.
fn pill_in(
    t: &Theme,
    key: String,
    icon: Option<&str>,
    label: String,
    tone: Color,
    look: &Look,
) -> El {
    let mut r = row()
        .key(key)
        .tall(22.0, look)
        .px(8.0)
        .gap(5.0)
        .radius(6.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.raised)
        .border(1.0, t.hairline);
    if let Some(i) = icon {
        r = r.child(icons::glyph(i, 12.0, tone).ink(look));
    }
    r.child(
        text(label)
            .font(look.font(TextStyle::new(11.0, 600.0)))
            .color(tone)
            .ink(look)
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
    let look = t.look_on(Part::Button, on);
    motion::quick(
        pill_in(
            t,
            key.to_owned(),
            icon,
            label,
            if on { t.accent } else { t.muted },
            &look,
        )
        .fill(if on { t.accent_soft } else { t.raised })
        .border(1.0, if on { t.accent } else { t.hairline })
        .hover_border(t.hairline_strong)
        .press_scale(0.97)
        .wear(&look)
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
    let look = t.look(Part::Badge, None);
    row()
        .key(key.to_owned())
        .tall(20.0, &look)
        .px(7.0)
        .gap(4.0)
        .radius(5.0)
        .center_y()
        .shrink_by(0.0)
        .border(1.0, tone.alpha(0.55))
        .wear(&look)
        .help("Runs through the provider's own terms-of-service-safe channel")
        .child(icons::glyph("check", 11.0, tone).ink(&look))
        .child(
            text(lane.to_owned())
                .font(look.font(TextStyle::new(10.5, 650.0)))
                .color(tone)
                .ink(&look)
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

fn top_strip(t: &Theme, v: &AgentStudioView, rail_visible: bool) -> El {
    let threads: usize = v.projects.iter().map(|p| p.threads.len()).sum();
    let working = v
        .projects
        .iter()
        .flat_map(|p| &p.threads)
        .filter(|r| r.state == AgentThreadState::Working)
        .count();
    let approvals = v
        .projects
        .iter()
        .flat_map(|p| &p.threads)
        .filter(|r| r.state == AgentThreadState::Approval)
        .count();
    let activity = if approvals > 0 {
        format!("{approvals} awaiting approval · {working} working")
    } else {
        format!(
            "{threads} thread{} · {working} working",
            if threads == 1 { "" } else { "s" }
        )
    };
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
                .key("agent-toggle-rail")
                .role("button")
                .label("Toggle thread list")
                .help("Show or hide the thread list")
                .on_press(move |s: &mut UiState| s.studio_ui.show_rail = Some(!rail_visible))
                .child(icons::glyph("list-tree", 14.0, t.accent)),
        )
        .child(
            text("Agent Studio")
                .font(TextStyle::new(14.0, 700.0))
                .color(t.text)
                .nowrap(),
        )
        .child(
            small(activity, if approvals > 0 { t.warning } else { t.dim })
                .key("agent-activity")
                .min_w(0.0)
                .truncate(),
        );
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
    let close = t.look(Part::Button, None).square();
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
                .wear(&close)
                .label("Close Agent Studio")
                .help("Back to code")
                .help_keys(vec!["esc".to_owned()])
                .on_press(|s: &mut UiState| {
                    s.host.command(UiCommand::Agent(AgentStudioCmd::Close));
                })
                .child(icons::glyph("x", 14.0, t.muted).ink(&close)),
        ));
    row()
        .key("agent-top")
        .w_full()
        // Large buttons make the strip taller.
        .min_h(STRIP_H)
        .py(3.0)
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
    let look = t.look_on(Part::Button, on);
    motion::quick(
        el().key(key)
            .tall(22.0, &look)
            .px(10.0)
            .radius(6.0)
            .center()
            .fill(if on { t.float } else { Color::TRANSPARENT })
            .hover_fill(t.float)
            .wear(&look)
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
                    .font(look.font(TextStyle::new(11.5, if on { 650.0 } else { 500.0 })))
                    .color(if on { t.text } else { t.muted })
                    .ink(&look),
            ),
    )
}

fn follow_toggle(t: &Theme, on: bool) -> El {
    let look = t.look_on(Part::Button, on);
    motion::quick(
        row()
            .key("agent-follow")
            .tall(24.0, &look)
            .px(9.0)
            .gap(6.0)
            .radius(6.0)
            .center_y()
            .shrink_by(0.0)
            .fill(if on { t.agent.alpha(0.16) } else { t.raised })
            .border(1.0, if on { t.agent } else { t.hairline })
            .hover_border(t.hairline_strong)
            .wear(&look)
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
            .child(
                small("Follow Agent", if on { t.text } else { t.muted })
                    .font(look.font(TextStyle::new(11.0, 500.0)))
                    .ink(&look),
            ),
    )
}

// ----- rail ------------------------------------------------------------------------------

fn rail(t: &Theme, v: &AgentStudioView) -> El {
    let mut list = col().w_full().min_w(0.0).gap(2.0).px(8.0).py(8.0);
    let press = t.look(Part::Button, None);
    let new_thread = motion::quick(
        row()
            .key("agent-new-thread")
            .w_full()
            .tall(30.0, &press)
            .px(10.0)
            .gap(8.0)
            .radius(7.0)
            .center_y()
            .fill(t.raised)
            .border(1.0, t.hairline)
            .hover_border(t.hairline_strong)
            .press_scale(0.98)
            .wear(&press)
            .label("New Thread")
            .help("New thread in this project")
            .help_keys(option_key::alt_keys("n"))
            .on_press(|s: &mut UiState| {
                s.host.command(UiCommand::Agent(AgentStudioCmd::NewThread));
            })
            .child(icons::glyph("plus", 13.0, t.caret).ink(&press))
            .child(
                text("New Thread")
                    .font(press.font(TextStyle::new(12.0, 600.0)))
                    .color(t.text)
                    .ink(&press),
            )
            .child(el().grow(1.))
            .child(small(option_key::alt("N").replace('+', " "), t.dim).ink(&press)),
    );
    if v.projects.is_empty() {
        list = list.child(
            text(if v.settled {
                "No settled threads"
            } else {
                if v.catalog.focus_only {
                    "No agents running. Start a thread or choose All."
                } else {
                    "No matching projects or threads"
                }
            })
            .key("agent-rail-empty")
            .font(TextStyle::new(11.5, 450.0))
            .color(t.dim)
            .py(10.0),
        );
    }
    for (i, p) in v.projects.iter().enumerate() {
        if !v.recent_first || p.threads.is_empty() {
            list = list.child(project_header(t, i, p, v.collapsed.contains(&p.path)));
        }
        for r in &p.threads {
            list = list.child(thread_row(
                t,
                r,
                v.compare.as_ref(),
                v.unread.contains(&r.id),
            ));
        }
    }
    use AgentStudioCmd::*;
    let mut filters = col()
        .px(8.0)
        .pt(10.0)
        .gap(7.0)
        .shrink_by(0.0)
        .child(
            row()
                .gap(5.0)
                .wrap_for(&press)
                .child(button_pill(
                    t,
                    "agent-group-projects",
                    Some("folder"),
                    "Projects".into(),
                    "Group by project",
                    !v.recent_first,
                    GroupByProject(true),
                ))
                .child(button_pill(
                    t,
                    "agent-group-recent",
                    None,
                    "Recent".into(),
                    "All projects by latest activity",
                    v.recent_first,
                    GroupByProject(false),
                ))
                .child(button_pill(
                    t,
                    "agent-search",
                    Some("search"),
                    String::new(),
                    &format!("Find a project or thread ({})", option_key::alt("/")),
                    v.field == Some(AgentField::Search),
                    BeginField(AgentField::Search),
                )),
        )
        .child(
            row()
                .gap(5.0)
                .wrap_for(&press)
                .child(button_pill(
                    t,
                    "agent-active",
                    None,
                    "All".into(),
                    "Show active threads",
                    !v.settled && !v.catalog.focus_only,
                    if v.catalog.focus_only {
                        ToggleFocusOnly
                    } else {
                        ShowSettled(false)
                    },
                ))
                .child(button_pill(
                    t,
                    "agent-focus-only",
                    None,
                    "Running".into(),
                    "Show only running threads and pending approvals",
                    v.catalog.focus_only && !v.settled,
                    if v.catalog.focus_only && v.settled {
                        ShowSettled(false)
                    } else {
                        ToggleFocusOnly
                    },
                ))
                .child(button_pill(
                    t,
                    "agent-settled",
                    None,
                    "Settled".into(),
                    "View completed threads",
                    v.settled,
                    ShowSettled(true),
                )),
        );
    if v.compare.is_none() && !v.query.is_empty() {
        let mut search = row()
            .gap(4.0)
            .center_y()
            .wrap_for(&press)
            .child(button_pill(
                t,
                "agent-search-query",
                Some("search"),
                v.query.chars().take(17).collect(),
                &format!("Search all projects and threads ({})", option_key::alt("/")),
                v.field == Some(AgentField::Search),
                BeginField(AgentField::Search),
            ));
        search = search.child(button_pill(
            t,
            "agent-search-clear",
            Some("x"),
            String::new(),
            "Clear filter",
            false,
            CancelField,
        ));
        filters = filters.child(search);
    }
    col()
        .key("agent-rail")
        .child(filters.child(new_thread))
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

fn project_header(t: &Theme, i: usize, p: &AgentProjectGroup, collapsed: bool) -> El {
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
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .center_y()
                .gap(5.0)
                .h(20.0)
                .key(format!("agent-project-{i}-toggle"))
                .label(format!("Toggle {}", p.name))
                .on_press({
                    let path = path.clone();
                    move |s: &mut UiState| {
                        s.host
                            .command(UiCommand::Agent(AgentStudioCmd::ToggleProject(
                                path.clone(),
                            )))
                    }
                })
                .child(icons::glyph(
                    if collapsed {
                        "chevron-right"
                    } else {
                        "chevron-down"
                    },
                    11.0,
                    t.dim,
                ))
                .child(
                    text(p.name.clone())
                        .font(TextStyle::new(12.0, 650.0))
                        .color(if p.active { t.accent } else { t.muted })
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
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

/// A rail row. While `compare` is open, pressing it compares the thread against the
/// baseline (and the baseline row carries a `Base` tag) instead of selecting it.
fn thread_row(
    t: &Theme,
    r: &AgentThreadRow,
    compare: Option<&AgentCompareView>,
    unread: bool,
) -> El {
    let id = r.id.clone();
    let base = compare.is_some_and(|c| c.baseline_id == r.id);
    let selected = compare.map_or(r.selected, |c| c.other_id == r.id);
    let r = &AgentThreadRow {
        selected,
        ..r.clone()
    };
    let cmd = match compare {
        Some(_) if base => None,
        Some(_) => Some(AgentStudioCmd::CompareWith(id)),
        None => Some(AgentStudioCmd::SelectThread(id)),
    };
    let look = t.row_look(r.selected);
    let t = &*t.inside(look.now());
    let mut meta = row().gap(5.0).center_y().min_w(0.0);
    if !base && (r.state == AgentThreadState::Approval || unread) {
        let (label, tone) = if r.state == AgentThreadState::Approval {
            ("Needs approval", t.warning)
        } else {
            ("Unread", t.accent)
        };
        meta = meta.child(
            text(label)
                .key(format!("agent-attention-{}", r.id))
                .font(TextStyle::new(10., 700.))
                .color(tone)
                .nowrap()
                .shrink_by(0.),
        );
    }
    if base {
        meta = meta.child(
            el().key(format!("agent-thread-{}-base", r.id))
                .px(5.0)
                .h(15.0)
                .radius(4.0)
                .center()
                .shrink_by(0.0)
                .fill(t.accent_soft)
                .help("The comparison's baseline")
                .child(
                    text("Base")
                        .font(TextStyle::new(9.5, 700.0))
                        .color(t.accent)
                        .nowrap(),
                ),
        );
    }
    meta = meta.child(
        el().px(5.0)
            .h(15.0)
            .radius(4.0)
            .center()
            .shrink_by(0.0)
            .border(1.0, t.hairline_strong)
            .child(
                text(r.provider.clone())
                    .max_w(if unread || r.state == AgentThreadState::Approval {
                        62.
                    } else {
                        122.
                    })
                    .truncate()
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
    if !unread && r.state != AgentThreadState::Approval && !r.when.is_empty() {
        meta = meta.child(small(r.when.clone(), t.dim).ink(&look));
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
            .wear(&look)
            .label(format!("Thread {} ({})", r.title, r.state.label()))
            .on_press(move |s: &mut UiState| {
                if let Some(cmd) = &cmd {
                    s.host.command(UiCommand::Agent(cmd.clone()));
                }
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
                            .font(
                                look.font(TextStyle::new(
                                    12.0,
                                    if r.selected { 650.0 } else { 500.0 },
                                )),
                            )
                            .color(if r.selected { t.text } else { t.muted })
                            .ink(&look)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(meta),
            ),
    )
}

// ----- conversation ----------------------------------------------------------------------

fn conversation(t: &Theme, plain: &Theme, v: &AgentStudioView, ui: &StudioUi, height: f32) -> El {
    let mut main = col()
        .key("agent-main")
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0);
    match &v.thread {
        Some(th) => {
            main = main
                .child(thread_header(t, th, v.settled))
                .child(turn_stream(t, th, ui.bar_room.get()));
            if ui.away.contains(&th.id) {
                let id = th.id.clone();
                main = main.child(row().w_full().justify_center().child(
                    input::control(t, "agent-latest", "↓  Latest", true).on_press(
                        move |s: &mut UiState, tx: &mut rune::Tx| {
                            tx.scroll_to_bottom(format!("{TURNS_SCROLL}-{id}"));
                            s.studio_ui.away.remove(&id);
                        },
                    ),
                ));
            }
            if let Some(path) = &v.following_file {
                let target = path.clone();
                main = main.child(
                    row().w_full().justify_center().child(
                        input::control(
                            t,
                            "agent-follow-file",
                            &format!("Following {path}  ·  Open file"),
                            true,
                        )
                        .max_w(420.)
                        .truncate()
                        .help(path.clone())
                        .on_press(move |s: &mut UiState| {
                            s.host
                                .command(UiCommand::Agent(AgentStudioCmd::OpenFile(target.clone())))
                        }),
                    ),
                );
            }
            if let Some(a) = &th.pending_approval {
                main = main.child(approval_card(plain, a));
            }
        }
        None => main = main.child(empty_state(t, v, height)),
    }
    if !v.settled {
        if v.thread.is_none() {
            main = main.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .px(18.0)
                    .py(6.0)
                    .center_y()
                    .gap(8.0)
                    .child(button_pill(
                        t,
                        "agent-choose-project",
                        Some("folder"),
                        "Project".into(),
                        "Enter a different project path",
                        false,
                        AgentStudioCmd::BeginField(AgentField::Project),
                    ))
                    .child(
                        mono(v.draft_path.clone(), t.muted)
                            .key("agent-draft-path")
                            .help(v.draft_path.clone())
                            .min_w(0.0)
                            .truncate(),
                    ),
            );
        }
        main = main.child(composer(t, v, ui, height));
    }
    if ui.stats {
        let mut stats = col()
            .key("agent-usage")
            .w(204.)
            .h_full()
            .scroll(ScrollSpec::default())
            .fill(t.chrome)
            .px(14.)
            .py(16.)
            .gap(13.);
        for (i, (k, value)) in v.stats.iter().enumerate() {
            stats = stats.child(
                row()
                    .w_full()
                    .center_y()
                    .gap(5.)
                    .child(small(k.clone(), t.muted))
                    .child(el().grow(1.))
                    .child(
                        mono(value.clone(), if i == 0 { t.caret } else { t.text })
                            .min_w(0.)
                            .truncate(),
                    ),
            );
        }
        stats = stats
            .child(
                small(
                    "Completed turns only. Speed includes tool time and waits.",
                    t.dim,
                )
                .wrap(),
            )
            .child(
                input::control(t, "agent-stats-close", "Close", false)
                    .on_press(|s: &mut UiState| s.studio_ui.stats = false),
            );
        return row().grow(1.).min_w(0.).h_full().child(main).child(stats);
    }
    main
}

fn thread_header(t: &Theme, th: &AgentThreadDetail, settled: bool) -> El {
    let branch = if th.branch.is_empty() {
        th.project.clone()
    } else {
        format!("{} · {}", th.project, th.branch)
    };
    row()
        .key("agent-header")
        .w_full()
        .flex_wrap()
        .min_h(44.0)
        .py(8.0)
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
        .child(
            button_pill(
                t,
                "agent-compare",
                Some("split"),
                "Compare".to_owned(),
                "Compare this thread side by side with another",
                false,
                AgentStudioCmd::ToggleCompare,
            )
            .help_keys(option_key::alt_keys("c")),
        )
        .child(if settled {
            pill(
                t,
                "agent-provider-badge".into(),
                Some("bot"),
                format!("{} · {}", th.provider, th.model),
                t.muted,
            )
        } else {
            el()
        })
        .child(compliance_badge(t, "agent-compliance", &th.compliance))
        .child(
            if matches!(
                th.state,
                AgentThreadState::Working | AgentThreadState::Approval
            ) {
                el()
            } else {
                button_pill(
                    t,
                    "agent-settle",
                    Some("check"),
                    if settled { "Reopen" } else { "Settle" }.into(),
                    &format!(
                        "Move between active and settled without deleting history ({})",
                        option_key::alt("X")
                    ),
                    settled,
                    AgentStudioCmd::Settle(th.id.clone()),
                )
            },
        )
}

fn empty_state(t: &Theme, v: &AgentStudioView, height: f32) -> El {
    use AgentStudioCmd::*;
    let (heading, copy, button, action) = if v.settled {
        (
            "No settled threads",
            "Settle a finished conversation to keep it here with its history and worktree.",
            "Back to active",
            ShowSettled(false),
        )
    } else if !v.providers.iter().any(|p| p.available) {
        (
            "Connect a coding agent",
            "Choose an installed CLI or adapter. You can also use an API key or a local model.",
            "Set up providers",
            ToggleProviders,
        )
    } else {
        (
            "Start a thread",
            "Describe a task below or choose another project. The editor stays in your current workspace.",
            "Find a project",
            BeginField(AgentField::Search),
        )
    };
    // In a low window the heading and the button stay, and what still has no room scrolls.
    let low = height < 520.0;
    let says = col()
        .w_full()
        .grow(1.0)
        .shrink_by(0.0)
        .gap(if low { 6.0 } else { 10.0 })
        .center()
        .px(16.0)
        .children((!low).then(|| icons::glyph("bot", 28.0, t.dim)))
        .child(
            text(heading)
                .font(TextStyle::new(16.0, 650.0))
                .color(t.text),
        )
        .child(
            text(copy)
                .font(TextStyle::new(12.5, 450.0))
                .color(t.muted)
                .max_w(440.0)
                .wrap(),
        )
        .child(button_pill(
            t,
            "agent-empty-action",
            None,
            button.into(),
            button,
            true,
            action,
        ));
    col()
        .key("agent-empty")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(says)
}

fn shown_turn<'a>(
    s: &'a UiState,
    thread: &str,
    i: usize,
) -> Option<(&'a AgentThreadDetail, &'a AgentTurnView)> {
    let th = s.host.agent_studio()?.thread.as_ref()?;
    (th.id == thread).then_some(())?;
    Some((th, th.turns.get(i)?))
}

/// A low guess at a turn's height until it is laid out, for the scrollbar.
fn turn_height(turn: &AgentTurnView) -> f32 {
    40.0 + (turn.text.len() / 120) as f32 * 20.0 + turn.tool_calls.len() as f32 * 38.0
}

/// `bar_room` keeps the end of the thread out from under the live bar.
fn turn_stream(t: &Theme, th: &AgentThreadDetail, bar_room: f32) -> El {
    let mut stream = col()
        .w_full()
        .min_w(0.0)
        .max_w(860.0)
        .gap(14.0)
        .px(24.0)
        .pt(18.0)
        .pb(18.0 + bar_room);
    // Only the turns near the viewport are built, so a long history costs a frame nothing.
    let row_theme = t.clone();
    let shown = th.id.clone();
    let estimated = th.id.clone();
    stream = stream.child(
        col()
            .key("agent-turn-rows")
            .w_full()
            .min_w(0.0)
            .gap(14.0)
            .growth(still_rows())
            .virtual_rows(
                th.turns.len(),
                80.0,
                |_: &UiState, i| format!("agent-turn-{i}").into(),
                move |s: &UiState, i| match shown_turn(s, &shown, i) {
                    Some((th, turn)) => {
                        let waiting = th.pending_approval.is_some();
                        turn_card(&row_theme, i, turn, &th.id, &s.studio_ui, waiting)
                            .arrives_whole()
                    }
                    None => el(),
                },
            )
            .virtual_rows_append_only()
            .virtual_row_estimates(move |s: &UiState, i| {
                shown_turn(s, &estimated, i).map_or(80.0, |(_, turn)| turn_height(turn))
            })
            .virtual_row_estimates_version(th.turns.len())
            // The default also keeps at least 32 rows, and one reply can be very long.
            .virtual_overscan(1.0, 0.5),
    );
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
    let id = th.id.clone();
    col()
        .key(format!("{TURNS_SCROLL}-{id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: true })
        .on_scroll_tail_gap_if(36., move |s: &mut UiState, away| {
            if away {
                s.studio_ui.away.insert(id.clone())
            } else {
                s.studio_ui.away.remove(&id)
            }
        })
        .items_start()
        .child(row().w_full().justify_center().child(stream))
}

fn turn_card(
    t: &Theme,
    i: usize,
    turn: &AgentTurnView,
    thread: &str,
    ui: &StudioUi,
    waiting: bool,
) -> El {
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
                .children((0..3).map(|i| {
                    el().size(5., 5.)
                        .radius(2.5)
                        .fill(if i == ui.phase { t.caret } else { t.dim })
                }))
                .child(small(
                    if waiting {
                        "Awaiting approval"
                    } else {
                        "Working"
                    },
                    t.caret,
                )),
        );
    } else if !turn.duration.is_empty() {
        head = head.child(small(turn.duration.clone(), t.dim));
    }
    if !turn.streaming && !turn.text.is_empty() {
        let source_key = thread.to_owned();
        let source = turn.text.clone();
        head = head
            .child(el().grow(1.))
            .child(
                input::control(t, &format!("agent-copy-as-{i}"), "Copy as…", false)
                    .help("Right-click a single paragraph or block to copy just that part")
                    .on_press(move |s: &mut UiState| offer_copy(s, &source)),
            )
            .child(
                input::control(t, &format!("agent-copy-turn-{i}"), "Copy", false)
                    .help("Copy the original Markdown")
                    .on_press(move |s: &mut UiState, tx: &mut rune::Tx| {
                        if let Some(turn) = s
                            .host
                            .agent_studio()
                            .and_then(|v| v.thread.as_ref())
                            .filter(|th| th.id == source_key)
                            .and_then(|th| th.turns.get(i))
                        {
                            tx.copy(turn.text.clone());
                        }
                    }),
            );
    }
    let mut body = col()
        .key(format!("agent-turn-{i}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(head);
    if !turn.text.is_empty() || turn.streaming {
        let txt = ui.replies.borrow_mut().message(
            t,
            thread,
            i,
            &turn.text,
            !turn.streaming && turn.error.is_none() && turn.role == AgentRole::Assistant,
        );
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
        body = body.child(tool_card(t, i, j, call, thread, ui));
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

/// The name of a tool for people: `mcp__zeile__zeile_put` is `zeile put`.
fn tool_name(name: &str) -> String {
    let parts = name.strip_prefix("mcp__").and_then(|n| n.split_once("__"));
    parts.map_or_else(
        || tool_label(name),
        |(server, tool)| {
            let tool = tool.strip_prefix(server).unwrap_or(tool);
            tool_label(&format!("{server} {}", tool.trim_start_matches('_')))
        },
    )
}

fn tool_label(s: &str) -> String {
    let mut label = String::new();
    for word in s.split_whitespace() {
        let left = 240 - label.len();
        if left <= 1 {
            break;
        }
        if !label.is_empty() {
            label.push(' ');
        }
        label.push_str(&word[..word.floor_char_boundary(word.len().min(left - 1))]);
    }
    label
}
fn tool_card(
    t: &Theme,
    i: usize,
    j: usize,
    call: &AgentToolCallView,
    thread: &str,
    ui: &StudioUi,
) -> El {
    let identity = (thread.to_owned(), i, j);
    let expanded = ui.expanded.contains(&identity);
    let (icon, tone) = match call.status.as_str() {
        "done" | "completed" => ("circle-check", t.success),
        "failed" => ("circle-x", t.error),
        "pending" => ("clock", t.warning),
        _ => ("circle-dot", t.caret),
    };
    let mut r = row()
        .key(format!("agent-tool-{i}-{j}"))
        .clip_rounded(7.)
        .shrink_by(0.)
        .role("button")
        .label("Show command and output")
        .hover_fill(t.raised)
        .on_press(move |s: &mut UiState| {
            let set = &mut s.studio_ui.expanded;
            if !set.remove(&identity) {
                set.insert(identity.clone());
            }
        })
        .child(small(if expanded { "▾" } else { "▸" }, t.dim))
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
        .child(mono(tool_name(&call.name), t.text).max_w(112.).truncate())
        .child(
            text(tool_label(&call.summary))
                .key(format!("agent-tool-summary-{i}-{j}"))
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
                    text(tool_label(&call.file_path))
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
    if !expanded {
        return r;
    }
    let output = if call.output.is_empty() {
        "No output reported."
    } else {
        call.output.as_str()
    };
    let content = format!("{}\n{output}", call.summary);
    let copy = content.clone();
    let command = call.summary.clone();
    let result = call.output.clone();
    col().w_full().gap(4.).child(r).child(
        col()
            .key(format!("agent-output-{i}-{j}"))
            .w_full()
            .max_h(230.)
            .scroll(ScrollSpec::default())
            .fill(t.chrome)
            .radius(6.)
            .px(12.)
            .py(8.)
            .child(
                row()
                    .w_full()
                    .flex_wrap()
                    .gap(5.)
                    .shrink_by(0.)
                    .child(
                        input::control(
                            t,
                            &format!("agent-copy-command-{i}-{j}"),
                            "Copy command",
                            false,
                        )
                        .on_press(
                            move |_: &mut UiState, tx: &mut rune::Tx| tx.copy(command.clone()),
                        ),
                    )
                    .child(
                        input::control(
                            t,
                            &format!("agent-copy-output-{i}-{j}"),
                            "Copy output",
                            false,
                        )
                        .on_press(
                            move |_: &mut UiState, tx: &mut rune::Tx| tx.copy(result.clone()),
                        ),
                    )
                    .child(
                        input::control(t, &format!("agent-copy-{i}-{j}"), "Copy both", false)
                            .on_press(move |_: &mut UiState, tx: &mut rune::Tx| {
                                tx.copy(copy.clone())
                            }),
                    ),
            )
            .child(
                text(content)
                    .shrink_by(0.)
                    .font(TextStyle::new(12., 450.).mono())
                    .color(t.text)
                    .w_full()
                    .wrap(),
            ),
    )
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
    let look = t.look(Part::Button, None);
    motion::quick(
        row()
            .key(format!("agent-file-{k}"))
            .tall(22.0, &look)
            .px(8.0)
            .gap(5.0)
            .radius(6.0)
            .center_y()
            .fill(t.raised)
            .border(1.0, t.hairline)
            .hover_border(t.accent)
            .press_scale(0.97)
            .wear(&look)
            .label(format!("Open {}", f.path))
            .help("Open in the editor")
            .on_press(move |s: &mut UiState| {
                s.host
                    .command(UiCommand::Agent(AgentStudioCmd::OpenFile(path.clone())));
            })
            .child(icons::glyph(icons::file_icon(&f.path), 11.0, t.accent).ink(&look))
            .child(
                text(f.path.clone())
                    .font(look.font(TextStyle::new(11.0, 550.0).mono()))
                    .color(t.text)
                    .ink(&look)
                    .max_w(260.0)
                    .truncate_head(),
            )
            .child(mono(format!("+{}", f.added), t.success))
            .child(mono(format!("-{}", f.removed), t.error)),
    )
}

/// What the agent asks to do. It is a question of permission, so `t` is the theme without any
/// rule ([`UiState::plain_theme`]) and nothing can hide or disguise it.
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
        .justify_center()
        .shrink_by(0.0)
        .px(24.0)
        .py(8.0)
        .child(
            // Its own ground, so the words are readable on any background of a style.
            el().w_full()
                .min_w(0.0)
                .max_w(860.)
                .radius(9.0)
                .fill(t.bg)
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
                                .key(format!("agent-approval-text-{}", a.id))
                                .grow(1.0)
                                .w(0.)
                                .min_w(0.0)
                                .max_h(94.)
                                .scroll(ScrollSpec::default())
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
                                        .w_full()
                                        .wrap()
                                        .help(a.command_or_path.clone()),
                                ),
                        )
                        .child(button("agent-deny", "Deny", false, AgentStudioCmd::Deny))
                        .child(button(
                            "agent-approve",
                            "Approve",
                            true,
                            AgentStudioCmd::Approve,
                        )),
                ),
        )
}

fn composer(t: &Theme, v: &AgentStudioView, ui: &StudioUi, height: f32) -> El {
    let c = &v.composer;
    let working = v.working();
    let provider = v.provider(&c.provider_id);
    let provider_label = provider.map_or_else(|| c.provider_id.clone(), |p| p.name.clone());
    let input = input::field(t, v, ui);
    let press = t.look(Part::Button, None);
    let mut send = row().gap(6.).center_y();
    if working {
        if !pending(v)
            && !c.text.trim().is_empty()
            && v.attachments.is_empty()
            && (c.provider_id == "pi" || v.queued.is_none())
        {
            let pi = c.provider_id == "pi";
            send = send.child(
                input::control(
                    t,
                    "agent-steer",
                    if pi { "Steer" } else { "Stop + send" },
                    true,
                )
                .help(format!(
                    "{} · {}",
                    if pi {
                        "Steer Pi before the next model call"
                    } else {
                        "Interrupt the running turn and send a new one"
                    },
                    option_key::alt("Enter")
                ))
                .on_press(|s: &mut UiState| {
                    s.host.command(UiCommand::Agent(AgentStudioCmd::Steer))
                }),
            );
        }
        send = send.child(motion::quick(
            row()
                .key("agent-stop")
                .tall(28.0, &press)
                .px(12.0)
                .gap(6.0)
                .radius(7.0)
                .center_y()
                .fill(t.raised)
                .border(1.0, t.error)
                .press_scale(0.97)
                .wear(&press)
                .label("Stop")
                .help_keys(option_key::alt_keys("s"))
                .on_press(|s: &mut UiState| {
                    s.host.command(UiCommand::Agent(AgentStudioCmd::StopThread));
                })
                .child(icons::glyph("pause", 12.0, t.error).ink(&press))
                .child(
                    small("Stop", t.error)
                        .font(press.font(TextStyle::new(11.0, 500.0)))
                        .ink(&press),
                ),
        ));
    }
    if !working || v.queued.is_none() {
        let action = if working { "Queue" } else { "Send" };
        let ready = !c.text.trim().is_empty();
        send = send.child(motion::quick(
            row()
                .key(if working { "agent-queue" } else { "agent-send" })
                .tall(28.0, &press)
                .px(12.0)
                .gap(6.0)
                .radius(7.0)
                .center_y()
                .fill(if ready { t.caret } else { t.raised })
                .border(1.0, if ready { t.caret } else { t.hairline })
                .press_scale(0.97)
                .wear(&press)
                .label(action)
                .help(if working {
                    "Send after this turn succeeds"
                } else {
                    "Send now"
                })
                .help_keys(vec!["enter".to_owned()])
                .on_press(|s: &mut UiState| {
                    s.host.command(UiCommand::Agent(AgentStudioCmd::SendPrompt));
                })
                .child(
                    icons::glyph(
                        "arrow-up-right",
                        12.0,
                        if ready { t.on_caret } else { t.dim },
                    )
                    .ink(&press),
                )
                .child(
                    text(action)
                        .font(press.font(TextStyle::new(12.0, 650.0)))
                        .color(if ready { t.on_caret } else { t.dim })
                        .ink(&press),
                ),
        ));
    }
    let controls = row()
        .key("agent-composer-controls")
        .flex_wrap()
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
            "Choose a provider. Switching starts a new thread",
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
            if v.thread.is_none() {
                "Default model for new threads with this provider"
            } else {
                "Model for this thread"
            },
            v.model_menu,
            AgentStudioCmd::ToggleModelMenu,
        ))
        .children(v.catalog.can_adjust.then(|| {
            button_pill(
                t,
                "agent-effort",
                None,
                if v.catalog.effort.is_empty() {
                    "Auto".into()
                } else {
                    v.catalog.effort.clone()
                },
                &format!(
                    "Reasoning for future turns with this model · {}",
                    option_key::alt("R")
                ),
                false,
                AgentStudioCmd::CycleEffort(c.model.clone()),
            )
        }))
        .child(button_pill(
            t,
            "agent-runtime-pill",
            Some(match c.runtime {
                AgentRuntimeMode::Approval => "circle-help",
                AgentRuntimeMode::AutoEdit => "pencil",
                AgentRuntimeMode::Full => "sparkles",
            }),
            if c.provider_id == "pi" && c.runtime == AgentRuntimeMode::Approval {
                "Read only".into()
            } else {
                c.runtime.label().to_owned()
            },
            "Runtime mode (Tab)",
            c.runtime == AgentRuntimeMode::Full,
            AgentStudioCmd::CycleRuntimeMode,
        ))
        .child(live::switch(t, v))
        .child(if v.thread.is_none() {
            button_pill(
                t,
                "agent-worktree-toggle",
                Some("git-branch"),
                "Isolated worktree".to_owned(),
                "Run new threads in their own zeile/… worktree",
                c.worktree,
                AgentStudioCmd::ToggleWorktree,
            )
        } else {
            el()
        })
        .child(el().grow(1.0))
        .child(send);
    let mut box_ = col()
        .key("agent-composer")
        .max_h((height * 0.52).max(190.))
        .scroll(ScrollSpec::default())
        .w_full()
        .max_w(860.0)
        .min_w(0.0)
        .radius(10.0)
        .fill(t.raised)
        .border(1.0, t.hairline_strong)
        .focus_within_ring(1.5, 1., t.caret)
        .wear(&t.look(
            Part::Input,
            ui.edit.borrow().1.focused.then_some(PartState::Focused),
        ));
    if !v.model_menu
        && let Some((summary, paused)) = &v.queued
    {
        box_ = box_.child(
            row()
                .key("agent-queued")
                .w_full()
                .gap(6.)
                .center_y()
                .px(10.)
                .py(5.)
                .child(small(
                    if *paused { "Paused" } else { "Queued" },
                    if *paused { t.warning } else { t.accent },
                ))
                .child(
                    small(summary.clone(), t.text)
                        .min_w(0.)
                        .grow(1.)
                        .truncate()
                        .help(if *paused {
                            "Delivery paused. Edit to review before sending."
                        } else {
                            "Sends after this turn succeeds."
                        }),
                )
                .child(
                    input::control(t, "agent-edit-queued", "Edit", true).on_press(
                        |s: &mut UiState, tx: &mut rune::Tx| {
                            s.host.command(UiCommand::Agent(AgentStudioCmd::EditQueued));
                            tx.focus("agent-composer-text", true);
                        },
                    ),
                )
                .child(
                    input::control(t, "agent-remove-queued", "Remove", false).on_press(
                        |s: &mut UiState| {
                            s.host
                                .command(UiCommand::Agent(AgentStudioCmd::RemoveQueued))
                        },
                    ),
                ),
        );
    }
    if v.model_menu {
        box_ = box_.child(model_menu(t, v, height));
    } else {
        box_ = box_
            .children(live::reminder(t, v))
            .child(input)
            .child(controls);
        if v.provider_menu {
            box_ = box_.child(provider_menu(t, v));
        }
        if v.live.menu {
            box_ = box_.child(live::menu(t, v));
        }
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
    let look = t.row_look(on);
    let t = &*t.inside(look.now());
    let mut r = row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .tall(28.0, &look)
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
                .font(look.font(TextStyle::new(12.0, 600.0)))
                .color(if enabled { t.text } else { t.dim })
                .ink(&look)
                .min_w(0.)
                .truncate(),
        )
        .child(
            text(detail)
                .font(TextStyle::new(11.0, 450.0))
                .color(t.dim)
                .ink(&look)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    if enabled {
        r = r
            .hover_fill(t.float)
            .on_press(move |s: &mut UiState| s.host.command(UiCommand::Agent(cmd.clone())));
    }
    r.wear(&look)
}

fn provider_menu(t: &Theme, v: &AgentStudioView) -> El {
    let mut m = col()
        .key("agent-provider-menu")
        .max_h(245.0)
        .scroll(ScrollSpec::default())
        .w_full()
        .px(6.0)
        .pb(6.0)
        .gap(1.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline);
    for p in ordered_providers(v) {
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

mod catalog;
pub use catalog::ModelPicker;
use catalog::model_menu;

// ----- comparison ------------------------------------------------------------------------

/// A small pressable action in the comparison.
fn compare_button(
    t: &Theme,
    key: &str,
    icon: Option<&str>,
    label: &str,
    help: &str,
    keys: &[&str],
    cmd: AgentStudioCmd,
) -> El {
    button_pill(t, key, icon, label.to_owned(), help, false, cmd).help_keys(
        keys.iter()
            .map(|k| (*k).to_owned())
            .collect::<Vec<String>>(),
    )
}

fn compare_canvas(t: &Theme, c: &AgentCompareView) -> El {
    let mut actions = row()
        .key("agent-compare-actions")
        .gap(6.0)
        .center_y()
        .shrink_by(0.0)
        .child(compare_button(
            t,
            "agent-compare-prev",
            None,
            "↑ Prev",
            "Compare the previous thread",
            &["k"],
            AgentStudioCmd::CompareMove(-1),
        ))
        .child(compare_button(
            t,
            "agent-compare-next",
            None,
            "↓ Next",
            "Compare the next thread",
            &["j"],
            AgentStudioCmd::CompareMove(1),
        ));
    if c.ready() {
        actions = actions.child(compare_button(
            t,
            "agent-compare-swap",
            Some("refresh-cw"),
            "Swap",
            "Make the compared thread the baseline",
            &["x"],
            AgentStudioCmd::SwapCompare,
        ));
    }
    actions = actions.child(motion::quick(
        el().key("agent-compare-close")
            .size(24.0, 24.0)
            .radius(6.0)
            .center()
            .hover_fill(t.raised)
            .label("Close comparison")
            .help("Back to the conversation")
            .help_keys(vec!["esc".to_owned()])
            .on_press(|s: &mut UiState| {
                s.host
                    .command(UiCommand::Agent(AgentStudioCmd::CloseCompare));
            })
            .child(icons::glyph("x", 13.0, t.muted)),
    ));
    let header = row()
        .key("agent-compare-header")
        .w_full()
        .h(44.0)
        .shrink_by(0.0)
        .px(18.0)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(icons::glyph("split", 14.0, t.accent))
        .child(
            text("Compare threads")
                .key("agent-compare-title")
                .font(TextStyle::new(14.0, 650.0))
                .color(t.text)
                .nowrap(),
        )
        .child(
            small("Read-only: nothing here sends, edits, or approves", t.dim)
                .min_w(0.0)
                .shrink()
                .truncate(),
        )
        .child(el().grow(1.0))
        .child(actions);

    let mut body = col()
        .w_full()
        .min_w(0.0)
        .max_w(1200.0)
        .gap(14.0)
        .px(24.0)
        .py(18.0);
    if c.ready() {
        body = body.child(differences_card(t, c));
    }
    body = body.child(
        row()
            .key("agent-compare-columns")
            .w_full()
            .min_w(0.0)
            .gap(14.0)
            .items_start()
            .child(compare_column(
                t,
                "baseline",
                "Baseline",
                &c.baseline_id,
                c.baseline.as_ref(),
            ))
            .child(compare_column(
                t,
                "other",
                "Compared",
                &c.other_id,
                c.other.as_ref(),
            )),
    );
    if c.ready() && !c.files.is_empty() {
        body = body.child(files_table(t, c));
    }
    col()
        .key("agent-compare")
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(header)
        .child(
            col()
                .key("agent-compare-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .items_start()
                .child(row().w_full().justify_center().child(body)),
        )
}

fn differences_card(t: &Theme, c: &AgentCompareView) -> El {
    let mut card = col()
        .key("agent-compare-diffs")
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(10.0)
        .gap(5.0)
        .radius(9.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .child(small("Differences", t.dim));
    for (i, d) in c.differences.iter().enumerate() {
        card = card.child(
            row()
                .key(format!("agent-compare-diff-{i}"))
                .w_full()
                .min_w(0.0)
                .gap(7.0)
                .center_y()
                .child(
                    el().size(4.0, 4.0)
                        .radius(2.0)
                        .shrink_by(0.0)
                        .fill(t.accent),
                )
                .child(
                    text(d.clone())
                        .font(TextStyle::new(12.0, 500.0))
                        .color(t.text)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }
    card
}

/// One side of the comparison, or its empty or deleted state.
fn compare_column(
    t: &Theme,
    slot: &str,
    heading: &str,
    id: &str,
    side: Option<&AgentCompareSide>,
) -> El {
    let col_el = col()
        .key(format!("agent-compare-{slot}"))
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .px(14.0)
        .py(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.chrome)
        .border(
            1.0,
            if slot == "baseline" {
                t.accent.alpha(0.55)
            } else {
                t.hairline
            },
        );
    let head = row().gap(6.0).center_y().child(
        text(heading.to_uppercase())
            .font(TextStyle::new(10.5, 700.0))
            .color(if slot == "baseline" {
                t.accent
            } else {
                t.muted
            })
            .nowrap(),
    );
    let Some(sd) = side else {
        let (title, hint) = if id.is_empty() {
            (
                "Pick a thread to compare",
                "Press a thread in the rail, or j and k to step through them.",
            )
        } else {
            (
                "This thread was deleted",
                "Pick another thread from the rail, or close the comparison.",
            )
        };
        return col_el.child(head).child(
            col()
                .key(format!("agent-compare-{slot}-empty"))
                .w_full()
                .py(28.0)
                .gap(6.0)
                .center()
                .child(icons::glyph(
                    if id.is_empty() { "split" } else { "trash" },
                    22.0,
                    t.dim,
                ))
                .child(text(title).font(TextStyle::new(13.0, 650.0)).color(t.text))
                .child(
                    text(hint)
                        .font(TextStyle::new(11.5, 450.0))
                        .color(t.muted)
                        .max_w(320.0)
                        .wrap(),
                ),
        );
    };
    let open_id = sd.id.clone();
    let head = head.child(el().grow(1.0)).child(motion::quick(
        el().key(format!("agent-compare-{slot}-open"))
            .h(20.0)
            .px(8.0)
            .radius(5.0)
            .center()
            .hover_fill(t.raised)
            .label(format!("Open {}", sd.title))
            .help("Open this thread's conversation")
            .help_keys(vec![
                if slot == "baseline" { "b" } else { "enter" }.to_owned(),
            ])
            .on_press(move |s: &mut UiState| {
                s.host.command(UiCommand::Agent(AgentStudioCmd::CompareOpen(
                    open_id.clone(),
                )));
            })
            .child(small("Open", t.muted)),
    ));
    let title = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(status_dot(t, format!("agent-compare-{slot}-dot"), sd.state))
        .child(
            text(if sd.title.is_empty() {
                "Untitled thread".to_owned()
            } else {
                sd.title.clone()
            })
            .key(format!("agent-compare-{slot}-title"))
            .font(TextStyle::new(13.5, 650.0))
            .color(t.text)
            .min_w(0.0)
            .shrink()
            .truncate(),
        )
        .child(small(sd.state.label(), sd.state.tone(t)));
    let mut badges = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .flex_wrap()
        .gaps(6.0, 6.0)
        .child(pill(
            t,
            format!("agent-compare-{slot}-provider"),
            Some("bot"),
            sd.provider_label(),
            t.muted,
        ));
    if !sd.compliance.is_empty() {
        badges = badges.child(compliance_badge(
            t,
            &format!("agent-compare-{slot}-lane"),
            &sd.compliance,
        ));
    }
    if !sd.branch.is_empty() {
        badges = badges.child(pill(
            t,
            format!("agent-compare-{slot}-branch"),
            Some(if sd.worktree { "git-branch" } else { "folder" }),
            sd.branch.clone(),
            if sd.worktree { t.caret } else { t.muted },
        ));
    }
    let mut stats = format!(
        "{} · {} · +{} -{} in {}",
        plural(sd.turns, "turn"),
        plural(sd.tool_calls, "tool call"),
        sd.added,
        sd.removed,
        plural(sd.files.len(), "file")
    );
    if sd.failed_tools > 0 {
        stats.push_str(&format!(" · {} failed", sd.failed_tools));
    }
    if !sd.duration.is_empty() {
        stats.push_str(&format!(" · {}", sd.duration));
    }
    let mut out = col_el
        .child(head)
        .child(title)
        .child(badges)
        .child(small(stats, t.dim).key(format!("agent-compare-{slot}-stats")));
    if sd.in_flight() {
        out = out.child(
            row()
                .key(format!("agent-compare-{slot}-streaming"))
                .gap(5.0)
                .center_y()
                .child(el().size(5.0, 5.0).radius(2.5).fill(t.caret))
                .child(small(
                    if sd.pending_approval {
                        "Waiting on an approval; answer it in the conversation"
                    } else {
                        "Still running; the reply may change"
                    },
                    if sd.pending_approval {
                        t.warning
                    } else {
                        t.caret
                    },
                )),
        );
    }
    if let Some(e) = &sd.error {
        out = out.child(
            text(e.clone())
                .key(format!("agent-compare-{slot}-error"))
                .font(TextStyle::new(11.5, 550.0).mono())
                .color(t.error)
                .min_w(0.0)
                .wrap(),
        );
    }
    let reply = if sd.reply.is_empty() {
        text(if sd.in_flight() {
            "Waiting for the first reply…"
        } else {
            "No reply yet"
        })
        .font(TextStyle::new(12.0, 450.0))
        .color(t.dim)
    } else {
        text(sd.reply.clone())
            .font(TextStyle::new(12.5, 450.0))
            .color(t.text)
            .min_w(0.0)
            .wrap()
    };
    out.child(small("Final reply", t.dim)).child(
        col()
            .key(format!("agent-compare-{slot}-reply"))
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(10.0)
            .radius(8.0)
            .fill(t.raised)
            .border(1.0, t.hairline)
            .child(reply),
    )
}

fn counts_cell(t: &Theme, key: String, counts: Option<(usize, usize)>) -> El {
    let cell = row().key(key).w(96.0).shrink_by(0.0).gap(6.0).center_y();
    match counts {
        Some((a, r)) => cell
            .child(mono(format!("+{a}"), t.success))
            .child(mono(format!("-{r}"), t.error)),
        None => cell.child(mono("—", t.dim)),
    }
}

fn files_table(t: &Theme, c: &AgentCompareView) -> El {
    let mut table = col()
        .key("agent-compare-files")
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(10.0)
        .gap(4.0)
        .radius(9.0)
        .fill(t.chrome)
        .border(1.0, t.hairline)
        .child(
            row()
                .w_full()
                .gap(10.0)
                .child(small("Changed files", t.dim).grow(1.0).min_w(0.0))
                .child(small("Baseline", t.dim).w(96.0).shrink_by(0.0))
                .child(small("Compared", t.dim).w(96.0).shrink_by(0.0))
                .child(small("", t.dim).w(86.0).shrink_by(0.0)),
        );
    for (i, f) in c.files.iter().enumerate() {
        let tone = match f.change {
            AgentCompareChange::Same => t.dim,
            AgentCompareChange::Different => t.warning,
            AgentCompareChange::OnlyBaseline => t.accent,
            AgentCompareChange::OnlyOther => t.caret,
        };
        table = table.child(
            row()
                .key(format!("agent-compare-file-{i}"))
                .w_full()
                .min_w(0.0)
                .h(22.0)
                .gap(10.0)
                .center_y()
                .child(icons::glyph(icons::file_icon(&f.path), 11.0, t.accent))
                .child(
                    text(f.path.clone())
                        .font(TextStyle::new(11.0, 550.0).mono())
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate_head(),
                )
                .child(counts_cell(
                    t,
                    format!("agent-compare-file-{i}-baseline"),
                    f.baseline,
                ))
                .child(counts_cell(
                    t,
                    format!("agent-compare-file-{i}-other"),
                    f.other,
                ))
                .child(small(f.change.label(), tone).w(86.0).shrink_by(0.0)),
        );
    }
    table
}

// ----- providers tab ---------------------------------------------------------------------

fn ordered_providers(v: &AgentStudioView) -> impl Iterator<Item = &AgentProviderView> {
    v.providers
        .iter()
        .filter(|p| p.available)
        .chain(v.providers.iter().filter(|p| !p.available))
}

fn providers_tab(t: &Theme, v: &AgentStudioView) -> El {
    use AgentStudioCmd::*;
    let ready = v.providers.iter().filter(|p| p.available).count();
    let intro = format!(
        "{ready} of {} detected. Sign in through each CLI before use. Switching agents starts a new thread in the same project.",
        v.providers.len()
    );
    let project_hint = match (v.hide_repot, v.repot_count) {
        (true, _) => "Current and recent projects only".to_owned(),
        (false, 0) => "No extra projects yet. Check repot list --json and rescan.".to_owned(),
        (false, n) => format!("{n} additional projects · Choose Find project or thread to browse"),
    };
    let actions = row()
        .flex_wrap()
        .w_full()
        .center_y()
        .gap(7.0)
        .child(
            text("Providers")
                .font(TextStyle::new(17.0, 700.0))
                .color(t.text),
        )
        .child(el().grow(1.0))
        .child(button_pill(
            t,
            "agent-rescan",
            None,
            "Rescan".into(),
            "Check installed agents and projects again",
            false,
            RefreshProviders,
        ))
        .child(button_pill(
            t,
            "agent-find-models",
            None,
            "Find models".into(),
            "Query all detected providers. This starts trusted CLIs and temporary ACP sessions.",
            false,
            RefreshModels(true),
        ))
        .child(button_pill(
            t,
            "agent-add-acp",
            Some("plus"),
            "Add ACP".into(),
            "Add a trusted adapter that speaks ACP over standard input",
            true,
            BeginField(AgentField::Executable(String::new())),
        ));
    let projects = row()
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .center_y()
        .child(button_pill(
            t,
            "agent-repot",
            Some("folder"),
            if v.hide_repot {
                "Enable repot"
            } else {
                "repot on"
            }
            .into(),
            "Include projects from repot list --json",
            !v.hide_repot,
            ToggleRepot,
        ))
        .child(small(project_hint, t.muted).min_w(0.0).truncate());
    let mut list = col()
        .w_full()
        .max_w(880.0)
        .min_w(0.0)
        .px(20.0)
        .py(16.0)
        .gap(8.0)
        .child(actions)
        .child(
            text(intro)
                .key("agent-providers-summary")
                .font(TextStyle::new(12.0, 450.0))
                .color(t.muted)
                .wrap(),
        )
        .child(projects);
    let mut section = None;
    for p in ordered_providers(v) {
        if section != Some(p.available) {
            section = Some(p.available);
            list = list.child(
                small(
                    if p.available {
                        "DETECTED"
                    } else {
                        "SETUP NEEDED"
                    },
                    t.dim,
                )
                .pt(8.0),
            );
        }
        let mut actions = row().gap(5.0).center_y().flex_wrap();
        if let Some(msg) = v.catalog.status.get(&p.id) {
            actions = actions.child(
                small(msg.clone(), t.muted)
                    .max_w(188.)
                    .truncate()
                    .help(msg.clone()),
            );
        }
        if let Some(model) = v.catalog.defaults.get(&p.id).filter(|m| !m.is_empty()) {
            actions = actions.child(
                small(format!("Default · {model}"), t.accent)
                    .max_w(185.)
                    .truncate()
                    .help(model.clone()),
            );
        }
        if v.overrides.contains(&p.id) {
            actions = actions.child(button_pill(
                t,
                &format!("agent-reset-{}", p.id),
                None,
                if p.id.starts_with("acp:") {
                    "Remove"
                } else {
                    "Reset"
                }
                .into(),
                "Remove saved path",
                false,
                ResetPath(p.id.clone()),
            ));
        }
        if matches!(p.compliance.as_str(), "Open ACP" | "Official CLI") {
            actions = actions.child(button_pill(
                t,
                &format!("agent-path-{}", p.id),
                None,
                "Set path".into(),
                "Choose the exact executable",
                false,
                BeginField(AgentField::Executable(p.id.clone())),
            ));
        }
        if p.available {
            actions = actions.child(button_pill(
                t,
                &format!("agent-use-{}", p.id),
                None,
                if p.id == v.composer.provider_id {
                    "Selected"
                } else {
                    "Use"
                }
                .into(),
                "Use this provider for new threads",
                p.id == v.composer.provider_id,
                SelectProvider(p.id.clone()),
            ));
        }
        let detail = match p.id.as_str() {
            "pi" => format!("{} · Run /login in Pi · Read only by default", p.detail),
            "opencode" => format!("{} · opencode auth login · ACP", p.detail),
            _ => p.detail.clone(),
        };
        list = list.child(
            row()
                .key(format!("agent-provider-row-{}", p.id))
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(9.0)
                .gap(9.0)
                .center_y()
                .radius(8.0)
                .fill(t.raised)
                .border(1.0, t.hairline)
                .child(
                    el().size(7.0, 7.0)
                        .radius(3.5)
                        .shrink_by(0.0)
                        .fill(if p.available { t.success } else { t.dim }),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(3.0)
                        .child(
                            row()
                                .center_y()
                                .gap(8.0)
                                .min_w(0.0)
                                .child(
                                    text(p.name.clone())
                                        .font(TextStyle::new(13.0, 650.0))
                                        .color(t.text)
                                        .min_w(0.0)
                                        .truncate(),
                                )
                                .child(compliance_badge(
                                    t,
                                    &format!("agent-provider-row-{}-lane", p.id),
                                    &p.compliance,
                                )),
                        )
                        .child(small(detail.clone(), t.muted).help(detail).truncate()),
                )
                .child(actions),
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

    fn detail(id: &str, provider: &str, state: AgentThreadState, reply: &str) -> AgentThreadDetail {
        AgentThreadDetail {
            id: id.into(),
            title: format!("Thread {id}"),
            provider: provider.into(),
            model: "m".into(),
            state,
            turns: vec![
                AgentTurnView {
                    role: AgentRole::User,
                    text: "Fix the parser".into(),
                    ..AgentTurnView::default()
                },
                AgentTurnView {
                    role: AgentRole::Assistant,
                    text: reply.into(),
                    streaming: state == AgentThreadState::Working,
                    tool_calls: vec![AgentToolCallView {
                        status: "done".into(),
                        ..AgentToolCallView::default()
                    }],
                    ..AgentTurnView::default()
                },
            ],
            ..AgentThreadDetail::default()
        }
    }

    fn file(path: &str, added: usize, removed: usize) -> AgentFilePill {
        AgentFilePill {
            path: path.into(),
            added,
            removed,
        }
    }

    #[test]
    fn tools_of_a_server_are_named_for_people() {
        for (name, shown) in [
            ("mcp__zeile__zeile_put", "zeile put"),
            ("mcp__github__create_issue", "github create_issue"),
            ("mcp__odd", "mcp__odd"),
            ("Read", "Read"),
        ] {
            assert_eq!(tool_name(name), shown);
        }
    }

    #[test]
    fn a_long_thread_follows_the_reply_and_scrolls_back_to_every_turn() {
        const SCROLL: &str = "agent-turns-long";
        let mut th = detail("long", "Claude", AgentThreadState::Working, "");
        let turn = |n: usize| AgentTurnView {
            text: format!("Turn {n}\n\n{}", "A paragraph.\n\n".repeat(10 + n % 3 * 30)),
            ..AgentTurnView::default()
        };
        th.turns = (0..12).map(turn).collect();
        th.turns.push(AgentTurnView {
            text: "Newest".into(),
            streaming: true,
            ..AgentTurnView::default()
        });
        let mut host = crate::SimpleHost::new(zeile_core::Workspace::new());
        host.set_agent_studio(Some(AgentStudioView {
            thread: Some(th.clone()),
            ..view()
        }));
        let mut rt = crate::build_app(Box::new(host), crate::LaunchSpec::default())
            .headless_runtime((1280., 800.), rune::Env::new(true, 1.));
        let settle = |rt: &mut rune::Runtime<UiState>| {
            for _ in 0..5 {
                rt.frame(1. / 60.);
            }
        };
        settle(&mut rt);
        let offset = |rt: &rune::Runtime<UiState>| rt.scroll_offset_f64(SCROLL).unwrap().1;
        // The bottom of the text, if it is inside the transcript.
        let shown = |rt: &rune::Runtime<UiState>, want: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.text.as_deref() == Some(want) && e.visible[3] > 0.)
                .map(|e| e.rect[1])
        };
        let stream = |rt: &mut rune::Runtime<UiState>, th: &mut AgentThreadDetail, more: &str| {
            th.turns.last_mut().unwrap().text.push_str(more);
            let studio = AgentStudioView {
                thread: Some(th.clone()),
                ..view()
            };
            rt.update(|s, _| {
                let host = s.host_as_mut::<crate::SimpleHost>().unwrap();
                host.set_agent_studio(Some(studio));
            });
            settle(rt);
        };
        assert!(shown(&rt, "Newest").is_some(), "opens at the newest text");
        let paragraphs = |e: &rune::ElementInfo| e.text.as_deref() == Some("A paragraph.");
        let mounted = rt.elements().into_iter().filter(paragraphs).count();
        assert!(mounted < 200, "{mounted} of 480 paragraphs laid out");
        let before = offset(&rt);
        for n in 0..15 {
            stream(
                &mut rt,
                &mut th,
                &format!("\n\nReply {n}\n\n```\nlet n = {n};\n```"),
            );
            assert!(shown(&rt, &format!("Reply {n}")).is_some(), "follows {n}");
        }
        assert!(offset(&rt) > before + 600.);

        // A reader further up keeps their place while the reply goes on.
        let mut seen = std::collections::BTreeSet::new();
        for step in 0..400 {
            rt.wheel(700., 400., 500.);
            settle(&mut rt);
            for n in 0..12 {
                if shown(&rt, &format!("Turn {n}")).is_some() {
                    seen.insert(n);
                }
            }
            if step == 10 {
                let held = rt
                    .elements()
                    .into_iter()
                    .find_map(|e| {
                        let text = e.text.filter(|t| t.starts_with("Turn "))?;
                        Some((text, e.rect[1]))
                    })
                    .expect("a turn is mounted");
                stream(&mut rt, &mut th, "\n\nMore below");
                let place = |rt: &rune::Runtime<UiState>| {
                    let mut all = rt.elements().into_iter();
                    all.find(|e| e.text.as_ref() == Some(&held.0))
                        .map(|e| e.rect[1])
                };
                assert_eq!(place(&rt), Some(held.1));
            }
            if offset(&rt) <= 0. {
                break;
            }
        }
        assert_eq!(seen.len(), 12, "every turn can be read: {seen:?}");
        assert!(shown(&rt, "Turn 0").is_some_and(|y| y < 300.));
    }

    #[test]
    fn comparison_lists_replies_files_and_meaningful_differences() {
        let mut a = detail(
            "a",
            "Claude Code",
            AgentThreadState::Done,
            "Split the lexer.\nAll tests pass.",
        );
        a.files = vec![file("src/lexer.rs", 40, 12), file("src/lib.rs", 2, 1)];
        let mut b = detail(
            "b",
            "Codex CLI",
            AgentThreadState::Failed,
            "Split the lexer.\nTests fail.",
        );
        b.files = vec![
            file("src/lexer.rs", 38, 12),
            file("src/parse.rs", 9, 0),
            file("src/lib.rs", 2, 1),
        ];
        b.turns[1].error = Some("exit 101".into());
        let c = AgentCompareView::new("a", Some(&a), "b", Some(&b));
        assert!(c.ready());
        let base = c.baseline.as_ref().unwrap();
        assert_eq!(base.reply, "Split the lexer.\nAll tests pass.");
        assert_eq!((base.added, base.removed, base.tool_calls), (42, 13, 1));
        assert_eq!(c.other.as_ref().unwrap().error.as_deref(), Some("exit 101"));
        let changes: Vec<(&str, AgentCompareChange)> = c
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.change))
            .collect();
        assert_eq!(
            changes,
            [
                ("src/lexer.rs", AgentCompareChange::Different),
                ("src/parse.rs", AgentCompareChange::OnlyOther),
                ("src/lib.rs", AgentCompareChange::Same),
            ],
            "differing files come first"
        );
        assert_eq!(c.files[1].baseline, None);
        assert_eq!(c.files[1].other, Some((9, 0)));
        let d = c.differences.join("\n");
        for want in [
            "Status: Done vs Failed",
            "Provider: Claude Code · m vs Codex CLI · m",
            "Only the other thread failed: exit 101",
            "Replies differ: 2 lines vs 2 lines, 1 shared",
            "Only the other thread changed 1 file",
            "Lines: +42 -13 vs +49 -13",
        ] {
            assert!(d.contains(want), "{want} in {d}");
        }
        assert!(!d.contains("Still running"));

        // The same thread twice has nothing to report.
        let same = AgentCompareView::new("a", Some(&a), "a2", Some(&a));
        assert_eq!(same.differences, ["Replies and change counts match"]);
    }

    #[test]
    fn comparison_handles_empty_deleted_and_streaming_sides() {
        let a = detail("a", "Claude Code", AgentThreadState::Done, "Done.");
        let picking = AgentCompareView::new("a", Some(&a), "", None);
        assert!(!picking.ready());
        assert!(picking.differences.is_empty() && picking.files.is_empty());
        let deleted = AgentCompareView::new("a", Some(&a), "gone", None);
        assert_eq!(deleted.other_id, "gone");
        assert!(deleted.other.is_none());

        let mut live = detail("b", "Claude Code", AgentThreadState::Working, "");
        live.turns.truncate(1);
        let c = AgentCompareView::new("a", Some(&a), "b", Some(&live));
        let other = c.other.as_ref().unwrap();
        assert!(other.in_flight() && other.reply.is_empty());
        assert!(
            c.differences
                .iter()
                .any(|d| d == "Only the baseline has a reply")
        );
        assert!(c.differences.iter().any(|d| d.starts_with("Still running")));
    }

    #[test]
    fn comparison_keys_navigate_and_never_write() {
        let a = detail("a", "Claude Code", AgentThreadState::Done, "x");
        let mut b = detail("b", "Codex CLI", AgentThreadState::Approval, "y");
        b.pending_approval = Some(AgentApprovalView::default());
        let mut v = AgentStudioView::compare_demo(a, b);
        v.composer.text = "draft".into();
        let cmd = |v: &AgentStudioView, k: KeyInput| agent_key(v, k);
        let a = |c| Some(UiCommand::Agent(c));
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Escape)),
            a(AgentStudioCmd::CloseCompare)
        );
        assert_eq!(
            cmd(&v, KeyInput::char('j')),
            a(AgentStudioCmd::CompareMove(1))
        );
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Up)),
            a(AgentStudioCmd::CompareMove(-1))
        );
        assert_eq!(cmd(&v, KeyInput::char('x')), a(AgentStudioCmd::SwapCompare));
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Enter)),
            a(AgentStudioCmd::CompareOpen("b".into()))
        );
        assert_eq!(
            cmd(&v, KeyInput::char('b')),
            a(AgentStudioCmd::CompareOpen("a".into()))
        );
        let alt = |c: char| KeyInput {
            alt: true,
            ..KeyInput::char(c)
        };
        assert_eq!(cmd(&v, alt('c')), a(AgentStudioCmd::CloseCompare));
        // No composer edits, prompts, or approval answers while comparing.
        assert_eq!(cmd(&v, KeyInput::char('z')), None);
        assert_eq!(cmd(&v, KeyInput::new(LogicalKey::Backspace)), None);
        assert_eq!(cmd(&v, alt('a')), None);
        assert_eq!(cmd(&v, alt('d')), None);
        assert_eq!(cmd(&v, KeyInput::ctrl('p')), None, "global chords pass");
        assert_eq!(agent_text(&v, "ü"), None);

        // Picking: no swap or open until a thread is chosen.
        v.compare = Some(AgentCompareView::new("a", v.thread.as_ref(), "", None));
        assert_eq!(cmd(&v, KeyInput::char('x')), None);
        assert_eq!(cmd(&v, KeyInput::new(LogicalKey::Enter)), None);

        // Alt+C opens it from a conversation.
        let plain = AgentStudioView {
            thread: Some(AgentThreadDetail::default()),
            ..view()
        };
        assert_eq!(cmd(&plain, alt('c')), a(AgentStudioCmd::ToggleCompare));
        assert_eq!(
            cmd(&view(), alt('c')),
            None,
            "nothing to compare without a thread"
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
