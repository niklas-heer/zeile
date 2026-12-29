//! Plugin glue: host snapshots, generated buffers, sidebar panels, and applying the writes
//! a plugin run queued.

pub(crate) mod compute;
pub(crate) mod data;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, CommandId, DocumentText, Edit, GeneratedBuffer,
    LanguageId, ProjectionKind, Revision, Severity, Transaction,
};
use zeile_plugin_host::{DispatchResult, HostSnapshot, QueuedWrite};
use zeile_protocol::{
    Action, DiagnosticInfo, DirEntry, FORGE_DETAIL_WORK, FORGE_REFRESH_WORK, GitDiff,
    GitFileStatus, MAX_UI_NODES, NodeKind, PluginEvent, PluginView, UiDocument, UiNode,
    WorkRequest, json_payload,
};
use zeile_services::{DirEntryInfo, GitStatusItem, LspDiagnosticItem};
use zeile_ui_rune::{SidebarPanel, VmTelemetry};

use crate::controller::Controller;
use crate::convert;
use crate::inspector::INSPECTOR;
use crate::notes::VAULT_PLUGIN;
use crate::reviews::FORGE_PLUGIN;

/// Work items (`work` runs) one user action may cause in total, across `work` →
/// `WorkDone` → `work` chains, so a plugin can never fan out without bound.
pub(crate) const MAX_WORK_ITEMS_PER_CHAIN: usize = 32;
/// Plugin lines listed in the sidebar.
const MAX_SIDEBAR_LINES: usize = 300;
/// First retry delay after a plugin view failed; doubles per failure.
const VIEW_RETRY_BASE: Duration = Duration::from_millis(250);
/// Longest retry delay after repeated view failures.
const VIEW_RETRY_MAX: Duration = Duration::from_secs(10);
/// Keep the cross-run cache bounded even if plugins visit many different paths.
const MAX_CACHED_DIRS: usize = 64;
/// How long a folder listing is reused. Renders come in bursts (an action, its work, the
/// refresh after it); one read of the disk serves the burst.
const DIR_LISTING_TTL: Duration = Duration::from_secs(1);

/// Short-lived raw entries shared by approved directory readers in this workspace.
/// Each plugin snapshot separately pins its serialized, Git-badged answers.
#[derive(Clone, Debug, Default)]
pub(crate) struct DirListings(Arc<Mutex<DirCache>>);
type DirCache = HashMap<String, (Instant, Vec<DirEntryInfo>)>;

impl DirListings {
    pub(crate) fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn entries(&self, root: &Path, path: &str) -> Vec<DirEntryInfo> {
        let now = Instant::now();
        {
            let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|_, (at, _)| now.duration_since(*at) < DIR_LISTING_TTL);
            if let Some((_, entries)) = cache.get(path) {
                return entries.clone();
            }
        }
        let entries = zeile_services::list_workspace_dir(root, path).unwrap_or_default();
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() < MAX_CACHED_DIRS {
            cache.insert(path.to_owned(), (now, entries.clone()));
        }
        entries
    }
}

/// The status word the file tree badges an entry with.
fn git_status_word(status: GitFileStatus) -> &'static str {
    match status {
        GitFileStatus::Modified => "modified",
        GitFileStatus::Added => "added",
        GitFileStatus::Deleted => "deleted",
        GitFileStatus::Renamed => "renamed",
        GitFileStatus::Untracked => "untracked",
    }
}

/// When a plugin view last rendered, and its failure backoff.
#[derive(Debug, Clone, Default)]
pub(crate) struct ViewGate {
    /// Fingerprint of the inputs of the last successful render.
    inputs: Option<u64>,
    failures: u32,
    pub(crate) retry_at: Option<Instant>,
}

/// Validates one plugin run's edits to a buffer as a single change set: in bounds, on char
/// boundaries, and non-overlapping, so they apply together against the snapshot.
pub(crate) fn edit_batch(text: &DocumentText, mut edits: Vec<Edit>) -> Result<ChangeSet, String> {
    let len = text.len_bytes();
    for e in &edits {
        if e.start > e.end || e.end.0 > len {
            return Err(format!(
                "range {}..{} is outside the buffer",
                e.start.0, e.end.0
            ));
        }
        if text.snap(e.start) != e.start || text.snap(e.end) != e.end {
            return Err(format!(
                "range {}..{} splits a character",
                e.start.0, e.end.0
            ));
        }
    }
    edits.sort_by_key(|e| (e.start, e.end));
    if edits.windows(2).any(|w| w[0].end > w[1].start) {
        return Err("overlapping edits".to_owned());
    }
    ChangeSet::new(edits).map_err(|e| format!("{e:?}"))
}

/// The plugin's panel, followed by its view lines (actionable lines as buttons) when
/// `with_lines` is set. Skips the first line, which plugins use as a title.
pub(crate) fn sidebar_document(plugin: &str, view: &PluginView, with_lines: bool) -> UiDocument {
    let mut doc = view.panel.clone();
    if !with_lines || view.lines.len() < 2 {
        return doc;
    }
    let budget = MAX_UI_NODES
        .saturating_sub(doc.nodes.len() + 1)
        .min(MAX_SIDEBAR_LINES);
    let list = doc.nodes.len();
    doc.nodes
        .push(UiNode::new(format!("{plugin}.lines"), NodeKind::Col));
    let mut children = Vec::new();
    for (i, line) in view.lines.iter().enumerate().skip(1) {
        if children.len() >= budget {
            break;
        }
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        let id = format!("{plugin}.line.{i}");
        let node = match &line.action {
            Some(action) => UiNode {
                text: format!("{}{text}", "  ".repeat(line.depth.min(8))),
                action: Some(action.clone()),
                ..UiNode::new(id, NodeKind::Button)
            },
            None => UiNode {
                text: text.to_owned(),
                ..UiNode::new(id, NodeKind::Section)
            },
        };
        children.push(doc.nodes.len());
        doc.nodes.push(node);
    }
    doc.nodes[list].children = children;
    doc.roots.push(list);
    doc
}

/// One part of the editor state plugins read that changes on its own. A plugin re-renders
/// when a part it can read changed, and its snapshot holds only those parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    /// Which file is open: its id, kind and path.
    Source,
    /// The text of the source buffer.
    Text,
    CursorLine,
    Selections,
    /// Panes and open buffers.
    Workspace,
    /// The syntax tree, which a worker finishes some time after the edit.
    Syntax,
    /// Themes, keymaps, and the current choice of each.
    Appearance,
    /// Folder listings, read from disk on demand.
    Folders,
    /// The plugin's own saved values. Its runs are the only writer in this editor.
    Storage,
    // The parts below are serialized once and shared by every plugin that reads them.
    Symbols,
    Diagnostics,
    GitStatus,
    GitDiffs,
    Vault,
    Agenda,
    Terminal,
    Projects,
    AgentTasks,
    /// Agent threads and the providers that run them.
    Agents,
    Stats,
    Registry,
    Forge,
}

impl Part {
    pub(crate) const ALL: [Self; 22] = [
        Self::Source,
        Self::Text,
        Self::CursorLine,
        Self::Selections,
        Self::Workspace,
        Self::Syntax,
        Self::Appearance,
        Self::Folders,
        Self::Storage,
        Self::Symbols,
        Self::Diagnostics,
        Self::GitStatus,
        Self::GitDiffs,
        Self::Vault,
        Self::Agenda,
        Self::Terminal,
        Self::Projects,
        Self::AgentTasks,
        Self::Agents,
        Self::Stats,
        Self::Registry,
        Self::Forge,
    ];

    /// The parts [`Controller::studio_changed`] speaks for.
    pub(crate) const STUDIO: [Self; 5] = [
        Self::Terminal,
        Self::Projects,
        Self::AgentTasks,
        Self::Agents,
        Self::Registry,
    ];

