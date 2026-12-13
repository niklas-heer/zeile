//! A Markdown embed is a view of a function or source range. Only visible cards and
//! explicit navigation ask the worker for source. The note owns no copy of it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use zeile_core::{
    BufferId, BufferKind, CommandId, LanguageId, LineIdx, Mode, PaneId, Revision, Severity,
    TextDocument,
};
use zeile_display::{StyledRun, code_embed_in_line};
use zeile_services::{
    RequestId,
    syntax::{CodeSnippet, rust_snippet},
};
use zeile_ui_rune::{CodeEmbedPreview, PreviewLine};

use crate::{controller::Controller, convert};

const SAMPLE_PATH: &str = "retry.rs";
const SAMPLE: &str = r#"//! A tiny client for a flaky connection.

pub fn should_retry(attempt: u8) -> bool {
    attempt < 3
}

#[test]
fn stops_after_three_attempts() {
    assert!(should_retry(2));
    assert!(!should_retry(3));
}
"#;

const MAX_CARDS: usize = 128;
type Location = (BufferId, usize);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Input {
    revision: Revision,
    path: String,
    symbol: String,
    // Saving can clear the dirty flag without changing the revision.
    source: Option<(BufferId, Revision, bool)>,
}

struct Card {
    input: Input,
    preview: CodeEmbedPreview,
}

#[derive(Default)]
pub(crate) struct LiveNotes {
    cards: HashMap<Location, Card>,
    pending: RefCell<HashMap<Location, (RequestId, Input)>>,
    jump: Option<(RequestId, PaneId)>,
    // Resolve aliases at open/save-as time, never in the render loop.
    sources: HashMap<BufferId, PathBuf>,
    // Reuse a split only while it still shows the file we put there.
    destination: Option<(PaneId, BufferId)>,
    // Only this particular welcome note may see this pathless sample buffer.
    tour: Option<(BufferId, BufferId)>,
    // The sample temporarily replaces the current file in the focused pane.
    before_tour: Option<crate::session::Session>,
    sample_closed: std::cell::OnceCell<CodeEmbedPreview>,
}

impl LiveNotes {
    pub(crate) fn is_tour_buffer(&self, id: BufferId) -> bool {
        self.tour
            .is_some_and(|(note, sample)| id == note || id == sample)
    }

    pub(crate) fn cancel_jump(&mut self) {
        self.jump = None;
    }

    pub(crate) fn invalidate_file(&mut self, root: &Path, file: &Path) {
        let keep = |input: &Input| root.join(&input.path) != file;
        self.cards.retain(|_, card| keep(&card.input));
        self.pending.get_mut().retain(|_, (_, input)| keep(input));
    }

    pub(crate) fn note_changed(&mut self, note: BufferId) {
        self.pending.get_mut().retain(|(id, _), _| *id != note);
    }

    pub(crate) fn track_source(&mut self, id: BufferId, path: Option<&Path>) {
        self.sources.remove(&id);
        if let Some(path) = path {
            self.sources
                .insert(id, path.canonicalize().unwrap_or_else(|_| path.to_owned()));
        }
    }

    pub(crate) fn forget(&mut self, id: BufferId) {
        self.sources.remove(&id);
        self.cards.retain(|(note, _), _| *note != id);
        self.pending.get_mut().retain(|(note, _), _| *note != id);
    }
}

