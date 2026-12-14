//! Try a tool on a synthetic workspace before installing anything. Preview actions
//! always use the draft broker, including actions in a full-size picker.
use super::{MAX_AUTHORING_SOURCE_BYTES, OpenBufferInfo, PaneInfo, Snapshot, WorkspaceLayout};
use crate::{controller::Controller, inspector::InspectorTab, replacements::Surface};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use zeile_core::{
    BufferId, ByteOffset, ChangeSet, DocumentText, Edit, LanguageId, Mode, Severity, Transaction,
};
use zeile_plugin_host::playground::{api_matches, evaluate, evaluate_with_modules};

const FILTER: &str = "const ONLY_UNSAVED = ";
const SAMPLE: &str = include_str!("../../../../plugins/buffers.mr");

#[derive(Default)]
pub(crate) struct Workshop {
    worker: Option<std::thread::JoinHandle<()>>,
    tour: Option<BufferId>,
    target: Option<(BufferId, Surface)>,
    pub(crate) checkpoint: Option<(BufferId, DocumentText)>,
    pub(super) state: Option<zeile_protocol::StateEnvelope>,
    pub(super) rewind: Option<Snapshot>,
    evaluation: Option<(Snapshot, Receiver<Result<String, String>>)>,
    pub(crate) result: Option<(Snapshot, Result<String, String>)>,
    pub(crate) matches: Vec<(String, String)>,
    pub(crate) expanded: bool,
    pub(crate) in_place: Option<BufferId>,
    pub(crate) full: Option<Snapshot>,
    pub(crate) layout_target: Option<String>,
}

impl Drop for Workshop {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Workshop {
    pub(crate) fn is_tour(&self, id: BufferId) -> bool {
        self.tour == Some(id)
    }
    pub(crate) fn target(&self, id: BufferId) -> Option<Surface> {
        self.target.filter(|t| t.0 == id).map(|t| t.1)
    }
    pub(super) fn follow_copy(&mut self, from: BufferId, to: BufferId) {
        if let Some(target) = self.target(from) {
            self.target = Some((to, target));
        }
    }
    pub(crate) fn running(&self) -> bool {
        self.evaluation.is_some()
    }
}

pub(super) fn sample_workspace() -> WorkspaceLayout {
    WorkspaceLayout {
        active_pane: 1,
        source_buffer: 1,
        panes: vec![PaneInfo {
            id: 1,
            buffer_id: 1,
            projection: "code".into(),
            focused: true,
        }],
        buffers: ["main.rs", "notes.md", "palette.mr", "week.pulse"]
            .iter()
            .enumerate()
            .map(|(i, name)| OpenBufferInfo {
                id: i as i64 + 1,
                kind: "text".into(),
                title: name.to_string(),
                path: format!("demo/{name}"),
                modified: i == 1 || i == 3,
                visible: i == 0,
            })
            .collect(),
    }
}

impl Controller {
    fn leave_for_workshop(&mut self) -> bool {
        if self.prompt.is_some()
            || self.quit_confirm.is_some()
            || self
                .agents
                .threads
                .iter()
                .any(|t| t.pending_approval.is_some())
        {
            self.status(
                Severity::Info,
                "Finish the pending decision before inspecting a tool",
            );
            return false;
        }
        self.close_overlay();
        self.close_git_workbench();
        self.close_agent_studio();
        self.close_settings();
        self.close_start_page();
        self.authoring.workshop.full = None;
        self.authoring.workshop.in_place = None;
        self.authoring.workshop.layout_target = None;
        true
    }

    pub(crate) fn start_workshop(&mut self) {
        if !self.leave_for_workshop() {
            return;
        }
        let id = self.open_scratch("my_buffers.mr", SAMPLE, LanguageId::Morrow);
        self.drop_empty_scratch();
        let lab = &mut self.authoring.workshop;
        lab.tour = Some(id);
        lab.target = Some((id, Surface::BufferPicker));
        lab.expanded = false;
        self.workshop_checkpoint();
        self.goto(
            SAMPLE
                .lines()
                .position(|l| l.starts_with(FILTER))
                .unwrap_or_default(),
            FILTER.len(),
        );
        self.request_plugin_check(false);
    }

