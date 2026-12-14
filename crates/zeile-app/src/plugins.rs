//! Plugin glue: host snapshots, generated buffers, sidebar panels, and applying the writes
//! a plugin run queued.

pub(crate) mod compute;
pub(crate) mod data;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, CommandId, DocumentText, Edit, GeneratedBuffer,
    LanguageId, ProjectionKind, Revision, Severity, Transaction,
};
use zeile_plugin_host::{DispatchResult, HostSnapshot, QueuedWrite};
use zeile_protocol::{
    Action, DirEntry, FORGE_DETAIL_WORK, FORGE_REFRESH_WORK, GitDiff, GitFileStatus, MAX_UI_NODES,
    NodeKind, PluginEvent, PluginView, UiDocument, UiNode, WorkRequest, json_payload,
};
use zeile_services::{DirEntryInfo, GitStatusItem};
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
    retry_at: Option<Instant>,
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

impl Controller {
    /// Immutable editor state for one plugin run, describing the source buffer.
    pub(crate) fn snapshot(&self) -> HostSnapshot {
        let mut snap = HostSnapshot::default();
        if let Some(id) = self.source
            && let Some(doc) = self.text_doc(id)
        {
            snap = HostSnapshot::new(Arc::new(doc.text().clone()));
            snap.buffer_id = i64::try_from(id.0).unwrap_or(i64::MAX);
            snap.buffer_kind = match doc.language() {
                LanguageId::Markdown => "markdown",
                LanguageId::Org => "org",
                _ => "code",
            }
            .to_owned();
            // A named scratch file has no disk path. Notes and registered
            // language tools use its tab name for type checks and navigation.
            snap.buffer_path = match doc.path() {
                Some(p) => self.rel_path(p),
                None if doc.language().is_rich_prose() || self.language_provider(id).is_some() => {
                    doc.title()
                }
                None => String::new(),
            };
            snap.cursor_line = i64::try_from(self.cursor_line(id)).unwrap_or(0);
            let symbols = self.buffer_symbols(id);
            if self.symbols.contains_key(&id) || !symbols.is_empty() {
                snap.symbols_json = json_payload(symbols).unwrap_or_else(|_| "[]".into());
            }
        }
        let diagnostics: Vec<_> = self
            .diagnostics
            .iter()
            .flat_map(|(path, items)| {
                let text = self.ws.buffers().find_map(|(_, b)| {
                    let d = b.as_text_document()?;
                    let p = d.path()?;
                    let pc = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                    (&pc == path).then(|| d.text().clone())
                });
                items
                    .iter()
                    .map(move |i| convert::diagnostic_info(i, &self.root, text.as_ref()))
                    .collect::<Vec<_>>()
            })
            .collect();
        snap.diagnostics_json = json_payload(&diagnostics).unwrap_or_else(|_| "[]".into());
        snap.git_status_json = json_payload(&self.git_status).unwrap_or_else(|_| "[]".into());
        snap.git_diffs = self.diff_payloads();
        self.forge.fill_snapshot(&mut snap);
        let knowledge = self.knowledge();
        snap.vault_graph_json.clone_from(&knowledge.graph_json);
        snap.org_agenda_json.clone_from(&knowledge.agenda_json);
        self.fill_studio_snapshot(&mut snap);
        self.fill_editing_snapshot(&mut snap);
        snap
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

    /// The broker resolves paths and charges the listing budget before calling
    /// the provider. No dependency on a particular plugin name or state schema.
    pub(crate) fn plugin_snapshot(&self, name: &str) -> HostSnapshot {
        // These views only need two small catalogs. Avoid collecting buffer,
        // Git, plugin registry and workspace data just to open a picker.
        let appearance = self.reads_appearance(name);
        let appearance_only = appearance
            && self
                .plugins
                .plugin(name)
                .is_some_and(|p| p.capabilities.externs.len() == 1);
        let mut snap = if appearance_only {
            HostSnapshot::default()
        } else {
            self.snapshot()
        };
        if appearance {
            crate::appearance::fill(
                &mut snap,
                &self.themes,
                &self.theme_id,
                self.ws.keymap().preset(),
            );
        }
        if appearance_only {
            return snap;
        }
        self.fill_storage_snapshot(name, &mut snap);
        self.fill_syntax_snapshot(&mut snap);
        if !self.reads_directories(name) {
            return snap;
        }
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
        snap
    }

    pub(crate) fn files_changed(&mut self) {
        self.dir_listings.clear();
        self.inputs_rev = self.inputs_rev.wrapping_add(1);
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
        self.config.config().layout.panels.contains_key(name)
            || (name == VAULT_PLUGIN && self.graph_pane().is_some())
            || self.sidebar_plugin.as_deref() == Some(name)
            || self
                .plugin_buffer(name)
                .is_some_and(|id| self.ws.panes().any(|p| p.buffer_id == id))
    }

    /// A fingerprint of everything a plugin view reads: the source buffer and revision, its
    /// cursor line, diagnostics/git/symbol updates, and focus.
    fn view_inputs(&self) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        let source = self.source_revision();
        source.map(|(id, rev)| (id.0, rev.0)).hash(&mut h);
        source.map(|(id, _)| self.cursor_line(id)).hash(&mut h);
        self.inputs_rev.hash(&mut h);
        self.ws.active_buffer_id().0.hash(&mut h);
        self.sidebar_plugin.hash(&mut h);
        self.knowledge_key().hash(&mut h);
        h.finish()
    }

