//! Pickers, global search, the command palette, hover, and completion.

use std::path::PathBuf;

use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, CommandId, Edit, KeyInput, LogicalKey, Mode,
    Revision, SelectionSet, Severity, Transaction, Utf16Pos,
};
use zeile_protocol::Action;
use zeile_services::{LspCompletionItem, PickerCandidate, RequestId, SearchHit};
use zeile_ui_rune::{
    CompletionOverlay, CompletionRow, HoverCard, PickerKind, PickerOverlay, PickerRow,
    PromptOverlay, SearchOverlay, SearchRow, UiOverlay,
};

use crate::controller::Controller;
use crate::convert::{self, fuzzy_match, palette_match};

/// Files listed by the picker.
const PICKER_LIMIT: usize = 200;
/// Grep hits listed by global search.
const GREP_LIMIT: usize = 500;

/// Matched byte ranges of a row label.
type Ranges = Vec<(usize, usize)>;

/// What a one-line prompt does with its input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PromptAction {
    /// Rename the symbol at `pos` of `buffer` as it was at `revision`.
    Rename {
        buffer: BufferId,
        revision: Revision,
        pos: Utf16Pos,
    },
    /// Commit staged changes through the plugin's `git:commit` action.
    GitCommit { plugin: String },
}

/// What the selected row of the overlay refers to.
#[derive(Debug, Clone)]
enum OverlayData {
    Files(Vec<PathBuf>),
    Search(Vec<SearchHit>),
    Commands(Vec<CommandId>),
    Buffers(Vec<BufferId>),
    /// Completion items for `buffer` at `revision` (the request's revision).
    Completion {
        items: Vec<LspCompletionItem>,
        buffer: BufferId,
        revision: Revision,
    },
    Hover,
    Prompt(PromptAction),
}

/// The open overlay: what the UI draws plus what its rows mean.
#[derive(Debug, Clone)]
pub struct OverlayState {
    pub ui: UiOverlay,
    data: OverlayData,
    request: Option<RequestId>,
}

impl OverlayState {
    pub(crate) fn hover(card: HoverCard) -> Self {
        Self {
            ui: UiOverlay::Hover(card),
            data: OverlayData::Hover,
            request: None,
        }
    }

    pub(crate) fn completion(
        items: Vec<LspCompletionItem>,
        buffer: BufferId,
        revision: Revision,
    ) -> Self {
        let rows = items
            .iter()
            .map(|i| CompletionRow {
                label: i.label.clone(),
                detail: i.detail.clone().unwrap_or_default(),
                kind: i.kind.clone(),
            })
            .collect();
        Self {
            ui: UiOverlay::Completion(CompletionOverlay { rows, selected: 0 }),
            data: OverlayData::Completion {
                items,
                buffer,
                revision,
            },
            request: None,
        }
    }

    pub(crate) fn prompt(action: PromptAction, title: &str, label: &str, input: String) -> Self {
        Self {
            ui: UiOverlay::Prompt(PromptOverlay {
                title: title.to_owned(),
                label: label.to_owned(),
                input,
                hint: "⏎ confirm · esc cancel".to_owned(),
            }),
            data: OverlayData::Prompt(action),
            request: None,
        }
    }

    /// True when typing goes into this overlay (a query or prompt input).
    pub(crate) fn takes_text(&self) -> bool {
        matches!(
            self.ui,
            UiOverlay::Picker(_) | UiOverlay::Search(_) | UiOverlay::Prompt(_)
        )
    }

    fn picker(kind: PickerKind, title: &str, data: OverlayData) -> Self {
        Self {
            ui: UiOverlay::Picker(PickerOverlay {
                kind,
                title: title.to_owned(),
                query: String::new(),
                rows: Vec::new(),
                selected: 0,
                status: String::new(),
            }),
            data,
            request: None,
        }
    }

