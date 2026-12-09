//! Plugin glue: host snapshots, generated buffers, sidebar panels, and applying the writes
//! a plugin run queued.

use std::path::Path;
use std::sync::Arc;

use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, CommandId, Edit, GeneratedBuffer, LanguageId,
    ProjectionKind, Severity, Transaction,
};
use zeile_plugin_host::{DispatchResult, HostSnapshot, QueuedWrite};
use zeile_protocol::{
    Action, MAX_UI_NODES, NodeKind, PluginEvent, PluginView, UiDocument, UiNode, json_payload,
};
use zeile_ui_rune::{SidebarPanel, VmTelemetry};

use crate::controller::Controller;
use crate::convert;

/// Bounds `work` → `WorkDone` → `work` chains.
const MAX_WORK_DEPTH: usize = 4;
/// Plugin lines listed in the sidebar.
const MAX_SIDEBAR_LINES: usize = 300;

/// The plugin's panel, followed by its view lines (actionable lines as buttons) when
/// `with_lines` is set. Skips the first line, which plugins use as a title.
fn sidebar_document(plugin: &str, view: &PluginView, with_lines: bool) -> UiDocument {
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
            snap.buffer_kind = if doc.language() == LanguageId::Markdown {
                "markdown"
            } else {
                "code"
            }
            .to_owned();
            snap.buffer_path = doc.path().map(|p| self.rel_path(p)).unwrap_or_default();
            snap.cursor_line = i64::try_from(self.cursor_line(id)).unwrap_or(0);
            if let Some(symbols) = self.symbols.get(&id) {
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
        snap.git_diffs = self.git_diffs.clone();
        snap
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
        self.sidebar_plugin.as_deref() == Some(name)
            || self
                .plugin_buffer(name)
                .is_some_and(|id| self.ws.panes().any(|p| p.buffer_id == id))
    }

    /// Renders the plugin's view and returns it.
    fn render_view(&mut self, name: &str) -> Option<PluginView> {
        let snap = self.snapshot();
        let result = self.plugins.refresh_view(name, &snap).cloned();
        self.note_telemetry(name);
        match result {
            Ok(view) => Some(view),
            Err(e) => {
                self.status(Severity::Error, format!("plugin {name}: {e}"));
                None
            }
        }
    }

    /// Re-renders a visible plugin into its buffer and sidebar panel.
    pub(crate) fn refresh_plugin(&mut self, name: &str) {
        if !self.plugin_visible(name) && self.plugin_buffer(name).is_none() {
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

    /// Re-renders every visible plugin.
    pub(crate) fn refresh_open_plugins(&mut self) {
        let mut names: Vec<String> = self.plugin_buffers.keys().cloned().collect();
        names.extend(self.sidebar_plugin.clone());
        names.sort();
        names.dedup();
        for name in names {
            self.refresh_plugin(&name);
        }
    }

    fn set_sidebar_panel(&mut self, name: &str, view: &PluginView) {
        // Without a pane showing the plugin's buffer, its lines go into the sidebar too.
        let with_lines = !self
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
        if self.plugins.plugin(name).is_none() {
            self.status(Severity::Error, format!("no plugin named `{name}`"));
            return;
        }
        if let Some(view) = self.render_view(name) {
            self.set_sidebar_panel(name, &view);
            self.bump();
        }
    }

    /// Opens (or focuses) a plugin's generated buffer in a split and shows its panel.
    pub fn open_plugin_buffer(&mut self, name: &str) {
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
        if !view.panel.nodes.is_empty() {
            self.set_sidebar_panel(name, &view);
        }
        if name == "git_status" {
            self.refresh_git_status();
        }
        self.bump();
    }

    /// Closes a plugin's pane when it is shown, otherwise opens it.
    pub(crate) fn toggle_plugin_buffer(&mut self, name: &str) {
        let shown = self
            .plugin_buffer(name)
            .and_then(|id| self.pane_showing(id));
        let Some(pane) = shown else {
            self.open_plugin_buffer(name);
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

    /// A key pressed in a plugin's generated buffer with the cursor on `line`.
    pub(crate) fn plugin_key(&mut self, plugin: &str, key: &str, line: usize) {
        let snap = self.snapshot();
        let result = self.plugins.dispatch_key(plugin, key, line, &snap);
        self.apply_dispatch(plugin, result, 0);
    }

    /// A panel button or item.
    pub(crate) fn plugin_action(&mut self, plugin: &str, action: Action) {
        let snap = self.snapshot();
        let result = self
            .plugins
            .dispatch_event(plugin, PluginEvent::Action(action), &snap);
        self.apply_dispatch(plugin, result, 0);
    }

    /// Applies a run's queued writes in order, then refreshes the plugin's view.
    pub(crate) fn apply_dispatch(&mut self, plugin: &str, result: DispatchResult, depth: usize) {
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
        for write in result.writes {
            self.apply_write(plugin, write, depth);
        }
        if result.view_dirty {
            self.refresh_plugin(plugin);
        }
        self.bump();
    }

    fn apply_write(&mut self, plugin: &str, write: QueuedWrite, depth: usize) {
        match write {
            QueuedWrite::ProposeEdit {
                buffer_id,
                start_byte,
                end_byte,
                insert,
            } => {
                let id = BufferId(u64::try_from(buffer_id).unwrap_or(0));
                let edit = Edit::new(ByteOffset(start_byte), ByteOffset(end_byte), insert);
                let applied = ChangeSet::new(vec![edit])
                    .map_err(|e| format!("{e:?}"))
                    .and_then(|set| {
                        self.ws
                            .apply_transaction(id, &Transaction::new(set))
                            .map_err(|e| format!("{e:?}"))
                    });
                if let Err(e) = applied {
                    self.status(
                        Severity::Error,
                        format!("plugin {plugin}: edit refused: {e}"),
                    );
                }
                self.sync();
            }
            QueuedWrite::JumpTo { path, line } => {
                if !path.is_empty() {
                    let target = self.resolve(&path);
                    if let Err(e) = self.open_path(&target) {
                        self.status(Severity::Error, e);
                        return;
                    }
                } else {
                    self.focus_text_pane();
                }
                self.goto(line, 0);
            }
            QueuedWrite::OpenFile { path } => {
                let target = self.resolve(&path);
                if let Err(e) = self.open_path(&target) {
                    self.status(Severity::Error, e);
                }
            }
            QueuedWrite::SwitchProjection { kind } => {
                let projection = match kind.as_str() {
                    "markdown" => ProjectionKind::MarkdownRich,
                    "raw" => ProjectionKind::RawSource,
                    _ => ProjectionKind::Code,
                };
                if let Some(pane) = self.source.and_then(|s| self.pane_showing(s))
                    && let Some(p) = self.ws.pane_mut(pane)
                {
                    p.projection = projection;
                }
            }
            QueuedWrite::SetStatus { message } => self.status(Severity::Info, message),
            QueuedWrite::RequestWork(req) => {
                if req.kind == "git.status" {
                    self.refresh_git_status();
                } else if depth < MAX_WORK_DEPTH {
                    let snap = self.snapshot();
                    let work = self.plugins.dispatch_work(plugin, &req, &snap);
                    self.apply_dispatch(plugin, work.result, depth + 1);
                    if let Some(reply) = work.reply {
                        let snap = self.snapshot();
                        let done = self.plugins.dispatch_event(
                            plugin,
                            PluginEvent::WorkDone {
                                id: reply.id,
                                payload_json: reply.payload_json,
                            },
                            &snap,
                        );
                        self.apply_dispatch(plugin, done, depth + 1);
                    }
                }
            }
            QueuedWrite::GitStage { path } => {
                self.hub.git_stage(Path::new(&path));
            }
            QueuedWrite::GitUnstage { path } => {
                self.hub.git_unstage(Path::new(&path));
            }
            QueuedWrite::GitCommit { message } => {
                self.hub.git_commit(&message);
            }
        }
    }
}
