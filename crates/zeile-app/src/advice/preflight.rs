//! Whether everything an action wants to do can be done, asked before any of it is.
//!
//! Half of an action would be worse than the command it surrounds. So its writes are looked
//! at in the order they would be made, with the checks they meet then, against the text and
//! the panes that the ones before them leave behind. What only the outside world can refuse,
//! such as a full disk or a forge, still shows up later.

use std::borrow::Cow;
use std::collections::HashMap;

use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, DocumentText, Edit, PaneId, Revision,
};
use zeile_plugin_host::QueuedWrite;
use zeile_plugin_host::bridge::MAX_PLUGIN_PANES;

use crate::controller::Controller;
use crate::notes::Target;
use crate::plugin_editing::{batch_transaction, selection_set};
use crate::plugins::{edit_batch, is_note_target};

/// Stands for a buffer or a pane that one of the writes makes.
const NEW: u64 = u64::MAX;

fn buffer(id: i64) -> BufferId {
    BufferId(u64::try_from(id).unwrap_or(NEW))
}

/// The panes as the writes so far leave them.
struct Panes<'a> {
    c: &'a Controller,
    all: Vec<(PaneId, BufferId)>,
    active: usize,
    source: Option<BufferId>,
}

impl<'a> Panes<'a> {
    fn of(c: &'a Controller) -> Self {
        let shown = |id: &PaneId| Some((*id, c.ws.pane(*id)?.buffer_id));
        let all: Vec<_> = c.ws.layout().panes().iter().filter_map(shown).collect();
        let active = c.ws.active_pane_id();
        Self {
            c,
            active: all.iter().position(|(p, _)| *p == active).unwrap_or(0),
            all,
            source: c.source,
        }
    }

    fn showing(&self, id: BufferId) -> Option<usize> {
        if self.all.get(self.active).is_some_and(|(_, b)| *b == id) {
            return Some(self.active);
        }
        self.all.iter().position(|(_, b)| *b == id)
    }

    fn exists(&self, id: BufferId) -> bool {
        id.0 != NEW && self.c.ws.buffer(id).is_some()
    }

    fn is_text(&self, id: BufferId) -> bool {
        id.0 == NEW || matches!(self.c.ws.buffer(id), Some(BufferKind::Text(_)))
    }

    fn show(&mut self, id: BufferId) {
        if let Some((_, shown)) = self.all.get_mut(self.active) {
            *shown = id;
        }
    }

    fn focus_text(&mut self) {
        if self
            .all
            .get(self.active)
            .is_some_and(|(_, b)| self.is_text(*b))
        {
            return;
        }
        let source = self.source.and_then(|id| self.showing(id));
        let text = source.or_else(|| self.all.iter().position(|(_, b)| self.is_text(*b)));
        self.active = text.unwrap_or(self.active);
    }

    fn show_text(&mut self, id: BufferId) {
        match self.showing(id) {
            Some(pane) => self.active = pane,
            None => {
                self.focus_text();
                self.show(id);
            }
        }
        self.source = Some(id);
    }

    fn open(&mut self, target: Target) -> Result<(), String> {
        let id = match target {
            Target::Open(id) => id,
            Target::New(_) => BufferId(NEW),
            Target::File(path) => match self.c.buffer_for_path(&path) {
                Some(id) => id,
                None => {
                    DocumentText::load(&path)
                        .map_err(|e| format!("{} does not open: {e:?}", path.display()))?;
                    BufferId(NEW)
                }
            },
        };
        self.show_text(id);
        Ok(())
    }
}