    fn query(&self) -> String {
        match &self.ui {
            UiOverlay::Picker(p) => p.query.clone(),
            UiOverlay::Search(s) => s.query.clone(),
            UiOverlay::Prompt(p) => p.input.clone(),
            _ => String::new(),
        }
    }

    fn set_query(&mut self, query: String) {
        match &mut self.ui {
            UiOverlay::Picker(p) => p.query = query,
            UiOverlay::Search(s) => s.query = query,
            UiOverlay::Prompt(p) => p.input = query,
            _ => {}
        }
    }

    fn len(&self) -> usize {
        match &self.ui {
            UiOverlay::Picker(p) => p.rows.len(),
            UiOverlay::Search(s) => s.rows.len(),
            UiOverlay::Completion(c) => c.rows.len(),
            UiOverlay::Hover(_) | UiOverlay::Prompt(_) => 0,
        }
    }

    fn selected(&self) -> usize {
        match &self.ui {
            UiOverlay::Picker(p) => p.selected,
            UiOverlay::Search(s) => s.selected,
            UiOverlay::Completion(c) => c.selected,
            UiOverlay::Hover(_) | UiOverlay::Prompt(_) => 0,
        }
    }

    fn select(&mut self, index: usize) {
        let index = index.min(self.len().saturating_sub(1));
        match &mut self.ui {
            UiOverlay::Picker(p) => p.selected = index,
            UiOverlay::Search(s) => s.selected = index,
            UiOverlay::Completion(c) => c.selected = index,
            UiOverlay::Hover(_) | UiOverlay::Prompt(_) => {}
        }
    }

    fn set_status(&mut self, status: String) {
        match &mut self.ui {
            UiOverlay::Picker(p) => p.status = status,
            UiOverlay::Search(s) => s.status = status,
            _ => {}
        }
    }
}

/// Default key hints for palette rows.
fn key_hint(cmd: &CommandId) -> &'static str {
    match cmd {
        CommandId::OpenFilePicker => "space f",
        CommandId::OpenGlobalSearch => "space /",
        CommandId::OpenCommandPalette => "space p",
        CommandId::OpenBufferPicker => "space b",
        CommandId::Hover => "space k",
        CommandId::RenameSymbol => "space r",
        CommandId::GotoDefinition => "g d",
        CommandId::Save => ":w",
        CommandId::Quit => ":q",
        CommandId::SplitVertical => "C-w v",
        CommandId::SplitHorizontal => "C-w s",
        CommandId::Undo => "u",
        CommandId::Redo => "U",
        CommandId::CloseBuffer => ":bc",
        CommandId::CloseBufferForce => ":bc!",
        _ => "",
    }
}

impl Controller {
    // ----- opening -------------------------------------------------------------------

    /// Shows `state`, dropping any half-typed key sequence and IME composition so the Space
    /// infobox and preedit never linger under an overlay.
    pub(crate) fn set_overlay(&mut self, state: OverlayState) {
        self.ws.keymap_mut().reset_pending();
        self.ws.set_ime_preedit(None);
        self.overlay = Some(state);
        self.bump();
    }

    /// True when an overlay with a text input is open.
    pub(crate) fn overlay_takes_text(&self) -> bool {
        self.overlay.as_ref().is_some_and(OverlayState::takes_text)
    }

    /// Appends composed text to the open overlay's input.
    pub(crate) fn overlay_insert_text(&mut self, text: &str) {
        let Some(state) = self.overlay.as_mut() else {
            return;
        };
        let mut q = state.query();
        q.push_str(text);
        state.set_query(q);
        if !matches!(state.data, OverlayData::Prompt(_)) {
            self.requery();
        }
        self.bump();
    }

    pub(crate) fn open_file_picker(&mut self) {
        let mut state = OverlayState::picker(
            PickerKind::Files,
            "Open file",
            OverlayData::Files(Vec::new()),
        );
        state.set_status("indexing…".into());
        state.request = Some(self.hub.request_picker("", PICKER_LIMIT));
        self.set_overlay(state);
    }