fn preview(result: Result<CodeSnippet, &'static str>, unsaved: bool) -> CodeEmbedPreview {
    let snippet = match result {
        Ok(snippet) => snippet,
        Err(error) => {
            return CodeEmbedPreview {
                error: Some(
                    match error {
                        "Rust function name is ambiguous" => {
                            "Rust function name is ambiguous. For a method, try Type::method."
                        }
                        "Python function name is ambiguous" | "JavaScript function name is ambiguous" => "Function name is ambiguous. Try Class.method or a range like L10-L15.",
                        "Go function name is ambiguous" => "Go function name is ambiguous. Try Type.Method or a range like L10-L15.",
                        other if other.ends_with("name is ambiguous") => "Function name is ambiguous. Try a range like L10-L15.",
                        other => other,
                    }
                    .to_owned(),
                ),
                unsaved,
                ..Default::default()
            };
        }
    };
    CodeEmbedPreview {
        first_line: snippet.line + 1,
        total_lines: snippet.total_lines,
        lines: snippet
            .lines
            .into_iter()
            .zip(snippet.spans)
            .map(|(text, spans)| PreviewLine {
                text,
                runs: spans
                    .into_iter()
                    .filter_map(|s| {
                        convert::token_face(s.kind)
                            .map(|face| StyledRun::new(s.start_byte, s.end_byte, face))
                    })
                    .collect(),
            })
            .collect(),
        unsaved,
        error: None,
    }
}

impl Controller {
    // Unlike ordinary note links, a code embed is always workspace-relative.
    // No disk access (including canonicalization) during a frame.
    fn embed_input(&self, (note, line): Location) -> Option<Input> {
        let doc = self.text_doc(note)?;
        if doc.language() != LanguageId::Markdown || line >= doc.text().line_count() {
            return None;
        }
        let raw = doc.text().line_text_without_newline(LineIdx(line));
        let (path, symbol) = code_embed_in_line(&raw)?;
        let target = self.root.join(path);
        let source = if let Some((welcome, sample)) = self.live_notes.tour
            && welcome == note
            && doc.path().is_none()
            && self.text_doc(sample).is_none_or(|d| d.path().is_none())
            && path == SAMPLE_PATH
        {
            Some(sample)
        } else if Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        {
            self.live_notes
                .sources
                .iter()
                .find_map(|(&id, path)| (path == &target).then_some(id))
        } else {
            None
        };
        let source = source.map(|id| {
            self.text_doc(id).map_or((id, Revision(0), false), |d| {
                (id, d.revision(), d.is_modified())
            })
        });
        Some(Input {
            revision: doc.revision(),
            path: path.to_owned(),
            symbol: symbol.to_owned(),
            source,
        })
    }

    pub(crate) fn embed_preview(&self, pane: PaneId, line: usize) -> Option<&CodeEmbedPreview> {
        let note = self.ws.pane(pane)?.buffer_id;
        let key = (note, line);
        let input = self.embed_input(key)?;
        if let Some((id, _, _)) = input.source
            && self.text_doc(id).is_none()
        {
            return Some(self.live_notes.sample_closed.get_or_init(|| {
                preview(
                    Err("Sample closed. Choose Try live notes to reopen it."),
                    false,
                )
            }));
        }
        // A note edit outside the link leaves the preview valid. While the
        // source changes, keep the previous rendering until its replacement
        // arrives. Never display a different symbol or a closed buffer's text.
        let previous = self.live_notes.cards.get(&key).filter(|card| {
            card.input.path == input.path
                && card.input.symbol == input.symbol
                && card.input.source.map(|s| s.0) == input.source.map(|s| s.0)
        });
        if let Some(card) = previous
            && card.input.source == input.source
        {
            return Some(&card.preview);
        }
        let fallback = previous.map(|c| &c.preview);
        let mut pending = self.live_notes.pending.borrow_mut();
        if self.offline
            || pending.get(&key).is_some_and(|(_, old)| *old == input)
            || (pending.len() >= MAX_CARDS && !pending.contains_key(&key))
        {
            return fallback;
        }
        let source = input
            .source
            .and_then(|(id, rev, _)| self.text_doc(id).map(|d| (id, rev, d.text().clone())));
        let id = self.hub.request_code_embed(
            (note, input.revision),
            line,
            input.path.clone(),
            input.symbol.clone(),
            source,
        );
        pending.insert(key, (id, input));
        fallback
    }