    /// Renders the plugin's view and returns it, tracking failures for backoff.
    pub(crate) fn render_view(&mut self, name: &str) -> Option<PluginView> {
        let inputs = self.view_inputs();
        let snap = self.plugin_snapshot(name);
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
                self.status(Severity::Error, format!("plugin {name}: {e}"));
                None
            }
        }
    }

    /// Re-renders a visible plugin when something it reads changed (and it is not backing
    /// off after a failure).
    pub(crate) fn refresh_plugin(&mut self, name: &str) {
        if name == INSPECTOR {
            self.refresh_inspector();
            return;
        }
        if let Some(gate) = self.view_gates.get(name) {
            if gate.inputs == Some(self.view_inputs()) {
                return;
            }
            if gate.retry_at.is_some_and(|t| Instant::now() < t) {
                return;
            }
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
        let Some(view) = self.render_view(name) else {
            return;
        };
        if let Some(id) = self.plugin_buffer(name) {
            let lines = view.lines.iter().map(convert::generated_line).collect();
            self.ws.update_generated(id, lines);
        }
        if self.sidebar_plugin.as_deref() == Some(name) {
            self.set_sidebar_panel(name, &view);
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
                .cloned(),
        );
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
        let with_lines = !rich_panel
            && !self
                .plugin_buffer(name)
                .is_some_and(|id| self.ws.panes().any(|p| p.buffer_id == id));
        self.sidebar = vec![SidebarPanel {
            plugin: name.to_owned(),
            title: view.title.clone(),
            document: sidebar_document(name, view, with_lines),
        }];
        self.sidebar_plugin = Some(name.to_owned());
    }

    /// Shows a plugin's panel in the sidebar.
    pub(crate) fn show_sidebar(&mut self, name: &str) {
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
        self.record_plugin_activity(plugin);
        let mut dirty = self.apply_result(plugin, result, snap_rev, &mut queue);
        let mut ran = 0;
        while let Some(req) = queue.pop_front() {
            if ran >= MAX_WORK_ITEMS_PER_CHAIN {
                queue.push_front(req);
                break;
            }
            ran += 1;
            if req.kind == "zeile.timer" {
                self.schedule_timer(plugin, req, snap_rev);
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
        for toast in result.toasts {
            self.push_toast(toast);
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
                    .apply_transaction(id, &tx)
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
            QueuedWrite::SetStatus { message } => self.status(Severity::Info, message),
            // Git and the forge answer through the services, not through a `work` run.
            QueuedWrite::RequestWork(req) => match req.kind.as_str() {
                "git.status" => self.refresh_git_status(),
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
            // Background reads checked against `data-access.toml` (`plugins/data.rs`).
            write @ (QueuedWrite::ReadWorkspaceFile { .. } | QueuedWrite::FetchHttps { .. }) => {
                self.queue_data(plugin, write);
            }
        }
    }
}

/// Whether a path names a Markdown or Org note.
fn is_note_target(path: &str) -> bool {
    Path::new(path.trim()).extension().is_some_and(|e| {
        let e = e.to_string_lossy().to_ascii_lowercase();
        matches!(e.as_str(), "md" | "markdown" | "org")
    })
}