    /// `space r`: a prompt prefilled with the identifier under the caret.
    pub(crate) fn open_rename_prompt(&mut self) {
        let Some((buffer, revision, pos, word)) = self.rename_target() else {
            self.status(Severity::Warning, "rename needs a file buffer");
            return;
        };
        self.set_overlay(OverlayState::prompt(
            PromptAction::Rename {
                buffer,
                revision,
                pos,
            },
            "Rename symbol",
            "Name",
            word,
        ));
    }

    /// The commit message prompt for the git plugin's `git:commit` action.
    pub(crate) fn open_commit_prompt(&mut self, plugin: &str) {
        self.set_overlay(OverlayState::prompt(
            PromptAction::GitCommit {
                plugin: plugin.to_owned(),
            },
            "Commit staged changes",
            "Message",
            String::new(),
        ));
    }

    pub(crate) fn open_global_search(&mut self) {
        self.ws.keymap_mut().reset_pending();
        self.overlay = Some(OverlayState {
            ui: UiOverlay::Search(SearchOverlay {
                query: String::new(),
                rows: Vec::new(),
                selected: 0,
                status: "type to search the workspace".into(),
            }),
            data: OverlayData::Search(Vec::new()),
            request: None,
        });
        self.bump();
    }

    pub(crate) fn open_command_palette(&mut self) {
        self.set_overlay(OverlayState::picker(
            PickerKind::Commands,
            "Command palette",
            OverlayData::Commands(Vec::new()),
        ));
        self.requery();
    }

    pub(crate) fn open_buffer_picker(&mut self) {
        self.set_overlay(OverlayState::picker(
            PickerKind::Buffers,
            "Buffers",
            OverlayData::Buffers(Vec::new()),
        ));
        self.requery();
    }

    // ----- keys ----------------------------------------------------------------------

    /// Routes a key to the open overlay. `None` when no overlay is open or the overlay
    /// let the key through to the editor.
    pub(crate) fn overlay_key(&mut self, key: KeyInput) -> Option<bool> {
        let state = self.overlay.as_mut()?;
        let selected = state.selected();
        let down = matches!(key.key, LogicalKey::Down | LogicalKey::Tab)
            || (key.ctrl && matches!(key.key, LogicalKey::Char('n' | 'j')));
        let up = key.key == LogicalKey::Up
            || (key.ctrl && matches!(key.key, LogicalKey::Char('p' | 'k')));
        match &state.data {
            OverlayData::Hover => {
                self.overlay = None;
                self.bump();
                return (key.key == LogicalKey::Escape).then_some(true);
            }
            OverlayData::Prompt(_) => {
                match key.key {
                    LogicalKey::Escape => self.overlay = None,
                    LogicalKey::Enter => self.submit_prompt(),
                    LogicalKey::Backspace => {
                        let mut q = state.query();
                        q.pop();
                        state.set_query(q);
                    }
                    _ => {
                        if let Some(c) = key.printable_char()
                            && !key.ctrl
                            && !key.alt
                        {
                            let mut q = state.query();
                            q.push(c);
                            state.set_query(q);
                        }
                    }
                }
                self.bump();
                return Some(true);
            }
            OverlayData::Completion { .. } => {
                if key.key == LogicalKey::Escape {
                    self.overlay = None;
                } else if down {
                    state.select(selected + 1);
                } else if up {
                    state.select(selected.saturating_sub(1));
                } else if key.key == LogicalKey::Enter {
                    self.overlay_pick(selected);
                } else {
                    self.overlay = None;
                    self.bump();
                    return None;
                }
                self.bump();
                return Some(true);
            }
            _ => {}
        }
        match key.key {
            LogicalKey::Escape => self.overlay = None,
            LogicalKey::Enter => self.overlay_pick(selected),
            LogicalKey::Backspace => {
                let mut q = state.query();
                q.pop();
                state.set_query(q);
                self.requery();
            }
            _ if down => state.select(selected + 1),
            _ if up => state.select(selected.saturating_sub(1)),
            _ => {
                if let Some(c) = key.printable_char() {
                    let mut q = state.query();
                    q.push(c);
                    state.set_query(q);
                    self.requery();
                }
            }
        }
        self.bump();
        Some(true)
    }