    /// Changes to these all go through [`Controller::part_changed`] or
    /// [`Controller::studio_changed`], so a change elsewhere does not serialize them again.
    /// The others only count `inputs_rev`.
    const fn announces_itself(self) -> bool {
        !matches!(self, Self::Forge)
    }

    const fn is_payload(self) -> bool {
        self as u8 >= Self::Symbols as u8
    }
}

/// The parts of the editor state a plugin can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Reads(u32);

impl Reads {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const ALL: Self = Self((1 << Part::ALL.len()) - 1);
    /// Parts that change without `inputs_rev` or the source pane telling, and are cheap
    /// enough to look at on every frame.
    pub(crate) const UNANNOUNCED: Self = Self::of(&[
        Part::Source,
        Part::Workspace,
        Part::Syntax,
        Part::Appearance,
    ]);
    /// What a live module may read without asking, and so what its first view may need.
    const LIVE: Self = Self::of(&[
        Part::Source,
        Part::Text,
        Part::CursorLine,
        Part::Selections,
        Part::Workspace,
        Part::Syntax,
        Part::Appearance,
        Part::Folders,
        Part::Storage,
        Part::Symbols,
        Part::Diagnostics,
        Part::GitStatus,
        Part::GitDiffs,
        Part::Vault,
        Part::Agenda,
        Part::Projects,
    ]);

    const fn of(parts: &[Part]) -> Self {
        let mut bits = 0;
        let mut i = 0;
        while i < parts.len() {
            bits |= 1 << parts[i] as u32;
            i += 1;
        }
        Self(bits)
    }

    pub(crate) const fn has(self, part: Part) -> bool {
        self.0 & (1 << part as u32) != 0
    }

    pub(crate) const fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub(crate) const fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn parts(self) -> impl Iterator<Item = Part> {
        Part::ALL.into_iter().filter(move |p| self.has(*p))
    }

    /// What one extern lets a plugin read. An extern this table does not know reads
    /// everything: a plugin may refresh too often, but never misses a change.
    pub(crate) fn of_extern(name: &str) -> Self {
        // What a plugin declares, such as `keys:g x` or `advice:instead:save`, is no call.
        if name.contains(':') {
            return Self::NONE;
        }
        let parts: &[Part] = match name.strip_prefix("editor.").unwrap_or(name) {
            "buffer_id" | "buffer_kind" | "buffer_path" => &[Part::Source],
            "line_count" | "line_text" | "line_ending" | "line_start_byte" | "buffer_revision" => {
                &[Part::Source, Part::Text]
            }
            "cursor_line" => &[Part::Source, Part::CursorLine],
            "cursor_byte" | "selections_json" => &[Part::Source, Part::Text, Part::Selections],
            "syntax_query" => &[Part::Source, Part::Text, Part::Syntax],
            "workspace_json" => &[Part::Workspace],
            "appearance" => &[Part::Appearance],
            // Entries carry a Git badge.
            "list_dir" => &[Part::Folders, Part::GitStatus],
            "storage_get" => &[Part::Storage],
            "symbols_json" => &[Part::Source, Part::Symbols],
            "diagnostics_json" => &[Part::Diagnostics],
            "git_status_json" => &[Part::GitStatus],
            "git_diff_json" => &[Part::GitDiffs],
            "vault_graph_json" => &[Part::Vault],
            "org_agenda_json" => &[Part::Agenda],
            "terminal_snapshot_json" => &[Part::Terminal],
            "projects_json" => &[Part::Projects],
            "agent_activity_json" => &[Part::AgentTasks],
            "agent_providers_json" | "agent_threads_json" => &[Part::Agents],
            "stats_json" => &[Part::Stats],
            "plugins_registry_json" => &[Part::Registry],
            "forge_list_json" | "forge_detail_json" => &[Part::Forge],
            "propose_edit"
            | "jump_to"
            | "open_file"
            | "switch_projection"
            | "set_status"
            | "notify"
            | "request_work"
            | "git_stage"
            | "git_unstage"
            | "git_commit"
            | "terminal_open"
            | "terminal_send"
            | "switch_project"
            | "agent_control"
            | "plugin_manage"
            | "forge_create"
            | "forge_review"
            | "forge_checkout"
            | "set_selections"
            | "apply_edits"
            | "split_pane"
            | "focus_pane"
            | "show_buffer"
            | "storage_set"
            | "storage_remove"
            | "emit_signal"
            | "read_workspace_file"
            | "fetch_https"
            | "call_original" => &[],
            _ => return Self::ALL,
        };
        Self::of(parts)
    }
}

/// What the parts of a snapshot were when it was taken, to tell later whether a view made
/// from it still shows the editor as it is.
#[derive(Debug, Clone, Default)]
pub(crate) struct PartStates(Vec<(Part, u64)>);

impl PartStates {
    fn of(&self, part: Part) -> Option<u64> {
        self.0.iter().find(|(p, _)| *p == part).map(|(_, s)| *s)
    }
}

/// How a payload part was last serialized.
#[derive(Debug, Clone, Copy, Default)]
struct Built {
    /// What it was serialized from. The same key means the same content.
    key: Option<u64>,
    /// Counts changes of the content itself, so an update that says nothing new re-renders
    /// nobody.
    rev: u64,
}

/// The serialized parts of the editor state, shared by all plugins that read them.
#[derive(Debug, Default)]
pub(crate) struct HostPayloads {
    data: HostSnapshot,
    built: [Built; Part::ALL.len()],
}

/// The parts [`Reads::LIVE`] leaves out that `source` may read, by the names it calls.
pub(crate) fn named_reads(source: &str) -> impl Iterator<Item = &'static str> {
    ["stats_json", "plugins_registry_json"]
        .into_iter()
        .filter(move |word| source.contains(word))
}

/// Replaces `slot` and says whether that changed anything.
fn replace<T: PartialEq>(slot: &mut T, next: T) -> bool {
    let changed = *slot != next;
    if changed {
        *slot = next;
    }
    changed
}

/// Resolved paths, kept for [`DIR_LISTING_TTL`]: every lookup walks the disk, and one frame
/// asks for the same few files again and again.
#[derive(Debug)]
pub(crate) struct PathCache {
    since: Instant,
    root: PathBuf,
    canonical: HashMap<PathBuf, PathBuf>,
    relative: HashMap<PathBuf, String>,
}

impl Default for PathCache {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            root: PathBuf::new(),
            canonical: HashMap::new(),
            relative: HashMap::new(),
        }
    }
}

impl PathCache {
    fn expire(&mut self) {
        if self.since.elapsed() >= DIR_LISTING_TTL {
            *self = Self::default();
        }
    }

    fn canonical(&mut self, path: &Path) -> &Path {
        self.expire();
        if !self.canonical.contains_key(path) {
            let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            self.canonical.insert(path.to_path_buf(), real);
        }
        &self.canonical[path]
    }

    pub(crate) fn relative(&mut self, root: &Path, path: &Path) -> String {
        self.expire();
        if self.root != root {
            self.relative.clear();
            self.root = root.to_path_buf();
        }
        if let Some(known) = self.relative.get(path) {
            return known.clone();
        }
        let relative = convert::relative(root, path);
        self.relative.insert(path.to_path_buf(), relative.clone());
        relative
    }
}

impl Controller {
    /// Records that `part` changed. Call it after every change to a part that
    /// [`Part::announces_itself`], before anything refreshes.
    pub(crate) fn part_changed(&mut self, part: Part) {
        self.parts_changed(&[part]);
    }

    pub(crate) fn parts_changed(&mut self, parts: &[Part]) {
        for part in parts {
            let rev = &mut self.part_revs[*part as usize];
            *rev = rev.wrapping_add(1);
        }
        self.inputs_rev = self.inputs_rev.wrapping_add(1);
    }

    /// Everything a plugin could read, for tests that look at the payloads.
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> HostSnapshot {
        self.host_snapshot(Reads::ALL, true)
    }

