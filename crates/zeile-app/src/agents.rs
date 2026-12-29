//! The full-canvas Agent Studio behind `space A` / `Ctrl+Shift+A`: multi-project,
//! multi-provider agent threads that run only through terms-of-service-safe lanes (the
//! vendor's own CLI, an open ACP adapter, the user's own API key, or a local model).
//!
//! Threads live in an [`AgentThreadStore`] (`~/.local/share/zeile/threads.db`, private to
//! the user) when Zeile runs interactively, and only in memory for tests and scenes.
//! Turns stream in as [`ServiceReply::AgentStream`] replies. The same threads and
//! providers reach Morrow plugins through `editor.agent_threads_json()` and
//! `editor.agent_providers_json()`, and the `agent_studio` sidebar answers approvals with
//! `editor.agent_control("approve" | "reject", thread_id, approval_id)`.
//!
//! [`ServiceReply::AgentStream`]: zeile_services::ServiceReply::AgentStream

mod access;
mod actions;
#[cfg(test)]
mod bench;
mod catalog;
mod lab;
mod live;
mod saver;
mod stats;
pub(crate) use stats::usage_report;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use zeile_core::Severity;
use zeile_protocol::{
    AgentApproval as ProtoApproval, AgentProvider, AgentThread as ProtoThread, AgentThreads,
    AgentToolCall as ProtoToolCall, AgentTurn as ProtoTurn, tos_safe_providers,
};
use zeile_services::{
    AgentApproval, AgentFileChange, AgentRunRequest, AgentStreamEvent, AgentThread,
    AgentThreadStore, AgentToolCall, AgentTurn, ProviderLane, ProviderStatus, RuntimeMode,
    ThreadStatus, create_thread_worktree, remove_thread_worktree,
};
use zeile_ui_rune::{
    AgentApprovalView, AgentCompareView, AgentComposer, AgentField, AgentFilePill, AgentLive,
    AgentProjectGroup, AgentProviderView, AgentRole, AgentRuntimeMode, AgentStudioCmd,
    AgentStudioView, AgentThreadDetail, AgentThreadRow, AgentThreadState, AgentToolCallView,
    AgentTurnView,
};

use crate::controller::Controller;
use crate::studio::now_ms;

/// Projects without threads listed in the rail, beyond the active one.
const MAX_IDLE_PROJECTS: usize = 8;
/// Characters of a prompt kept as a new thread's title.
const TITLE_CHARS: usize = 60;
/// Characters of the title kept in a worktree slug.
const SLUG_CHARS: usize = 32;

/// The lane label plugins and the studio show: `"Official API"` for the user's own key
/// (as `zeile_protocol::AGENT_PROVIDER_LANES` names it), with `BYOK` in the detail.
pub(crate) fn lane_label(lane: ProviderLane) -> &'static str {
    match lane {
        ProviderLane::OfficialCli => "Official CLI",
        ProviderLane::OpenAcp => "Open ACP",
        ProviderLane::OfficialApiByok => "Official API",
        ProviderLane::Local => "Local",
    }
}

/// The short badge of a provider in the rail.
pub(crate) fn provider_short(id: &str) -> String {
    match id {
        "claude" => "Claude",
        "codex" => "Codex",
        "gemini" => "Gemini",
        "opencode" => "OpenCode",
        "pi" => "Pi",
        "acp" => "ACP",
        "anthropic-api" => "Anthropic",
        "openai-api" => "OpenAI",
        "gemini-api" => "Gemini API",
        "openrouter" => "OpenRouter",
        "ollama" => "Ollama",
        other => other.strip_prefix("acp:").unwrap_or(other),
    }
    .to_owned()
}

/// One provider as `editor.agent_providers_json()` lists it.
pub(crate) fn provider_payload(p: &ProviderStatus) -> AgentProvider {
    let mut models = Vec::new();
    if !p.default_model.is_empty() {
        models.push(p.default_model.clone());
    }
    models.extend(p.models.iter().filter(|m| **m != p.default_model).cloned());
    let detail = if p.lane == ProviderLane::OfficialApiByok {
        if p.detail.is_empty() {
            "BYOK".to_owned()
        } else {
            format!("BYOK · {}", p.detail)
        }
    } else {
        p.detail.clone()
    };
    AgentProvider {
        id: p.id.clone(),
        name: p.name.clone(),
        lane: lane_label(p.lane).to_owned(),
        available: p.available,
        status: if p.available { "ready" } else { "missing" }.to_owned(),
        version: String::new(),
        models,
        default_model: p.default_model.clone(),
        detail,
    }
}

/// Every terms-of-service-safe provider, as plugins see them.
pub(crate) fn providers_payload(providers: &[ProviderStatus]) -> Vec<AgentProvider> {
    tos_safe_providers(providers.iter().map(provider_payload))
}

fn status_payload(status: ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Idle => "queued",
        ThreadStatus::Working => "running",
        ThreadStatus::WaitingApproval => "waiting",
        ThreadStatus::Done => "done",
        ThreadStatus::Failed => "failed",
    }
}

/// How long streamed text may wait for a tool call or the turn's end before it is saved.
const CHECKPOINT_SECS: f64 = 5.;

const PLUGIN_TURN_CHARS: usize = 400;

fn thread_payload(t: &AgentThread) -> ProtoThread {
    ProtoThread {
        id: t.id.clone(),
        task_id: String::new(),
        title: t.title.clone(),
        project: t.project_name.clone(),
        project_path: t.project_path.display().to_string(),
        provider: t.provider_id.clone(),
        model: t.model.clone(),
        status: status_payload(t.status).to_owned(),
        branch: t.branch.clone().unwrap_or_default(),
        worktree: t
            .worktree_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        turns: t
            .turns
            .iter()
            .map(|turn| ProtoTurn {
                id: turn.id.clone(),
                role: turn.role.clone(),
                text: turn.text.chars().take(PLUGIN_TURN_CHARS).collect(),
                tool_calls: turn
                    .tool_calls
                    .iter()
                    .map(|c| ProtoToolCall {
                        id: c.id.clone(),
                        name: c.name.clone(),
                        status: c.status.clone(),
                        summary: c.summary.clone(),
                        path: c.file_path.clone().unwrap_or_default(),
                    })
                    .collect(),
            })
            .collect(),
        pending_approvals: t
            .pending_approval
            .iter()
            .map(|a| ProtoApproval {
                id: a.id.clone(),
                kind: if a.command_or_path.contains('/') && !a.command_or_path.contains(' ') {
                    "edit"
                } else {
                    "command"
                }
                .to_owned(),
                summary: a.summary.clone(),
                detail: a.command_or_path.clone(),
            })
            .collect(),
    }
}

/// `editor.agent_threads_json()`: every thread, most recent first, cut to the ABI caps.
pub(crate) fn threads_payload(active: &str, threads: &[AgentThread]) -> AgentThreads {
    AgentThreads {
        active_thread_id: active.to_owned(),
        threads: threads.iter().map(thread_payload).collect(),
    }
    .capped()
}

fn runtime_to_ui(mode: RuntimeMode) -> AgentRuntimeMode {
    match mode {
        RuntimeMode::ApprovalRequired => AgentRuntimeMode::Approval,
        RuntimeMode::AutoAcceptEdits => AgentRuntimeMode::AutoEdit,
        RuntimeMode::FullAccess => AgentRuntimeMode::Full,
    }
}

fn runtime_from_ui(mode: AgentRuntimeMode) -> RuntimeMode {
    match mode {
        AgentRuntimeMode::Approval => RuntimeMode::ApprovalRequired,
        AgentRuntimeMode::AutoEdit => RuntimeMode::AutoAcceptEdits,
        AgentRuntimeMode::Full => RuntimeMode::FullAccess,
    }
}

fn state_of(status: ThreadStatus) -> AgentThreadState {
    match status {
        ThreadStatus::Idle => AgentThreadState::Idle,
        ThreadStatus::Working => AgentThreadState::Working,
        ThreadStatus::WaitingApproval => AgentThreadState::Approval,
        ThreadStatus::Done => AgentThreadState::Done,
        ThreadStatus::Failed => AgentThreadState::Failed,
    }
}