    /// Refreshes the overlay rows for its query.
    fn requery(&mut self) {
        let Some(state) = self.overlay.as_ref() else {
            return;
        };
        let query = state.query();
        match &state.data {
            OverlayData::Files(_) => {
                let id = self.hub.request_picker(&query, PICKER_LIMIT);
                if let Some(s) = self.overlay.as_mut() {
                    s.request = Some(id);
                }
            }
            OverlayData::Search(_) => {
                if query.chars().count() < 2 {
                    if let Some(s) = self.overlay.as_mut() {
                        s.request = None;
                        s.data = OverlayData::Search(Vec::new());
                        if let UiOverlay::Search(ui) = &mut s.ui {
                            ui.rows.clear();
                            ui.status = "type at least 2 characters".into();
                        }
                    }
                    return;
                }
                let id = self.hub.request_grep(&query, GREP_LIMIT);
                if let Some(s) = self.overlay.as_mut() {
                    s.request = Some(id);
                    s.set_status("searching…".into());
                }
            }
            OverlayData::Commands(_) => {
                // The palette never lists itself.
                let mut scored: Vec<(i64, CommandId, Ranges)> = CommandId::all()
                    .filter(|c| !matches!(c, CommandId::OpenCommandPalette))
                    .filter_map(|c| {
                        let name = c.name();
                        let (score, ranges) = palette_match(&query, &name)?;
                        Some((score, c.clone(), ranges))
                    })
                    .collect();
                if !query.is_empty() {
                    scored.sort_by_key(|(s, _, _)| -s);
                }
                let rows = scored
                    .iter()
                    .map(|(_, c, ranges)| PickerRow {
                        label: c.name(),
                        detail: c.description(),
                        hint: key_hint(c).to_owned(),
                        matched: ranges.clone(),
                    })
                    .collect();
                let cmds = scored.into_iter().map(|(_, c, _)| c).collect();
                self.set_picker_rows(rows, OverlayData::Commands(cmds));
            }
            OverlayData::Buffers(_) => {
                let mut scored: Vec<(i64, BufferId, String, String, Ranges)> = self
                    .ws
                    .buffers()
                    .filter_map(|(id, b)| {
                        let title = b.title();
                        let detail = match b {
                            BufferKind::Text(d) => {
                                let path = d.path().map(|p| self.rel_path(p)).unwrap_or_default();
                                if d.is_modified() {
                                    format!("{path} [+]")
                                } else {
                                    path
                                }
                            }
                            BufferKind::Generated(g) => format!("morrow · {}", g.plugin_id()),
                            BufferKind::Panel(p) => format!("panel · {}", p.plugin_id),
                        };
                        let (score, ranges) = fuzzy_match(&query, &title)?;
                        Some((score, id, title, detail, ranges))
                    })
                    .collect();
                if !query.is_empty() {
                    scored.sort_by_key(|(s, ..)| -s);
                }
                let rows = scored
                    .iter()
                    .map(|(_, _, title, detail, ranges)| PickerRow {
                        label: title.clone(),
                        detail: detail.clone(),
                        hint: String::new(),
                        matched: ranges.clone(),
                    })
                    .collect();
                let ids = scored.into_iter().map(|(_, id, ..)| id).collect();
                self.set_picker_rows(rows, OverlayData::Buffers(ids));
            }
            OverlayData::Completion { .. } | OverlayData::Hover | OverlayData::Prompt(_) => {}
        }
        self.bump();
    }