    pub(crate) fn inspect_element(&mut self, target: &str, node: &str) {
        if !self.leave_for_workshop() {
            return;
        }
        let named = target.strip_prefix("plugin:");
        if named == Some(crate::inspector::INSPECTOR)
            && let Some(id) = node
                .strip_prefix("pv:")
                .or_else(|| node.strip_prefix("sandbox:"))
            && let Some((draft, _)) = self.plugin_draft()
            && let Some(doc) = self.text_doc(draft)
            && let Some(line) =
                zeile_plugin_host::playground::node_line(&doc.text().to_string(), id)
        {
            self.goto(line, 0);
            self.refresh_inspector();
            return;
        }
        let surface = Surface::ALL
            .into_iter()
            .find(|s| s.id() == target)
            .or_else(|| Surface::for_region(target))
            .or_else(|| {
                // A click directly on a chip identifies its plugin, not the
                // bar. Keep the replacement target when opening its source.
                let name = named?;
                Surface::ALL
                    .into_iter()
                    .find(|&surface| {
                        surface.chrome_slot().is_some_and(|slot| {
                            self.replacement_for(surface).as_deref() == Some(name)
                                && self.extensions.items.iter().any(|item| {
                                    item.slot == slot && item.plugin == name && item.node.id == node
                                })
                        })
                    })
                    .or_else(|| Surface::for_plugin(name))
            });
        let owner = named.map(str::to_owned).or_else(|| {
            surface.and_then(|s| {
                self.replacement_for(s)
                    .filter(|p| self.plugins.plugin(p).is_some_and(|p| p.is_runnable()))
                    .or_else(|| s.builtin_plugin().map(str::to_owned))
            })
        });
        if let Some(name) =
            owner.filter(|name| self.plugins.plugin(name).is_some_and(|p| p.is_runnable()))
        {
            self.inspect_plugin_source(&name, node);
            if let Some((id, _)) = self.plugin_draft() {
                self.authoring.workshop.target = surface.map(|s| (id, s));
                self.workshop_checkpoint();
            }
        } else if let Some(surface) = surface {
            // Native pages do not have a Morrow source file. Start a new draft,
            // never overwrite an installed plugin or silently change the tool.
            let name = format!("my_{}", surface.id());
            let source = match surface.chrome_slot() {
                Some(slot) => crate::templates::chrome_source(&name, slot),
                None => match surface {
                    Surface::Settings => include_str!("quick_settings.mr").into(),
                    Surface::GitWorkbench => {
                        include_str!("../../../../plugins/git_status.mr").into()
                    }
                    Surface::AgentStudio => {
                        include_str!("../../../../plugins/agent_studio.mr").into()
                    }
                    _ => crate::templates::plugin_source(&name),
                },
            };
            let id = self.open_scratch(&format!("{name}.mr"), &source, LanguageId::Morrow);
            self.authoring.workshop.target = Some((id, surface));
            self.workshop_checkpoint();
            self.request_plugin_check(false);
            self.status(
                Severity::Info,
                format!(
                    "{} is native. This is a replacement template.",
                    surface.label()
                ),
            );
        } else {
            self.authoring.workshop.layout_target = Some(target.chars().take(64).collect());
            self.open_inspector(Some(InspectorTab::Config));
        }
    }

    fn workshop_edit(&mut self, start: usize, end: usize, replace: &str, rewind: bool) {
        let Some((id, rev)) = self.plugin_draft() else {
            return;
        };
        let Ok(changes) =
            ChangeSet::new(vec![Edit::new(ByteOffset(start), ByteOffset(end), replace)])
        else {
            return;
        };
        let tx = Transaction::new(changes).with_expected_revision(rev);
        if self.ws.apply_transaction(id, &tx).is_ok() {
            self.sync();
            if rewind {
                self.authoring.workshop.rewind = self.plugin_draft();
            }
            self.request_plugin_check(false);
        } else {
            self.status(Severity::Error, "Could not edit this draft");
        }
    }

    pub(crate) fn workshop_checkpoint(&mut self) {
        if let Some(key @ (id, _)) = self.plugin_draft()
            && let Some(doc) = self.text_doc(id)
            && doc.text().len_bytes() <= MAX_AUTHORING_SOURCE_BYTES
        {
            self.authoring.workshop.checkpoint = Some((id, doc.text().clone()));
            self.authoring.workshop.state = self
                .authoring
                .preview(key)
                .filter(|p| p.key == key)
                .map(|p| p.session.state().clone());
        }
    }