    /// The parts of the editor state plugin `name` can read. Every export counts, because
    /// one snapshot serves a whole run.
    pub(crate) fn reads(&self, name: &str) -> Reads {
        self.plugins.plugin(name).map_or(Reads::NONE, |p| {
            let caps = &p.capabilities;
            caps.externs
                .iter()
                .chain(&caps.unknown)
                .map(|e| Reads::of_extern(e))
                .fold(Reads::NONE, Reads::or)
        })
    }

    /// Immutable editor state for one plugin run, describing the source buffer and holding
    /// the parts in `reads`. `fresh` serializes shared payloads again instead of trusting
    /// `inputs_rev`.
    fn host_snapshot(&self, reads: Reads, fresh: bool) -> HostSnapshot {
        let mut snap = HostSnapshot::default();
        // The broker checks every edit against the buffer, so these are always there.
        if let Some(id) = self.source
            && let Some(doc) = self.text_doc(id)
        {
            snap = HostSnapshot::new(Arc::new(doc.text().clone()));
            snap.buffer_id = i64::try_from(id.0).unwrap_or(i64::MAX);
            snap.buffer_revision = i64::try_from(doc.revision().0).unwrap_or(i64::MAX);
            snap.buffer_kind = match doc.language() {
                LanguageId::Markdown => "markdown",
                LanguageId::Org => "org",
                _ => "code",
            }
            .to_owned();
            if reads.has(Part::Source) {
                // A named scratch file has no disk path. Notes and registered
                // language tools use its tab name for type checks and navigation.
                snap.buffer_path = match doc.path() {
                    Some(p) => self.rel_path(p),
                    None if doc.language().is_rich_prose()
                        || self.language_provider(id).is_some() =>
                    {
                        doc.title()
                    }
                    None => String::new(),
                };
            }
            snap.cursor_line = i64::try_from(self.cursor_line(id)).unwrap_or(0);
        }
        if reads.has(Part::Selections) || reads.has(Part::Workspace) {
            self.fill_editing_snapshot(&mut snap);
        }
        if reads.has(Part::Syntax) {
            self.fill_syntax_snapshot(&mut snap);
        }
        for part in reads.parts().filter(|p| p.is_payload()) {
            self.update_payload(part, fresh);
            let data = &self.payloads.borrow().data;
            match part {
                Part::Symbols => snap.symbols_json.clone_from(&data.symbols_json),
                Part::Diagnostics => snap.diagnostics_json.clone_from(&data.diagnostics_json),
                Part::GitStatus => snap.git_status_json.clone_from(&data.git_status_json),
                Part::GitDiffs => snap.git_diffs.clone_from(&data.git_diffs),
                Part::Vault => snap.vault_graph_json.clone_from(&data.vault_graph_json),
                Part::Agenda => snap.org_agenda_json.clone_from(&data.org_agenda_json),
                Part::Terminal => snap
                    .terminal_snapshot_json
                    .clone_from(&data.terminal_snapshot_json),
                Part::Projects => snap.projects_json.clone_from(&data.projects_json),
                Part::AgentTasks => snap
                    .agent_activity_json
                    .clone_from(&data.agent_activity_json),
                Part::Agents => {
                    snap.agent_providers_json
                        .clone_from(&data.agent_providers_json);
                    snap.agent_threads_json.clone_from(&data.agent_threads_json);
                }
                Part::Stats => snap.stats.clone_from(&data.stats),
                Part::Registry => snap
                    .plugins_registry_json
                    .clone_from(&data.plugins_registry_json),
                Part::Forge => {
                    snap.forge_list_json.clone_from(&data.forge_list_json);
                    snap.forge_details.clone_from(&data.forge_details);
                }
                _ => {}
            }
        }
        snap
    }

    /// Serializes a payload part again when something it is made from may have changed, or
    /// always when `fresh`. Returns how often its content changed so far.
    fn update_payload(&self, part: Part, fresh: bool) -> u64 {
        // Scenes set their content directly, without counting revisions.
        let key = self.payload_key(part).filter(|_| !self.offline);
        let slot = part as usize;
        {
            let built = self.payloads.borrow().built[slot];
            if !fresh && key.is_some() && built.key == key {
                return built.rev;
            }
        }
        // Serialized before the borrow below: some of these look at other cached state.
        let mut next = HostSnapshot::default();
        match part {
            Part::Symbols => {
                let symbols = self.source.map_or(&[][..], |id| self.buffer_symbols(id));
                next.symbols_json = json_payload(symbols).unwrap_or_else(|_| "[]".into());
            }
            Part::Diagnostics => next.diagnostics_json = self.diagnostics_payload(),
            Part::GitStatus => {
                next.git_status_json =
                    json_payload(&self.git_status).unwrap_or_else(|_| "[]".into());
            }
            Part::GitDiffs => next.git_diffs = self.diff_payloads(),
            Part::Vault => next
                .vault_graph_json
                .clone_from(&self.knowledge().graph_json),
            Part::Agenda => next
                .org_agenda_json
                .clone_from(&self.knowledge().agenda_json),
            Part::Agents => self.fill_agent_snapshot(&mut next),
            Part::Forge => self.forge.fill_snapshot(&mut next),
            _ => self.fill_studio_part(part, &mut next),
        }
        let mut payloads = self.payloads.borrow_mut();
        let HostPayloads { data, built } = &mut *payloads;
        let changed = match part {
            Part::Symbols => replace(&mut data.symbols_json, next.symbols_json),
            Part::Diagnostics => replace(&mut data.diagnostics_json, next.diagnostics_json),
            Part::GitStatus => replace(&mut data.git_status_json, next.git_status_json),
            Part::GitDiffs => replace(&mut data.git_diffs, next.git_diffs),
            Part::Vault => replace(&mut data.vault_graph_json, next.vault_graph_json),
            Part::Agenda => replace(&mut data.org_agenda_json, next.org_agenda_json),
            Part::Terminal => replace(
                &mut data.terminal_snapshot_json,
                next.terminal_snapshot_json,
            ),
            Part::Projects => replace(&mut data.projects_json, next.projects_json),
            Part::AgentTasks => replace(&mut data.agent_activity_json, next.agent_activity_json),
            Part::Agents => {
                replace(&mut data.agent_providers_json, next.agent_providers_json)
                    | replace(&mut data.agent_threads_json, next.agent_threads_json)
            }
            Part::Stats => replace(&mut data.stats, next.stats),
            Part::Registry => replace(&mut data.plugins_registry_json, next.plugins_registry_json),
            Part::Forge => {
                replace(&mut data.forge_list_json, next.forge_list_json)
                    | replace(&mut data.forge_details, next.forge_details)
            }
            _ => false,
        };
        built[slot].key = key;
        built[slot].rev += u64::from(changed);
        built[slot].rev
    }

    /// Identifies what a payload is serialized from, or `None` when only serializing it
    /// tells. Whoever changes shared state counts `inputs_rev` up; these keys add what
    /// changes without that.
    fn payload_key(&self, part: Part) -> Option<u64> {
        let mut h = std::hash::DefaultHasher::new();
        match part {
            Part::Vault | Part::Agenda => return Some(self.knowledge_key()),
            // Its own cache knows when the database moved on.
            Part::Stats => return None,
            // The tools of a language plugin belong to one revision.
            Part::Symbols => self
                .source_revision()
                .map(|(id, rev)| (id.0, rev.0))
                .hash(&mut h),
            // Columns are converted with the text of the open file they are in.
            Part::Diagnostics if self.diagnostics.is_empty() => {}
            Part::Diagnostics => {
                let mut paths = self.paths.borrow_mut();
                for (id, b) in self.ws.buffers() {
                    if let Some(doc) = b.as_text_document()
                        && let Some(path) = doc.path()
                        && self.diagnostics.contains_key(paths.canonical(path))
                    {
                        (id.0, doc.revision().0, path).hash(&mut h);
                    }
                }
            }
            Part::Registry => {
                self.clock().hash(&mut h);
                self.config.config().plugins.hash(&mut h);
                for name in &self.studio.disabled {
                    name.hash(&mut h);
                }
                for p in self.plugins.active_plugins() {
                    p.name.hash(&mut h);
                }
            }
            _ => {}
        }
        if part.announces_itself() {
            self.part_revs[part as usize].hash(&mut h);
        } else {
            self.inputs_rev.hash(&mut h);
        }
        Some(h.finish())
    }