/// `now`, `5m`, `2h`, `3d`.
pub(crate) fn ago(then_ms: u64, now: u64) -> String {
    let secs = now.saturating_sub(then_ms) / 1000;
    match secs {
        0..60 => "now".to_owned(),
        60..3_600 => format!("{}m", secs / 60),
        3_600..86_400 => format!("{}h", secs / 3_600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// A worktree slug from a thread title: lowercase words joined by hyphens, then a short
/// unique suffix, so branches read like `zeile/fix-login-timeout-3f2a`.
pub(crate) fn worktree_slug(title: &str, id: &str) -> String {
    let mut words = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            words.push(c);
        } else if !words.ends_with('-') && !words.is_empty() {
            words.push('-');
        }
        if words.len() >= SLUG_CHARS {
            break;
        }
    }
    let words = words.trim_matches('-');
    let suffix: String = id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    match (words.is_empty(), suffix.is_empty()) {
        (true, true) => "thread".to_owned(),
        (true, false) => format!("thread-{suffix}"),
        (false, true) => words.to_owned(),
        (false, false) => format!("{words}-{suffix}"),
    }
}

/// What the Agent Studio holds.
pub(crate) struct AgentStudio {
    /// The private thread store; `None` keeps threads in memory (tests, scenes, or a store
    /// that could not open).
    store: Option<saver::Saver>,
    /// Threads with streamed text the store has not been given yet.
    unsaved: std::collections::BTreeSet<String>,
    last_checkpoint: f64,
    /// Every thread, most recent first.
    pub(crate) threads: Vec<AgentThread>,
    /// The terms-of-service-safe providers found on this machine.
    pub(crate) providers: Vec<ProviderStatus>,
    /// The selected thread, `""` for a new-thread draft.
    pub(crate) active: String,
    /// Where a new-thread draft will run, `None` for the open workspace.
    pub(crate) draft_project: Option<PathBuf>,
    pub(crate) composer: AgentComposer,
    pub(crate) open: bool,
    pub(crate) show_providers: bool,
    pub(crate) provider_menu: bool,
    pub(crate) model_menu: bool,
    catalog: catalog::Catalog,
    media: Vec<zeile_services::AgentAttachment>,
    live: live::Live,
    steering: BTreeMap<String, String>,
    trial: lab::Trial,
    access: Option<access::Scan>,
    queued: BTreeMap<String, FollowUp>,
    unread: std::collections::BTreeSet<String>,
    last_edit: Option<(String, String)>,
    /// Studio's Follow button tracks attributed edits even after the Studio closes.
    pub(crate) follow_thread_only: bool,
    last_clock: f64,
    media_drafts: BTreeMap<String, Vec<zeile_services::AgentAttachment>>,
    local_result: String,
    /// The view the UI reads while the studio is open.
    pub(crate) view: Option<AgentStudioView>,
    /// The read-only side-by-side comparison: `(baseline id, compared id)`, the compared
    /// id empty until one is picked. Ids may outlive their threads (shown as deleted).
    pub(crate) compare: Option<(String, String)>,
    pub(crate) prefs: zeile_services::AgentPreferences,
    settled: bool,
    collapsed: std::collections::BTreeSet<String>,
    field: Option<AgentField>,
    input: String,
    query: String,
    notice: String,
    drafts: BTreeMap<String, String>,
    seq: u64,
}

/// One explicitly queued follow-up per thread, kept in memory like a draft.
/// Never resolve the recipient or permissions from whichever composer is now open.
struct FollowUp {
    /// Goes out also when the turn before it was stopped.
    interrupt: bool,
    /// Typed into the Ask field.
    ask: bool,
    live: Option<zeile_protocol::live::LiveScope>,
    effort: String,
    text: String,
    media: Vec<zeile_services::AgentAttachment>,
    provider: String,
    binary: Option<PathBuf>,
    model: String,
    mode: RuntimeMode,
    paused: bool,
}

impl Drop for AgentStudio {
    fn drop(&mut self) {
        // The saver writes what it was given when it is dropped in turn.
        self.persist_streamed();
    }
}

impl std::fmt::Debug for AgentStudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentStudio")
            .field("persistent", &self.persistent())
            .field("threads", &self.threads.len())
            .field("providers", &self.providers.len())
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl Default for AgentStudio {
    fn default() -> Self {
        Self::new(None, false)
    }
}

impl AgentStudio {
    /// Load local preferences before discovery. Isolated controllers skip system probes.
    pub(crate) fn new(store: Option<AgentThreadStore>, system: bool) -> Self {
        let threads = store
            .as_ref()
            .and_then(|s| s.list_threads().ok())
            .unwrap_or_default();
        let prefs = store
            .as_ref()
            .and_then(|s| s.preferences().ok())
            .unwrap_or_default();
        let providers = if system {
            zeile_services::discover_with_paths(&prefs.paths)
        } else {
            Vec::new()
        };
        let mut studio = Self {
            prefs,
            settled: false,
            collapsed: Default::default(),
            field: None,
            input: String::new(),
            query: String::new(),
            notice: String::new(),
            live: Default::default(),
            steering: Default::default(),
            trial: Default::default(),
            access: None,
            queued: BTreeMap::new(),
            unread: Default::default(),
            last_edit: None,
            follow_thread_only: false,
            last_clock: 0.,
            drafts: BTreeMap::new(),
            store: store.map(saver::Saver::new),
            unsaved: Default::default(),
            last_checkpoint: 0.,
            threads,
            providers,
            active: String::new(),
            draft_project: None,
            composer: AgentComposer {
                worktree: false,
                ..AgentComposer::default()
            },
            open: false,
            show_providers: false,
            provider_menu: false,
            model_menu: false,
            catalog: Default::default(),
            media: vec![],
            media_drafts: BTreeMap::new(),
            local_result: String::new(),
            view: None,
            compare: None,
            seq: 0,
        };
        if let Some(t) = studio.threads.iter().find(|t| !t.settled) {
            studio.active = t.id.clone();
            studio.composer.provider_id = t.provider_id.clone();
            studio.composer.model = t.model.clone();
            studio.composer.runtime = runtime_to_ui(t.runtime_mode);
        } else {
            studio.default_provider();
        }
        studio
    }

    /// The store opened at `path`, `None` when it cannot open.
    pub(crate) fn open_store(path: &Path) -> Option<AgentThreadStore> {
        AgentThreadStore::open(path).ok()
    }

    /// Whether threads are written to disk.
    pub(crate) fn persistent(&self) -> bool {
        self.store.is_some()
    }

    /// Picks the first available provider (else Claude Code) for the composer.
    fn default_provider(&mut self) {
        if !self.active.is_empty()
            || self
                .providers
                .iter()
                .any(|p| p.available && p.id == self.composer.provider_id)
        {
            return;
        }
        let p = self
            .providers
            .iter()
            .find(|p| p.available && p.id == self.prefs.preferred_provider)
            .or_else(|| self.providers.iter().find(|p| p.available))
            .or_else(|| self.providers.first());
        self.composer.provider_id = p.map_or_else(|| "claude".to_owned(), |p| p.id.clone());
        self.composer.model = p.map(|p| self.preferred_model(p)).unwrap_or_default();
    }

    fn preferred_model(&self, p: &ProviderStatus) -> String {
        self.prefs
            .models
            .get(&p.id)
            .filter(|m| !m.is_empty())
            .unwrap_or(&p.default_model)
            .clone()
    }

    /// Replaces the providers (a fresh discovery, or a scene's fixed list).
    pub(crate) fn set_providers(&mut self, providers: Vec<ProviderStatus>) {
        self.providers = providers;
        self.default_provider();
    }

    pub(crate) fn thread(&self, id: &str) -> Option<&AgentThread> {
        self.threads.iter().find(|t| t.id == id)
    }

    pub(crate) fn thread_mut(&mut self, id: &str) -> Option<&mut AgentThread> {
        self.threads.iter_mut().find(|t| t.id == id)
    }

    /// Any thread has a turn streaming.
    pub(crate) fn any_working(&self) -> bool {
        self.threads
            .iter()
            .any(|t| t.status == ThreadStatus::Working)
    }

    /// Writes `id` to the store (no-op in memory) before returning the store's error. For
    /// changes the caller takes back when they cannot be saved; a turn in progress uses
    /// [`Self::persist_later`].
    pub(crate) fn persist(&self, id: &str) -> Result<(), String> {
        match (&self.store, self.thread(id)) {
            (Some(store), Some(t)) => store.save(t),
            _ => Ok(()),
        }
    }

    /// Hands a copy of `id` to the store's worker. A failure shows in the status line.
    fn persist_later(&mut self, id: &str) {
        self.unsaved.remove(id);
        if let (Some(store), Some(t)) = (&self.store, self.thread(id)) {
            store.save_later(t.clone());
        }
    }

    /// Hands over text that streamed in since the last tool call or turn end.
    fn persist_streamed(&mut self) {
        for id in std::mem::take(&mut self.unsaved) {
            self.persist_later(&id);
        }
    }

    /// Writes every pending change before returning. Must run before the process exits, which
    /// may happen without running destructors.
    pub(crate) fn flush(&mut self) {
        self.persist_streamed();
        if let Some(store) = &self.store {
            store.flush();
        }
    }

    /// Adds `thread` at the top and makes it the active one.
    pub(crate) fn insert(&mut self, thread: AgentThread) {
        self.active.clone_from(&thread.id);
        self.threads.retain(|t| t.id != thread.id);
        self.threads.insert(0, thread);
    }

    /// `text` for thread `id` once its running turn is over, `None` without that thread.
    fn follow_up(
        &self,
        id: &str,
        text: String,
        media: Vec<zeile_services::AgentAttachment>,
        ask: bool,
    ) -> Option<FollowUp> {
        let t = self.thread(id)?;
        Some(FollowUp {
            // Stopping holds back what waits already, so a wish that waits then came after.
            interrupt: ask,
            ask,
            live: self.live.scope(id),
            effort: self.effort(&t.provider_id, &t.model),
            text,
            provider: t.provider_id.clone(),
            binary: self.prefs.paths.get(&t.provider_id).cloned(),
            model: t.model.clone(),
            mode: t.runtime_mode,
            media,
            paused: false,
        })
    }

    fn next_id(&mut self) -> String {
        self.seq += 1;
        format!("th-{}-{}", now_ms(), self.seq)
    }

    fn provider(&self, id: &str) -> Option<&ProviderStatus> {
        self.providers.iter().find(|p| p.id == id)
    }

    /// Thread `t` as the conversation shows it.
    fn detail(&self, t: &AgentThread, root: &Path, branch: &str) -> AgentThreadDetail {
        let provider = self.provider(&t.provider_id);
        let compliance = provider.map_or_else(
            || "Official CLI".to_owned(),
            |p| lane_label(p.lane).to_owned(),
        );
        let last_assistant = t.turns.iter().rposition(|x| x.role == "assistant");
        AgentThreadDetail {
            id: t.id.clone(),
            title: t.title.clone(),
            project: t.project_name.clone(),
            branch: t.branch.clone().unwrap_or_else(|| {
                if t.project_path == root {
                    branch.to_owned()
                } else {
                    String::new()
                }
            }),
            worktree: t.worktree_path.is_some(),
            provider: provider.map_or_else(|| provider_short(&t.provider_id), |p| p.name.clone()),
            compliance,
            model: t.model.clone(),
            state: state_of(t.status),
            turns: t
                .turns
                .iter()
                .enumerate()
                .map(|(i, turn)| AgentTurnView {
                    role: match turn.role.as_str() {
                        "user" => AgentRole::User,
                        "system" => AgentRole::System,
                        _ => AgentRole::Assistant,
                    },
                    text: turn.text.clone(),
                    tool_calls: turn
                        .tool_calls
                        .iter()
                        .map(|c| AgentToolCallView {
                            output: c.output.clone(),
                            name: c.name.clone(),
                            summary: c.summary.clone(),
                            file_path: c.file_path.clone().unwrap_or_default(),
                            status: c.status.clone(),
                            duration_ms: c.duration_ms,
                        })
                        .collect(),
                    // A turn waiting on an approval is still in flight.
                    streaming: matches!(
                        t.status,
                        ThreadStatus::Working | ThreadStatus::WaitingApproval
                    ) && Some(i) == last_assistant,
                    error: turn.error.clone(),
                    duration: if turn.duration_ms > 0 {
                        zeile_duration(turn.duration_ms)
                    } else {
                        String::new()
                    },
                })
                .collect(),
            files: t
                .touched_files
                .iter()
                .map(|f| AgentFilePill {
                    path: f.path.clone(),
                    added: f.added,
                    removed: f.removed,
                })
                .collect(),
            pending_approval: t.pending_approval.as_ref().map(|a| AgentApprovalView {
                id: a.id.clone(),
                summary: a.summary.clone(),
                command_or_path: a.command_or_path.clone(),
            }),
        }
    }

    /// Thread ids in rail order (the open workspace's first, then by project).
    pub(crate) fn rail_ids(&self, view: Option<&AgentStudioView>) -> Vec<String> {
        match view {
            Some(v) => v.thread_ids().into_iter().map(str::to_owned).collect(),
            None => self.threads.iter().map(|t| t.id.clone()).collect(),
        }
    }

    /// The studio as the UI draws it.
    pub(crate) fn build_view(
        &self,
        root: &Path,
        branch: &str,
        projects: &[(String, PathBuf)],
        follow: bool,
    ) -> AgentStudioView {
        let now = now_ms();
        // Group threads by project, keeping the open workspace first.
        let mut groups: Vec<AgentProjectGroup> = Vec::new();
        let mut index: BTreeMap<PathBuf, usize> = BTreeMap::new();
        let mut add_group = |groups: &mut Vec<AgentProjectGroup>, name: String, path: &Path| {
            *index.entry(path.to_path_buf()).or_insert_with(|| {
                groups.push(AgentProjectGroup {
                    name,
                    path: path.display().to_string(),
                    active: path == root,
                    threads: Vec::new(),
                });
                groups.len() - 1
            })
        };
        let root_name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.display().to_string());
        let query = if self.field == Some(AgentField::Search) {
            &self.input
        } else {
            &self.query
        };
        let needle = query.trim().to_lowercase();
        let browsing = self.field == Some(AgentField::Search) || !needle.is_empty();
        let matches = |s: &str| needle.is_empty() || s.to_lowercase().contains(&needle);
        let mut threads: Vec<_> = self
            .threads
            .iter()
            .filter(|t| t.settled == self.settled)
            .collect();
        let open = threads.len();
        threads.sort_by_key(|t| {
            (
                t.status != ThreadStatus::WaitingApproval,
                std::cmp::Reverse(t.updated_ms),
            )
        });
        let focused = self.prefs.focus_only && !self.settled && !browsing;
        if focused {
            threads.retain(|t| {
                matches!(
                    t.status,
                    ThreadStatus::Working | ThreadStatus::WaitingApproval
                )
            });
        }
        let recent = self.prefs.recent_first;
        if !focused && !recent && !self.settled && matches(&root.to_string_lossy()) {
            add_group(&mut groups, root_name, root);
        }
        for t in threads {
            if !matches(&t.title)
                && !matches(&t.project_name)
                && !matches(&t.project_path.to_string_lossy())
                && !matches(&t.provider_id)
                && !matches(t.branch.as_deref().unwrap_or_default())
            {
                continue;
            }
            let name = if t.project_name.is_empty() {
                t.project_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                t.project_name.clone()
            };
            let i = if recent {
                groups.push(AgentProjectGroup {
                    name: name.clone(),
                    path: t.project_path.display().to_string(),
                    active: t.project_path == root,
                    threads: vec![],
                });
                groups.len() - 1
            } else {
                add_group(&mut groups, name.clone(), &t.project_path)
            };
            if !browsing
                && !recent
                && t.status != ThreadStatus::WaitingApproval
                && self.collapsed.contains(&groups[i].path)
            {
                continue;
            }
            groups[i].threads.push(AgentThreadRow {
                id: t.id.clone(),
                title: if t.title.is_empty() {
                    "Untitled thread".to_owned()
                } else {
                    t.title.clone()
                },
                state: state_of(t.status),
                provider: if recent {
                    format!("{name} · {}", provider_short(&t.provider_id))
                } else {
                    provider_short(&t.provider_id)
                },
                branch: t.branch.clone().unwrap_or_default(),
                when: ago(t.updated_ms, now),
                selected: t.id == self.active,
            });
        }
        let with_threads = groups.len();
        for (name, path) in projects {
            if focused || self.settled || (recent && !browsing) {
                break;
            }
            if !matches(name) && !matches(&path.to_string_lossy()) {
                continue;
            }
            if !browsing && groups.len() >= with_threads + MAX_IDLE_PROJECTS {
                break;
            }
            add_group(&mut groups, name.clone(), path);
        }
        let thread = self
            .thread(&self.active)
            .map(|t| self.detail(t, root, branch));
        let compare = self.compare.as_ref().map(|(base, other)| {
            let side = |id: &str| {
                self.thread(id)
                    .filter(|_| !id.is_empty())
                    .map(|t| self.detail(t, root, branch))
            };
            AgentCompareView::new(base, side(base).as_ref(), other, side(other).as_ref())
        });
        let mut view = AgentStudioView {
            unread: self.unread.clone(),
            following_file: self
                .last_edit
                .as_ref()
                .filter(|(id, _)| follow && *id == self.active)
                .map(|(_, path)| path.clone()),
            queued: self.queued.get(&self.active).map(|q| {
                let mut summary: String = q.text.chars().take(180).collect();
                if !q.media.is_empty() {
                    summary = format!("{} attached · {summary}", q.media.len());
                }
                (summary, q.paused)
            }),
            recent_first: recent,
            catalog: self.catalog_view(),
            stats: self.studio_stats(),
            peers: self
                .threads
                .iter()
                .filter(|t| !t.settled && t.id != self.active)
                .take(100)
                .map(|t| (t.id.clone(), format!("{} · {}", t.project_name, t.title)))
                .collect(),
            attachments: self.media.iter().map(|f| f.name.clone()).collect(),
            local_result: self.local_result.clone(),
            settled: self.settled,
            active_count: if focused {
                groups.iter().map(|g| g.threads.len()).sum()
            } else if self.settled {
                self.threads.len() - open
            } else {
                open
            },
            settled_count: if self.settled {
                open
            } else {
                self.threads.len() - open
            },
            collapsed: if browsing {
                vec![]
            } else {
                self.collapsed.iter().cloned().collect()
            },
            hide_repot: self.prefs.hide_repot,
            repot_count: 0,
            overrides: self.prefs.paths.keys().cloned().collect(),
            field: self.field.clone(),
            input: self.input.clone(),
            query: self.query.clone(),
            notice: self.notice.clone(),
            draft_path: self
                .draft_project
                .as_deref()
                .unwrap_or(root)
                .display()
                .to_string(),
            projects: groups,
            thread,
            providers: self
                .providers
                .iter()
                .map(|p| AgentProviderView {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    short: provider_short(&p.id),
                    compliance: lane_label(p.lane).to_owned(),
                    available: p.available,
                    detail: if p.lane == ProviderLane::OfficialApiByok {
                        format!("BYOK · {}", p.detail)
                    } else {
                        p.detail.clone()
                    },
                    models: p.models.clone(),
                })
                .collect(),
            composer: self.composer.clone(),
            follow_enabled: follow,
            show_providers: self.show_providers,
            provider_menu: self.provider_menu,
            model_menu: self.model_menu,
            live: self.live_view(),
            compare,
        };
        self.describe_model(&mut view);
        view
    }
}