    pub(crate) fn receive_embed(
        &mut self,
        key: Location,
        id: RequestId,
        result: Result<CodeSnippet, &'static str>,
    ) {
        let pending = self.live_notes.pending.get_mut();
        if pending.get(&key).is_none_or(|(current, _)| *current != id) {
            return;
        }
        let Some((_, input)) = pending.remove(&key) else {
            return;
        };
        if self.embed_input(key).as_ref() != Some(&input) {
            return;
        }
        self.store_embed(key, input, result);
        if let Some((request, pane)) = self.live_notes.jump
            && request == id
        {
            self.live_notes.jump = None;
            if self.ws.pane(pane).is_some_and(|p| p.buffer_id == key.0) {
                self.open_embed(pane, key.1);
            }
        }
    }

    fn store_embed(
        &mut self,
        key: Location,
        input: Input,
        result: Result<CodeSnippet, &'static str>,
    ) {
        let cards = &mut self.live_notes.cards;
        if cards.len() >= MAX_CARDS
            && !cards.contains_key(&key)
            && let Some(old) = cards.keys().next().copied()
        {
            cards.remove(&old);
        }
        let preview = preview(result, input.source.is_some_and(|(_, _, dirty)| dirty));
        cards.insert(key, Card { input, preview });
    }

    /// Keep the note visible. Reuse an existing source pane on subsequent visits.
    pub(crate) fn open_embed(&mut self, pane: PaneId, line: usize) {
        let Some(note) = self.ws.pane(pane).map(|p| p.buffer_id) else {
            return;
        };
        let key = (note, line);
        let card = self.embed_preview(pane, line);
        // A stale rendering is fine for continuity, never for navigation.
        let request = self.live_notes.pending.borrow().get(&key).map(|v| v.0);
        if let Some(request) = request {
            self.live_notes.jump = Some((request, pane));
            return;
        }
        let Some(card) = card else {
            return;
        };
        if let Some(error) = card.error.clone() {
            self.status(Severity::Warning, error);
            return;
        }
        let target = card.first_line.saturating_sub(1);
        let Some(input) = self.embed_input(key) else {
            return;
        };
        let buffer = input.source.map(|(id, ..)| id);
        if let Some(id) = buffer
            && let Some(existing) = self.pane_showing(id)
        {
            self.ws.focus_pane(existing);
        } else {
            let path = self.root.join(&input.path);
            if buffer.is_none()
                && (!path.is_file() || path.canonicalize().ok().as_ref() != Some(&path))
            {
                self.status(
                    Severity::Warning,
                    "Source has moved or is outside the workspace",
                );
                return;
            }
            let reuse = self.live_notes.destination.filter(|&(dest, last)| {
                dest != pane && self.ws.pane(dest).is_some_and(|p| p.buffer_id == last)
            });
            if let Some((dest, _)) = reuse {
                self.ws.focus_pane(dest);
            } else {
                self.ws.focus_pane(pane);
                self.ws.execute_command(CommandId::SplitVertical);
            }
            if let Some(id) = buffer {
                self.ws.show_buffer(id);
            } else if let Err(error) = self.open_path(&path) {
                if reuse.is_none() {
                    self.ws.execute_command(CommandId::ClosePane);
                }
                self.ws.focus_pane(pane);
                self.status(Severity::Error, error);
                return;
            }
            self.live_notes.destination =
                Some((self.ws.active_pane_id(), self.ws.active_buffer_id()));
        }
        self.goto(target, 0);
        self.note_focus();
    }

    /// Keep a tour opened over real files from erasing their layout on quit.
    pub(crate) fn preserve_tour_session(&self, session: &mut crate::session::Session) {
        if let Some((note, code)) = self.live_notes.tour
            && let Some(previous) = &self.live_notes.before_tour
            && self.pane_showing(note).is_some()
            && self.pane_showing(code).is_some()
            && session
                .files
                .iter()
                .map(|f| &f.path)
                .eq(previous.files.iter().map(|f| &f.path))
        {
            session.layout.clone_from(&previous.layout);
            session.active.clone_from(&previous.active);
            session.files.clone_from(&previous.files);
        }
    }