    /// Seconds since start. Parts read from disk may change behind the editor's back, so
    /// whatever else wakes a plugin lets it look again once a second.
    fn clock(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// Identifies the current state of one part, as plugin `name` reads it.
    fn part_state(&self, name: &str, part: Part, h: &mut impl Hasher) {
        let source = self.source.and_then(|id| Some((id, self.text_doc(id)?)));
        match part {
            Part::Source => {
                if let Some((id, doc)) = source {
                    (id.0, doc.language(), doc.path()).hash(h);
                    if doc.path().is_none() {
                        doc.title().hash(h);
                        self.language_provider(id).is_some().hash(h);
                    }
                }
            }
            Part::Text => source.map(|(_, doc)| doc.revision().0).hash(h),
            Part::CursorLine => source.map(|(id, _)| self.cursor_line(id)).hash(h),
            Part::Selections => {
                let pane = source
                    .and_then(|(id, _)| self.pane_showing(id))
                    .and_then(|p| self.ws.pane(p));
                pane.map(|p| (p.id.0, &p.selections)).hash(h);
            }
            Part::Workspace => {
                self.source.map(|id| id.0).hash(h);
                self.ws.active_pane_id().0.hash(h);
                for id in self.ws.layout().panes() {
                    if let Some(p) = self.ws.pane(id) {
                        (p.id.0, p.buffer_id.0, p.projection).hash(h);
                    }
                }
                for id in self.ws.recent_buffers() {
                    id.0.hash(h);
                    match self.ws.buffer(id) {
                        Some(BufferKind::Text(d)) if d.path().is_some() => {
                            (d.path(), d.is_modified()).hash(h);
                        }
                        Some(BufferKind::Text(d)) => (d.title(), d.is_modified()).hash(h),
                        Some(other) => other.title().hash(h),
                        None => {}
                    }
                }
            }
            Part::Syntax => source
                .and_then(|(id, _)| self.hub.syntax_trees().get(id))
                .map(|tree| tree.revision().0)
                .hash(h),
            Part::Appearance => {
                self.theme_id.hash(h);
                self.ws.keymap().preset().id().hash(h);
                for theme in self.themes.all() {
                    let custom = self.themes.is_custom(&theme.id);
                    (
                        &theme.id,
                        &theme.name,
                        &theme.family,
                        theme.is_light,
                        custom,
                    )
                        .hash(h);
                }
            }
            Part::Folders => (self.part_revs[part as usize], self.clock()).hash(h),
            // Another window may write the file, which only the clock notices.
            Part::Storage => (self.storage_revs.get(name), self.clock()).hash(h),
            payload => self.update_payload(payload, false).hash(h),
        }
    }

    /// A fingerprint of every part in `reads`, as plugin `name` reads them.
    pub(crate) fn reads_state(&self, name: &str, reads: Reads) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        for part in reads.parts() {
            self.part_state(name, part, &mut h);
        }
        h.finish()
    }