    fn set_picker_rows(&mut self, rows: Vec<PickerRow>, data: OverlayData) {
        let Some(state) = self.overlay.as_mut() else {
            return;
        };
        let count = rows.len();
        if let UiOverlay::Picker(p) = &mut state.ui {
            p.rows = rows;
            p.selected = 0;
            p.status = format!("{count} items");
        }
        state.data = data;
    }

    // ----- replies -------------------------------------------------------------------

    pub(crate) fn on_picker_reply(&mut self, request: RequestId, candidates: Vec<PickerCandidate>) {
        let Some(state) = self.overlay.as_ref() else {
            return;
        };
        if state.request != Some(request) {
            return;
        }
        let query = state.query();
        let rows = candidates
            .iter()
            .map(|c| PickerRow {
                label: c.rel_path.clone(),
                detail: String::new(),
                hint: String::new(),
                matched: fuzzy_match(&query, &c.rel_path)
                    .map(|m| m.1)
                    .unwrap_or_default(),
            })
            .collect();
        let paths = candidates.into_iter().map(|c| c.path).collect();
        self.set_picker_rows(rows, OverlayData::Files(paths));
        if let Some(UiOverlay::Picker(p)) = self.overlay.as_mut().map(|s| &mut s.ui) {
            p.status = format!("{} files", p.rows.len());
        }
    }

    pub(crate) fn on_grep_reply(
        &mut self,
        request: RequestId,
        result: Result<Vec<SearchHit>, String>,
    ) {
        let Some(state) = self.overlay.as_mut() else {
            return;
        };
        if state.request != Some(request) {
            return;
        }
        match result {
            Ok(hits) => {
                let rows = hits
                    .iter()
                    .map(|h| {
                        let trimmed = h.line_text.trim_start();
                        let cut = h.line_text.len() - trimmed.len();
                        SearchRow {
                            path: h.rel_path.clone(),
                            line: h.line + 1,
                            snippet: trimmed.to_owned(),
                            match_range: (
                                h.match_start.saturating_sub(cut),
                                h.match_end.saturating_sub(cut),
                            ),
                        }
                    })
                    .collect::<Vec<_>>();
                if let UiOverlay::Search(s) = &mut state.ui {
                    s.status = format!("{} matches", rows.len());
                    s.rows = rows;
                    s.selected = 0;
                }
                state.data = OverlayData::Search(hits);
            }
            Err(e) => state.set_status(e),
        }
    }

    // ----- picking -------------------------------------------------------------------

    /// Activates overlay row `index` and closes the overlay.
    pub(crate) fn overlay_pick(&mut self, index: usize) {
        let Some(state) = self.overlay.take() else {
            return;
        };
        match state.data {
            OverlayData::Files(paths) => {
                if let Some(path) = paths.get(index)
                    && let Err(e) = self.open_path(path)
                {
                    self.status(Severity::Error, e);
                }
            }
            OverlayData::Search(hits) => {
                if let Some(hit) = hits.get(index) {
                    match self.open_path(&hit.path) {
                        Ok(_) => self.goto(hit.line, hit.col),
                        Err(e) => self.status(Severity::Error, e),
                    }
                }
            }
            OverlayData::Commands(cmds) => {
                if let Some(cmd) = cmds.get(index) {
                    let out = self.ws.execute_command(cmd.clone());
                    self.handle_outcome(out);
                }
            }
            OverlayData::Buffers(ids) => {
                if let Some(id) = ids.get(index).copied() {
                    if let Some(p) = self.pane_showing(id) {
                        self.ws.focus_pane(p);
                    } else {
                        self.ws.show_buffer(id);
                    }
                }
            }
            OverlayData::Completion {
                items,
                buffer,
                revision,
            } => {
                if let Some(item) = items.get(index) {
                    self.accept_completion(item, buffer, revision);
                }
            }
            OverlayData::Hover => {}
            OverlayData::Prompt(_) => {
                self.overlay = Some(state);
                self.submit_prompt();
            }
        }
        self.note_focus();
        self.bump();
    }