impl Controller {
    /// Whether all `writes` of `plugin` can be made. `seen` is what its action saw.
    pub(super) fn check_writes(
        &self,
        plugin: &str,
        writes: &[QueuedWrite],
        seen: Option<(BufferId, Revision)>,
    ) -> Result<(), String> {
        if writes.is_empty() {
            return Ok(());
        }
        // The edits first, then what the plugin saves, then the others one by one.
        let mut edits: HashMap<BufferId, Vec<Edit>> = HashMap::new();
        for write in writes {
            if let QueuedWrite::ProposeEdit {
                buffer_id,
                start_byte,
                end_byte,
                insert,
            } = write
            {
                edits.entry(buffer(*buffer_id)).or_default().push(Edit::new(
                    ByteOffset(*start_byte),
                    ByteOffset(*end_byte),
                    insert.clone(),
                ));
            }
        }
        let mut texts: HashMap<BufferId, Cow<'_, DocumentText>> = HashMap::new();
        // Only a selection asks what the text is after an edit.
        let selects = |w: &QueuedWrite| matches!(w, QueuedWrite::SetSelections(_));
        let selects = writes.iter().any(selects);
        let edited = |text: &DocumentText, changes: &ChangeSet| {
            let mut text = text.clone();
            changes.apply(&mut text).map_err(|e| format!("{e:?}"))?;
            Ok::<_, String>(text)
        };
        for (id, edits) in edits {
            let doc = self
                .text_doc(id)
                .ok_or_else(|| format!("there is no text buffer {}", id.0))?;
            if seen.is_some_and(|(b, rev)| b == id && rev != doc.revision()) {
                return Err("the text changed meanwhile".into());
            }
            let changes = edit_batch(doc.text(), edits)?;
            if selects {
                texts.insert(id, Cow::Owned(edited(doc.text(), &changes)?));
            }
        }
        if writes.iter().any(QueuedWrite::is_storage) {
            let saved = writes.iter().filter(|w| w.is_storage()).cloned();
            self.storage_fits(plugin, &saved.collect::<Vec<_>>())?;
        }

        let mut panes = Panes::of(self);
        let mut work = None;
        let mut signals = self.signals_left();
        let mut leaves = false;
        for write in writes {
            let here = matches!(
                write,
                QueuedWrite::JumpTo { .. }
                    | QueuedWrite::OpenFile { .. }
                    | QueuedWrite::SwitchProjection { .. }
                    | QueuedWrite::SetSelections(_)
                    | QueuedWrite::ApplyEdits(_)
            ) || write.is_layout();
            if leaves && here {
                return Err("it goes on in a project it has left".into());
            }
            match write {
                QueuedWrite::JumpTo { path, .. } if path.is_empty() => panes.focus_text(),
                QueuedWrite::JumpTo { path, .. } => {
                    panes.open(self.find_target(path, true, false)?)?;
                }
                QueuedWrite::OpenFile { path } => {
                    let note = plugin == crate::notes::VAULT_PLUGIN || is_note_target(path);
                    panes.open(self.find_target(path, note, note)?)?;
                }
                QueuedWrite::SwitchProjection { .. } => {
                    panes.source.ok_or("there is no text to show another way")?;
                }
                QueuedWrite::SetSelections(change) => {
                    let id = buffer(change.buffer_id);
                    let text = match texts.get(&id) {
                        Some(text) => text,
                        None => self
                            .text_doc(id)
                            .ok_or_else(|| format!("there is no text buffer {}", id.0))?
                            .text(),
                    };
                    selection_set(text, &change.ranges, change.primary, self.ws.mode())?;
                    let shown = panes.showing(id);
                    shown.ok_or_else(|| format!("no pane shows buffer {}", id.0))?;
                }
                QueuedWrite::ApplyEdits(batch) => {
                    let id = buffer(batch.buffer_id);
                    let doc = self
                        .text_doc(id)
                        .ok_or_else(|| format!("there is no text buffer {}", id.0))?;
                    let shown = panes.showing(id).is_some();
                    let tx = batch_transaction(doc, batch, shown, self.ws.mode())?;
                    if selects {
                        texts.insert(id, Cow::Owned(edited(doc.text(), &tx.changes)?));
                    }
                }
                QueuedWrite::SplitPane { buffer_id, .. } => {
                    if panes.all.len() >= MAX_PLUGIN_PANES {
                        return Err(format!("there are {MAX_PLUGIN_PANES} panes already"));
                    }
                    let id = match buffer_id {
                        -1 => panes.all.get(panes.active).map(|(_, b)| *b),
                        id => Some(buffer(*id)).filter(|id| panes.exists(*id)),
                    };
                    let id = id.ok_or_else(|| format!("no open buffer {buffer_id}"))?;
                    panes.all.push((PaneId(NEW), id));
                    panes.active = panes.all.len() - 1;
                }
                QueuedWrite::FocusPane { pane_id } => {
                    let id = u64::try_from(*pane_id).ok().filter(|id| *id != NEW);
                    let found = panes.all.iter().position(|(p, _)| Some(p.0) == id);
                    panes.active = found.ok_or_else(|| format!("there is no pane {pane_id}"))?;
                }
                QueuedWrite::ShowBuffer { buffer_id } => {
                    let id = buffer(*buffer_id);
                    if !panes.exists(id) {
                        return Err(format!("no open buffer {buffer_id}"));
                    }
                    if panes.is_text(id) {
                        panes.show_text(id);
                    } else if let Some(pane) = panes.showing(id) {
                        panes.active = pane;
                    } else {
                        panes.show(id);
                    }
                }
                QueuedWrite::RequestWork(req) => match req.kind.as_str() {
                    "git.status" => {}
                    "zeile.timer" | "zeile.compute" => work
                        .get_or_insert_with(|| self.planned_work(plugin))
                        .add(req)?,
                    // The plugin would run again and again, all inside this key press.
                    _ => {
                        return Err("it asked for work, which takes a timer or compute here".into());
                    }
                },
                QueuedWrite::TerminalOpen { cwd, .. } => {
                    self.terminal_dir(cwd)?;
                }
                QueuedWrite::TerminalSend { .. } => {
                    self.terminal_dir("")?;
                }
                QueuedWrite::SwitchProject { path } => {
                    let edited = writes.iter().any(QueuedWrite::is_edit);
                    leaves |= self.project_ahead(path, edited)?.is_some();
                }
                QueuedWrite::AgentControl {
                    action,
                    task_id,
                    payload,
                } => self.agent_can(action, task_id, payload)?,
                QueuedWrite::PluginManage { action, spec } => {
                    self.can_manage_plugin(action, spec)?;
                }
                QueuedWrite::EmitSignal { topic, .. } => {
                    signals = signals
                        .checked_sub(1)
                        .ok_or_else(|| format!("signal `{topic}` finds no place in the queue"))?;
                }
                // Checked above, or already by the broker, or answered with a reply that says
                // what went wrong.
                QueuedWrite::ProposeEdit { .. }
                | QueuedWrite::StorageSet { .. }
                | QueuedWrite::StorageRemove { .. }
                | QueuedWrite::SetStatus { .. }
                | QueuedWrite::GitStage { .. }
                | QueuedWrite::GitUnstage { .. }
                | QueuedWrite::GitCommit { .. }
                | QueuedWrite::ForgeCreate { .. }
                | QueuedWrite::ForgeReview { .. }
                | QueuedWrite::ForgeCheckout { .. }
                | QueuedWrite::ReadWorkspaceFile { .. }
                | QueuedWrite::FetchHttps { .. }
                | QueuedWrite::CallOriginal => {}
            }
        }
        Ok(())
    }
}