    /// A pair of disposable buffers. Reopening the tour keeps any edits.
    pub(crate) fn start_tour(&mut self) {
        let tour = self.live_notes.tour;
        if self
            .ws
            .active_document()
            .is_some_and(|doc| doc.path().is_some())
        {
            self.live_notes.before_tour = Some(self.capture_session());
        }
        let scratch = |c: &mut Self, id: Option<BufferId>, name: &str, body: &str, language| {
            id.filter(|id| c.text_doc(*id).is_some_and(|doc| doc.path().is_none()))
                .unwrap_or_else(|| {
                    c.ws.add_buffer(BufferKind::Text(TextDocument::scratch(
                        name, body, language,
                    )))
                })
        };
        let guide = tour_text(&self.ws);
        // Regenerate key hints if the user switched homes. Preserve a hand-edited guide.
        let mut previous = tour.map(|t| t.0);
        let guide_pane = previous.and_then(|id| self.pane_showing(id));
        if let Some(id) = previous
            && self.text_doc(id).is_some_and(|d| {
                d.path().is_none() && !d.is_modified() && d.text().to_string() != guide
            })
        {
            self.ws.close_buffer(id);
            previous = None;
        }
        let note = scratch(self, previous, "welcome.md", &guide, LanguageId::Markdown);
        let code = scratch(
            self,
            tour.map(|t| t.1),
            SAMPLE_PATH,
            SAMPLE,
            LanguageId::Rust,
        );
        self.live_notes.tour = Some((note, code));
        if let Some(pane) = guide_pane {
            self.ws.focus_pane(pane);
        } else if self.ws.active_buffer_id() == code {
            self.ws.execute_command(CommandId::SplitVertical);
        }
        self.show_text_buffer(note);
        self.ws.active_pane_mut().projection = self.rich_projection(note);
        if previous != Some(note) {
            self.goto(1, 0);
        }
        let left = self.ws.active_pane_id();
        if self.pane_showing(code).is_none() {
            let duplicate = self
                .ws
                .panes()
                .find(|p| p.id != left && p.buffer_id == note)
                .map(|p| p.id);
            if let Some(right) = duplicate {
                self.ws.focus_pane(right);
            } else {
                self.ws.execute_command(CommandId::SplitVertical);
            }
            self.ws.show_buffer(code);
            self.goto(3, 14);
            self.ws.focus_pane(left);
        }
        self.drop_empty_scratch();
        self.close_start_page();
        self.sync();
        self.bump();
    }

    /// Headless snapshots have no service loop. Prime the same card from the sample.
    pub(crate) fn prime_tour(&mut self) -> Option<BufferId> {
        let (note, code) = self.live_notes.tour?;
        let source = self.text_doc(code)?.text().clone();
        let line = self
            .text_doc(note)?
            .text()
            .to_string()
            .lines()
            .position(|l| code_embed_in_line(l).is_some())?;
        let input = self.embed_input((note, line))?;
        let result = rust_snippet(&source, &input.symbol);
        self.store_embed((note, line), input, result);
        Some(code)
    }
}

fn tour_text(ws: &zeile_core::Workspace) -> String {
    let preset = ws.keymap().preset();
    let typing = if ws.resting_mode() == Mode::Insert {
        "Click before the `3` in the Rust pane. Press `Delete`, then type `5`."
    } else {
        "Click the `3` in the Rust pane. Press `i`, then `Delete`, `5` and `Esc`."
    };
    let palette = zeile_ui_rune::hint_keys(ws, CommandId::OpenCommandPalette)
        .map_or_else(|| "the search bar".to_owned(), |s| format!("`{s}`"));
    format!(
        "# Welcome to Zeile\n\n{typing} Watch the function below change before you save.\n\n![[{SAMPLE_PATH}#should_retry]]\n\n- [ ] Update the test to match the new limit.\n\n## Try it in your project\n\nPut `![[src/lib.rs#my_function]]` on its own line in Markdown. Use a path from the project root.\n\n**{}** · Open the command palette with {palette}.\n",
        preset.label()
    )
}