/// `14s`, `1m 4s`.
fn zeile_duration(ms: u64) -> String {
    match ms {
        0..1_000 => format!("{ms}ms"),
        1_000..60_000 => format!("{}s", ms / 1_000),
        _ => format!("{}m {}s", ms / 60_000, (ms % 60_000) / 1_000),
    }
}

/// Puts `call` into the newest assistant turn, replacing an earlier report of it.
fn upsert_tool_call(turn: &mut AgentTurn, call: AgentToolCall) {
    match turn
        .tool_calls
        .iter_mut()
        .find(|c| !call.id.is_empty() && c.id == call.id)
    {
        Some(existing) => *existing = call,
        None => turn.tool_calls.push(call),
    }
}

/// What thread `t` waits for, when that is still `id`. An empty `id` means whatever it is.
pub(crate) fn thread_approval<'a>(
    t: &'a AgentThread,
    id: &str,
) -> Result<&'a zeile_services::AgentApproval, String> {
    let Some(pending) = &t.pending_approval else {
        return Err("nothing waits for approval".to_owned());
    };
    if !id.is_empty() && pending.id != id {
        return Err(format!("approval `{id}` is no longer pending"));
    }
    Ok(pending)
}

/// The newest assistant turn of `t`, appended when the last turn is someone else's.
fn assistant_turn(t: &mut AgentThread) -> &mut AgentTurn {
    if t.turns.last().is_none_or(|x| x.role != "assistant") {
        t.turns.push(AgentTurn {
            id: format!("{}-a{}", t.id, t.turns.len()),
            role: "assistant".to_owned(),
            ts_ms: now_ms(),
            ..AgentTurn::default()
        });
    }
    let last = t.turns.len() - 1;
    &mut t.turns[last]
}

impl Controller {
    /// Whether turns start real provider processes: only in the interactive editor, never
    /// in scenes or tests.
    pub(crate) fn agents_live(&self) -> bool {
        !self.offline && self.opts.system
    }

    /// `space A`, `Ctrl+Shift+A`, the strip's Agent button.
    pub(crate) fn toggle_agent_studio(&mut self) {
        if !self.agents.open && self.toggle_replacement(crate::replacements::Surface::AgentStudio) {
            return;
        }
        if self.agents.open {
            self.close_agent_studio();
        } else {
            self.open_agent_studio();
        }
    }

    pub(crate) fn open_agent_studio(&mut self) {
        self.close_overlay();
        self.close_git_workbench();
        self.close_settings();
        self.ws.keymap_mut().reset_pending();
        if self.agents_live() {
            self.rescan_agents();
        }
        if self.opts.system && !self.studio.projects_scanned {
            self.refresh_projects();
        }
        self.agents.open = true;
        self.refresh_agent_view();
        self.bump();
    }

    pub(crate) fn close_agent_studio(&mut self) {
        if self.agents.open {
            self.agents.open = false;
            self.agents.field = None;
            self.agents.notice.clear();
            self.agents.provider_menu = false;
            self.agents.model_menu = false;
            self.agents.live.menu = false;
            self.agents.compare = None;
            self.agents.view = None;
            self.bump();
        }
    }

    // Expensive history and catalog projections change on events. Only the
    // relative timestamps need a periodic refresh when Studio is idle.
    pub(crate) fn refresh_agent_clock(&mut self, now: f64) {
        if let Some(e) = self.agents.store.as_ref().and_then(|s| s.take_error()) {
            self.status(Severity::Warning, format!("agent threads: {e}"));
        }
        // A long answer without tool calls would otherwise be lost whole in a crash.
        if (now - self.agents.last_checkpoint).abs() >= CHECKPOINT_SECS {
            self.agents.last_checkpoint = now;
            self.agents.persist_streamed();
        }
        if self.agents.open && (now - self.agents.last_clock).abs() >= 15. {
            self.agents.last_clock = now;
            self.refresh_agent_view();
        }
    }

    /// Rebuilds the view the UI reads (only while the studio is open).
    pub(crate) fn refresh_agent_view(&mut self) {
        self.check_ask_target();
        if !self.agents.open {
            self.agents.view = None;
            return;
        }
        let projects: Vec<(String, PathBuf)> = self
            .studio
            .projects
            .iter()
            .map(|p| (p.name.clone(), PathBuf::from(&p.path)))
            .collect();
        if !self.agents.show_providers && self.agents.compare.is_none() {
            self.agents.unread.remove(&self.agents.active);
        }
        let mut view = self.agents.build_view(
            &self.root,
            &self.branch,
            &projects,
            self.studio.agent.follow_enabled,
        );
        view.repot_count = self
            .studio
            .projects
            .iter()
            .filter(|p| p.source == "repot")
            .count();
        if self.agents.view.as_ref() != Some(&view) {
            self.agents.view = Some(view);
            self.bump();
        }
    }

    /// Keys reach here while the studio is open only as Ctrl or Super chords the composer
    /// did not claim. Only the editor's global commands run (the palette, pickers, quit,
    /// the studio toggle); nothing edits the buffer hidden underneath.
    pub(crate) fn global_studio_key(&mut self, key: zeile_core::KeyInput) -> bool {
        use zeile_core::{CommandId, KeyAction, KeyTrie};
        let found = self.ws.keymap().lookup(self.ws.mode(), &[key]).cloned();
        match found {
            Some(KeyTrie::Leaf(KeyAction::Command(cmd)))
                if cmd.is_host_command() || matches!(cmd, CommandId::Quit) =>
            {
                self.others_key = self.ws.keymap().bound_by_others(self.ws.mode(), key);
                self.run_command(cmd);
                true
            }
            _ => false,
        }
    }

    fn rescan_agents(&mut self) {
        let providers = zeile_services::discover_with_paths(&self.agents.prefs.paths);
        self.replace_discovery(providers);
    }

    fn save_agent_preferences(
        &mut self,
        prefs: zeile_services::AgentPreferences,
    ) -> Result<(), String> {
        if let Some(store) = &self.agents.store {
            store.save_preferences(&prefs)?;
        }
        self.agents.prefs = prefs;
        Ok(())
    }

    fn submit_agent_field(&mut self) -> Result<(), String> {
        let a = &self.agents;
        let input = a.input.trim().to_owned();
        match a.field.clone() {
            None => return Ok(()),
            Some(AgentField::Attachment) => self.add_files(vec![input.into()])?,
            Some(AgentField::Search) => self.agents.query = input,
            Some(AgentField::Model) => {
                if !input.is_empty() && !zeile_services::valid_model_id(&input) {
                    return Err("Enter a model ID without spaces".into());
                }
                self.choose_agent_model(input);
            }
            Some(AgentField::Project) => {
                let path = PathBuf::from(input);
                if !path.is_absolute() || !path.is_dir() {
                    return Err("Enter the full path to a project folder".into());
                }
                self.agent_draft(Some(path.canonicalize().map_err(|e| e.to_string())?));
            }
            Some(AgentField::Executable(mut id)) => {
                let path = zeile_services::resolve_agent_binary(&input)?;
                let mut prefs = a.prefs.clone();
                if id.is_empty() {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    if name.len() > 64
                        || !name
                            .chars()
                            .all(|c| c.is_alphanumeric() || "._- ".contains(c))
                    {
                        return Err("Choose an adapter with a short, plain filename".into());
                    }
                    id = format!("acp:{name}");
                    if prefs.paths.contains_key(&id) {
                        return Err("Adapter already added. Use Set path to change it.".into());
                    }
                }
                prefs.paths.insert(id, path);
                self.save_agent_preferences(prefs)?;
                self.rescan_agents();
            }
        }
        self.agents.field = None;
        Ok(())
    }

    // Keep unsent text scoped to the conversation or the draft's project.
    fn swap_agent_draft(&mut self, new_key: String) {
        let a = &mut self.agents;
        let key = if a.active.is_empty() {
            format!(
                "draft:{}",
                a.draft_project.as_deref().unwrap_or(&self.root).display()
            )
        } else {
            a.active.clone()
        };
        a.local_result.clear();
        if !a.media.is_empty() {
            a.media_drafts
                .insert(key.clone(), std::mem::take(&mut a.media));
        }
        a.media = a.media_drafts.remove(&new_key).unwrap_or_default();
        let text = std::mem::take(&mut a.composer.text);
        if !text.is_empty() {
            a.drafts.insert(key, text);
        }
        a.composer.text = a.drafts.remove(&new_key).unwrap_or_default();
        a.show_providers = false;
        a.field = None;
        a.model_menu = false;
        a.provider_menu = false;
        a.live.drop_draft();
    }

    fn agent_draft(&mut self, project: Option<PathBuf>) {
        let path = project
            .as_deref()
            .unwrap_or(&self.root)
            .display()
            .to_string();
        self.swap_agent_draft(format!("draft:{path}"));
        let a = &mut self.agents;
        a.compare = None;
        a.active.clear();
        a.settled = false;
        a.query.clear();
        a.collapsed.remove(&path);
        a.draft_project = project;
        a.composer.runtime = AgentRuntimeMode::Approval;
        a.composer.provider_id.clear();
        a.default_provider();
    }

    fn choose_agent_model(&mut self, mut model: String) {
        if !model.is_empty() && !zeile_services::valid_model_id(&model) {
            self.agents.notice = "Invalid model ID".into();
            return;
        }
        if self.agents.active.is_empty() {
            let mut prefs = self.agents.prefs.clone();
            let id = &self.agents.composer.provider_id;
            if model.is_empty() {
                prefs.models.remove(id);
                model = self
                    .agents
                    .provider(id)
                    .map(|p| p.default_model.clone())
                    .unwrap_or_default();
            } else {
                prefs.models.insert(id.clone(), model.clone());
            }
            if let Err(e) = self.save_agent_preferences(prefs) {
                self.agents.notice = e;
                return;
            }
        }
        let a = &mut self.agents;
        let id = a.active.clone();
        if let Some(t) = a.thread_mut(&id) {
            let old = std::mem::replace(&mut t.model, model.clone());
            if let Err(e) = a.persist(&id) {
                if let Some(t) = a.thread_mut(&id) {
                    t.model = old;
                }
                a.notice = e;
                return;
            }
        }
        a.composer.model = model;
        a.model_menu = false;
    }

    fn show_agent_list(&mut self, settled: bool) {
        self.agents.query.clear();
        self.agents.field = None;
        self.agents.show_providers = false;
        self.agents.compare = None;
        self.agents.settled = settled;
        if let Some(t) = self
            .agents
            .threads
            .iter()
            .filter(|t| {
                t.settled == settled
                    && (settled
                        || !self.agents.prefs.focus_only
                        || matches!(
                            t.status,
                            ThreadStatus::Working | ThreadStatus::WaitingApproval
                        ))
            })
            .max_by_key(|t| {
                (
                    t.id == self.agents.active,
                    t.status == ThreadStatus::WaitingApproval,
                    t.updated_ms,
                )
            })
        {
            self.select_agent_thread(&t.id.clone());
        } else {
            self.agent_draft(None);
            self.agents.settled = settled;
        }
    }

    fn settle_agent(&mut self, id: &str) {
        let Some(t) = self.agents.thread_mut(id) else {
            return;
        };
        if t.pending_approval.is_some()
            || matches!(
                t.status,
                ThreadStatus::Working | ThreadStatus::WaitingApproval
            )
        {
            self.agents.notice = "Finish or stop the turn before settling this thread.".into();
            return;
        }
        t.settled = !t.settled;
        let settled = t.settled;
        if let Err(e) = self.agents.persist(id) {
            if let Some(t) = self.agents.thread_mut(id) {
                t.settled = !settled;
            }
            self.agents.notice = e;
        } else if !settled {
            self.agents.query.clear();
            self.select_agent_thread(id);
        } else {
            self.end_agent_live(id);
            if self.agents.active == id {
                self.show_agent_list(false);
            }
        }
    }