    pub(crate) fn workshop_action(&mut self, verb: &str, input: &str) {
        match verb {
            "tour" => self.start_workshop(),
            "checkpoint" => {
                self.workshop_checkpoint();
                self.status(Severity::Info, "Saved a draft checkpoint for this session");
            }
            "restore" => {
                let Some((id, old)) = &self.authoring.workshop.checkpoint else {
                    return;
                };
                if self.plugin_draft().is_some_and(|key| key.0 == *id)
                    && let Some(doc) = self.text_doc(*id)
                {
                    if doc.text().content_hash() != old.content_hash() {
                        self.workshop_edit(0, doc.text().len_bytes(), &old.to_string(), true);
                    } else {
                        let state = self.authoring.workshop.state.clone();
                        self.step_preview(|preview, _, _| {
                            preview.session.rewind(state.as_ref());
                            preview.last = None;
                            preview.pending_input = None;
                        });
                    }
                }
            }
            action if action.starts_with("toggle:") => {
                let Some(key @ (id, revision)) = self.plugin_draft() else {
                    return;
                };
                let Some(option) = action
                    .strip_prefix(&format!("toggle:{}:{}:", id.0, revision.0))
                    .and_then(|i| i.parse::<usize>().ok())
                    .and_then(|i| self.authoring.report(key)?.toggles.get(i))
                else {
                    return;
                };
                let Some(doc) = self.text_doc(id) else { return };
                let (old, new) = if option.value {
                    ("true", "false")
                } else {
                    ("false", "true")
                };
                let start = ByteOffset(option.start);
                let end = ByteOffset(start.0 + old.len());
                if end.0 > doc.text().len_bytes() || doc.text().slice_str(start, end) != old {
                    return;
                }
                let line = doc.text().byte_to_line(start);
                let column = start.0 - doc.text().line_start_byte(line).0;
                self.workshop_edit(start.0, end.0, new, false);
                self.goto(line.0, column);
            }
            "place" => {
                self.authoring.workshop.full = None;
                self.authoring.workshop.in_place = self.plugin_draft().map(|k| k.0);
            }
            "try" => {
                let Some(key) = self.plugin_draft() else {
                    return;
                };
                let Some(view) = self
                    .authoring
                    .preview(key)
                    .filter(|p| p.key == key && p.render_error.is_none())
                    .and_then(|p| p.session.view())
                else {
                    return;
                };
                if let Some(surface) = crate::appearance::design_surface(view) {
                    let view = view.clone();
                    if self.present_design(surface, &view, None) == Some(false) {
                        self.status(
                            Severity::Warning,
                            "Check the screen's choices and action IDs",
                        );
                    }
                    return;
                }
                if view.panel.layout == "picker" {
                    let view = view.clone();
                    self.try_draft_picker(key, &view);
                } else {
                    self.authoring.workshop.full = Some(key);
                }
            }
            "back" => {
                self.authoring.workshop.full = None;
                self.authoring.workshop.in_place = None;
            }
            "tools" => {
                if let Some(surface) = self.authoring.workshop.target(self.ws.active_buffer_id()) {
                    self.choose_tool(surface);
                }
            }
            "layout" => self.edit_config_source(),
            "settings" => self.open_settings(None),
            "console" => self.authoring.workshop.expanded = !self.authoring.workshop.expanded,
            "eval" => self.evaluate_expression(input.trim().to_owned()),
            "selection" => {
                let Some(doc) = self.ws.active_document() else {
                    return;
                };
                let sel = self.ws.selections().primary();
                if sel.end().0.saturating_sub(sel.start().0) > 8192 {
                    self.status(Severity::Warning, "Select a shorter expression");
                    return;
                }
                let text = doc.text();
                let selected = text.slice_str(sel.start(), sel.end());
                let expr = if selected.chars().take(2).count() <= 1 {
                    let line = text.byte_to_line(sel.start());
                    if text.line_end_byte(line).0 - text.line_start_byte(line).0 > 8192 {
                        self.status(Severity::Warning, "Select a shorter expression");
                        return;
                    }
                    text.line_text_without_newline(line)
                } else {
                    selected
                };
                self.evaluate_expression(expr.trim().to_owned());
            }
            "api" => {
                self.authoring.workshop.matches =
                    api_matches(input.trim()).into_iter().take(10).collect()
            }
            _ => {}
        }
        self.refresh_inspector();
        self.bump();
    }

