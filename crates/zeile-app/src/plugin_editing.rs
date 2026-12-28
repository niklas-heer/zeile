//! Live-editing externs: the selections and layout a plugin run sees, and applying the
//! selection, edit-batch, and pane writes it queued.
//!
//! The broker already checked each write against the run's snapshot (buffer, revision,
//! offsets, budgets). Here the app checks what only the live workspace knows: character
//! boundaries, the buffer end after this run's edits, and whether panes and buffers still
//! exist. A refused write leaves the editor unchanged and shows a status message.

use zeile_core::{
    BufferId, BufferKind, ByteOffset, DocumentText, Edit, Mode, PaneId, ProjectionKind, Revision,
    SelectionRange, SelectionSet, Severity, SplitAxis, TextDocument, Transaction,
};
use zeile_plugin_host::QueuedWrite;
use zeile_plugin_host::bridge::{
    EditBatch, HostSnapshot, MAX_PLUGIN_PANES, OpenBufferInfo, PaneInfo, SelectionChange,
    SelectionInfo, SelectionSpec, SelectionsInfo, WorkspaceLayout,
};

use crate::controller::Controller;
use crate::plugins::edit_batch;

fn int(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn offset(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn projection_name(kind: ProjectionKind) -> &'static str {
    match kind {
        ProjectionKind::Code => "code",
        ProjectionKind::MarkdownRich => "markdown",
        ProjectionKind::OrgRich => "org",
        ProjectionKind::RawSource => "raw",
    }
}

/// `editor.SelectionsInfo` for `set` over `text`.
pub(crate) fn selections_info(
    buffer: BufferId,
    revision: Revision,
    pane: Option<PaneId>,
    set: &SelectionSet,
    text: &DocumentText,
) -> SelectionsInfo {
    SelectionsInfo {
        buffer_id: int(buffer.0),
        revision: int(revision.0),
        pane_id: pane.map_or(-1, |p| int(p.0)),
        primary: offset(set.primary_index()),
        ranges: set
            .ranges()
            .iter()
            .map(|r| SelectionInfo {
                anchor: offset(r.anchor.0),
                head: offset(r.head.0),
                start: offset(r.start().0),
                end: offset(r.end().0),
                cursor: offset(r.cursor(text).0),
            })
            .collect(),
    }
}

/// Plugin selection specs as a selection set over `text`: every offset in bounds and on a
/// character boundary. Outside Insert mode an empty range covers the grapheme at it, like
/// every Normal-mode cursor.
pub(crate) fn selection_set(
    text: &DocumentText,
    specs: &[SelectionSpec],
    primary: i64,
    mode: Mode,
) -> Result<SelectionSet, String> {
    let len = text.len_bytes();
    let mut ranges = Vec::with_capacity(specs.len());
    for spec in specs {
        let at = |o: i64| {
            usize::try_from(o)
                .ok()
                .filter(|o| *o <= len && text.snap(ByteOffset(*o)).0 == *o)
                .map(ByteOffset)
        };
        let (Some(anchor), Some(head)) = (at(spec.anchor), at(spec.head)) else {
            return Err(format!(
                "selection {}..{} is outside the buffer or splits a character",
                spec.anchor, spec.head
            ));
        };
        let range = SelectionRange::new(anchor, head);
        ranges.push(if mode == Mode::Insert {
            range
        } else {
            range.min_width_1(text)
        });
    }
    let primary = usize::try_from(primary).unwrap_or(0);
    SelectionSet::from_ranges(ranges, primary).ok_or_else(|| "no selections".to_owned())
}

/// The transaction `batch` asks for on `doc`. `shown` says that a pane shows the buffer, and
/// so has a selection to set.
pub(crate) fn batch_transaction(
    doc: &TextDocument,
    batch: &EditBatch,
    shown: bool,
    mode: Mode,
) -> Result<Transaction, String> {
    let revision = Revision(u64::try_from(batch.revision).unwrap_or(u64::MAX));
    if doc.revision() != revision {
        return Err(format!(
            "buffer moved on from revision {} to {}",
            revision.0,
            doc.revision().0
        ));
    }
    let mut edits = Vec::with_capacity(batch.edits.len());
    for e in &batch.edits {
        let (Ok(start), Ok(end)) = (usize::try_from(e.start_byte), usize::try_from(e.end_byte))
        else {
            return Err(format!("range {}..{}", e.start_byte, e.end_byte));
        };
        edits.push(Edit::new(
            ByteOffset(start),
            ByteOffset(end),
            e.insert.clone(),
        ));
    }
    let set = edit_batch(doc.text(), edits)?;
    let tx = Transaction::new(set).with_expected_revision(revision);
    if batch.selections.is_empty() {
        return Ok(tx);
    }
    if !shown {
        return Err("no pane shows the edited buffer".into());
    }
    // Validate post-edit offsets against a cheap rope clone before committing.
    // Recording the selections in the transaction also restores them on redo.
    let mut after = doc.text().clone();
    tx.changes.apply(&mut after).map_err(|e| format!("{e:?}"))?;
    let selections = selection_set(&after, &batch.selections, batch.primary, mode)?;
    Ok(tx.with_selection(selections))
}

impl Controller {
    /// Fills the live-editing fields of a plugin snapshot: the source buffer's cursor,
    /// revision, and selections, and the pane layout.
    pub(crate) fn fill_editing_snapshot(&self, snap: &mut HostSnapshot) {
        if let Some(id) = self.source
            && let Some(doc) = self.text_doc(id)
        {
            let text = doc.text();
            let pane = self.pane_showing(id);
            let set = pane.and_then(|p| self.ws.pane(p)).map_or_else(
                || SelectionSet::single(ByteOffset(0)),
                |p| p.selections.clone(),
            );
            let info = selections_info(id, doc.revision(), pane, &set, text);
            snap.cursor_byte = info.ranges.get(set.primary_index()).map_or(0, |r| r.cursor);
            snap.buffer_revision = int(doc.revision().0);
            snap.selections_json = serde_json::to_string(&info).unwrap_or_default();
        }
        snap.workspace_json = self.workspace_layout().to_json();
    }

    /// The panes in layout order and the open buffers, active first.
    pub(crate) fn workspace_layout(&self) -> WorkspaceLayout {
        let active = self.ws.active_pane_id();
        let pane_ids = self.ws.layout().panes();
        let panes = pane_ids
            .iter()
            .filter_map(|id| self.ws.pane(*id))
            .map(|p| PaneInfo {
                id: int(p.id.0),
                buffer_id: int(p.buffer_id.0),
                projection: match self.ws.buffer(p.buffer_id) {
                    Some(BufferKind::Text(_)) => projection_name(p.projection),
                    _ => "other",
                }
                .to_owned(),
                focused: p.id == active,
            })
            .collect::<Vec<_>>();
        let mut order = self.ws.recent_buffers();
        // `recent_buffers` lists the active buffer last; plugins get it first.
        order.rotate_right(1);
        let buffers = order
            .into_iter()
            .filter_map(|id| {
                let buffer = self.ws.buffer(id)?;
                let (kind, path, modified) = match buffer {
                    BufferKind::Text(d) => (
                        "text",
                        d.path().map(|p| self.rel_path(p)).unwrap_or_default(),
                        d.is_modified(),
                    ),
                    BufferKind::Generated(_) => ("generated", String::new(), false),
                    BufferKind::Panel(_) => ("panel", String::new(), false),
                };
                Some(OpenBufferInfo {
                    id: int(id.0),
                    kind: kind.to_owned(),
                    title: buffer.title(),
                    path,
                    modified,
                    visible: panes.iter().any(|p| p.buffer_id == int(id.0)),
                })
            })
            .collect();
        WorkspaceLayout {
            active_pane: int(active.0),
            source_buffer: self.source.map_or(-1, |b| int(b.0)),
            panes,
            buffers,
        }
    }

    /// Applies one live-editing write. Other writes are ignored here.
    pub(crate) fn apply_editing_write(&mut self, plugin: &str, write: QueuedWrite) {
        let outcome = match write {
            QueuedWrite::SetSelections(change) => self.plugin_set_selections(&change),
            QueuedWrite::ApplyEdits(batch) => self.plugin_apply_edits(&batch),
            QueuedWrite::SplitPane { axis, buffer_id } => self.plugin_split_pane(&axis, buffer_id),
            QueuedWrite::FocusPane { pane_id } => self.plugin_focus_pane(pane_id),
            QueuedWrite::ShowBuffer { buffer_id } => self.plugin_show_buffer(buffer_id),
            _ => Ok(()),
        };
        if let Err(e) = outcome {
            self.status(Severity::Error, format!("plugin {plugin}: {e}"));
        }
        self.bump();
    }

    /// Replaces the selections of the pane showing the buffer (the active pane first).
    fn set_pane_selections(&mut self, id: BufferId, set: SelectionSet) -> Result<(), String> {
        let pane = self
            .pane_showing(id)
            .ok_or_else(|| format!("no pane shows buffer {}", id.0))?;
        if pane == self.ws.active_pane_id() {
            self.ws.set_selections(set);
        } else if let Some(p) = self.ws.pane_mut(pane) {
            p.selections = set;
        }
        Ok(())
    }

    fn plugin_set_selections(&mut self, change: &SelectionChange) -> Result<(), String> {
        let id = BufferId(u64::try_from(change.buffer_id).unwrap_or(u64::MAX));
        let doc = self
            .text_doc(id)
            .ok_or_else(|| format!("selections refused: no text buffer {}", change.buffer_id))?;
        let set = selection_set(doc.text(), &change.ranges, change.primary, self.ws.mode())
            .map_err(|e| format!("selections refused: {e}"))?;
        self.set_pane_selections(id, set)
            .map_err(|e| format!("selections refused: {e}"))
    }

    /// One atomic transaction against the revision the plugin named; then the batch's
    /// selections, when it set any.
    fn plugin_apply_edits(&mut self, batch: &EditBatch) -> Result<(), String> {
        let refused = |e: String| format!("edit refused: {e}");
        let id = BufferId(u64::try_from(batch.buffer_id).unwrap_or(u64::MAX));
        let doc = self
            .text_doc(id)
            .ok_or_else(|| refused(format!("no text buffer {}", batch.buffer_id)))?;
        let shown = self.pane_showing(id).is_some();
        let tx = batch_transaction(doc, batch, shown, self.ws.mode()).map_err(refused)?;
        self.ws
            .apply_own_step(id, &tx)
            .map_err(|e| refused(format!("{e:?}")))?;
        self.sync();
        Ok(())
    }

    fn plugin_split_pane(&mut self, axis: &str, buffer_id: i64) -> Result<(), String> {
        let axis = match axis {
            "horizontal" => SplitAxis::Horizontal,
            _ => SplitAxis::Vertical,
        };
        if self.ws.layout().panes().len() >= MAX_PLUGIN_PANES {
            return Err(format!("split refused: already {MAX_PLUGIN_PANES} panes"));
        }
        let show = match buffer_id {
            -1 => None,
            id => {
                let id = BufferId(u64::try_from(id).unwrap_or(u64::MAX));
                self.ws
                    .buffer(id)
                    .ok_or_else(|| format!("split refused: no open buffer {buffer_id}"))?;
                Some(id)
            }
        };
        let active = self.ws.active_pane_id();
        let new = self
            .ws
            .split_pane(active, axis, 0.5)
            .ok_or_else(|| "split refused: the focused pane cannot split".to_owned())?;
        self.ws.focus_pane(new);
        if let Some(id) = show {
            self.ws.show_buffer(id);
        }
        self.note_focus();
        Ok(())
    }

    fn plugin_focus_pane(&mut self, pane_id: i64) -> Result<(), String> {
        let id = PaneId(u64::try_from(pane_id).unwrap_or(u64::MAX));
        if !self.ws.layout().panes().contains(&id) || !self.ws.focus_pane(id) {
            return Err(format!("focus refused: no pane {pane_id}"));
        }
        self.note_focus();
        Ok(())
    }

    fn plugin_show_buffer(&mut self, buffer_id: i64) -> Result<(), String> {
        let id = BufferId(u64::try_from(buffer_id).unwrap_or(u64::MAX));
        match self.ws.buffer(id) {
            None => return Err(format!("show refused: no open buffer {buffer_id}")),
            Some(BufferKind::Text(_)) => self.show_text_buffer(id),
            Some(_) => match self.pane_showing(id) {
                Some(pane) => {
                    self.ws.focus_pane(pane);
                }
                None => {
                    self.ws.show_buffer(id);
                }
            },
        }
        self.note_focus();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use zeile_core::{BufferId, ByteOffset, Mode};
    use zeile_plugin_host::bridge::{
        EditBatch, SelectionChange, SelectionSpec, SelectionsInfo, TextEdit, WorkspaceLayout,
    };
    use zeile_plugin_host::{DispatchResult, QueuedWrite};

    use zeile_ui_rune::EditorHost;

    use crate::controller::{Controller, ControllerOptions};
    use crate::test_dir;

    const PLUGIN: &str = "live_test";

    fn open(text: &str) -> (Controller, BufferId) {
        let dir = test_dir("live-editing");
        let file = dir.join("a.txt");
        std::fs::write(&file, text).unwrap();
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        let id = c.open_path(&file).expect("open");
        c.drop_empty_scratch();
        (c, id)
    }

    fn apply(c: &mut Controller, writes: Vec<QueuedWrite>) {
        let snap_rev = c.source_revision();
        let result = DispatchResult {
            writes,
            ..DispatchResult::default()
        };
        c.apply_dispatch(PLUGIN, result, snap_rev);
    }

    fn text(c: &Controller, id: BufferId) -> String {
        c.text_doc(id).unwrap().text().to_string()
    }

    fn spec(anchor: i64, head: i64) -> SelectionSpec {
        SelectionSpec { anchor, head }
    }

    #[test]
    fn snapshot_reports_live_selections_and_layout() {
        let (mut c, id) = open("alpha beta\ngamma\n");
        let bid = i64::try_from(id.0).unwrap();
        apply(
            &mut c,
            vec![QueuedWrite::SetSelections(SelectionChange {
                buffer_id: bid,
                ranges: vec![spec(0, 5), spec(11, 16)],
                primary: 1,
            })],
        );
        let snap = c.snapshot();
        let info: SelectionsInfo = serde_json::from_str(&snap.selections_json).unwrap();
        assert_eq!(info.buffer_id, bid);
        assert_eq!(info.primary, 1);
        let ranges: Vec<(i64, i64)> = info.ranges.iter().map(|r| (r.start, r.end)).collect();
        assert_eq!(ranges, [(0, 5), (11, 16)]);
        // The block cursor sits on the last grapheme of a forward selection.
        assert_eq!(snap.cursor_byte, 15);
        let layout: WorkspaceLayout = serde_json::from_str(&snap.workspace_json).unwrap();
        assert_eq!(layout.source_buffer, bid);
        assert_eq!(layout.panes.len(), 1);
        assert!(layout.panes[0].focused);
        assert_eq!(layout.buffers[0].id, bid);
        assert_eq!(layout.buffers[0].path, "a.txt");
    }

    #[test]
    fn an_edit_batch_is_one_undo_step_with_its_selections() {
        let (mut c, id) = open("one two\n");
        let bid = i64::try_from(id.0).unwrap();
        let rev = i64::try_from(c.text_doc(id).unwrap().revision().0).unwrap();
        apply(
            &mut c,
            vec![QueuedWrite::ApplyEdits(EditBatch {
                buffer_id: bid,
                revision: rev,
                edits: vec![
                    TextEdit {
                        start_byte: 0,
                        end_byte: 3,
                        insert: "ONE".to_owned(),
                    },
                    TextEdit {
                        start_byte: 4,
                        end_byte: 7,
                        insert: "TWO!".to_owned(),
                    },
                ],
                selections: vec![spec(4, 8)],
                primary: 0,
            })],
        );
        assert_eq!(text(&c, id), "ONE TWO!\n");
        let sel = c.ws.selections().primary();
        assert_eq!((sel.anchor, sel.head), (ByteOffset(4), ByteOffset(8)));
        // One undo restores both edits.
        assert!(c.ws.mode() == Mode::Normal);
        c.handle_key(zeile_core::KeyInput::char('u'));
        assert_eq!(text(&c, id), "one two\n");
    }

    #[test]
    fn stale_or_split_character_writes_change_nothing() {
        let (mut c, id) = open("héllo\n");
        let bid = i64::try_from(id.0).unwrap();
        let before = c.ws.selections().clone();
        // Offset 2 is inside `é`.
        apply(
            &mut c,
            vec![QueuedWrite::SetSelections(SelectionChange {
                buffer_id: bid,
                ranges: vec![spec(2, 2)],
                primary: 0,
            })],
        );
        assert_eq!(c.ws.selections(), &before);
        let batch = |revision: i64, start: i64| EditBatch {
            buffer_id: bid,
            revision,
            edits: vec![TextEdit {
                start_byte: start,
                end_byte: start,
                insert: "x".to_owned(),
            }],
            selections: Vec::new(),
            primary: 0,
        };
        let rev = i64::try_from(c.text_doc(id).unwrap().revision().0).unwrap();
        apply(&mut c, vec![QueuedWrite::ApplyEdits(batch(rev + 5, 0))]);
        apply(&mut c, vec![QueuedWrite::ApplyEdits(batch(rev, 2))]);
        let mut invalid = batch(rev, 0);
        // After inserting x, offset 3 would be inside é.
        invalid.selections = vec![spec(3, 3)];
        apply(&mut c, vec![QueuedWrite::ApplyEdits(invalid)]);
        assert_eq!(text(&c, id), "héllo\n");
        assert_eq!(c.ws.selections(), &before);
        assert_eq!(c.text_doc(id).unwrap().revision().0 as i64, rev);
    }

    #[test]
    fn split_focus_and_show_existing_buffers() {
        let (mut c, first) = open("first\n");
        let second_path = c.root.join("b.txt");
        std::fs::write(&second_path, "second\n").unwrap();
        let second = c.open_path(&second_path).unwrap();
        c.show_text_buffer(first);
        let original = c.ws.active_pane_id();
        apply(
            &mut c,
            vec![QueuedWrite::SplitPane {
                axis: "vertical".to_owned(),
                buffer_id: i64::try_from(second.0).unwrap(),
            }],
        );
        assert_eq!(c.ws.layout().panes().len(), 2);
        let split = c.ws.active_pane_id();
        assert_ne!(split, original);
        assert_eq!(c.ws.active_buffer_id(), second);
        assert_eq!(c.source, Some(second));

        apply(
            &mut c,
            vec![QueuedWrite::FocusPane {
                pane_id: i64::try_from(original.0).unwrap(),
            }],
        );
        assert_eq!(c.ws.active_pane_id(), original);
        assert_eq!(c.source, Some(first));

        // Showing a buffer another pane shows focuses that pane.
        apply(
            &mut c,
            vec![QueuedWrite::ShowBuffer {
                buffer_id: i64::try_from(second.0).unwrap(),
            }],
        );
        assert_eq!(c.ws.active_pane_id(), split);

        // Unknown ids are refused without changing focus or the layout.
        apply(
            &mut c,
            vec![
                QueuedWrite::FocusPane { pane_id: 999 },
                QueuedWrite::ShowBuffer { buffer_id: 999 },
                QueuedWrite::SplitPane {
                    axis: "horizontal".to_owned(),
                    buffer_id: 999,
                },
            ],
        );
        assert_eq!(c.ws.active_pane_id(), split);
        assert_eq!(c.ws.layout().panes().len(), 2);
    }
}