    /// An action from the studio.
    pub(crate) fn agent_command(&mut self, cmd: AgentStudioCmd) {
        if matches!(
            &cmd,
            AgentStudioCmd::SelectModel(_)
                | AgentStudioCmd::MarkModel(_)
                | AgentStudioCmd::PrepareTrial(_)
                | AgentStudioCmd::CycleEffort(_)
                | AgentStudioCmd::DefaultModel(_)
                | AgentStudioCmd::EditQueued
                | AgentStudioCmd::RemoveQueued
                | AgentStudioCmd::AttachFiles(_)
                | AgentStudioCmd::PasteImage(_)
                | AgentStudioCmd::RemoveAttachment(_)
                | AgentStudioCmd::InsertDraft(_)
                | AgentStudioCmd::SuggestAction(_)
                | AgentStudioCmd::PreviewCode(_)
                | AgentStudioCmd::Local(_)
        ) && (self.agents.compare.is_some()
            || self.agents.settled
            || self.agents.show_providers
            || self.agents.field.is_some())
        {
            return;
        }
        // The comparison is read-only: nothing sends, edits the composer, or answers an
        // approval while it is open, whatever sent the command.
        if self.agents.compare.is_some()
            && matches!(
                cmd,
                AgentStudioCmd::SendPrompt
                    | AgentStudioCmd::Steer
                    | AgentStudioCmd::ComposerEdit(_)
                    | AgentStudioCmd::Approve
                    | AgentStudioCmd::Deny
                    | AgentStudioCmd::StopThread
                    | AgentStudioCmd::Settle(_)
                    | AgentStudioCmd::SelectProvider(_)
                    | AgentStudioCmd::SelectModel(_)
                    | AgentStudioCmd::CycleRuntimeMode
                    | AgentStudioCmd::SetLive(_)
                    | AgentStudioCmd::ToggleLiveMenu
                    | AgentStudioCmd::ToggleWorktree
                    | AgentStudioCmd::BeginField(_)
                    | AgentStudioCmd::DeleteThread(_)
            )
        {
            return;
        }
        if (self.agents.show_providers || self.agents.settled || self.agents.field.is_some())
            && matches!(
                cmd,
                AgentStudioCmd::ComposerEdit(_)
                    | AgentStudioCmd::SendPrompt
                    | AgentStudioCmd::Steer
                    | AgentStudioCmd::CycleRuntimeMode
                    | AgentStudioCmd::SetLive(_)
                    | AgentStudioCmd::ToggleLiveMenu
                    | AgentStudioCmd::ToggleWorktree
                    | AgentStudioCmd::StopThread
                    | AgentStudioCmd::Approve
                    | AgentStudioCmd::Deny
            )
        {
            return;
        }
        self.agents.notice.clear();
        match cmd {
            AgentStudioCmd::EditQueued => {
                let a = &mut self.agents;
                if !a.composer.text.is_empty() || !a.media.is_empty() {
                    a.notice = "Clear your current draft before editing the queued message.".into();
                } else if let Some(q) = a.queued.remove(&a.active) {
                    a.composer.text = q.text;
                    a.media = q.media;
                }
            }
            AgentStudioCmd::RemoveQueued => {
                self.agents.queued.remove(&self.agents.active);
            }
            AgentStudioCmd::AttachFiles(paths) => {
                if let Err(e) = self.add_files(paths) {
                    self.agents.notice = e;
                }
            }
            AgentStudioCmd::PasteImage(data) => {
                match zeile_services::AgentAttachment::new("Screenshot.png", data) {
                    Ok(f) => {
                        self.agents.media.push(f);
                        if let Err(e) = zeile_services::AgentAttachment::check(
                            &self.agents.media,
                            &self.agents.composer.provider_id,
                        ) {
                            self.agents.media.pop();
                            self.agents.notice = e;
                        }
                    }
                    Err(e) => self.agents.notice = e,
                }
            }
            AgentStudioCmd::RemoveAttachment(i) => {
                if i < self.agents.media.len() {
                    self.agents.media.remove(i);
                }
            }
            AgentStudioCmd::SuggestAction(text) => {
                if self.agents.composer.text.is_empty() && self.agents.media.is_empty() {
                    self.agents.composer.text = text.trim().into();
                } else {
                    self.agents.notice =
                        "Clear your draft and attachments before reviewing a local command.".into();
                }
            }
            AgentStudioCmd::InsertDraft(text) => {
                self.insert_agent_text(&text);
                self.agents.local_result.clear();
            }
            AgentStudioCmd::Local(cmd) => {
                if cmd.is_empty() {
                    self.agents.local_result.clear();
                } else {
                    self.local_action(&cmd, false);
                }
            }
            AgentStudioCmd::PreviewCode(source) => {
                self.close_agent_studio();
                self.open_scratch("agent_view.mr", &source, zeile_core::LanguageId::Morrow);
                self.request_plugin_check(false);
                return;
            }
            AgentStudioCmd::ToggleFocusOnly => {
                let mut prefs = self.agents.prefs.clone();
                prefs.focus_only = !prefs.focus_only;
                if let Err(e) = self.save_agent_preferences(prefs) {
                    self.agents.notice = e
                }
                self.agents.query.clear();
                self.agents.field = None;
                self.show_agent_list(false);
            }
            AgentStudioCmd::RefreshModels(all) => self.scan_models(all, true),
            AgentStudioCmd::MarkModel(id) => {
                let picks = &mut self.agents.catalog.picks;
                if id.is_empty() {
                    picks.clear();
                } else if picks.contains(&id) {
                    picks.retain(|v| v != &id);
                } else if picks.len() < 4 {
                    picks.push(id);
                } else {
                    self.agents.notice = "Compare up to four models".into();
                }
            }
            AgentStudioCmd::PrepareTrial(cmd) => {
                if self.agents.compare.is_none() {
                    self.agents.composer.text = format!("{cmd}\n{}", self.agents.composer.text);
                    self.agents.model_menu = false;
                    self.agents.notice=if cmd.starts_with("/judge "){"Send shares the last trial task and answers with these judges."}else if cmd.starts_with("/fork "){"Press Enter to prepare the new draft."}else{"Review the recipients and enter a task below the first line. Send starts all candidates."}.into();
                }
            }
            AgentStudioCmd::CycleEffort(m) => self.cycle_effort(&m),
            AgentStudioCmd::DefaultModel(m) => self.update_model_default(m),
            AgentStudioCmd::FilterModels(q) => {
                self.agents.catalog.query = q.chars().take(256).collect();
                self.agents.catalog.index = 0;
            }
            AgentStudioCmd::MoveModel(step) => {
                let n = self
                    .agents
                    .view
                    .as_ref()
                    .map_or(0, |v| v.model_choices().len());
                let index = &mut self.agents.catalog.index;
                *index = index
                    .saturating_add_signed(step as isize)
                    .min(n.saturating_sub(1));
            }
            AgentStudioCmd::RefreshProviders => {
                if self.agents_live() {
                    self.rescan_agents();
                }
                self.refresh_projects();
            }
            AgentStudioCmd::GroupByProject(grouped) => {
                let mut prefs = self.agents.prefs.clone();
                prefs.recent_first = !grouped;
                if let Err(e) = self.save_agent_preferences(prefs) {
                    self.agents.notice = e;
                }
            }
            AgentStudioCmd::ToggleRepot => {
                let mut prefs = self.agents.prefs.clone();
                prefs.hide_repot = !prefs.hide_repot;
                if let Err(e) = self.save_agent_preferences(prefs) {
                    self.agents.notice = e;
                } else {
                    self.studio.projects_rx = None;
                    self.studio.projects.retain(|p| p.source != "repot");
                    self.refresh_projects();
                }
            }
            AgentStudioCmd::ToggleProject(path) => {
                self.agents.field = None;
                self.agents.query.clear();
                if !self.agents.collapsed.remove(&path) {
                    self.agents.collapsed.insert(path);
                }
            }
            AgentStudioCmd::ShowSettled(on) => self.show_agent_list(on),
            AgentStudioCmd::Settle(id) => self.settle_agent(&id),
            AgentStudioCmd::ResetPath(id) => {
                self.agents.field = None;
                let mut prefs = self.agents.prefs.clone();
                prefs.paths.remove(&id);
                if id.starts_with("acp:") {
                    prefs.models.remove(&id);
                }
                if let Err(e) = self.save_agent_preferences(prefs) {
                    self.agents.notice = e;
                } else {
                    self.rescan_agents();
                }
            }
            AgentStudioCmd::BeginField(field) => {
                if field == AgentField::Search {
                    self.agents.show_providers = false;
                }
                self.agents.input = match &field {
                    AgentField::Search => self.agents.query.clone(),
                    AgentField::Executable(id) => self
                        .agents
                        .prefs
                        .paths
                        .get(id)
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                self.agents.field = Some(field);
                self.agents.model_menu = false;
                self.agents.provider_menu = false;
            }
            AgentStudioCmd::EditField(input) => {
                if self.agents.field.is_some() {
                    self.agents.input = input
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(4096)
                        .collect();
                }
                self.refresh_agent_view();
                return;
            }
            AgentStudioCmd::SubmitField => {
                if let Err(e) = self.submit_agent_field() {
                    self.agents.notice = e;
                }
            }
            AgentStudioCmd::CancelField => {
                if matches!(self.agents.field, None | Some(AgentField::Search)) {
                    self.agents.query.clear();
                }
                self.agents.field = None;
            }

            AgentStudioCmd::ToggleCompare
            | AgentStudioCmd::CompareWith(_)
            | AgentStudioCmd::CompareMove(_)
            | AgentStudioCmd::SwapCompare
            | AgentStudioCmd::CompareOpen(_)
            | AgentStudioCmd::CloseCompare => self.compare_command(cmd),
            AgentStudioCmd::Close => self.close_agent_studio(),
            AgentStudioCmd::SelectThread(id) => self.select_agent_thread(&id),
            AgentStudioCmd::MoveThread(delta) => {
                let ids = self
                    .agents
                    .view
                    .as_ref()
                    .map(AgentStudioView::thread_ids)
                    .unwrap_or_default();
                if !ids.is_empty() {
                    let at = ids.iter().position(|i| *i == self.agents.active);
                    let next = match at {
                        Some(i) => (i as i64 + i64::from(delta)).clamp(0, ids.len() as i64 - 1),
                        None => 0,
                    };
                    let id = ids[next as usize].to_owned();
                    self.select_agent_thread(&id);
                }
            }
            AgentStudioCmd::NewThread => self.new_studio_draft(),
            AgentStudioCmd::NewThreadIn(path) => self.agent_draft(Some(PathBuf::from(path))),
            AgentStudioCmd::DeleteThread(id) => self.delete_agent_thread(&id),
            AgentStudioCmd::SendPrompt => self.send_agent_prompt(),
            AgentStudioCmd::Steer => self.steer(),
            AgentStudioCmd::StopThread => {
                let id = self.agents.active.clone();
                self.stop_agent_thread(&id);
            }
            AgentStudioCmd::SelectProvider(id) => {
                if let Some(p) = self.agents.provider(&id) {
                    if p.available {
                        let model = self.agents.preferred_model(p);
                        if let Some(t) = self.agents.thread(&self.agents.active)
                            && t.provider_id != id
                        {
                            self.agent_draft(Some(t.project_path.clone()));
                        }
                        if self.agents.active.is_empty() {
                            self.agents.composer.model = model;
                            self.agents.composer.runtime = AgentRuntimeMode::Approval;
                            self.agents.live.drop_draft();
                        }
                        self.agents.composer.provider_id = id.clone();
                        self.agents.show_providers = false;
                        self.agents.field = None;
                        let mut prefs = self.agents.prefs.clone();
                        self.agents.ask_next(&id);
                        prefs.preferred_provider = id;
                        if let Err(e) = self.save_agent_preferences(prefs) {
                            self.agents.notice = e;
                        }
                    } else {
                        let hint = p.detail.clone();
                        self.toast("warning", format!("{} is not ready", p.name), &hint);
                    }
                }
                self.agents.provider_menu = false;
            }
            AgentStudioCmd::SelectModel(model) => {
                self.choose_agent_model(model);
            }
            AgentStudioCmd::CycleRuntimeMode => {
                let next = self.agents.composer.runtime.next();
                self.agents.composer.runtime = next;
                let id = self.agents.active.clone();
                if let Some(t) = self.agents.thread_mut(&id) {
                    // Applies from the thread's next turn.
                    t.runtime_mode = runtime_from_ui(next);
                    self.agents.persist_later(&id);
                }
            }
            AgentStudioCmd::SetLive(scope) => self.set_agent_live(scope),
            AgentStudioCmd::ToggleLiveMenu => {
                self.agents.live.menu = !self.agents.live.menu;
                self.agents.provider_menu = false;
                self.agents.model_menu = false;
            }
            AgentStudioCmd::ToggleWorktree => {
                if self.agents.active.is_empty() {
                    self.agents.composer.worktree = !self.agents.composer.worktree;
                }
            }
            AgentStudioCmd::Approve | AgentStudioCmd::Deny => {
                let id = self.agents.active.clone();
                let allow = cmd == AgentStudioCmd::Approve;
                if let Err(e) = self.answer_agent_approval(&id, "", allow) {
                    self.status(Severity::Warning, format!("agent: {e}"));
                }
            }
            AgentStudioCmd::OpenFile(path) => self.open_agent_file(&path),
            AgentStudioCmd::ToggleFollow => {
                self.agents.last_edit = None;
                self.toggle_agent_follow();
            }
            AgentStudioCmd::ComposerEdit(text) => {
                self.agents.composer.text = text;
                // Typing does not change thread history or any plugin snapshot.
                if let Some(view) = self.agents.view.as_mut() {
                    view.composer.text.clone_from(&self.agents.composer.text);
                    view.notice.clear();
                    self.bump();
                }
                return;
            }
            AgentStudioCmd::ToggleProviders => {
                self.agents.field = None;
                self.agents.show_providers = !self.agents.show_providers;
                self.agents.provider_menu = false;
                self.agents.model_menu = false;
            }
            AgentStudioCmd::ToggleProviderMenu => {
                self.agents.provider_menu = !self.agents.provider_menu;
                self.agents.model_menu = false;
                self.agents.live.menu = false;
            }
            AgentStudioCmd::ToggleModelMenu => {
                self.agents.model_menu = !self.agents.model_menu;
                self.agents.catalog.query.clear();
                self.agents.catalog.index = 0;
                if self.agents.model_menu {
                    self.scan_models(false, false);
                }
                self.agents.provider_menu = false;
                self.agents.live.menu = false;
            }
            AgentStudioCmd::CloseMenus => {
                self.agents.provider_menu = false;
                self.agents.model_menu = false;
                self.agents.live.menu = false;
            }
        }
        self.agents_changed();
    }

    /// The comparison's commands. They only move ids around; no thread changes.
    fn compare_command(&mut self, cmd: AgentStudioCmd) {
        let a = &mut self.agents;
        if !a.open {
            // Only an open studio shows a comparison.
            a.compare = None;
            return;
        }
        match cmd {
            AgentStudioCmd::ToggleCompare if a.compare.is_some() => a.compare = None,
            AgentStudioCmd::ToggleCompare => {
                if a.thread(&a.active).is_none() {
                    self.status(Severity::Info, "agent: select a thread to compare");
                    return;
                }
                a.compare = Some((a.active.clone(), String::new()));
                a.show_providers = false;
                a.provider_menu = false;
                a.model_menu = false;
            }
            AgentStudioCmd::CompareWith(id) => {
                if let Some((base, other)) = &mut a.compare
                    && *base != id
                    && a.threads.iter().any(|t| t.id == id)
                {
                    *other = id;
                }
            }
            AgentStudioCmd::CompareMove(delta) => {
                let ids = a.rail_ids(a.view.as_ref());
                if let Some((base, other)) = &mut a.compare {
                    let ids: Vec<&String> = ids.iter().filter(|i| *i != base).collect();
                    if !ids.is_empty() {
                        let last = ids.len() as i64 - 1;
                        let next = match ids.iter().position(|i| *i == other) {
                            Some(i) => (i as i64 + i64::from(delta)).clamp(0, last),
                            None if delta < 0 => last,
                            None => 0,
                        };
                        other.clone_from(ids[next as usize]);
                    }
                }
            }
            AgentStudioCmd::SwapCompare => {
                if let Some((base, other)) = &mut a.compare
                    && !other.is_empty()
                {
                    std::mem::swap(base, other);
                }
            }
            AgentStudioCmd::CompareOpen(id) => {
                a.compare = None;
                self.select_agent_thread(&id);
            }
            AgentStudioCmd::CloseCompare => a.compare = None,
            _ => {}
        }
    }

    /// Selects thread `id`; the composer takes over its provider, model, and runtime mode.
    fn select_agent_thread(&mut self, id: &str) {
        let Some(t) = self.agents.thread(id) else {
            return;
        };
        let (provider, model, runtime) = (t.provider_id.clone(), t.model.clone(), t.runtime_mode);
        let path = t.project_path.display().to_string();
        self.agents.settled = t.settled;
        self.agents.collapsed.remove(&path);
        self.swap_agent_draft(id.to_owned());
        self.agents.active = id.to_owned();
        self.agents.unread.remove(id);
        self.agents.draft_project = None;
        let c = &mut self.agents.composer;
        c.provider_id = provider;
        c.model = model;
        c.runtime = runtime_to_ui(runtime);
    }

    /// Thread data changed: plugins reading it re-render, and the view rebuilds.
    pub(crate) fn agents_changed(&mut self) {
        self.refresh_agent_view();
        self.studio_changed();
        self.refresh_open_plugins();
    }

    /// Creates a thread for the composer's prompt in the draft project, in an isolated
    /// worktree when the composer asks for one.
    fn new_agent_thread(&mut self, prompt: &str) -> Result<String, String> {
        let project = self
            .agents
            .draft_project
            .clone()
            .unwrap_or_else(|| self.root.clone());
        let id = self.agents.next_id();
        let title: String = prompt
            .lines()
            .next()
            .unwrap_or(prompt)
            .chars()
            .take(TITLE_CHARS)
            .collect();
        let c = self.agents.composer.clone();
        let (worktree_path, branch) = if c.worktree {
            let slug = worktree_slug(&title, &id);
            if self.agents_live() {
                let (path, branch) = create_thread_worktree(&project, &slug)?;
                (Some(path), Some(branch))
            } else {
                // Scenes and tests show the branch without touching Git.
                (
                    Some(project.join(".zeile-worktrees").join(&slug)),
                    Some(format!("zeile/{slug}")),
                )
            }
        } else {
            (None, None)
        };
        let now = now_ms();
        self.agents.insert(AgentThread {
            id: id.clone(),
            project_name: project
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            project_path: project,
            worktree_path,
            branch,
            title,
            provider_id: c.provider_id,
            model: c.model,
            runtime_mode: runtime_from_ui(c.runtime),
            created_ms: now,
            updated_ms: now,
            ..AgentThread::default()
        });
        self.agents.draft_project = None;
        self.agents.live.adopt_draft(&id);
        Ok(id)
    }

    /// Sends the composer's text: a new thread from a draft, else a follow-up turn.
    pub(crate) fn send_agent_prompt(&mut self) {
        let a = &self.agents;
        if a.settled || a.thread(&a.active).is_some_and(|t| t.settled) {
            return;
        }
        let original = a.composer.text.trim().to_owned();
        if self.local_action(&original, true) {
            return;
        }
        let a = &self.agents;
        if let Err(e) = zeile_services::AgentAttachment::check(&a.media, &a.composer.provider_id) {
            self.agents.notice = e;
            return;
        }
        // Old ACP sessions used the OpenCode fallback before it had its own entry.
        let legacy_acp = a.thread(&a.active).is_some_and(|t| t.provider_id == "acp")
            && !a.prefs.paths.contains_key("acp");
        if self.agents_live()
            && !legacy_acp
            && !a
                .provider(&a.composer.provider_id)
                .is_some_and(|p| p.available)
        {
            self.agents.notice =
                "Choose an installed provider before sending. Your draft is saved here.".into();
            self.agents.show_providers = true;
            return;
        }
        let prompt = original;
        if prompt.is_empty() {
            return;
        }
        let id = if self.agents.thread(&self.agents.active).is_some() {
            self.agents.active.clone()
        } else {
            match self.new_agent_thread(&prompt) {
                Ok(id) => id,
                Err(e) => {
                    self.toast("error", "Could not start the thread", &e);
                    return;
                }
            }
        };
        let a = &mut self.agents;
        if let Some(t) = a.thread(&id)
            && matches!(
                t.status,
                ThreadStatus::Working | ThreadStatus::WaitingApproval
            )
        {
            if a.queued.contains_key(&id) {
                a.notice = "One message is already queued. This draft stays here.".into();
                return;
            }
            let media = std::mem::take(&mut a.media);
            if let Some(next) = a.follow_up(&id, prompt, media, false) {
                a.queued.insert(id, next);
            }
            a.composer.text.clear();
            a.local_result.clear();
            return;
        }
        let media = std::mem::take(&mut self.agents.media);
        self.agents.local_result.clear();
        self.agents.composer.text.clear();
        self.agents.query.clear();
        self.start_studio_turn(id, prompt, media);
    }

    fn start_studio_turn(
        &mut self,
        id: String,
        prompt: String,
        media: Vec<zeile_services::AgentAttachment>,
    ) {
        self.start_turn(id, prompt, media, false);
    }

    /// Starts a turn with words of the person. `ask` marks a wish from the Ask field.
    fn start_turn(
        &mut self,
        id: String,
        mut prompt: String,
        media: Vec<zeile_services::AgentAttachment>,
        ask: bool,
    ) {
        self.forgive_live(&id);
        let live = self.agents_live();
        let link = self.connect_agent(&id);
        if ask {
            self.live_wish(&id, &prompt);
        }
        let binary_override = self
            .agents
            .thread(&id)
            .and_then(|t| self.agents.prefs.paths.get(&t.provider_id))
            .cloned();
        let effort = self
            .agents
            .thread(&id)
            .map(|t| self.agents.effort(&t.provider_id, &t.model))
            .unwrap_or_default();
        let now = now_ms();
        let Some(t) = self.agents.thread_mut(&id) else {
            return;
        };
        t.turns.push(AgentTurn {
            id: format!("{id}-u{}", t.turns.len()),
            role: "user".to_owned(),
            text: if media.is_empty() {
                prompt.clone()
            } else {
                format!(
                    "{}\n\nAttached · {}",
                    prompt,
                    media
                        .iter()
                        .map(|f| f.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
            ts_ms: now,
            ..AgentTurn::default()
        });
        t.status = ThreadStatus::Working;
        t.updated_ms = now;
        let attachments = zeile_services::AgentAttachment::prepare(&media, &mut prompt);
        if ask {
            prompt = live::with_ask_note(&prompt);
        }
        let (link, unconnected) = match link {
            Ok(link) => (link, None),
            Err(why) => (None, Some(why)),
        };
        // Resolve the previous session model before inserting the new assistant row.
        let req = AgentRunRequest {
            effort,
            interactive_pi: true,
            attachments,
            thread_id: id.clone(),
            project_path: t.project_path.clone(),
            working_dir: t
                .worktree_path
                .clone()
                .unwrap_or_else(|| t.project_path.clone()),
            provider_id: t.provider_id.clone(),
            model: t.model.clone(),
            runtime_mode: t.runtime_mode,
            session_id: t.session_id.clone(),
            session_model: t
                .turns
                .iter()
                .rev()
                .find(|turn| turn.role == "assistant")
                .filter(|turn| {
                    turn.error.is_none() && turn.duration_ms > 0 && !turn.model.is_empty()
                })
                .map(|turn| turn.model.clone()),
            prompt,
            binary_override,
            live: link,
        };
        let turn = assistant_turn(t);
        turn.effort.clone_from(&req.effort);
        turn.model.clone_from(&req.model);
        let started = match unconnected {
            Some(why) => Err(why),
            None if live => self.hub.start_agent_turn(req),
            None => Ok(()),
        };
        if let Err(e) = started {
            self.apply_agent_event(&id, AgentStreamEvent::Failed(e));
        }
        self.agents.persist_later(&id);
        self.record_plugin_activity("agent");
    }

    fn stop_agent_thread(&mut self, id: &str) {
        if let Some(q) = self.agents.queued.get_mut(id) {
            q.paused = true;
        }
        // At once: until the agent is gone it may still finish a change.
        self.disconnect_agent(id);
        let live = self.agents_live() && self.hub.cancel_agent_turn(id);
        if !live
            && self.agents.thread(id).is_some_and(|t| {
                matches!(
                    t.status,
                    ThreadStatus::Working | ThreadStatus::WaitingApproval
                )
            })
        {
            self.apply_agent_event(id, AgentStreamEvent::Failed("Stopped by you".into()));
        }
    }

    fn delete_agent_thread(&mut self, id: &str) {
        let Some(t) = self.agents.thread(id).cloned() else {
            return;
        };
        if self.agents_live() {
            self.hub.cancel_agent_turn(id);
            if let Some(path) = &t.worktree_path
                && let Err(e) = remove_thread_worktree(&t.project_path, path)
            {
                self.toast("warning", "Worktree kept", &e);
            }
        }
        self.end_agent_live(id);
        self.agents.live.drop_wish(id);
        self.forget_asked(id);
        self.agents.threads.retain(|x| x.id != id);
        if let Some(store) = &self.agents.store
            && let Err(e) = store.delete(id)
        {
            self.status(Severity::Warning, format!("agent threads: {e}"));
        }
        if self.agents.active == id {
            self.show_agent_list(self.agents.settled);
        }
        self.agents.queued.remove(id);
        self.agents.unread.remove(id);
        self.agents.unsaved.remove(id);
        self.agents.drafts.remove(id);
        self.agents.media_drafts.remove(id);
    }

    /// Answers thread `id`'s pending approval (`approval_id` must match when given).
    pub(crate) fn answer_agent_approval(
        &mut self,
        id: &str,
        approval_id: &str,
        allow: bool,
    ) -> Result<(), String> {
        let live = self.agents_live();
        let Some(t) = self.agents.thread_mut(id) else {
            return Err(format!("no agent thread `{id}`"));
        };
        let pending = thread_approval(t, approval_id)?.clone();
        t.pending_approval = None;
        t.status = ThreadStatus::Working;
        t.updated_ms = now_ms();
        let turn = assistant_turn(t);
        if let Some(call) = turn
            .tool_calls
            .iter_mut()
            .rev()
            .find(|c| c.status == "pending")
        {
            call.status = if allow { "running" } else { "failed" }.to_owned();
        }
        if live {
            self.hub.respond_agent_approval(id, &pending.id, allow);
        }
        self.agents.persist_later(id);
        self.status(
            Severity::Info,
            if allow {
                format!("Approved: {}", pending.summary)
            } else {
                format!("Denied: {}", pending.summary)
            },
        );
        Ok(())
    }

    /// `ServiceReply::AgentStream`: streams one event into its thread.
    pub(crate) fn on_agent_stream(&mut self, thread_id: &str, event: AgentStreamEvent) {
        self.apply_agent_batch([(thread_id.to_owned(), event)]);
    }

    pub(crate) fn apply_agent_batch(
        &mut self,
        events: impl IntoIterator<Item = (String, AgentStreamEvent)>,
    ) {
        let mut rebuild = false;
        let mut notify_plugins = false;
        let mut changed = std::collections::BTreeSet::new();
        for (id, event) in events {
            let Some(thread) = self.agents.thread(&id) else {
                continue;
            };
            // Only append directly when the same assistant row is already on
            // screen. Rebuild for state transitions, comparisons and tool calls.
            if let AgentStreamEvent::Delta(text) = &event
                && thread.status == ThreadStatus::Working
                && let Some(last) = thread.turns.last().filter(|x| x.role == "assistant")
            {
                notify_plugins |= last.text.chars().nth(PLUGIN_TURN_CHARS - 1).is_none();
                if self.agents.compare.is_some() {
                    rebuild = true;
                } else if self.agents.open && id == self.agents.active && !rebuild {
                    let before = last.text.len();
                    if let Some(turn) = self
                        .agents
                        .view
                        .as_mut()
                        .and_then(|v| v.thread.as_mut())
                        .filter(|t| t.id == id)
                        .and_then(|t| t.turns.last_mut())
                        .filter(|t| t.streaming && t.text.len() == before)
                    {
                        turn.text.push_str(text);
                        self.bump();
                    } else {
                        rebuild = true;
                    }
                }
            } else {
                rebuild = true;
                notify_plugins = true;
            }
            if self.apply_event(&id, event) {
                changed.insert(id);
            }
        }
        // One copy per batch, however many tool calls arrived together.
        for id in changed {
            self.agents.persist_later(&id);
        }
        if rebuild {
            self.refresh_agent_view();
        }
        if notify_plugins {
            self.studio_changed();
            self.refresh_open_plugins();
        }
    }

    /// Applies one stream event to thread `id`, persisting everything but text deltas.
    pub(crate) fn apply_agent_event(&mut self, id: &str, event: AgentStreamEvent) {
        if self.apply_event(id, event) {
            self.agents.persist_later(id);
        }
    }

    /// Returns whether the thread has to be saved now rather than at the next checkpoint.
    fn apply_event(&mut self, id: &str, event: AgentStreamEvent) -> bool {
        let delta = matches!(event, AgentStreamEvent::Delta(_));
        let interrupted = matches!(&event,AgentStreamEvent::Failed(e) if e=="Agent turn cancelled"||e=="Stopped by you");
        let completed = matches!(event, AgentStreamEvent::Completed { .. });
        let terminal = completed || matches!(event, AgentStreamEvent::Failed(_));
        let mut followed: Option<AgentFileChange> = None;
        let mut approval: Option<AgentApproval> = None;
        let mut said = None;
        let now = now_ms();
        {
            let Some(t) = self.agents.thread_mut(id) else {
                return false;
            };
            t.updated_ms = now;
            let started = t
                .turns
                .iter()
                .rev()
                .find(|x| x.role == "user")
                .map(|x| x.ts_ms)
                .unwrap_or(now);
            match event {
                AgentStreamEvent::SteerAccepted => {
                    if let Some(instruction) = self.agents.steering.remove(id) {
                        // Keep the original timestamp and one user/assistant pair per turn.
                        if let Some(prompt) = self.agents.thread_mut(id).and_then(|thread| {
                            thread.turns.iter_mut().rev().find(|x| x.role == "user")
                        }) {
                            prompt.text.push_str("\n\nSteered · ");
                            prompt.text.push_str(&instruction);
                        }
                        if self.agents.active == id {
                            self.agents.notice = "Pi accepted the steering message".into();
                        }
                    }
                }
                AgentStreamEvent::Inventory(s) => assistant_turn(t).inventory = s,
                AgentStreamEvent::Usage(new) => {
                    let sum = t.provider_id == "pi";
                    let total = &mut assistant_turn(t).usage;
                    for (field, n) in [
                        (&mut total.input, new.input),
                        (&mut total.output, new.output),
                        (&mut total.cached, new.cached),
                    ] {
                        if let Some(n) = n {
                            *field = Some(if sum {
                                field.unwrap_or(0).saturating_add(n)
                            } else {
                                n
                            });
                        }
                    }
                }
                AgentStreamEvent::Delta(text) => {
                    if !text.is_empty() {
                        assistant_turn(t)
                            .first_text_ms
                            .get_or_insert(now.saturating_sub(started));
                    }
                    if t.status == ThreadStatus::Idle || t.status == ThreadStatus::Done {
                        t.status = ThreadStatus::Working;
                    }
                    assistant_turn(t).text.push_str(&text);
                }
                AgentStreamEvent::ToolCall(call) => {
                    let turn = assistant_turn(t);
                    said = Some(turn.text.len());
                    upsert_tool_call(turn, call);
                }
                AgentStreamEvent::FileChanged(change) => {
                    match t.touched_files.iter_mut().find(|f| f.path == change.path) {
                        Some(f) => {
                            f.added += change.added;
                            f.removed += change.removed;
                            f.summary.clone_from(&change.summary);
                        }
                        None => t.touched_files.push(change.clone()),
                    }
                    followed = Some(change);
                }
                AgentStreamEvent::SessionId(session) => t.session_id = Some(session),
                AgentStreamEvent::ApprovalRequested(a) => {
                    t.status = ThreadStatus::WaitingApproval;
                    t.pending_approval = Some(a.clone());
                    approval = Some(a);
                }
                AgentStreamEvent::Completed { duration_ms } => {
                    t.status = ThreadStatus::Done;
                    t.pending_approval = None;
                    let turn = assistant_turn(t);
                    turn.duration_ms = if duration_ms == 0 {
                        now.saturating_sub(started).max(1)
                    } else {
                        duration_ms
                    };
                    for c in &mut turn.tool_calls {
                        if c.status == "running" || c.status == "pending" {
                            c.status = "done".to_owned();
                        }
                    }
                }
                AgentStreamEvent::Failed(error) => {
                    t.status = ThreadStatus::Failed;
                    t.pending_approval = None;
                    let turn = assistant_turn(t);
                    turn.error = Some(error);
                    for call in &mut turn.tool_calls {
                        if matches!(call.status.as_str(), "running" | "pending") {
                            call.status = "failed".into();
                        }
                    }
                }
            }
        }
        if let Some(said) = said {
            self.agents.live.worked(id, said);
        }
        if delta && self.agents.store.is_some() && !self.agents.unsaved.contains(id) {
            self.agents.unsaved.insert(id.to_owned());
        }
        if let Some(a) = approval {
            let title = self
                .agents
                .thread(id)
                .map(|t| t.title.clone())
                .unwrap_or_default();
            self.toast("warning", format!("Approval needed: {title}"), &a.summary);
        }
        if let Some(change) = followed
            && self.studio.agent.follow_enabled
            && self.agents.active == id
        {
            self.agents.last_edit = Some((id.into(), change.path.clone()));
            if !self.agents.open
                && self.agents.composer.text.is_empty()
                && self.agents.media.is_empty()
            {
                self.follow_agent_file(id, &change);
            }
        }
        if terminal {
            self.disconnect_agent(id);
            self.forget_asked(id);
            self.report_asked_turn(id, interrupted);
            let a = &mut self.agents;
            if !a.open || a.active != id || a.show_providers || a.compare.is_some() {
                a.unread.insert(id.into());
            }
            if let Some(text) = a.steering.remove(id) {
                let draft = if a.active == id {
                    &mut a.composer.text
                } else {
                    a.drafts.entry(id.into()).or_default()
                };
                if !draft.is_empty() {
                    draft.push_str("\n\n");
                }
                draft.push_str(&text);
                a.notice = "Steering was not confirmed. Check the draft before retrying.".into();
            }
            if let Some(mut q) = a.queued.remove(id) {
                let unchanged = a.thread(id).is_some_and(|t| {
                    !t.settled
                        && t.provider_id == q.provider
                        && t.model == q.model
                        && a.effort(&t.provider_id, &t.model) == q.effort
                        && t.runtime_mode == q.mode
                        && a.live.scope(id) == q.live
                        && a.prefs.paths.get(&q.provider) == q.binary.as_ref()
                });
                if (completed || (interrupted && q.interrupt)) && unchanged && !q.paused {
                    if q.ask {
                        let mark = self.live_mark();
                        self.agents.live.ask(id, mark);
                    }
                    self.start_turn(id.into(), q.text, q.media, q.ask);
                } else {
                    q.paused = true;
                    a.queued.insert(id.into(), q);
                }
            }
        }
        !delta
    }

    /// The working directory of thread `id`: its worktree, else its project.
    fn agent_dir(&self, id: &str) -> PathBuf {
        self.agents.thread(id).map_or_else(
            || self.root.clone(),
            |t| {
                t.worktree_path
                    .clone()
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| t.project_path.clone())
            },
        )
    }

    /// Follow Agent: jumps into the file the agent just changed and lights the HUD.
    fn follow_agent_file(&mut self, id: &str, change: &AgentFileChange) {
        let path = self.agent_dir(id).join(&change.path);
        let Some(t) = self.agents.thread(id) else {
            return;
        };
        let banner = &mut self.studio.banner;
        banner.active = true;
        banner.task_title.clone_from(&t.title);
        banner.agent_name = provider_short(&t.provider_id);
        banner.project.clone_from(&t.project_name);
        banner.summary = format!("+{} -{} · Following live", change.added, change.removed);
        if path.is_file()
            && let Ok(b) = self.open_path(&path)
        {
            self.studio.banner.buffer = Some(b);
            self.studio.banner.highlighted_lines = vec![0];
        }
        self.bump();
    }

    /// A diff pill or tool call's file: opens it in the editor.
    fn open_agent_file(&mut self, path: &str) {
        let id = self.agents.active.clone();
        let target = if Path::new(path).is_absolute() {
            PathBuf::from(path)
        } else {
            self.agent_dir(&id).join(path)
        };
        let target = if target.is_file() {
            target
        } else {
            self.resolve(path)
        };
        match self.open_path(&target) {
            Ok(_) => self.close_agent_studio(),
            Err(e) => self.toast("warning", "Could not open the file", &e),
        }
    }

    /// `editor.agent_control` for a thread id (from the Morrow `agent_studio` sidebar).
    /// Returns `None` when `id` names no thread, so task ids keep their own meaning.
    pub(crate) fn agent_thread_control(
        &mut self,
        action: &str,
        id: &str,
        payload: &str,
    ) -> Option<Result<(), String>> {
        self.agents.thread(id)?;
        let out = match action {
            "approve" | "reject" => self.answer_agent_approval(id, payload, action == "approve"),
            "stop" => {
                self.stop_agent_thread(id);
                Ok(())
            }
            "focus" => {
                self.select_agent_thread(id);
                Ok(())
            }
            _ => return None,
        };
        self.agents_changed();
        Some(out)
    }

    /// The payloads Morrow plugins read.
    pub(crate) fn fill_agent_snapshot(&self, snap: &mut zeile_plugin_host::HostSnapshot) {
        snap.agent_providers_json =
            zeile_protocol::json_payload(&providers_payload(&self.agents.providers))
                .unwrap_or_else(|_| zeile_plugin_host::EMPTY_AGENT_PROVIDERS_JSON.into());
        snap.agent_threads_json = zeile_protocol::json_payload(&threads_payload(
            &self.agents.active,
            &self.agents.threads,
        ))
        .unwrap_or_else(|_| zeile_plugin_host::EMPTY_AGENT_THREADS_JSON.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_valid_worktree_names() {
        assert_eq!(
            worktree_slug("Fix the login timeout!", "th-17-3"),
            "fix-the-login-timeout-th173"
        );
        assert_eq!(worktree_slug("", "th-1"), "thread-th1");
        assert_eq!(worktree_slug("Ünïcode ✨ only", ""), "n-code-only");
        let long = worktree_slug(&"word ".repeat(40), "th-9");
        assert!(long.len() <= SLUG_CHARS + 8, "{long}");
        for slug in [long, worktree_slug("a--b", "x")] {
            assert!(
                slug.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            );
            assert!(!slug.starts_with('-') && !slug.ends_with('-'));
        }
    }

    #[test]
    fn studio_queue_and_follow_respect_the_original_thread_and_drafts() {
        use AgentStudioCmd::*;
        let dir = crate::test_dir("agent-queue");
        std::fs::write(dir.join("edited.rs"), "fn main() {}").unwrap();
        let mut c = Controller::new(crate::controller::ControllerOptions::isolated(&dir));
        c.agents.set_providers(crate::scenes::demo_providers());
        for id in ["one", "two"] {
            c.agents.insert(AgentThread {
                id: id.into(),
                project_path: dir.clone(),
                provider_id: "claude".into(),
                status: ThreadStatus::Working,
                ..Default::default()
            });
        }
        c.open_agent_studio();
        c.agent_command(ToggleFollow);
        let change = || {
            AgentStreamEvent::FileChanged(AgentFileChange {
                path: "edited.rs".into(),
                added: 1,
                removed: 0,
                summary: String::new(),
            })
        };
        c.agent_command(SelectThread("one".into()));
        c.agent_command(ComposerEdit("next".into()));
        c.on_agent_stream("two", change());
        assert!(c.agents.open && !c.studio.banner.active);
        assert!(c.agents.view.as_ref().unwrap().following_file.is_none());
        c.on_agent_stream("one", change());
        assert_eq!(
            c.agents.view.as_ref().unwrap().following_file.as_deref(),
            Some("edited.rs")
        );
        assert_eq!(c.agents.composer.text, "next");
        c.agent_command(AttachFiles(vec![dir.join("edited.rs")]));
        c.agent_command(SendPrompt);
        assert!(c.agents.composer.text.is_empty() && c.agents.media.is_empty());
        assert!(c.agents.view.as_ref().unwrap().queued.is_some());
        c.agent_command(ComposerEdit("later".into()));
        c.agent_command(SendPrompt);
        c.agent_command(EditQueued);
        assert_eq!(c.agents.composer.text, "later");
        c.agent_command(SelectThread("two".into()));
        c.agent_command(ComposerEdit("private".into()));
        c.on_agent_stream("one", AgentStreamEvent::Completed { duration_ms: 25 });
        let t = c.agents.thread("one").unwrap();
        assert_eq!(t.status, ThreadStatus::Working);
        assert_eq!(t.turns.iter().filter(|x| x.role == "user").count(), 1);
        assert!(
            t.turns
                .iter()
                .any(|x| x.text == "next\n\nAttached · edited.rs")
        );
        assert_eq!(c.agents.composer.text, "private");
        assert!(c.agents.queued.is_empty());
        c.on_agent_stream("one", AgentStreamEvent::Completed { duration_ms: 45 });
        assert!(c.agents.view.as_ref().unwrap().unread.contains("one"));
        c.agent_command(SelectThread("one".into()));
        assert!(c.agents.unread.is_empty());
        assert_eq!(c.agents.composer.text, "later");
        c.agent_command(ComposerEdit(String::new()));
        c.close_agent_studio();
        // A background agent also generates an unattributed disk notification.
        // Neither event should navigate, but the selected agent can still do so.
        let file = dir.join("edited.rs");
        c.on_agent_stream("two", change());
        c.on_file_changed(&file, zeile_services::WatchEventKind::Modified);
        assert!(c.buffer_for_path(&file).is_none());
        c.on_agent_stream("one", change());
        assert!(c.buffer_for_path(&file).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn studio_records_confirmed_steering_once_and_finishes_failed_tool_rows() {
        let dir = crate::test_dir("agent-steering");
        let mut c = Controller::new(crate::controller::ControllerOptions::isolated(&dir));
        c.agents.insert(AgentThread {
            id: "pi-test".into(),
            provider_id: "pi".into(),
            project_path: dir.clone(),
            ..Default::default()
        });
        let id = "pi-test";
        c.start_studio_turn(id.into(), "Review".into(), vec![]);
        c.agents.steering.insert(id.into(), "Focus on input".into());
        c.agents.notice = "Other thread".into();
        c.agents.active = "elsewhere".into();
        c.on_agent_stream(id, AgentStreamEvent::SteerAccepted);
        c.on_agent_stream(id, AgentStreamEvent::SteerAccepted);
        assert_eq!(c.agents.notice, "Other thread");
        let t = c.agents.thread_mut(id).unwrap();
        assert_eq!(t.turns[0].text, "Review\n\nSteered · Focus on input");
        for status in ["running", "pending", "done"] {
            assistant_turn(t)
                .tool_calls
                .push(zeile_services::AgentToolCall {
                    status: status.into(),
                    ..Default::default()
                });
        }
        c.on_agent_stream(id, AgentStreamEvent::Failed("Stopped".into()));
        let t = c.agents.thread(id).unwrap();
        assert_eq!(t.turns.len(), 2);
        assert_eq!(
            t.turns[1]
                .tool_calls
                .iter()
                .map(|c| c.status.as_str())
                .collect::<Vec<_>>(),
            ["failed", "failed", "done"]
        );
        assert!(c.agents.drafts.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn streamed_turns_reach_the_disk_without_a_wait_and_before_quitting() {
        let dir = crate::test_dir("agent-durable");
        let db = dir.join("private/threads.db");
        let mut opts = crate::controller::ControllerOptions::isolated(&dir);
        opts.agent_threads_path = Some(db.clone());
        let mut c = Controller::new(opts);
        c.agents.insert(AgentThread {
            id: "t".into(),
            project_path: dir.clone(),
            provider_id: "claude".into(),
            ..Default::default()
        });
        c.start_studio_turn("t".into(), "Review".into(), vec![]);
        let saved = || AgentThreadStore::read_threads(&db).unwrap_or_default();
        let wait_for = |done: &dyn Fn(&AgentThread) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !saved().first().is_some_and(done) {
                assert!(std::time::Instant::now() < deadline, "{:?}", saved());
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let delta = |s: &str| AgentStreamEvent::Delta(s.into());
        c.on_agent_stream("t", delta("One"));
        c.on_agent_stream("t", AgentStreamEvent::Completed { duration_ms: 5 });
        wait_for(&|t| t.status == ThreadStatus::Done && t.turns[1].text == "One");
        // Text alone waits for the checkpoint, which a running window reaches by itself.
        c.start_studio_turn("t".into(), "More".into(), vec![]);
        c.on_agent_stream("t", delta("Two"));
        c.refresh_agent_clock(CHECKPOINT_SECS * 2.);
        wait_for(&|t| t.turns.last().unwrap().text == "Two");
        c.on_agent_stream("t", delta(" and three"));
        c.agents.flush();
        assert_eq!(saved()[0].turns.last().unwrap().text, "Two and three");
        c.on_agent_stream("t", delta(" and four"));
        drop(c);
        assert_eq!(
            saved()[0].turns.last().unwrap().text,
            "Two and three and four"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn studio_pauses_queued_work_after_stop_failure_or_changed_permissions() {
        use AgentStudioCmd::*;
        let dir = crate::test_dir("agent-queue-pause");
        let mut c = Controller::new(crate::controller::ControllerOptions::isolated(&dir));
        c.agents.set_providers(crate::scenes::demo_providers());
        c.open_agent_studio();
        for action in ["stop", "failed", "mode", "model", "path"] {
            c.agents.insert(AgentThread {
                id: action.into(),
                provider_id: "claude".into(),
                status: ThreadStatus::Working,
                ..Default::default()
            });
            c.agent_command(SelectThread(action.into()));
            c.agent_command(ComposerEdit("review".into()));
            c.agent_command(SendPrompt);
            match action {
                "failed" => c.on_agent_stream(action, AgentStreamEvent::Failed("bad".into())),
                "stop" => c.agent_command(StopThread),
                _ => {
                    if action == "mode" {
                        c.agent_command(CycleRuntimeMode);
                    }
                    if action == "model" {
                        c.agent_command(SelectModel("other".into()));
                    }
                    if action == "path" {
                        c.agents
                            .prefs
                            .paths
                            .insert("claude".into(), dir.join("other"));
                    }
                    c.on_agent_stream(action, AgentStreamEvent::Completed { duration_ms: 5 });
                }
            }
            assert!(c.agents.queued[action].paused, "{action}");
            assert!(
                c.agents
                    .thread(action)
                    .unwrap()
                    .turns
                    .iter()
                    .all(|t| t.role != "user")
            );
            c.agent_command(EditQueued);
            assert!(c.agents.queued.is_empty());
            assert_eq!(c.agents.composer.text, "review");
            c.agent_command(ComposerEdit(String::new()));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn studio_publishes_stream_batches_only_when_the_plugin_excerpt_changes() {
        let dir = crate::test_dir("agent-batch");
        let mut c = Controller::new(crate::controller::ControllerOptions::isolated(&dir));
        for n in 0..200 {
            c.agents.insert(AgentThread {
                id: format!("t{n}"),
                project_path: dir.clone(),
                status: ThreadStatus::Working,
                turns: vec![AgentTurn {
                    role: "assistant".into(),
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        c.open_agent_studio();
        let initial = c.inputs_rev;
        let batch = || {
            (0..100).flat_map(|_| {
                ["t0", "t199"].map(|id| (id.into(), AgentStreamEvent::Delta("åß界🙂".into())))
            })
        };
        c.apply_agent_batch(batch());
        assert_eq!(c.inputs_rev, initial + 1);
        c.apply_agent_batch(batch());
        assert_eq!(c.inputs_rev, initial + 1);
        assert_eq!(
            c.agents
                .view
                .as_ref()
                .unwrap()
                .thread
                .as_ref()
                .unwrap()
                .turns[0]
                .text,
            "åß界🙂".repeat(200)
        );
        assert_eq!(
            c.agents.thread("t0").unwrap().turns[0].text,
            "åß界🙂".repeat(200)
        );
        c.on_agent_stream("t0", AgentStreamEvent::Completed { duration_ms: 31 });
        assert_eq!(c.inputs_rev, initial + 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn studio_custom_defaults_and_attachment_checks_use_the_chosen_provider() {
        use AgentStudioCmd::*;
        let dir = crate::test_dir("agent-custom-default");
        let mut c = Controller::new(crate::controller::ControllerOptions::isolated(&dir));
        c.agents.set_providers(crate::scenes::demo_providers());
        c.open_agent_studio();
        c.agent_command(NewThread);
        c.agent_command(SelectProvider("claude".into()));
        let original = c.agents.composer.model.clone();
        c.agent_command(SelectModel("another".into()));
        c.agent_command(SelectModel("-invalid".into()));
        assert_eq!(c.agents.composer.model, "another");
        c.agent_command(BeginField(AgentField::Model));
        c.agent_command(SubmitField);
        assert!(!c.agents.prefs.models.contains_key("claude"));
        assert_eq!(c.agents.composer.model, original);
        let path = dir.join("sample.mp3");
        std::fs::write(&path, b"ID3sample").unwrap();
        c.agent_command(AttachFiles(vec![path]));
        assert!(c.agents.media.is_empty());
        assert!(c.agents.notice.contains("cannot send"));
        c.agent_command(ComposerEdit("keep".into()));
        c.agent_command(SuggestAction("/threads".into()));
        assert_eq!(c.agents.composer.text, "keep");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn studio_defaults_and_declutter_survive_restart_independently_of_thread_model() {
        use AgentStudioCmd::*;
        let dir = crate::test_dir("agent-defaults");
        let db = dir.join("private/threads.db");
        let mut opts = crate::controller::ControllerOptions::isolated(&dir);
        opts.agent_threads_path = Some(db.clone());
        let mut c = Controller::new(opts);
        c.agents.set_providers(crate::scenes::demo_providers());
        for (id, status) in [
            ("working", ThreadStatus::Working),
            ("approval", ThreadStatus::WaitingApproval),
            ("done", ThreadStatus::Done),
        ] {
            c.agents.insert(AgentThread {
                id: id.into(),
                title: id.into(),
                project_path: dir.clone(),
                provider_id: "claude".into(),
                status,
                model: "original".into(),
                ..Default::default()
            });
        }
        c.open_agent_studio();
        c.agent_command(SelectThread("done".into()));
        c.agent_command(DefaultModel(Some("provider/custom".into())));
        assert_eq!(c.agents.composer.model, "original");
        c.agent_command(ToggleModelMenu);
        let view = c.agents.view.as_ref().unwrap();
        assert_eq!(view.model_choices()[view.catalog.index], "original");
        c.agent_command(ToggleModelMenu);
        c.agent_command(ToggleFocusOnly);
        let ids = c.agents.view.as_ref().unwrap().thread_ids();
        assert_eq!(ids, ["approval", "working"]);
        assert_eq!(c.agents.active, "approval");
        c.agent_command(NewThread);
        assert_eq!(c.agents.composer.model, "provider/custom");
        let prefs = AgentThreadStore::read_preferences(&db).unwrap();
        assert!(prefs.focus_only);
        assert_eq!(prefs.models["claude"], "provider/custom");
        c.agent_command(DefaultModel(None));
        assert_ne!(c.agents.composer.model, "provider/custom");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn agent_rail_filters_projects_and_preserves_drafts_and_settlement() {
        use AgentStudioCmd::*;
        let dir = crate::test_dir("agent-organize");
        let db = dir.join("private/threads.db");
        let mut opts = crate::controller::ControllerOptions::isolated(&dir);
        opts.agent_threads_path = Some(db.clone());
        let mut c = Controller::new(opts);
        c.agents.set_providers(crate::scenes::demo_providers());
        for (i, id) in ["one", "two", "three"].into_iter().enumerate() {
            c.agents.insert(AgentThread {
                id: id.into(),
                title: id.into(),
                project_path: dir.join(if i == 1 { "other" } else { "app" }),
                provider_id: "pi".into(),
                updated_ms: i as u64,
                status: ThreadStatus::Done,
                session_id: Some(id.into()),
                ..Default::default()
            });
            c.agents.persist(id).unwrap();
        }
        c.open_agent_studio();
        c.agent_command(SelectThread("three".into()));
        c.agent_command(ComposerEdit("private draft".into()));
        c.agent_command(SelectThread("two".into()));
        assert!(c.agents.composer.text.is_empty());
        c.agent_command(SelectThread("three".into()));
        assert_eq!(c.agents.composer.text, "private draft");
        assert_eq!(
            c.agents.view.as_ref().unwrap().thread_ids(),
            ["three", "one", "two"]
        );
        c.agent_command(ToggleProject(dir.join("app").display().to_string()));
        assert_eq!(c.agents.view.as_ref().unwrap().thread_ids(), ["two"]);
        c.agent_command(GroupByProject(false));
        assert_eq!(
            c.agents.view.as_ref().unwrap().thread_ids(),
            ["three", "two", "one"]
        );
        c.agent_command(BeginField(AgentField::Search));
        c.agent_command(EditField("OTHER".into()));
        assert_eq!(c.agents.view.as_ref().unwrap().thread_ids(), ["two"]);
        c.agent_command(CancelField);
        c.agent_command(Settle("three".into()));
        assert_eq!(c.agents.view.as_ref().unwrap().thread_ids(), ["two", "one"]);
        c.agent_command(ShowSettled(true));
        assert_eq!(c.agents.view.as_ref().unwrap().thread_ids(), ["three"]);
        c.agent_command(SendPrompt);
        let t = c.agents.thread("three").unwrap();
        assert!(t.turns.is_empty());
        assert_eq!(t.status, ThreadStatus::Done);
        c.agent_command(ToggleRepot);
        let before = c.agents.composer.runtime;
        c.agent_command(CycleRuntimeMode);
        assert_eq!(before, c.agents.composer.runtime);
        let saved = AgentStudio::new(AgentStudio::open_store(&db), false);
        assert!(saved.prefs.recent_first && saved.prefs.hide_repot);
        assert!(saved.thread("three").unwrap().settled);
        assert_eq!(saved.active, "two");
        c.agent_command(Settle("three".into()));
        assert_eq!(c.agents.active, "three");
        assert_eq!(
            c.agents.thread("three").unwrap().session_id.as_deref(),
            Some("three")
        );
        assert!(!c.agents.settled);
        for status in [ThreadStatus::WaitingApproval, ThreadStatus::Working] {
            c.agents.thread_mut("three").unwrap().status = status;
            c.agent_command(Settle("three".into()));
            assert!(!c.agents.thread("three").unwrap().settled);
        }
    }

    #[test]
    fn agent_setup_switches_harness_without_reusing_a_session() {
        use AgentStudioCmd::*;
        let dir = crate::test_dir("agent-setup");
        let db = dir.join("private/threads.db");
        let mut opts = crate::controller::ControllerOptions::isolated(&dir);
        opts.agent_threads_path = Some(db.clone());
        let mut c = Controller::new(opts);
        c.agents.set_providers(crate::scenes::demo_providers());
        c.open_agent_studio();
        c.agent_command(NewThreadIn(dir.join("other").display().to_string()));
        c.agent_command(SelectProvider("pi".into()));
        c.agent_command(SelectModel("local/default".into()));
        c.agent_command(NewThreadIn(dir.join("other").display().to_string()));
        assert_eq!(c.agents.composer.model, "local/default");
        c.agent_command(ComposerEdit("run".into()));
        c.agent_command(SendPrompt);
        let first = c.agents.active.clone();
        c.agent_command(ComposerEdit("keep this".into()));
        c.agent_command(SelectProvider("opencode".into()));
        assert!(c.agents.active.is_empty());
        assert_eq!(c.agents.draft_project, Some(dir.join("other")));
        assert!(c.agents.composer.text.is_empty());
        c.agent_command(SelectThread(first.clone()));
        assert_eq!(c.agents.composer.text, "keep this");
        assert_eq!(c.agents.composer.provider_id, "pi");
        c.agent_command(SelectModel("local/test".into()));
        assert_eq!(c.agents.thread(&first).unwrap().model, "local/test");
        assert_eq!(c.agents.prefs.models["pi"], "local/default");
        c.agent_command(ToggleProviders);
        c.agent_command(BeginField(AgentField::Executable("pi".into())));
        c.agent_command(EditField("relative".into()));
        c.agent_command(SubmitField);
        assert!(!c.agents.notice.is_empty() && c.agents.prefs.paths.is_empty());
        let path = std::env::current_exe().unwrap();
        c.agent_command(EditField(path.display().to_string()));
        c.agent_command(SubmitField);
        assert_eq!(c.agents.prefs.paths["pi"], path);
        let prefs = AgentThreadStore::read_preferences(&db).unwrap();
        assert_eq!(prefs.paths["pi"], path);
        assert_eq!(prefs.models["pi"], "local/default");
        c.agent_command(ResetPath("pi".into()));
        assert!(c.agents.prefs.paths.is_empty());
    }

    #[test]
    fn agent_search_reaches_projects_beyond_the_shortlist() {
        let projects: Vec<_> = (0..35)
            .map(|i| (format!("app-{i}"), PathBuf::from(format!("/work/app-{i}"))))
            .collect();
        let mut a = AgentStudio::default();
        let root = Path::new("/work/current");
        assert_eq!(
            a.build_view(root, "", &projects, false).projects.len(),
            MAX_IDLE_PROJECTS + 1
        );
        a.query = "app-34".into();
        assert_eq!(
            a.build_view(root, "", &projects, false).projects[0].name,
            "app-34"
        );
    }

    mod compare {
        use zeile_services::{
            AgentApproval, AgentFileChange, AgentThread, AgentTurn, ThreadStatus,
        };
        use zeile_ui_rune::{AgentStudioCmd, AgentThreadState, EditorHost, UiCommand};

        use crate::controller::{Controller, ControllerOptions};

        fn thread(id: &str, status: ThreadStatus, reply: &str, files: &[&str]) -> AgentThread {
            AgentThread {
                id: id.into(),
                title: format!("Thread {id}"),
                provider_id: "claude".into(),
                status,
                turns: vec![
                    AgentTurn {
                        role: "user".into(),
                        text: "Fix it".into(),
                        ..AgentTurn::default()
                    },
                    AgentTurn {
                        role: "assistant".into(),
                        text: reply.into(),
                        ..AgentTurn::default()
                    },
                ],
                touched_files: files
                    .iter()
                    .map(|p| AgentFileChange {
                        path: (*p).into(),
                        added: 3,
                        removed: 1,
                        ..AgentFileChange::default()
                    })
                    .collect(),
                ..AgentThread::default()
            }
        }

        fn studio() -> Controller {
            let dir = crate::test_dir("agent-compare");
            let mut c = Controller::new(ControllerOptions::isolated(&dir));
            c.agents.set_providers(crate::scenes::demo_providers());
            let project = dir.clone();
            for t in [
                thread("c", ThreadStatus::Working, "", &[]),
                thread("b", ThreadStatus::Failed, "It broke.", &["src/b.rs"]),
                thread("a", ThreadStatus::Done, "All good.", &["src/a.rs"]),
            ] {
                c.agents.insert(AgentThread {
                    project_path: project.clone(),
                    ..t
                });
            }
            let mut b = c.agents.thread("b").unwrap().clone();
            b.pending_approval = Some(AgentApproval {
                id: "ap".into(),
                ..AgentApproval::default()
            });
            c.agents.insert(b);
            c.agents.active = "a".into();
            c.open_agent_studio();
            c
        }

        fn agent(c: &mut Controller, cmd: AgentStudioCmd) {
            c.command(UiCommand::Agent(cmd));
        }

        fn ids(c: &Controller) -> (String, String) {
            let v = c.agent_studio().expect("studio open");
            let cmp = v.compare.as_ref().expect("comparing");
            (cmp.baseline_id.clone(), cmp.other_id.clone())
        }

        #[test]
        fn pick_navigate_swap_and_open_threads_side_by_side() {
            let mut c = studio();
            agent(&mut c, AgentStudioCmd::ToggleCompare);
            assert_eq!(
                ids(&c),
                ("a".into(), String::new()),
                "the selection is the baseline"
            );
            let v = c.agent_studio().unwrap().compare.clone().unwrap();
            assert!(v.baseline.is_some() && v.other.is_none());

            // Baseline cannot be compared with itself; unknown ids are ignored.
            agent(&mut c, AgentStudioCmd::CompareWith("a".into()));
            agent(&mut c, AgentStudioCmd::CompareWith("nope".into()));
            assert_eq!(ids(&c).1, "");

            agent(&mut c, AgentStudioCmd::CompareWith("b".into()));
            let v = c.agent_studio().unwrap().compare.clone().unwrap();
            assert_eq!(v.other.as_ref().unwrap().reply, "It broke.");
            assert_eq!(v.baseline.as_ref().unwrap().state, AgentThreadState::Done);
            assert!(
                v.differences.iter().any(|d| d == "Status: Done vs Failed"),
                "{:?}",
                v.differences
            );
            assert_eq!(v.files.len(), 2);

            // j/k step through the rail, skipping the baseline, and stop at the ends.
            let rail: Vec<String> = c
                .agent_studio()
                .unwrap()
                .thread_ids()
                .into_iter()
                .filter(|i| *i != "a")
                .map(str::to_owned)
                .collect();
            let at = rail.iter().position(|i| i == "b").unwrap();
            agent(&mut c, AgentStudioCmd::CompareMove(1));
            assert_eq!(ids(&c).1, rail[(at + 1).min(rail.len() - 1)]);
            agent(&mut c, AgentStudioCmd::CompareMove(-5));
            assert_eq!(ids(&c).1, rail[0]);

            agent(&mut c, AgentStudioCmd::CompareWith("c".into()));
            agent(&mut c, AgentStudioCmd::SwapCompare);
            assert_eq!(ids(&c), ("c".into(), "a".into()));
            assert_eq!(
                c.agents.active, "a",
                "comparing never changes the selection"
            );

            agent(&mut c, AgentStudioCmd::CompareOpen("c".into()));
            assert!(c.agent_studio().unwrap().compare.is_none());
            assert_eq!(c.agents.active, "c");

            agent(&mut c, AgentStudioCmd::ToggleCompare);
            assert!(c.agent_studio().unwrap().compare.is_some());
            agent(&mut c, AgentStudioCmd::CloseCompare);
            assert!(c.agent_studio().unwrap().compare.is_none());
            agent(&mut c, AgentStudioCmd::ToggleCompare);
            agent(&mut c, AgentStudioCmd::Close);
            agent(&mut c, AgentStudioCmd::ToggleCompare);
            c.open_agent_studio();
            assert!(
                c.agent_studio().unwrap().compare.is_none(),
                "closing the studio ends it"
            );
        }

        #[test]
        fn comparing_is_read_only_and_survives_deletion() {
            let mut c = studio();
            agent(&mut c, AgentStudioCmd::ToggleCompare);
            agent(&mut c, AgentStudioCmd::CompareWith("b".into()));
            let before = c.agents.threads.clone();
            agent(&mut c, AgentStudioCmd::ComposerEdit("hello".into()));
            agent(&mut c, AgentStudioCmd::SendPrompt);
            agent(&mut c, AgentStudioCmd::Approve);
            agent(&mut c, AgentStudioCmd::Deny);
            agent(&mut c, AgentStudioCmd::StopThread);
            agent(&mut c, AgentStudioCmd::DeleteThread("b".into()));
            assert_eq!(c.agents.threads, before, "no thread changed");
            assert!(c.agents.composer.text.is_empty());
            assert!(c.agents.thread("b").unwrap().pending_approval.is_some());

            // A thread deleted elsewhere (another window, a plugin) reads as deleted.
            c.agents.threads.retain(|t| t.id != "b");
            c.agents_changed();
            let v = c.agent_studio().unwrap().compare.clone().unwrap();
            assert_eq!(v.other_id, "b");
            assert!(v.other.is_none() && v.differences.is_empty());
            agent(&mut c, AgentStudioCmd::SwapCompare);
            assert_eq!(ids(&c), ("b".into(), "a".into()));

            // Out of the comparison, the composer works again.
            agent(&mut c, AgentStudioCmd::CloseCompare);
            agent(&mut c, AgentStudioCmd::ComposerEdit("hello".into()));
            assert_eq!(c.agents.composer.text, "hello");
        }

        #[test]
        fn comparing_needs_a_selected_thread() {
            let mut c = studio();
            agent(&mut c, AgentStudioCmd::NewThread);
            agent(&mut c, AgentStudioCmd::ToggleCompare);
            assert!(c.agent_studio().unwrap().compare.is_none());
        }
    }

    #[test]
    fn studio_automations_and_attachments_never_send_or_mix_drafts() {
        use AgentStudioCmd::*;
        let dir = crate::test_dir("agent-coordination");
        let mut opts = crate::controller::ControllerOptions::isolated(&dir);
        opts.config_path = Some(dir.join("config.mr"));
        let functions = dir.join("studio");
        std::fs::create_dir_all(&functions).unwrap();
        std::fs::write(
            functions.join("shout.mr"),
            "pub pure fn run(input: String) -> String { input.to_uppercase() }",
        )
        .unwrap();
        let mut c = Controller::new(opts);
        for id in ["a", "b"] {
            c.agents.insert(AgentThread {
                id: id.into(),
                project_name: id.into(),
                project_path: dir.join(id),
                provider_id: "codex".into(),
                ..Default::default()
            });
        }
        c.open_agent_studio();
        c.agent_command(SelectThread("a".into()));
        c.agent_command(ComposerEdit("in progress".into()));
        c.agent_command(PasteImage(b"\x89PNG\r\n\x1a\n".as_slice().into()));
        c.agent_command(SelectThread("b".into()));
        assert!(c.agents.media.is_empty());
        c.agent_command(ComposerEdit("/run shout straße".into()));
        c.agent_command(SendPrompt);
        assert_eq!(c.agents.local_result, "STRASSE", "{}", c.agents.notice);
        c.agent_command(ComposerEdit("/message a Ready to review".into()));
        c.agent_command(SendPrompt);
        assert_eq!(c.agents.active, "a");
        assert!(c.agents.composer.text.starts_with("in progress"));
        assert!(c.agents.composer.text.ends_with("Ready to review"));
        assert_eq!(c.agents.media.len(), 1);
        assert!(c.agents.threads.iter().all(|t| t.turns.is_empty()));
        c.apply_agent_event("b", AgentStreamEvent::Delta("second reply".into()));
        c.apply_agent_event(
            "b",
            AgentStreamEvent::Usage(zeile_services::AgentUsage {
                input: Some(234),
                output: Some(10),
                cached: None,
            }),
        );
        c.apply_agent_event("b", AgentStreamEvent::Completed { duration_ms: 2000 });
        c.agent_command(Local("/read b".into()));
        assert!(c.agents.local_result.contains("second reply"));
        assert!(!c.agents.composer.text.contains("second reply"));
        c.agent_command(SelectThread("b".into()));
        assert!(
            c.agents
                .studio_stats()
                .contains(&("Output / sec".into(), "5.0 tok".into()))
        );
        c.agent_command(NewThread);
        assert_eq!(c.agents.draft_project.as_ref(), Some(&dir.join("b")));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn ages_read_short() {
        assert_eq!(ago(1_000, 30_000), "now");
        assert_eq!(ago(0, 5 * 60_000), "5m");
        assert_eq!(ago(0, 2 * 3_600_000), "2h");
        assert_eq!(ago(0, 3 * 86_400_000), "3d");
    }
}