    fn state_of(&self, name: &str, part: Part) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        self.part_state(name, part, &mut h);
        h.finish()
    }

    fn part_states(&self, name: &str, reads: Reads) -> PartStates {
        let states = reads.parts().map(|p| (p, self.state_of(name, p)));
        PartStates(states.collect())
    }

    fn diagnostics_payload(&self) -> String {
        let mut paths = self.paths.borrow_mut();
        let mut texts: HashMap<PathBuf, &DocumentText> = HashMap::new();
        if !self.diagnostics.is_empty() {
            for (_, b) in self.ws.buffers() {
                if let Some(doc) = b.as_text_document()
                    && let Some(path) = doc.path()
                {
                    let real = paths.canonical(path).to_path_buf();
                    texts.entry(real).or_insert_with(|| doc.text());
                }
            }
        }
        let mut all = Vec::new();
        for (path, items) in &self.diagnostics {
            let text = texts.get(path).copied();
            for item in items {
                // Every item names its file, and resolving that walks the disk. Convert
                // the rest without a path and put the cached one in.
                let bare = LspDiagnosticItem {
                    path: String::new(),
                    ..item.clone()
                };
                all.push(DiagnosticInfo {
                    path: paths.relative(&self.root, Path::new(&item.path)),
                    ..convert::diagnostic_info(&bare, Path::new(""), text)
                });
            }
        }
        json_payload(&all).unwrap_or_else(|_| "[]".into())
    }

    /// The cached diffs as plugin payloads by path: the staged side first, then the
    /// unstaged side, so a partially staged file shows both.
    fn diff_payloads(&self) -> BTreeMap<String, String> {
        let mut by_path: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for staged in [true, false] {
            for ((path, side), lines) in &self.git_diffs {
                if *side == staged {
                    by_path
                        .entry(path.as_str())
                        .or_default()
                        .extend(lines.iter().cloned());
                }
            }
        }
        by_path
            .into_iter()
            .filter_map(|(path, lines)| {
                let diff = GitDiff {
                    path: path.to_owned(),
                    lines,
                };
                Some((path.to_owned(), json_payload(&diff).ok()?))
            })
            .collect()
    }

    pub(crate) fn reads_directories(&self, name: &str) -> bool {
        self.plugins
            .plugin(name)
            .is_some_and(|p| p.is_runnable() && p.capabilities.externs.contains("editor.list_dir"))
    }

    /// The state plugin `name` can read, for a run that may act on it.
    pub(crate) fn plugin_snapshot(&self, name: &str) -> HostSnapshot {
        self.snapshot_for(name, true)
    }

    /// The same for a run that cannot write, such as a view. These run whenever something
    /// changed, so they share what `inputs_rev` says is current.
    pub(crate) fn view_snapshot(&self, name: &str) -> HostSnapshot {
        self.snapshot_for(name, false)
    }

    /// The broker resolves paths and charges the listing budget before calling
    /// the provider. No dependency on a particular plugin name or state schema.
    fn snapshot_for(&self, name: &str, fresh: bool) -> HostSnapshot {
        let mut snap = self.host_snapshot(self.reads(name), fresh);
        if self.reads_appearance(name) {
            self.fill_appearance_snapshot(&mut snap);
        }
        if self.reads_storage(name) {
            self.fill_storage_snapshot(name, &mut snap);
        }
        if self.reads_directories(name) {
            self.fill_folder_snapshot(&mut snap);
        }
        snap
    }

    fn fill_appearance_snapshot(&self, snap: &mut HostSnapshot) {
        crate::appearance::fill(
            snap,
            &self.themes,
            &self.theme_id,
            self.ws.keymap().preset(),
        );
    }

    /// The state the next version of installed plugin `name` starts against on a worker,
    /// as far as the running version reads it.
    pub(crate) fn pinned_snapshot(&self, name: &str) -> (HostSnapshot, PartStates) {
        let states = self.part_states(name, self.reads(name));
        (self.view_snapshot(name), states)
    }

    /// The state a live change starts against. Nobody knows yet what `source` reads, so it
    /// holds what any live module may, what the person allowed this one (`reaches`), and
    /// the parts that take a trip to the disk only when the source names them.
    pub(crate) fn live_snapshot(
        &self,
        name: &str,
        source: &str,
        reaches: &BTreeSet<String>,
    ) -> (HostSnapshot, PartStates) {
        let reads = named_reads(source)
            .map(Reads::of_extern)
            .chain(reaches.iter().map(|name| Reads::of_extern(name)))
            .fold(Reads::LIVE.or(self.reads(name)), Reads::or);
        let states = self.part_states(name, reads);
        let mut snap = self.host_snapshot(reads, false);
        self.fill_appearance_snapshot(&mut snap);
        self.fill_live_storage(name, &mut snap);
        self.fill_folder_snapshot(&mut snap);
        (snap, states)
    }

    fn fill_folder_snapshot(&self, snap: &mut HostSnapshot) {
        let root = self.root.clone();
        let cache = self.dir_listings.clone();
        let pinned = Mutex::new(HashMap::<String, String>::new());
        let status: Vec<GitStatusItem> = self
            .git_status
            .iter()
            .map(|e| GitStatusItem {
                path: e.path.clone(),
                staged: e.staged,
                unstaged: e.unstaged,
                status: git_status_word(e.status).to_owned(),
            })
            .collect();
        snap.directory_reader = Some(Arc::new(move |path| {
            let mut answers = pinned.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(answer) = answers.get(path) {
                return answer.clone();
            }
            let mut entries = cache.entries(&root, path);
            zeile_services::apply_git_status(&mut entries, &status);
            let payload: Vec<DirEntry> = entries
                .into_iter()
                .map(|e| DirEntry {
                    name: e.name,
                    path: e.rel_path,
                    is_dir: e.is_dir,
                    git_status: e.git_status.unwrap_or_default(),
                })
                .collect();
            let json = json_payload(&payload).unwrap_or_else(|_| "[]".into());
            answers.insert(path.to_owned(), json.clone());
            json
        }));
    }

    pub(crate) fn files_changed(&mut self) {
        self.dir_listings.clear();
        self.paths.take();
        self.part_changed(Part::Folders);
        let readers: Vec<_> = self
            .plugins
            .active_plugins()
            .filter(|p| p.capabilities.externs.contains("editor.list_dir"))
            .map(|p| p.name.clone())
            .collect();
        for name in readers {
            self.refresh_plugin(&name);
        }
    }

    /// The source buffer and its revision, as a plugin snapshot sees it.
    pub(crate) fn source_revision(&self) -> Option<(BufferId, Revision)> {
        let id = self.source?;
        Some((id, self.text_doc(id)?.revision()))
    }

    fn note_telemetry(&mut self, plugin: &str) {
        if let Some(p) = self.plugins.plugin(plugin) {
            self.telemetry = Some(VmTelemetry {
                plugin: plugin.to_owned(),
                duration_us: p.telemetry.duration_us,
                fuel: p.telemetry.fuel_used,
            });
        }
    }

    /// The plugin's generated buffer, if it still exists.
    pub(crate) fn plugin_buffer(&self, name: &str) -> Option<BufferId> {
        self.plugin_buffers
            .get(name)
            .copied()
            .filter(|id| self.ws.buffer(*id).is_some())
    }

    /// The plugin's buffer is shown in a pane or its panel in the sidebar.
    pub(crate) fn plugin_visible(&self, name: &str) -> bool {
        self.live_docked(name)
            || (self.config.config().layout.panels.contains_key(name) && !self.is_closed(name))
            || (name == VAULT_PLUGIN && self.graph_pane().is_some())
            || self.sidebar_plugin.as_deref() == Some(name)
            || self.plugin_pane_shown(name)
    }

    /// A fingerprint of everything that decides what this plugin shows: the parts of the
    /// editor it can read, its running version, and how the sidebar presents it.
    fn view_inputs(&self, name: &str) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        self.reads_state(name, self.reads(name)).hash(&mut h);
        self.plugins.plugin(name).map(|p| p.generation).hash(&mut h);
        if self.sidebar_plugin.as_deref() == Some(name) {
            self.plugin_pane_shown(name).hash(&mut h);
        }
        h.finish()
    }

    /// Whether the plugin's view shows what it would show if it ran now.
    pub(crate) fn view_is_current(&self, name: &str) -> bool {
        self.plugins
            .plugin(name)
            .is_some_and(|p| p.view.is_some() && !p.view_dirty)
            && self
                .view_gates
                .get(name)
                .and_then(|gate| gate.inputs)
                .is_some_and(|inputs| inputs == self.view_inputs(name))
    }

    /// When a view that failed renders again.
    pub(crate) fn view_retry_at(&self, name: &str) -> Option<Instant> {
        self.view_gates.get(name)?.retry_at
    }

    /// The plugin's generated buffer is open in a pane.
    fn plugin_pane_shown(&self, name: &str) -> bool {
        self.plugin_buffer(name)
            .is_some_and(|id| self.ws.panes().any(|p| p.buffer_id == id))
    }

    /// Renders the plugin's view and returns it, tracking failures for backoff.
    pub(crate) fn render_view(&mut self, name: &str) -> Option<PluginView> {
        let inputs = self.view_inputs(name);
        let snap = self.view_snapshot(name);
        let result = self.plugins.refresh_view(name, &snap).cloned();
        self.note_telemetry(name);
        let gate = self.view_gates.entry(name.to_owned()).or_default();
        match result {
            Ok(view) => {
                *gate = ViewGate {
                    inputs: Some(inputs),
                    failures: 0,
                    retry_at: None,
                };
                if name == VAULT_PLUGIN {
                    self.note_vault_view(&view.panel);
                    self.bump();
                }
                Some(view)
            }
            Err(e) => {
                gate.failures = gate.failures.saturating_add(1);
                gate.inputs = None;
                let backoff = VIEW_RETRY_BASE
                    .saturating_mul(1 << gate.failures.min(6).saturating_sub(1))
                    .min(VIEW_RETRY_MAX);
                gate.retry_at = Some(Instant::now() + backoff);
                self.plugin_failed(name, &format!("plugin {name}: {e}"));
                None
            }
        }
    }

    /// Reports a failed run. An agent tries things out, and a live module that keeps
    /// failing goes back on its own, so its failures do not interrupt the person.
    pub(crate) fn plugin_failed(&mut self, name: &str, message: &str) {
        if self.is_live(name) {
            self.bump();
        } else {
            self.status(Severity::Error, message);
        }
    }

    /// Re-renders a visible plugin when something it reads changed (and it is not backing
    /// off after a failure).
    pub(crate) fn refresh_plugin(&mut self, name: &str) {
        if let Some(names) = &mut self.deferred_refresh {
            names.insert(name.to_owned());
            return;
        }
        if name == INSPECTOR {
            self.refresh_inspector();
            return;
        }
        if self.view_is_current(name)
            || self
                .view_gates
                .get(name)
                .and_then(|gate| gate.retry_at)
                .is_some_and(|t| Instant::now() < t)
        {
            return;
        }
        self.refresh_plugin_now(name);
    }

    /// Re-renders a visible plugin into its buffer and sidebar panel unconditionally (its
    /// own state changed, or it was just approved).
    pub(crate) fn refresh_plugin_now(&mut self, name: &str) {
        if name == INSPECTOR {
            self.refresh_inspector();
            return;
        }
        if self.live_held(name) {
            return;
        }
        if !self.plugin_visible(name)
            && self.plugin_buffer(name).is_none()
            && !self.plugins.plugin(name).is_some_and(|p| {
                p.is_runnable()
                    && p.module
                        .as_ref()
                        .is_some_and(|m| m.extensions.live || m.extensions.language.is_some())
            })
        {
            return;
        }
        if let Some(view) = self.render_view(name) {
            self.present_view(name, &view);
        }
    }

    /// Shows the view a worker rendered for a version that just went into service, or
    /// renders it again when something it reads moved on meanwhile.
    pub(crate) fn show_prepared_view(&mut self, name: &str, seen: &PartStates) {
        let current = self
            .reads(name)
            .parts()
            .all(|part| seen.of(part) == Some(self.state_of(name, part)));
        let view = self
            .plugins
            .plugin(name)
            .filter(|p| current && !p.view_dirty)
            .and_then(|p| p.view.clone());
        let Some(view) = view else {
            self.view_gates.remove(name);
            self.refresh_plugin_now(name);
            return;
        };
        let inputs = Some(self.view_inputs(name));
        let gate = ViewGate {
            inputs,
            ..ViewGate::default()
        };
        self.view_gates.insert(name.to_owned(), gate);
        self.present_view(name, &view);
    }

    /// Puts a rendered view where the plugin is shown.
    fn present_view(&mut self, name: &str, view: &PluginView) {
        if let Some(id) = self.plugin_buffer(name) {
            let lines = view.lines.iter().map(convert::generated_line).collect();
            self.ws.update_generated(id, lines);
        }
        if self.sidebar_plugin.as_deref() == Some(name) {
            let canvas = self.canvas_owner().is_some();
            self.set_sidebar_panel(name, view);
            // A canvas takes the keyboard, so a live module gets one when the person opens
            // it and not by changing.
            if !canvas && self.is_live(name) {
                for panel in &mut self.sidebar {
                    panel.document.layout = "sidebar".into();
                }
            }
        }
        self.bump();
    }

    /// Re-renders every visible plugin whose inputs changed.
    pub(crate) fn refresh_open_plugins(&mut self) {
        let mut names: Vec<String> = self.plugin_buffers.keys().cloned().collect();
        names.extend(self.sidebar_plugin.clone());
        names.extend(
            self.config
                .config()
                .layout
                .panels
                .keys()
                .filter(|n| self.plugins.plugin(n).is_some_and(|p| p.is_runnable()))
                .filter(|n| !self.is_closed(n))
                .cloned(),
        );
        names.extend(self.live_dock_names());
        if self.graph_pane().is_some() {
            names.push(VAULT_PLUGIN.to_owned());
        }
        names.sort();
        names.dedup();
        for name in names {
            self.refresh_plugin(&name);
        }
    }

    pub(crate) fn set_sidebar_panel(&mut self, name: &str, view: &PluginView) {
        // Without a pane showing the plugin's buffer, its lines go into the sidebar too.
        // A plugin that draws a panel already shows its content there, so the plain
        // lines would only repeat it below.
        let rich_panel = !view.panel.nodes.is_empty();
        let with_lines = !rich_panel && !self.plugin_pane_shown(name);
        let mut document = sidebar_document(name, view, with_lines);
        // A canvas covers the text and takes the keyboard.
        if document.panel_layout() == zeile_protocol::PanelLayout::Canvas
            && self.takes_no_keys(name)
        {
            document.layout = "sidebar".into();
        }
        self.sidebar = vec![SidebarPanel {
            plugin: name.to_owned(),
            title: view.title.clone(),
            document,
        }];
        self.sidebar_plugin = Some(name.to_owned());
    }

    /// Puts the open panel where it belongs after plugins were switched off or on: a canvas
    /// stands beside the text while they are off.
    pub(crate) fn show_panel_again(&mut self) {
        let shown = self.sidebar.first().map(|p| p.plugin.clone());
        if let Some(name) = shown
            && let Some(view) = self.plugins.view(&name).cloned()
            && view.panel.panel_layout() == zeile_protocol::PanelLayout::Canvas
        {
            self.set_sidebar_panel(&name, &view);
        }
    }

    /// Shows a plugin's panel in the sidebar.
    pub(crate) fn show_sidebar(&mut self, name: &str) {
        if self.open_closed_panel(name) {
            return;
        }
        let name = &self.running_name(name);
        if self.replace_sidebar_plugin(name) {
            return;
        }
        self.leave_zen_for_panel();
        if name == INSPECTOR {
            self.open_inspector(None);
            return;
        }
        if self.plugins.plugin(name).is_none() {
            self.status(Severity::Error, format!("no plugin named `{name}`"));
            return;
        }
        if self.say_live_held(name) {
            return;
        }
        if let Some(view) = self.render_view(name) {
            if let Some(surface) = crate::appearance::design_surface(&view)
                && let Some(opened) = self.present_design(surface, &view, Some(name))
            {
                if !opened {
                    self.status(
                        Severity::Warning,
                        "Check the screen's choices and action IDs",
                    );
                }
                return;
            }
            if view.panel.layout == "picker" {
                self.present_picker(name, &view);
                return;
            }
            self.set_sidebar_panel(name, &view);
            self.bump();
        }
    }

    /// Opens (or focuses) a plugin's generated buffer in a split and shows its panel.
    pub fn open_plugin_buffer(&mut self, name: &str) {
        if !self.show_replacement_for_plugin(name) {
            self.open_default_plugin_buffer(name);
        }
    }

    pub(crate) fn open_default_plugin_buffer(&mut self, name: &str) {
        self.leave_zen_for_panel();
        if self.plugins.plugin(name).is_none() {
            self.status(Severity::Error, format!("no plugin named `{name}`"));
            return;
        }
        let name = &self.running_name(name);
        if self.say_live_held(name) {
            return;
        }
        if self.source.is_none() {
            self.note_focus();
        }
        let Some(view) = self.render_view(name) else {
            return;
        };
        let lines = view.lines.iter().map(convert::generated_line).collect();
        let id = match self.plugin_buffer(name) {
            Some(id) => {
                self.ws.update_generated(id, lines);
                id
            }
            None => self
                .ws
                .add_buffer(BufferKind::Generated(GeneratedBuffer::new(
                    name,
                    view.title.clone(),
                    lines,
                ))),
        };
        self.plugin_buffers.insert(name.to_owned(), id);
        if let Some(p) = self.pane_showing(id) {
            self.ws.focus_pane(p);
        } else {
            let reuse = self
                .ws
                .panes()
                .find(|p| matches!(self.ws.buffer(p.buffer_id), Some(BufferKind::Generated(_))))
                .map(|p| p.id);
            match reuse {
                Some(p) => {
                    self.ws.focus_pane(p);
                }
                None => {
                    self.focus_text_pane();
                    self.ws.execute_command(CommandId::SplitVertical);
                }
            }
            self.ws.show_buffer(id);
        }
        if view.panel.panel_layout() == zeile_protocol::PanelLayout::Canvas {
            if self.canvas_owner().is_some() {
                self.sidebar.clear();
                self.sidebar_plugin = None;
            }
        } else if !view.panel.nodes.is_empty() {
            self.set_sidebar_panel(name, &view);
        }
        if name == "git_status" {
            self.refresh_git_status();
        }
        // The panel never asks for the list by itself: showing it does.
        if name == FORGE_PLUGIN {
            self.ensure_forge_list();
        }
        self.bump();
    }

    /// Closes a plugin's pane when it is shown, otherwise opens it.
    pub(crate) fn toggle_plugin_buffer(&mut self, name: &str) {
        if self.replace_sidebar_plugin(name) {
            return;
        }
        let shown = self
            .plugin_buffer(name)
            .and_then(|id| self.pane_showing(id));
        let Some(pane) = shown else {
            self.open_default_plugin_buffer(name);
            return;
        };
        if self.ws.layout().panes().len() > 1 {
            self.ws.focus_pane(pane);
            self.ws.execute_command(CommandId::ClosePane);
        } else if let Some(src) = self.source {
            self.ws.show_buffer(src);
        }
        if self.sidebar_plugin.as_deref() == Some(name) {
            self.sidebar.clear();
            self.sidebar_plugin = None;
        }
        self.focus_text_pane();
        self.bump();
    }

    /// What a key on `line` of the plugin's buffer would dispatch, resolved like the
    /// supervisor resolves it.
    fn resolved_key_action(&self, plugin: &str, key: &str, line: usize) -> Option<Action> {
        let view = self.plugins.view(plugin)?;
        let line_action = view.lines.get(line).and_then(|l| l.action.as_ref());
        match (view.keys.get(key), line_action) {
            (Some(binding), _) => Some(Action::resolve_key_binding(binding, line_action)),
            (None, Some(action)) if key == "Enter" => Some(action.clone()),
            _ => None,
        }
    }

    /// A key pressed in a plugin's generated buffer with the cursor on `line`.
    pub(crate) fn plugin_key(&mut self, plugin: &str, key: &str, line: usize) {
        let resolved = self.resolved_key_action(plugin, key, line);
        if resolved
            .as_ref()
            .is_some_and(|a| self.prompt_for_action(plugin, a))
        {
            return;
        }
        if resolved.as_ref().is_some_and(|a| a.name == "files:refresh")
            && self.reads_directories(plugin)
        {
            self.dir_listings.clear();
        }
        if let Some(action) = &resolved
            && self.forge_host_action(plugin, action)
        {
            return;
        }
        let snap_rev = self.source_revision();
        let snap = self.plugin_snapshot(plugin);
        let result = self.plugins.dispatch_key(plugin, key, line, &snap);
        self.apply_dispatch(plugin, result, snap_rev);
    }

    /// A panel button or item.
    pub(crate) fn plugin_action(&mut self, plugin: &str, action: Action) {
        if plugin == INSPECTOR {
            self.inspector_action(&action);
            return;
        }
        if self.prompt_for_action(plugin, &action) {
            return;
        }
        if action.name == "files:refresh" && self.reads_directories(plugin) {
            self.dir_listings.clear();
        }
        if self.forge_host_action(plugin, &action) {
            return;
        }
        self.dispatch_plugin_action(plugin, action);
    }

    /// Deliver only to this module. Submissions and palette commands cannot
    /// invoke host shortcuts by choosing a built-in action name.
    pub(crate) fn dispatch_plugin_action(&mut self, plugin: &str, action: Action) {
        // A panel or prompt can outlive the file its language command belongs to.
        if self.plugins.plugin(plugin).is_some_and(|p| p.is_runnable())
            && self.extension(plugin).is_none()
        {
            self.status(
                Severity::Warning,
                format!("{plugin} is inactive for this file"),
            );
            return;
        }
        let snap_rev = self.source_revision();
        let snap = self.plugin_snapshot(plugin);
        let result = self
            .plugins
            .dispatch_event(plugin, PluginEvent::Action(action), &snap);
        self.apply_dispatch(plugin, result, snap_rev);
    }

    /// Applies a run's writes, then runs the `work` it requested from a bounded queue
    /// (at most [`MAX_WORK_ITEMS_PER_CHAIN`] items in total), then refreshes the view once.
    /// `snap_rev` is the source buffer revision the run's snapshot described.
    pub(crate) fn apply_dispatch(
        &mut self,
        plugin: &str,
        result: DispatchResult,
        snap_rev: Option<(BufferId, Revision)>,
    ) {
        let mut queue: VecDeque<WorkRequest> = VecDeque::new();
        let epoch = self.workspace_epoch;
        // Statistics are written to disk, and nothing about a live module is.
        if !self.is_live(plugin) {
            self.record_plugin_activity(plugin);
        }
        let mut dirty = self.apply_result(plugin, result, snap_rev, &mut queue);
        let mut ran = 0;
        while let Some(req) = queue.pop_front() {
            if ran >= MAX_WORK_ITEMS_PER_CHAIN {
                queue.push_front(req);
                break;
            }
            ran += 1;
            if req.kind == "zeile.timer" {
                self.schedule_timer(plugin, req, epoch);
                continue;
            }
            if req.kind == "zeile.compute" {
                self.queue_compute(plugin, req, snap_rev);
                continue;
            }
            let snap_rev = self.source_revision();
            let snap = self.plugin_snapshot(plugin);
            let work = self.plugins.dispatch_work(plugin, &req, &snap);
            dirty |= self.apply_result(plugin, work.result, snap_rev, &mut queue);
            if let Some(reply) = work.reply {
                let snap_rev = self.source_revision();
                let snap = self.plugin_snapshot(plugin);
                let done = self.plugins.dispatch_event(
                    plugin,
                    PluginEvent::WorkDone {
                        id: reply.id,
                        payload_json: reply.payload_json,
                    },
                    &snap,
                );
                dirty |= self.apply_result(plugin, done, snap_rev, &mut queue);
            }
        }
        if !queue.is_empty() {
            self.status(
                Severity::Warning,
                format!(
                    "plugin {plugin}: stopped after {MAX_WORK_ITEMS_PER_CHAIN} work items ({} dropped)",
                    queue.len()
                ),
            );
        }
        // Signals queued by this chain's runs: deliver only once every write committed.
        self.deliver_signals();
        if dirty {
            self.refresh_plugin_now(plugin);
        }
        self.bump();
    }

    /// Applies one run's result: its edits as one atomic transaction per buffer, then its
    /// other writes in order. Requested work is queued. Returns whether the view is dirty.
    fn apply_result(
        &mut self,
        plugin: &str,
        result: DispatchResult,
        snap_rev: Option<(BufferId, Revision)>,
        queue: &mut VecDeque<WorkRequest>,
    ) -> bool {
        self.note_telemetry(plugin);
        if let Some(e) = &result.error {
            self.status(Severity::Error, format!("plugin {plugin}: {e}"));
        }
        if let Some(v) = result.rejected.first() {
            self.status(
                Severity::Warning,
                format!("plugin {plugin}: write refused: {v:?}"),
            );
        }
        // `editor.notify`: the broker already bounded and checked these.
        let live = self.is_live(plugin);
        for mut toast in result.toasts {
            if live {
                // Toasts outlive a pause and speak with the editor's voice.
                toast.title = format!("{plugin}: {}", toast.title);
                toast.action_cmd.clear();
            }
            // The run was about this text, whatever is in front.
            match snap_rev {
                Some((text, _)) => self.push_toast_about(toast, text),
                None => self.push_toast(toast),
            }
        }
        let mut batches: Vec<(BufferId, Vec<Edit>)> = Vec::new();
        let mut storage = Vec::new();
        let mut rest = Vec::new();
        for write in result.writes {
            match write {
                QueuedWrite::ProposeEdit {
                    buffer_id,
                    start_byte,
                    end_byte,
                    insert,
                } => {
                    let id = BufferId(u64::try_from(buffer_id).unwrap_or(u64::MAX));
                    let edit = Edit::new(ByteOffset(start_byte), ByteOffset(end_byte), insert);
                    match batches.iter_mut().find(|(b, _)| *b == id) {
                        Some((_, edits)) => edits.push(edit),
                        None => batches.push((id, vec![edit])),
                    }
                }
                // `editor.storage_*`: committed together, all or nothing.
                write if write.is_storage() => storage.push(write),
                other => rest.push(other),
            }
        }
        if !batches.is_empty() {
            self.apply_edit_batches(plugin, batches, snap_rev);
        }
        self.commit_plugin_storage(plugin, storage);
        for write in rest {
            self.apply_write(plugin, write, queue);
        }
        result.view_dirty
    }

    /// Applies each buffer's edits as one transaction (one undo step) against the revision
    /// the plugin saw; any invalid edit refuses that buffer's whole batch.
    fn apply_edit_batches(
        &mut self,
        plugin: &str,
        batches: Vec<(BufferId, Vec<Edit>)>,
        snap_rev: Option<(BufferId, Revision)>,
    ) {
        for (id, edits) in batches {
            let Some(doc) = self.text_doc(id) else {
                self.status(
                    Severity::Error,
                    format!("plugin {plugin}: edit refused: no text buffer {}", id.0),
                );
                continue;
            };
            let expected = match snap_rev {
                Some((b, rev)) if b == id => rev,
                _ => doc.revision(),
            };
            let applied = edit_batch(doc.text(), edits).and_then(|set| {
                let tx = Transaction::new(set).with_expected_revision(expected);
                self.ws
                    .apply_own_step(id, &tx)
                    .map(|_| ())
                    .map_err(|e| format!("{e:?}"))
            });
            if let Err(e) = applied {
                self.status(
                    Severity::Error,
                    format!("plugin {plugin}: edit refused: {e}"),
                );
            }
        }
        self.sync();
    }

    fn apply_write(&mut self, plugin: &str, write: QueuedWrite, queue: &mut VecDeque<WorkRequest>) {
        match write {
            // Batched into one transaction per buffer by `apply_result`.
            QueuedWrite::ProposeEdit { .. } => {}
            // Paths name files or open (possibly unsaved, pathless) buffers; vault notes
            // also resolve by title or stem, and a missing note opens as a new one.
            QueuedWrite::JumpTo { path, line } => {
                if path.is_empty() {
                    self.focus_text_pane();
                } else if !self.open_target(&path, true, false) {
                    return;
                }
                self.goto(line, 0);
                self.note_focus();
            }
            // Only the vault (or a note path) may resolve by title or open a new note:
            // another plugin naming a missing file gets a status message, not a fake note.
            QueuedWrite::OpenFile { path } => {
                let note = plugin == crate::notes::VAULT_PLUGIN || is_note_target(&path);
                if self.open_target(&path, note, note) {
                    self.note_focus();
                }
            }
            QueuedWrite::SwitchProjection { kind } => {
                let Some(src) = self.source else {
                    return;
                };
                let projection = match kind.as_str() {
                    "markdown" => match self.rich_projection(src) {
                        ProjectionKind::Code => ProjectionKind::MarkdownRich,
                        rich => rich,
                    },
                    "raw" => ProjectionKind::RawSource,
                    _ => ProjectionKind::Code,
                };
                if let Some(pane) = self.pane_showing(src)
                    && let Some(p) = self.ws.pane_mut(pane)
                {
                    p.projection = projection;
                }
            }
            QueuedWrite::SetStatus { message } if self.is_live(plugin) => {
                self.status(Severity::Info, format!("{plugin}: {message}"));
            }
            QueuedWrite::SetStatus { message } => self.status(Severity::Info, message),
            // Git and the forge answer through the services, not through a `work` run.
            QueuedWrite::RequestWork(req) => match req.kind.as_str() {
                "git.status" => self.refresh_git_status(),
                // These call the forge, so a live module needs the person's yes to read it.
                FORGE_REFRESH_WORK | FORGE_DETAIL_WORK
                    if self.is_live(plugin) && !self.reads(plugin).has(Part::Forge) =>
                {
                    self.status(
                        Severity::Warning,
                        format!("{plugin} may not read the forge"),
                    );
                }
                FORGE_REFRESH_WORK => self.forge_refresh_work(),
                FORGE_DETAIL_WORK => self.forge_detail_work(plugin, &req.payload_json),
                _ => queue.push_back(req),
            },
            QueuedWrite::GitStage { path } => {
                self.hub.git_stage(Path::new(&path));
            }
            QueuedWrite::GitUnstage { path } => {
                self.hub.git_unstage(Path::new(&path));
            }
            QueuedWrite::GitCommit { message } => {
                self.hub.git_commit(&message);
            }
            QueuedWrite::ForgeCreate {
                title,
                body,
                base,
                draft,
            } => self.forge_create(&title, &body, &base, draft),
            QueuedWrite::ForgeReview {
                number,
                verdict,
                body,
            } => self.forge_review_write(plugin, number, &verdict, &body),
            QueuedWrite::ForgeCheckout { number } => self.forge_checkout_write(plugin, number),
            QueuedWrite::TerminalOpen { cwd, command } => {
                if let Err(e) = self.terminal_open(&cwd, &command) {
                    self.status(Severity::Error, format!("plugin {plugin}: terminal: {e}"));
                }
                self.studio_changed();
            }
            QueuedWrite::TerminalSend { input } => {
                if let Err(e) = self.terminal_send(&input) {
                    self.status(Severity::Error, format!("plugin {plugin}: terminal: {e}"));
                }
                self.studio_changed();
            }
            QueuedWrite::SwitchProject { path } => {
                if let Err(e) = self.switch_project(&path) {
                    self.status(Severity::Error, format!("plugin {plugin}: {e}"));
                }
            }
            QueuedWrite::AgentControl {
                action,
                task_id,
                payload,
            } => {
                if let Err(e) = self.agent_control(&action, &task_id, &payload) {
                    self.status(Severity::Error, format!("plugin {plugin}: agent: {e}"));
                }
            }
            QueuedWrite::PluginManage { action, spec } => {
                match self.plugin_manage(&action, &spec) {
                    Ok(msg) => self.status(Severity::Info, msg),
                    Err(e) => self.status(Severity::Error, format!("plugin {plugin}: {e}")),
                }
            }
            // Live editing: selections, edit batches, and panes (`plugin_editing.rs`).
            write @ (QueuedWrite::SetSelections(_)
            | QueuedWrite::ApplyEdits(_)
            | QueuedWrite::SplitPane { .. }
            | QueuedWrite::FocusPane { .. }
            | QueuedWrite::ShowBuffer { .. }) => self.apply_editing_write(plugin, write),
            // Committed as one batch by `apply_result` (`plugin_storage.rs`).
            QueuedWrite::StorageSet { .. } | QueuedWrite::StorageRemove { .. } => {}
            // Delivered read-only after the whole chain committed (`extensions.rs`).
            QueuedWrite::EmitSignal {
                topic,
                payload_json,
            } => self.queue_signal(plugin, topic, payload_json),
            // Only advice gives it a meaning, and takes it out before this.
            QueuedWrite::CallOriginal => {}
            // Background reads checked against `data-access.toml` (`plugins/data.rs`).
            write @ (QueuedWrite::ReadWorkspaceFile { .. } | QueuedWrite::FetchHttps { .. }) => {
                self.queue_data(plugin, write);
            }
        }
    }
}