    fn workshop_key(&self) -> Snapshot {
        (
            self.ws.active_buffer_id(),
            self.ws
                .active_buffer()
                .map_or(zeile_core::Revision(0), |b| b.revision()),
        )
    }

    fn evaluate_expression(&mut self, expression: String) {
        if self.authoring.workshop.running() {
            return;
        }
        let key = self.workshop_key();
        if expression.is_empty() || expression.len() > 8192 {
            self.authoring.workshop.result =
                Some((key, Err("Enter an expression up to 8 KiB".into())));
            return;
        }
        let source = self
            .plugin_draft()
            .and_then(|k| self.text_doc(k.0))
            .filter(|doc| doc.text().len_bytes() <= MAX_AUTHORING_SOURCE_BYTES)
            .map(|doc| doc.text().to_string())
            .unwrap_or_default();
        self.authoring.workshop.result = None;
        let (tx, rx) = mpsc::sync_channel(1);
        let slot = self.waker.clone();
        let modules = self
            .plugins
            .shared_modules_dir()
            .map(zeile_protocol::modules::SharedModuleDir::new);
        let spawn = std::thread::Builder::new()
            .name("zeile-expression".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let result = match modules {
                    Some(dir) => evaluate_with_modules(&source, &expression, &dir),
                    None => evaluate(&source, &expression),
                };
                let _ = tx.send(result);
                if let Some(wake) = slot.lock().ok().and_then(|w| w.clone()) {
                    wake()
                }
            });
        match spawn {
            Ok(worker) => {
                self.authoring.workshop.worker = Some(worker);
                self.authoring.workshop.evaluation = Some((key, rx));
            }
            Err(e) => self.authoring.workshop.result = Some((key, Err(e.to_string()))),
        }
    }

    pub(super) fn poll_workshop(&mut self) {
        let key = self.workshop_key();
        let showing_draft = self.inspector_open() && self.inspector.tab == InspectorTab::Morrow;
        let lab = &mut self.authoring.workshop;
        if !showing_draft || lab.in_place.is_some_and(|id| id != key.0) {
            lab.in_place = None;
        }
        if lab.full.is_some_and(|k| k != key) {
            lab.full = None;
        }
        let Some((request, rx)) = lab.evaluation.take() else {
            return;
        };
        let reply = match rx.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Empty) => {
                lab.evaluation = Some((request, rx));
                return;
            }
            Err(TryRecvError::Disconnected) => Err("Evaluation stopped".into()),
        };
        lab.worker.take();
        if key == request {
            lab.result = Some((key, reply));
            self.bump();
        }
    }

    pub(crate) fn complete_morrow_api(&mut self) -> bool {
        let Some(doc) = self
            .ws
            .active_document()
            .filter(|d| d.language() == LanguageId::Morrow)
        else {
            return false;
        };
        let text = doc.text();
        let sel = self.ws.selections().primary();
        let at = if self.ws.mode() == Mode::Insert {
            sel.head
        } else {
            sel.cursor(text)
        };
        let (line, col) = text.line_col_bytes(at);
        let start = text.line_start_byte(line);
        if col > 8192 {
            return false;
        }
        let before = text.slice_str(start, at);
        let Some((prefix, query)) = before.rsplit_once("editor.") else {
            return false;
        };
        if prefix.ends_with(|c: char| c.is_alphanumeric() || c == '_')
            || !query.chars().all(|c| c.is_alphanumeric() || c == '_')
        {
            return false;
        }
        let items: Vec<_> = api_matches(query)
            .into_iter()
            .filter_map(|(name, detail)| {
                let insert_text = name.strip_prefix("editor.")?.to_owned();
                Some(zeile_services::LspCompletionItem {
                    label: name,
                    insert_text,
                    detail: Some(detail),
                    kind: "function".into(),
                    text_edit: None,
                    additional_text_edits: vec![],
                })
            })
            .take(64)
            .collect();
        if items.is_empty() {
            return false;
        }
        self.set_overlay(crate::overlay::OverlayState::completion(
            items,
            self.ws.active_buffer_id(),
            doc.revision(),
        ));
        true
    }
}