    /// Runs the open prompt with its input and closes it. An empty commit message keeps
    /// the prompt open.
    fn submit_prompt(&mut self) {
        let Some(state) = self.overlay.as_ref() else {
            return;
        };
        let input = state.query();
        let OverlayData::Prompt(action) = &state.data else {
            return;
        };
        if matches!(action, PromptAction::GitCommit { .. }) && input.trim().is_empty() {
            self.status(Severity::Warning, "Enter a commit message");
            return;
        }
        let action = action.clone();
        self.overlay = None;
        match action {
            PromptAction::Rename {
                buffer,
                revision,
                pos,
            } => self.rename_at(buffer, revision, pos, &input),
            PromptAction::GitCommit { plugin } => {
                let action = Action::new("git:commit").with_text(input.trim());
                self.plugin_action(&plugin, action);
            }
        }
    }

    /// Accepts a completion item. With a server `textEdit`, applies it and the item's
    /// additional edits as one transaction checked against the request's revision (dropped
    /// when stale); without one, replaces the word before the insertion point.
    pub(crate) fn accept_completion(
        &mut self,
        item: &LspCompletionItem,
        buffer: BufferId,
        revision: Revision,
    ) {
        let Some(doc) = self.text_doc(buffer) else {
            return;
        };
        if doc.revision() != revision {
            self.status(Severity::Warning, "completion dropped: the buffer changed");
            return;
        }
        let text = doc.text().clone();
        let Some(main) = &item.text_edit else {
            self.insert_completion(buffer, &item.insert_text);
            return;
        };
        let main = convert::lsp_edit(&text, main);
        let extra = Self::lsp_edits_to_bytes(&text, &item.additional_text_edits);
        // The caret lands after the main insert, shifted by extra edits before it.
        let shift: isize = extra
            .iter()
            .filter(|e| e.end <= main.start)
            .map(|e| e.insert.len() as isize - (e.end.0 - e.start.0) as isize)
            .sum();
        let caret = (main.start.0 as isize + shift).max(0) as usize + main.insert.len();
        let mut edits = extra;
        edits.push(main);
        edits.sort_by_key(|e| (e.start, e.end));
        let Ok(set) = ChangeSet::new(edits) else {
            self.status(Severity::Error, "completion: overlapping edits from server");
            return;
        };
        let tx = Transaction::new(set)
            .with_expected_revision(revision)
            .with_selection(SelectionSet::single(ByteOffset(caret)));
        if let Err(e) = self.ws.apply_transaction(buffer, &tx) {
            self.status(Severity::Error, format!("completion: {e:?}"));
        }
        self.sync();
    }

    /// Replaces the word before the insertion point (the selection head in Insert mode) with
    /// `insert`.
    fn insert_completion(&mut self, buffer: BufferId, insert: &str) {
        let Some(text) = self.text_doc(buffer).map(|d| d.text().clone()) else {
            return;
        };
        let sel = self.ws.active_pane().selections.primary();
        let cursor = if self.ws.mode() == Mode::Insert {
            sel.head
        } else {
            sel.cursor(&text)
        };
        let (line, col) = text.line_col_bytes(cursor);
        let line_text = text.line_text_without_newline(line);
        let before = &line_text[..col.min(line_text.len())];
        let word = before
            .char_indices()
            .rev()
            .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
            .last()
            .map_or(col, |(i, _)| i);
        let start = ByteOffset(cursor.0 - (col - word));
        let Ok(set) = ChangeSet::new(vec![Edit::new(start, cursor, insert)]) else {
            return;
        };
        let tx = Transaction::new(set)
            .with_selection(SelectionSet::single(ByteOffset(start.0 + insert.len())));
        if let Err(e) = self.ws.apply_transaction(buffer, &tx) {
            self.status(Severity::Error, format!("completion: {e:?}"));
        }
        self.sync();
    }
}