/// Whether a path names a Markdown or Org note.
pub(crate) fn is_note_target(path: &str) -> bool {
    Path::new(path.trim()).extension().is_some_and(|e| {
        let e = e.to_string_lossy().to_ascii_lowercase();
        matches!(e.as_str(), "md" | "markdown" | "org")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::ControllerOptions;
    use zeile_ui_rune::EditorHost as _;

    #[test]
    fn diagnostics_are_serialized_again_only_when_their_own_file_changes() {
        let dir = std::fs::canonicalize(crate::test_dir("plugin-diagnostics-key")).unwrap();
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        let (bad, fine) = (dir.join("bad.rs"), dir.join("fine.rs"));
        for path in [&bad, &fine] {
            std::fs::write(path, "fn main() {}\n").unwrap();
        }
        let type_in = |c: &mut Controller, path: &Path| {
            c.open_path(path).unwrap();
            for ch in ['i', 'x'] {
                c.handle_key(zeile_core::KeyInput::char(ch));
            }
            c.handle_key(zeile_core::KeyInput::new(zeile_core::LogicalKey::Escape));
        };
        let key = |c: &Controller| c.payload_key(Part::Diagnostics);

        let before = key(&c);
        type_in(&mut c, &fine);
        assert_eq!(key(&c), before, "there are none to serialize");
        c.open_path(&bad).unwrap();
        let item = LspDiagnosticItem {
            path: bad.display().to_string(),
            line: 0,
            col: 3,
            end_line: 0,
            end_col: 7,
            severity: "error".into(),
            message: "no".into(),
            source: "test".into(),
        };
        c.set_diagnostics(bad.clone(), vec![item]);
        let before = key(&c);
        type_in(&mut c, &fine);
        assert_eq!(key(&c), before, "nothing in this file");
        type_in(&mut c, &bad);
        assert_ne!(key(&c), before, "the text its columns are converted with");
    }

    #[test]
    fn a_theme_that_changes_under_its_name_reaches_the_plugins_that_list_it() {
        let dir = crate::test_dir("plugin-appearance-key");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        let mut theme = c.themes.all()[0].clone();
        let mut states = vec![c.state_of("", Part::Appearance)];
        c.themes.register_custom(theme.clone());
        states.push(c.state_of("", Part::Appearance));
        theme.is_light = !theme.is_light;
        c.themes.register_custom(theme.clone());
        states.push(c.state_of("", Part::Appearance));
        theme.family = "Mine".into();
        c.themes.register_custom(theme);
        states.push(c.state_of("", Part::Appearance));
        assert!(states.windows(2).all(|two| two[0] != two[1]), "{states:?}");
    }
}
