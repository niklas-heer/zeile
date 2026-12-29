//! Buffers, panes, split layout, and the workspace that holds them.
//!
//! Commands that act on a workspace live in [`crate::modal`]
//! (`Workspace::execute_command` and `Workspace::handle_key`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::document::{
    DiskState, DocumentText, LanguageId, LoadError, SaveError, SaveReport, normalize_path,
};
use crate::modal::{KeyTrace, Keymap, Mode, RegisterKind};
use crate::pos::{
    Affinity, BufferId, ByteOffset, LineIdx, PaneId, Revision, SelectionRange, SelectionSet,
};
use crate::transaction::{
    ChangeSet, ChangeSetError, HistoryMark, HistoryReplay, Transaction, TransactionError,
    TreeSitterEdit, UndoHistory,
};

// ----- text documents -------------------------------------------------------

/// Where every text buffer's history was at [`Workspace::begin_step`].
#[derive(Debug)]
pub struct StepMark(Vec<(BufferId, HistoryMark)>);

/// A step that waits for something from outside, see [`Workspace::pause_step`].
#[derive(Debug)]
pub struct PausedStep(BTreeMap<BufferId, (HistoryMark, Revision)>);

/// What applying a transaction produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedTransaction {
    /// The document revision after the change.
    pub revision: Revision,
    /// The selection after the change.
    pub selection: SelectionSet,
    /// The applied changes; map other views through them.
    pub changes: ChangeSet,
    pub syntax_edits: Vec<TreeSitterEdit>,
}

/// An editable file-backed (or scratch) document with revision and history.
#[derive(Debug, Clone)]
pub struct TextDocument {
    text: DocumentText,
    language: LanguageId,
    /// Name shown for a buffer without a file path, such as `welcome.md`.
    display_name: Option<String>,
    /// The text belongs to the host, which saves it: `:w` hands it over.
    host_saves: bool,
    revision: Revision,
    saved_revision: Revision,
    successful_saves: u64,
    history: UndoHistory,
    pending_syntax_edits: Vec<TreeSitterEdit>,
}

impl Default for TextDocument {
    fn default() -> Self {
        Self::new(DocumentText::new())
    }
}

impl TextDocument {
    /// Wraps text; the language comes from its path, if any.
    #[must_use]
    pub fn new(text: DocumentText) -> Self {
        let language = text.path().map(LanguageId::from_path).unwrap_or_default();
        Self {
            text,
            language,
            display_name: None,
            host_saves: false,
            revision: Revision(0),
            saved_revision: Revision(0),
            successful_saves: 0,
            history: UndoHistory::new(),
            pending_syntax_edits: Vec::new(),
        }
    }

    /// Loads a file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LoadError> {
        Ok(Self::new(DocumentText::load(path)?))
    }

    /// A named, pathless scratch document (welcome, sample, or stress
    /// buffers). It shows `name` as its title but has no file path, so `:w`
    /// asks for one instead of writing anywhere.
    #[must_use]
    pub fn scratch(name: impl Into<String>, text: impl Into<String>, language: LanguageId) -> Self {
        let mut doc = Self::new(DocumentText::from(text.into()));
        doc.language = language;
        doc.display_name = Some(name.into());
        doc
    }

    /// The name shown for a pathless buffer, if one was given.
    #[must_use]
    pub fn display_name(&self) -> Option<&str> {
        self.display_name.as_deref()
    }

    pub fn set_display_name(&mut self, name: Option<String>) {
        self.display_name = name;
    }

    /// A display title: the file name, else the display name, else
    /// `[scratch]`.
    #[must_use]
    pub fn title(&self) -> String {
        self.path()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| self.display_name.clone())
            .unwrap_or_else(|| "[scratch]".to_owned())
    }

    #[must_use]
    pub fn text(&self) -> &DocumentText {
        &self.text
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.text.path()
    }

    #[must_use]
    pub fn language(&self) -> LanguageId {
        self.language
    }

    pub fn set_language(&mut self, language: LanguageId) {
        self.language = language;
    }

    #[must_use]
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// True when the document changed since it was loaded or last saved.
    #[must_use]
    pub fn is_modified(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// Whether saving asks the host with [`crate::CommandId::Save`] instead of writing a file.
    #[must_use]
    pub fn host_saves(&self) -> bool {
        self.host_saves
    }

    pub fn set_host_saves(&mut self, on: bool) {
        self.host_saves = on;
    }

    /// The host has the text as it was at `revision`.
    pub fn mark_saved(&mut self, revision: Revision) {
        self.saved_revision = revision;
    }

    /// Nobody has this text but the buffer, so closing it asks first.
    pub fn mark_unsaved(&mut self) {
        self.saved_revision = Revision(u64::MAX);
    }

    /// Turns a buffer the host saved into the file at `path`, where the host wrote `saved`,
    /// the text it had last. Edits since then stay unsaved. When somebody else has changed
    /// the file meanwhile, [`Self::check_disk_conflict`] says so.
    pub fn continue_in_file(
        &mut self,
        path: impl AsRef<Path>,
        saved: &str,
    ) -> Result<(), LoadError> {
        self.text
            .adopt_file_state(&DocumentText::load_written(path, saved)?);
        self.host_saves = false;
        self.display_name = None;
        Ok(())
    }

    #[must_use]
    pub fn history(&self) -> &UndoHistory {
        &self.history
    }

    pub fn begin_undo_group(&mut self) {
        self.history.begin_group();
    }

    pub fn end_undo_group(&mut self) {
        self.history.end_group();
    }

    /// Applies a transaction and records it for undo. `selection_before` is the
    /// editing view's selection; it is mapped through the changes when the
    /// transaction carries no explicit next selection.
    pub fn apply_transaction(
        &mut self,
        tx: &Transaction,
        selection_before: &SelectionSet,
    ) -> Result<AppliedTransaction, TransactionError> {
        if let Some(expected) = tx.expected_revision
            && expected != self.revision
        {
            return Err(TransactionError::StaleRevision {
                expected,
                actual: self.revision,
            });
        }
        let (inverse, syntax_edits) = tx.changes.apply_with_inverse(&mut self.text)?;
        let mut selection = tx
            .next_selection
            .clone()
            .unwrap_or_else(|| selection_before.map_through(&tx.changes));
        selection.clamp(self.text.len_bytes());
        self.history
            .record(tx.changes.clone(), inverse, selection_before, &selection);
        self.revision = self.revision.next();
        self.pending_syntax_edits.extend_from_slice(&syntax_edits);
        Ok(AppliedTransaction {
            revision: self.revision,
            selection,
            changes: tx.changes.clone(),
            syntax_edits,
        })
    }

    /// Undoes the latest history entry.
    pub fn undo(&mut self) -> Result<Option<HistoryReplay>, ChangeSetError> {
        let replay = self.history.undo(&mut self.text)?;
        self.after_replay(replay.as_ref());
        Ok(replay)
    }

    /// Redoes the latest undone history entry.
    pub fn redo(&mut self) -> Result<Option<HistoryReplay>, ChangeSetError> {
        let replay = self.history.redo(&mut self.text)?;
        self.after_replay(replay.as_ref());
        Ok(replay)
    }

    fn after_replay(&mut self, replay: Option<&HistoryReplay>) {
        if let Some(r) = replay {
            self.revision = self.revision.next();
            self.pending_syntax_edits.extend_from_slice(&r.syntax_edits);
        }
    }

    /// Drains the tree-sitter edits accumulated since the last call.
    pub fn take_syntax_edits(&mut self) -> Vec<TreeSitterEdit> {
        std::mem::take(&mut self.pending_syntax_edits)
    }

    /// Successful writes, including a save without edits. Undo and reload never count.
    pub fn successful_saves(&self) -> u64 {
        self.successful_saves
    }

    /// Atomically saves to the document's path.
    pub fn save(&mut self) -> Result<SaveReport, SaveError> {
        let report = self.text.save()?;
        self.saved_revision = self.revision;
        self.successful_saves = self.successful_saves.wrapping_add(1);
        Ok(report)
    }

    /// Atomically saves to `path` and adopts it.
    pub fn save_as(&mut self, path: impl AsRef<Path>) -> Result<SaveReport, SaveError> {
        let report = self.text.save_as(path)?;
        self.saved_revision = self.revision;
        self.host_saves = false;
        self.successful_saves = self.successful_saves.wrapping_add(1);
        if self.language == LanguageId::Plain {
            self.language = self
                .text
                .path()
                .map(LanguageId::from_path)
                .unwrap_or_default();
        }
        Ok(report)
    }

    #[must_use]
    pub fn check_disk_conflict(&self) -> DiskState {
        self.text.check_disk_conflict()
    }

    /// Takes over the lines that differ in the file as one undoable change
    /// and marks the document as saved. [`Workspace::reload_buffer`] also
    /// keeps the place of every view.
    pub fn reload_from_disk(
        &mut self,
        selection: &SelectionSet,
    ) -> Result<AppliedTransaction, ReloadError> {
        let path = self.text.path().ok_or(ReloadError::NoPath)?.to_path_buf();
        let fresh = DocumentText::load(&path).map_err(ReloadError::Load)?;
        let changes = ChangeSet::between(&self.text.to_string(), &fresh.to_string());
        let applied = if changes.is_empty() {
            AppliedTransaction {
                revision: self.revision,
                selection: selection.clone(),
                changes,
                syntax_edits: Vec::new(),
            }
        } else {
            self.apply_transaction(&Transaction::new(changes), selection)?
        };
        self.text.adopt_file_state(&fresh);
        self.saved_revision = self.revision;
        Ok(applied)
    }
}

/// Why reloading from disk failed.
#[derive(Debug)]
pub enum ReloadError {
    NoPath,
    Load(LoadError),
    Transaction(TransactionError),
}

impl std::fmt::Display for ReloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPath => f.write_str("buffer has no file name"),
            Self::Load(e) => e.fmt(f),
            Self::Transaction(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ReloadError {}

impl From<TransactionError> for ReloadError {
    fn from(e: TransactionError) -> Self {
        Self::Transaction(e)
    }
}

// ----- generated and panel buffers -------------------------------------------

/// A styled byte range within one generated line.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TextFaceSpan {
    /// Byte offset within the line text.
    pub start: usize,
    /// Exclusive end byte offset within the line text.
    pub end: usize,
    /// Theme face name, such as `"diff.plus"` or `"ui.text.focus"`.
    pub face: String,
}

/// One line of a plugin-generated buffer.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct GeneratedLine {
    pub text: String,
    pub spans: Vec<TextFaceSpan>,
    /// Nesting depth, used for folding.
    pub depth: u16,
    /// Section name this line belongs to.
    pub section: String,
    /// Plugin action to run when this line is activated.
    pub action: Option<String>,
}

impl GeneratedLine {
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

/// A read-only, plugin-generated buffer (Magit-style status, outline,
/// diagnostics). Its text is real [`DocumentText`], so motions, search, yank,
/// and folding work as in any other buffer.
#[derive(Debug, Clone)]
pub struct GeneratedBuffer {
    plugin_id: String,
    title: String,
    text: DocumentText,
    lines: Vec<GeneratedLine>,
    revision: Revision,
}

impl GeneratedBuffer {
    /// Builds the buffer. Line breaks inside a line's text become spaces so
    /// line indices match `lines`.
    #[must_use]
    pub fn new(
        plugin_id: impl Into<String>,
        title: impl Into<String>,
        lines: Vec<GeneratedLine>,
    ) -> Self {
        let mut buf = Self {
            plugin_id: plugin_id.into(),
            title: title.into(),
            text: DocumentText::new(),
            lines: Vec::new(),
            revision: Revision(0),
        };
        buf.set_lines(lines);
        buf
    }

    /// Replaces the content and bumps the revision.
    pub fn set_lines(&mut self, mut lines: Vec<GeneratedLine>) {
        let mut joined = String::new();
        for (i, line) in lines.iter_mut().enumerate() {
            if line.text.contains([
                '\n', '\r', '\u{0B}', '\u{0C}', '\u{85}', '\u{2028}', '\u{2029}',
            ]) {
                line.text = line.text.replace(
                    [
                        '\n', '\r', '\u{0B}', '\u{0C}', '\u{85}', '\u{2028}', '\u{2029}',
                    ],
                    " ",
                );
            }
            if i > 0 {
                joined.push('\n');
            }
            joined.push_str(&line.text);
        }
        self.text = DocumentText::from(joined.as_str());
        self.lines = lines;
        self.revision = self.revision.next();
    }

    #[must_use]
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    #[must_use]
    pub fn text(&self) -> &DocumentText {
        &self.text
    }

    #[must_use]
    pub fn lines(&self) -> &[GeneratedLine] {
        &self.lines
    }

    #[must_use]
    pub fn revision(&self) -> Revision {
        self.revision
    }

    #[must_use]
    pub fn line(&self, line: LineIdx) -> Option<&GeneratedLine> {
        self.lines.get(line.0)
    }

    /// The action of the line containing `offset`.
    #[must_use]
    pub fn action_at(&self, offset: ByteOffset) -> Option<&str> {
        self.line(self.text.byte_to_line(offset))
            .and_then(|l| l.action.as_deref())
    }

    /// The section of the line containing `offset`.
    #[must_use]
    pub fn section_at(&self, offset: ByteOffset) -> Option<&str> {
        self.line(self.text.byte_to_line(offset))
            .map(|l| l.section.as_str())
    }

    /// First and last line (inclusive) of the named section.
    #[must_use]
    pub fn section_range(&self, section: &str) -> Option<(usize, usize)> {
        let first = self.lines.iter().position(|l| l.section == section)?;
        let last = self.lines.iter().rposition(|l| l.section == section)?;
        Some((first, last))
    }

    /// The fold for `line`: the following lines nested deeper than it.
    #[must_use]
    pub fn fold_range_at(&self, line: LineIdx) -> Option<(usize, usize)> {
        let depth = self.lines.get(line.0)?.depth;
        let end = self.lines[line.0 + 1..]
            .iter()
            .take_while(|l| l.depth > depth)
            .count();
        (end > 0).then_some((line.0, line.0 + end))
    }
}

/// A plugin panel rendered by the UI from an opaque serialized view document.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct PanelBuffer {
    pub plugin_id: String,
    pub title: String,
    pub json_view: String,
}

/// The content of a buffer.
#[derive(Debug, Clone)]
pub enum BufferKind {
    Text(TextDocument),
    Generated(GeneratedBuffer),
    Panel(PanelBuffer),
}

impl BufferKind {
    /// The navigable text, for text and generated buffers.
    #[must_use]
    pub fn text(&self) -> Option<&DocumentText> {
        match self {
            Self::Text(d) => Some(d.text()),
            Self::Generated(g) => Some(g.text()),
            Self::Panel(_) => None,
        }
    }

    #[must_use]
    pub fn as_text_document(&self) -> Option<&TextDocument> {
        match self {
            Self::Text(d) => Some(d),
            _ => None,
        }
    }

    pub fn as_text_document_mut(&mut self) -> Option<&mut TextDocument> {
        match self {
            Self::Text(d) => Some(d),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_read_only(&self) -> bool {
        !matches!(self, Self::Text(_))
    }

    #[must_use]
    pub fn revision(&self) -> Revision {
        match self {
            Self::Text(d) => d.revision(),
            Self::Generated(g) => g.revision(),
            Self::Panel(_) => Revision(0),
        }
    }

    /// A display title: the file name, the scratch display name, the plugin
    /// title, or `[scratch]`.
    #[must_use]
    pub fn title(&self) -> String {
        match self {
            Self::Text(d) => d.title(),
            Self::Generated(g) => g.title().to_owned(),
            Self::Panel(p) => p.title.clone(),
        }
    }
}

// ----- panes and layout -------------------------------------------------------

/// How a pane presents its buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ProjectionKind {
    /// Source text with syntax highlighting.
    #[default]
    Code,
    /// Rendered Markdown over the same source bytes.
    MarkdownRich,
    /// Markdown or Org shown as plain source.
    RawSource,
    /// Rendered Org-mode outline over the same source bytes.
    OrgRich,
}

impl ProjectionKind {
    /// The projection a freshly shown buffer of `language` starts in:
    /// rich Markdown for Markdown, rich Org for Org, code otherwise.
    #[must_use]
    pub const fn default_for(language: LanguageId) -> Self {
        match language {
            LanguageId::Markdown => Self::MarkdownRich,
            LanguageId::Org => Self::OrgRich,
            _ => Self::Code,
        }
    }

    /// True for the rendered prose projections.
    #[must_use]
    pub const fn is_rich(self) -> bool {
        matches!(self, Self::MarkdownRich | Self::OrgRich)
    }
}

/// The folds of one pane, captured as byte anchors before an edit.
#[derive(Debug, Clone)]
pub(crate) struct PaneFolds {
    pane: PaneId,
    folds: Vec<FoldAnchor>,
}

/// One fold `(start_line, end_line)` held as byte anchors that survive edits.
#[derive(Debug, Clone)]
struct FoldAnchor {
    /// Start of the heading line (mapped with `After`).
    start: ByteOffset,
    /// Start of the line after the fold, or the text end when the fold runs to
    /// the last line (mapped with `Before`, so text inserted right after the
    /// fold stays visible).
    end: ByteOffset,
    /// True when `end` is the text end rather than the next line's start.
    end_at_eof: bool,
    /// The heading line's text; any change to it drops the fold.
    heading: String,
}

impl FoldAnchor {
    fn capture(text: &DocumentText, start: usize, end: usize) -> Option<Self> {
        if start >= end || end > text.last_line().0 {
            return None;
        }
        let end_at_eof = end == text.last_line().0;
        Some(Self {
            start: text.line_start_byte(LineIdx(start)),
            end: if end_at_eof {
                ByteOffset(text.len_bytes())
            } else {
                text.line_start_byte(LineIdx(end + 1))
            },
            end_at_eof,
            heading: text.line_text_without_newline(LineIdx(start)).into_owned(),
        })
    }

    fn remap(self, text: &DocumentText, changes: &[ChangeSet]) -> Option<(usize, usize)> {
        let (mut start, mut end) = (self.start, self.end);
        for c in changes {
            start = c.map_offset(start, Affinity::After);
            end = c.map_offset(end, Affinity::Before);
        }
        let line = text.byte_to_line(start);
        // An edit that reached into the heading leaves the anchor mid-line or
        // changes the heading's text: the fold no longer names its heading.
        if text.line_start_byte(line) != start
            || text.line_text_without_newline(line) != self.heading
        {
            return None;
        }
        let end_line = if self.end_at_eof {
            text.byte_to_line(end).0
        } else {
            text.byte_to_line(end).0.checked_sub(1)?
        };
        let end_line = end_line.min(text.last_line().0);
        (line.0 < end_line).then_some((line.0, end_line))
    }
}

/// One view onto a buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct Pane {
    pub id: PaneId,
    pub buffer_id: BufferId,
    pub projection: ProjectionKind,
    pub selections: SelectionSet,
    pub scroll_top_line: usize,
    pub scroll_offset_px: f32,
    /// Grapheme column kept across vertical moves.
    pub preferred_col: Option<usize>,
    /// Folded line ranges (inclusive).
    pub folds: Vec<(usize, usize)>,
    /// The caret's position when this view came back (see [`Workspace::show_buffer`]). While
    /// the caret is still there, nothing scrolls to it, even if it was left out of sight.
    pub came_back_at: Option<ByteOffset>,
}

impl Pane {
    /// True until the caret of a view that came back moves.
    #[must_use]
    pub fn is_as_left(&self) -> bool {
        self.came_back_at == Some(self.selections.primary().head)
    }

    /// The id of a view no pane shows (see [`Workspace::show_buffer`]). Real ids start at 1.
    const LEFT: PaneId = PaneId(0);

    #[must_use]
    pub fn new(id: PaneId, buffer_id: BufferId, projection: ProjectionKind) -> Self {
        Self {
            id,
            buffer_id,
            projection,
            selections: SelectionSet::single(ByteOffset(0)),
            scroll_top_line: 0,
            scroll_offset_px: 0.0,
            preferred_col: None,
            folds: Vec::new(),
            came_back_at: None,
        }
    }
}

/// How a split divides its area. `Horizontal` stacks children top and bottom
/// (Helix `hsplit`); `Vertical` places them side by side (Helix `vsplit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

/// A focus direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// A rectangle in layout space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    /// The unit square.
    pub const UNIT: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };
}

/// A node of the split tree.
#[derive(Debug, Clone, PartialEq)]
pub enum SplitNode {
    Leaf(PaneId),
    Split {
        axis: SplitAxis,
        /// Share of the area given to `first`, in
        /// [`SPLIT_RATIO_MIN`]`..=`[`SPLIT_RATIO_MAX`].
        ratio: f32,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

/// Binary tree of pane splits.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitTree {
    root: SplitNode,
}

/// The smallest share a resized split gives either side.
pub const SPLIT_RATIO_MIN: f32 = 0.15;
/// The largest share a resized split gives either side.
pub const SPLIT_RATIO_MAX: f32 = 0.85;
/// The share a new split gives each side.
pub const SPLIT_RATIO_DEFAULT: f32 = 0.5;
/// How much [`CommandId::GrowSplit`](crate::CommandId::GrowSplit) and
/// [`CommandId::ShrinkSplit`](crate::CommandId::ShrinkSplit) move a split.
pub const SPLIT_RESIZE_STEP: f32 = 0.05;
const MIN_RATIO: f32 = SPLIT_RATIO_MIN;
const MAX_RATIO: f32 = SPLIT_RATIO_MAX;
const EPS: f32 = 1e-4;

impl SplitTree {
    #[must_use]
    pub fn new(root: PaneId) -> Self {
        Self {
            root: SplitNode::Leaf(root),
        }
    }

    #[must_use]
    pub fn root(&self) -> &SplitNode {
        &self.root
    }

    /// Panes in layout order (top-left to bottom-right).
    #[must_use]
    pub fn panes(&self) -> Vec<PaneId> {
        fn walk(n: &SplitNode, out: &mut Vec<PaneId>) {
            match n {
                SplitNode::Leaf(p) => out.push(*p),
                SplitNode::Split { first, second, .. } => {
                    walk(first, out);
                    walk(second, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out
    }

    #[must_use]
    pub fn contains(&self, pane: PaneId) -> bool {
        self.panes().contains(&pane)
    }

    /// Splits `target`, placing `new_pane` below (`Horizontal`) or to the
    /// right (`Vertical`). Returns false when `target` is not in the tree.
    pub fn split(&mut self, target: PaneId, new_pane: PaneId, axis: SplitAxis) -> bool {
        self.split_with_ratio(target, new_pane, axis, SPLIT_RATIO_DEFAULT)
    }

    /// Splits `target` like [`SplitTree::split`], giving `target` a `ratio`
    /// share of the area. The ratio is clamped to
    /// [`SPLIT_RATIO_MIN`]`..=`[`SPLIT_RATIO_MAX`]; a non-finite one falls
    /// back to [`SPLIT_RATIO_DEFAULT`].
    pub fn split_with_ratio(
        &mut self,
        target: PaneId,
        new_pane: PaneId,
        axis: SplitAxis,
        ratio: f32,
    ) -> bool {
        fn go(
            n: &mut SplitNode,
            target: PaneId,
            new_pane: PaneId,
            axis: SplitAxis,
            r: f32,
        ) -> bool {
            match n {
                SplitNode::Leaf(p) if *p == target => {
                    *n = SplitNode::Split {
                        axis,
                        ratio: r,
                        first: Box::new(SplitNode::Leaf(target)),
                        second: Box::new(SplitNode::Leaf(new_pane)),
                    };
                    true
                }
                SplitNode::Leaf(_) => false,
                SplitNode::Split { first, second, .. } => {
                    go(first, target, new_pane, axis, r) || go(second, target, new_pane, axis, r)
                }
            }
        }
        if target == new_pane || self.contains(new_pane) {
            return false;
        }
        let ratio = if ratio.is_finite() {
            ratio.clamp(MIN_RATIO, MAX_RATIO)
        } else {
            SPLIT_RATIO_DEFAULT
        };
        go(&mut self.root, target, new_pane, axis, ratio)
    }

    /// Splits `target` top/bottom.
    pub fn split_h(&mut self, target: PaneId, new_pane: PaneId) -> bool {
        self.split(target, new_pane, SplitAxis::Horizontal)
    }

    /// Splits `target` left/right.
    pub fn split_v(&mut self, target: PaneId, new_pane: PaneId) -> bool {
        self.split(target, new_pane, SplitAxis::Vertical)
    }

    /// Removes `pane` and returns the pane that should take focus. Returns
    /// `None` when `pane` is missing or is the last pane.
    pub fn close_pane(&mut self, pane: PaneId) -> Option<PaneId> {
        fn first_leaf(n: &SplitNode) -> PaneId {
            match n {
                SplitNode::Leaf(p) => *p,
                SplitNode::Split { first, .. } => first_leaf(first),
            }
        }
        fn go(n: &mut SplitNode, pane: PaneId) -> Option<PaneId> {
            let SplitNode::Split { first, second, .. } = n else {
                return None;
            };
            let sibling = if matches!(**first, SplitNode::Leaf(p) if p == pane) {
                Some(std::mem::replace(&mut **second, SplitNode::Leaf(pane)))
            } else if matches!(**second, SplitNode::Leaf(p) if p == pane) {
                Some(std::mem::replace(&mut **first, SplitNode::Leaf(pane)))
            } else {
                None
            };
            if let Some(s) = sibling {
                let focus = first_leaf(&s);
                *n = s;
                return Some(focus);
            }
            go(first, pane).or_else(|| go(second, pane))
        }
        go(&mut self.root, pane)
    }

    /// The pane after `current` in layout order, wrapping around.
    #[must_use]
    pub fn focus_next(&self, current: PaneId) -> PaneId {
        let panes = self.panes();
        let i = panes.iter().position(|p| *p == current).unwrap_or(0);
        panes[(i + 1) % panes.len()]
    }

    /// The pane before `current` in layout order, wrapping around.
    #[must_use]
    pub fn focus_prev(&self, current: PaneId) -> PaneId {
        let panes = self.panes();
        let i = panes.iter().position(|p| *p == current).unwrap_or(0);
        panes[(i + panes.len() - 1) % panes.len()]
    }

    /// Lays the tree out in `area`.
    #[must_use]
    pub fn layout(&self, area: Rect) -> Vec<(PaneId, Rect)> {
        fn go(n: &SplitNode, r: Rect, out: &mut Vec<(PaneId, Rect)>) {
            match n {
                SplitNode::Leaf(p) => out.push((*p, r)),
                SplitNode::Split {
                    axis,
                    ratio,
                    first,
                    second,
                } => {
                    let (a, b) = match axis {
                        SplitAxis::Horizontal => {
                            let h = r.height * ratio;
                            (
                                Rect { height: h, ..r },
                                Rect {
                                    y: r.y + h,
                                    height: r.height - h,
                                    ..r
                                },
                            )
                        }
                        SplitAxis::Vertical => {
                            let w = r.width * ratio;
                            (
                                Rect { width: w, ..r },
                                Rect {
                                    x: r.x + w,
                                    width: r.width - w,
                                    ..r
                                },
                            )
                        }
                    };
                    go(first, a, out);
                    go(second, b, out);
                }
            }
        }
        let mut out = Vec::new();
        go(&self.root, area, &mut out);
        out
    }

    /// The nearest pane in `dir` from `current` that shares an edge span.
    #[must_use]
    pub fn focus_dir(&self, current: PaneId, dir: Direction) -> Option<PaneId> {
        let rects = self.layout(Rect::UNIT);
        let c = rects.iter().find(|(p, _)| *p == current)?.1;
        let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| a1.min(b1) - a0.max(b0);
        rects
            .iter()
            .filter(|(p, _)| *p != current)
            .filter_map(|(p, r)| {
                let (dist, ov) = match dir {
                    Direction::Right => (
                        r.x - (c.x + c.width),
                        overlap(c.y, c.y + c.height, r.y, r.y + r.height),
                    ),
                    Direction::Left => (
                        c.x - (r.x + r.width),
                        overlap(c.y, c.y + c.height, r.y, r.y + r.height),
                    ),
                    Direction::Down => (
                        r.y - (c.y + c.height),
                        overlap(c.x, c.x + c.width, r.x, r.x + r.width),
                    ),
                    Direction::Up => (
                        c.y - (r.y + r.height),
                        overlap(c.x, c.x + c.width, r.x, r.x + r.width),
                    ),
                };
                (dist > -EPS && ov > EPS).then_some((*p, dist, ov))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.2.total_cmp(&a.2)))
            .map(|(p, _, _)| p)
    }

    /// Grows `pane` by `delta` (a share of its parent split) along `axis` by
    /// adjusting the nearest enclosing split on that axis. Returns false when
    /// there is no such split.
    pub fn resize(&mut self, pane: PaneId, axis: SplitAxis, delta: f32) -> bool {
        fn contains(n: &SplitNode, pane: PaneId) -> bool {
            match n {
                SplitNode::Leaf(p) => *p == pane,
                SplitNode::Split { first, second, .. } => {
                    contains(first, pane) || contains(second, pane)
                }
            }
        }
        // Returns Some(adjusted) once a deeper split took the change.
        fn go(n: &mut SplitNode, pane: PaneId, axis: SplitAxis, delta: f32) -> bool {
            let SplitNode::Split {
                axis: a,
                ratio,
                first,
                second,
            } = n
            else {
                return false;
            };
            let in_first = contains(first, pane);
            if !in_first && !contains(second, pane) {
                return false;
            }
            let deeper = if in_first {
                go(first, pane, axis, delta)
            } else {
                go(second, pane, axis, delta)
            };
            if deeper {
                return true;
            }
            if *a != axis {
                return false;
            }
            let signed = if in_first { delta } else { -delta };
            *ratio = (*ratio + signed).clamp(MIN_RATIO, MAX_RATIO);
            true
        }
        go(&mut self.root, pane, axis, delta)
    }

    /// Grows `pane` by `delta` (a share of its parent split) by adjusting the
    /// innermost split that contains it, whatever its axis. The ratio stays
    /// in [`SPLIT_RATIO_MIN`]`..=`[`SPLIT_RATIO_MAX`]. Returns false when
    /// `pane` is the only pane or is missing.
    pub fn resize_nearest(&mut self, pane: PaneId, delta: f32) -> bool {
        fn go(n: &mut SplitNode, pane: PaneId, delta: f32) -> bool {
            let SplitNode::Split {
                ratio,
                first,
                second,
                ..
            } = n
            else {
                return false;
            };
            let first_leaf = matches!(**first, SplitNode::Leaf(p) if p == pane);
            let second_leaf = matches!(**second, SplitNode::Leaf(p) if p == pane);
            if first_leaf || second_leaf {
                let signed = if first_leaf { delta } else { -delta };
                *ratio = (*ratio + signed).clamp(MIN_RATIO, MAX_RATIO);
                return true;
            }
            go(first, pane, delta) || go(second, pane, delta)
        }
        go(&mut self.root, pane, delta)
    }

    /// The ratio of the innermost split that contains `pane`, from `pane`'s
    /// side: the share of that split's area `pane`'s side receives.
    #[must_use]
    pub fn ratio_for(&self, pane: PaneId) -> Option<f32> {
        fn go(n: &SplitNode, pane: PaneId) -> Option<f32> {
            let SplitNode::Split {
                ratio,
                first,
                second,
                ..
            } = n
            else {
                return None;
            };
            if matches!(**first, SplitNode::Leaf(p) if p == pane) {
                return Some(*ratio);
            }
            if matches!(**second, SplitNode::Leaf(p) if p == pane) {
                return Some(1.0 - *ratio);
            }
            go(first, pane).or_else(|| go(second, pane))
        }
        go(&self.root, pane)
    }

    /// Gives every pane in a run of same-axis splits an equal share, so
    /// three side-by-side panes each get a third. Ratios stay in
    /// [`SPLIT_RATIO_MIN`]`..=`[`SPLIT_RATIO_MAX`].
    pub fn equalize(&mut self) {
        /// Panes side by side along `axis` (nested splits on another axis
        /// count as one slot).
        fn slots(n: &SplitNode, axis: SplitAxis) -> usize {
            match n {
                SplitNode::Split {
                    axis: a,
                    first,
                    second,
                    ..
                } if *a == axis => slots(first, axis) + slots(second, axis),
                _ => 1,
            }
        }
        fn go(n: &mut SplitNode) {
            if let SplitNode::Split {
                axis,
                ratio,
                first,
                second,
            } = n
            {
                let a = slots(first, *axis) as f32;
                let b = slots(second, *axis) as f32;
                *ratio = (a / (a + b)).clamp(MIN_RATIO, MAX_RATIO);
                go(first);
                go(second);
            }
        }
        go(&mut self.root);
    }
}

// ----- workspace ----------------------------------------------------------------

/// In-progress IME composition text for the active pane.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImePreedit {
    pub text: String,
    /// Selected byte range within `text`, if the IME reports one.
    pub cursor: Option<(usize, usize)>,
}

/// Status message severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// A message for the status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusMessage {
    pub severity: Severity,
    pub text: String,
}

/// What the command-line prompt is collecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptKind {
    /// A `:` command.
    Command,
    /// A `/` search query.
    Search,
}

/// The active command-line prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandLineState {
    pub kind: PromptKind,
    pub input: String,
    pub(crate) return_mode: Mode,
}

/// Buffers, panes, layout, modal state, and registers.
#[derive(Debug, Clone)]
pub struct Workspace {
    pub(crate) buffers: BTreeMap<BufferId, BufferKind>,
    pub(crate) panes: BTreeMap<PaneId, Pane>,
    /// How each text buffer looked when a pane last left it. Edits move these views along
    /// with the ones on screen.
    left: BTreeMap<BufferId, Pane>,
    pub(crate) layout: SplitTree,
    pub(crate) active_pane: PaneId,
    pub(crate) mode: Mode,
    pub(crate) keymap: Keymap,
    pub(crate) key_trace: KeyTrace,
    pub(crate) command_line: Option<CommandLineState>,
    pub(crate) yank_register: Vec<String>,
    pub(crate) yank_kind: RegisterKind,
    /// The host owns a system clipboard: paste commands go through it.
    pub(crate) system_clipboard: bool,
    /// The register changed since the host last copied it out.
    pub(crate) register_changed: bool,
    /// True when the last command was a kill (`C-k`), so the next kill in
    /// the Emacs home appends to the register instead of replacing it.
    pub(crate) last_was_kill: bool,
    pub(crate) last_search: Option<String>,
    pub(crate) ime_preedit: Option<ImePreedit>,
    pub(crate) status: Option<StatusMessage>,
    pub(crate) viewport_lines: usize,
    pub(crate) indent_unit: String,
    /// The project's folder and the person's home folder, left out of paths in messages.
    folders: (Option<PathBuf>, Option<PathBuf>),
    pub(crate) quit_requested: bool,
    /// The person said to quit whatever is lost.
    pub(crate) quit_forced: bool,
    /// Buffers from most to least recently shown in the active pane.
    pub(crate) mru: Vec<BufferId>,
    /// The pane shown alone while the others are hidden, if any.
    pub(crate) maximized_pane: Option<PaneId>,
    next_buffer_id: u64,
    next_pane_id: u64,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    /// A workspace with one empty scratch buffer in one pane.
    #[must_use]
    pub fn new() -> Self {
        let buffer_id = BufferId(1);
        let pane_id = PaneId(1);
        let mut buffers = BTreeMap::new();
        buffers.insert(buffer_id, BufferKind::Text(TextDocument::default()));
        let mut panes = BTreeMap::new();
        panes.insert(pane_id, Pane::new(pane_id, buffer_id, ProjectionKind::Code));
        Self {
            buffers,
            panes,
            left: BTreeMap::new(),
            layout: SplitTree::new(pane_id),
            active_pane: pane_id,
            mode: Mode::Normal,
            keymap: Keymap::default(),
            key_trace: KeyTrace::default(),
            command_line: None,
            yank_register: Vec::new(),
            yank_kind: RegisterKind::Charwise,
            system_clipboard: false,
            register_changed: false,
            last_was_kill: false,
            last_search: None,
            ime_preedit: None,
            status: None,
            viewport_lines: 40,
            indent_unit: "    ".to_owned(),
            folders: (None, None),
            quit_requested: false,
            quit_forced: false,
            mru: vec![buffer_id],
            maximized_pane: None,
            next_buffer_id: 2,
            next_pane_id: 2,
        }
    }

    /// A workspace showing `text` as a scratch buffer.
    #[must_use]
    pub fn with_text(text: &str) -> Self {
        let mut ws = Self::new();
        let id = ws.add_buffer(BufferKind::Text(TextDocument::new(DocumentText::from(
            text,
        ))));
        ws.show_buffer(id);
        ws
    }

    // ----- buffers -----

    /// Adds a buffer without showing it.
    pub fn add_buffer(&mut self, kind: BufferKind) -> BufferId {
        let id = BufferId(self.next_buffer_id);
        self.next_buffer_id += 1;
        self.buffers.insert(id, kind);
        id
    }

    /// Adds a text document and shows it in the active pane.
    pub fn open_document(&mut self, doc: TextDocument) -> BufferId {
        let id = self.add_buffer(BufferKind::Text(doc));
        self.show_buffer(id);
        id
    }

    /// Adds a named, pathless scratch buffer (see [`TextDocument::scratch`])
    /// and shows it in the active pane.
    pub fn open_scratch(
        &mut self,
        name: impl Into<String>,
        text: impl Into<String>,
        language: LanguageId,
    ) -> BufferId {
        self.open_document(TextDocument::scratch(name, text, language))
    }

    /// Opens a file in the active pane, reusing an existing buffer for it.
    /// Relative paths resolve against the current directory; the buffer
    /// stores an absolute path.
    pub fn open_file(&mut self, path: impl AsRef<Path>) -> Result<BufferId, LoadError> {
        let path = &normalize_path(path.as_ref());
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        let existing = self.buffers.iter().find_map(|(id, b)| {
            let p = b.as_text_document()?.path()?;
            let pc = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            (pc == canonical).then_some(*id)
        });
        let id = match existing {
            Some(id) => id,
            None => {
                let doc = match TextDocument::open(path) {
                    Ok(d) => d,
                    Err(LoadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                        let mut text = DocumentText::new();
                        text.set_path(Some(path.clone()));
                        TextDocument::new(text)
                    }
                    Err(e) => return Err(e),
                };
                self.add_buffer(BufferKind::Text(doc))
            }
        };
        self.show_buffer(id);
        Ok(id)
    }

    /// Adds a generated buffer and shows it in the active pane.
    pub fn open_generated(&mut self, buffer: GeneratedBuffer) -> BufferId {
        let id = self.add_buffer(BufferKind::Generated(buffer));
        self.show_buffer(id);
        id
    }

    /// Adds a panel buffer and shows it in the active pane.
    pub fn open_panel(&mut self, panel: PanelBuffer) -> BufferId {
        let id = self.add_buffer(BufferKind::Panel(panel));
        self.show_buffer(id);
        id
    }

    /// Replaces a generated buffer's lines, keeping panes' selections in
    /// bounds. Returns false when `id` is not a generated buffer.
    pub fn update_generated(&mut self, id: BufferId, lines: Vec<GeneratedLine>) -> bool {
        let Some(BufferKind::Generated(g)) = self.buffers.get_mut(&id) else {
            return false;
        };
        g.set_lines(lines);
        let len = g.text().len_bytes();
        for pane in self.panes.values_mut().filter(|p| p.buffer_id == id) {
            pane.selections.clamp(len);
        }
        true
    }

    /// Remembers the view of `pane` before it closes or shows something else.
    pub(crate) fn leave(&mut self, pane: PaneId) {
        let Some(pane) = self.panes.get(&pane) else {
            return;
        };
        if let Some(BufferKind::Text(_)) = self.buffers.get(&pane.buffer_id) {
            let view = Pane {
                id: Pane::LEFT,
                ..pane.clone()
            };
            self.left.insert(view.buffer_id, view);
        }
    }

    /// The view `id` had when a pane last left it, with cursors for the current mode.
    fn left_view(&self, id: BufferId) -> Option<Pane> {
        let mut view = self.left.get(&id)?.clone();
        let text = self.buffers.get(&id)?.text()?;
        let caret = self.mode == Mode::Insert;
        view.selections.transform(|r| {
            let r = SelectionRange::new(text.snap(r.anchor), text.snap(r.head));
            if caret {
                SelectionRange::point(r.cursor(text))
            } else {
                r.min_width_1(text)
            }
        });
        Some(view)
    }

    /// Shows `id` in the active pane, which ends Select mode. A text buffer comes back the
    /// way it was left. Otherwise the cursor is at the start, and Markdown and Org open in
    /// their rich projections.
    pub fn show_buffer(&mut self, id: BufferId) -> bool {
        if self.buffers.contains_key(&id) {
            self.end_select();
            self.leave(self.active_pane);
        }
        let left = self.left_view(id);
        let Some(buffer) = self.buffers.get(&id) else {
            return false;
        };
        let projection = match buffer {
            BufferKind::Text(d) => ProjectionKind::default_for(d.language()),
            _ => ProjectionKind::Code,
        };
        // Insert mode (the Emacs home's resting mode) uses a caret, not a block.
        let selection = match buffer.text() {
            Some(t) if self.mode != Mode::Insert => {
                SelectionSet::from_range(SelectionRange::point(ByteOffset(0)).min_width_1(t))
            }
            _ => SelectionSet::single(ByteOffset(0)),
        };
        if let Some(pane) = self.panes.get_mut(&self.active_pane) {
            *pane = match left {
                Some(view) => Pane {
                    id: pane.id,
                    came_back_at: Some(view.selections.primary().head),
                    ..view
                },
                None => Pane {
                    selections: selection,
                    ..Pane::new(pane.id, id, projection)
                },
            };
        }
        self.touch_mru(id);
        true
    }

    /// True when `id` is a text buffer with unsaved changes.
    #[must_use]
    pub fn is_buffer_modified(&self, id: BufferId) -> bool {
        self.buffers
            .get(&id)
            .and_then(BufferKind::as_text_document)
            .is_some_and(TextDocument::is_modified)
    }

    /// Removes a buffer unconditionally, discarding unsaved changes. Panes
    /// showing it switch to another buffer (or a new scratch buffer). The
    /// `:bc` command checks [`Workspace::is_buffer_modified`] first.
    /// Panes fall back to the most recently used remaining buffer.
    pub fn close_buffer(&mut self, id: BufferId) -> bool {
        if self.buffers.remove(&id).is_none() {
            return false;
        }
        self.left.remove(&id);
        self.mru.retain(|b| *b != id);
        let fallback = match self
            .mru
            .iter()
            .copied()
            .find(|b| self.buffers.contains_key(b))
            .or_else(|| self.buffers.keys().next().copied())
        {
            Some(b) => b,
            None => self.add_buffer(BufferKind::Text(TextDocument::default())),
        };
        let active = self.active_pane;
        let affected: Vec<PaneId> = self
            .panes
            .values()
            .filter(|p| p.buffer_id == id)
            .map(|p| p.id)
            .collect();
        // Showing the fallback in a background pane must not reorder history.
        let history = self.mru.clone();
        let active_affected = affected.contains(&active);
        for p in affected {
            self.active_pane = p;
            self.show_buffer(fallback);
        }
        self.active_pane = active;
        self.mru = history;
        if active_affected {
            self.touch_mru(fallback);
        }
        true
    }

    // ----- buffer history -----

    /// Moves `id` to the front of the most-recently-used history.
    pub(crate) fn touch_mru(&mut self, id: BufferId) {
        if !self.buffers.contains_key(&id) {
            return;
        }
        if self.mru.first() == Some(&id) {
            return;
        }
        self.mru.retain(|b| *b != id);
        self.mru.insert(0, id);
    }

    /// Buffers from most to least recently shown in the active pane. The
    /// buffer the active pane shows is first once it has been shown; buffers
    /// that were added but never shown are absent.
    #[must_use]
    pub fn mru_buffers(&self) -> &[BufferId] {
        &self.mru
    }

    /// Every buffer in switcher order: the previously used buffer first,
    /// then older history, then never-shown buffers in id order, and the
    /// active buffer last. Choosing the first entry toggles between the two
    /// most recent buffers.
    #[must_use]
    pub fn recent_buffers(&self) -> Vec<BufferId> {
        let active = self.active_buffer_id();
        let mut out: Vec<BufferId> = self
            .mru
            .iter()
            .copied()
            .filter(|b| *b != active && self.buffers.contains_key(b))
            .collect();
        out.extend(
            self.buffers
                .keys()
                .copied()
                .filter(|b| *b != active && !self.mru.contains(b)),
        );
        if self.buffers.contains_key(&active) {
            out.push(active);
        }
        out
    }

    /// The buffer shown before the active one, if any.
    #[must_use]
    pub fn previous_buffer(&self) -> Option<BufferId> {
        let active = self.active_buffer_id();
        self.mru
            .iter()
            .copied()
            .find(|b| *b != active && self.buffers.contains_key(b))
    }

    #[must_use]
    pub fn buffer(&self, id: BufferId) -> Option<&BufferKind> {
        self.buffers.get(&id)
    }

    pub fn buffer_mut(&mut self, id: BufferId) -> Option<&mut BufferKind> {
        self.buffers.get_mut(&id)
    }

    pub fn buffers(&self) -> impl Iterator<Item = (BufferId, &BufferKind)> {
        self.buffers.iter().map(|(id, b)| (*id, b))
    }

    // ----- panes -----

    #[must_use]
    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes.get(&id)
    }

    pub fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.panes.get_mut(&id)
    }

    pub fn panes(&self) -> impl Iterator<Item = &Pane> {
        self.panes.values()
    }

    #[must_use]
    pub fn active_pane_id(&self) -> PaneId {
        self.active_pane
    }

    /// Focuses `id`. Returns false when it does not exist.
    pub fn focus_pane(&mut self, id: PaneId) -> bool {
        let Some(buffer) = self.panes.get(&id).map(|p| p.buffer_id) else {
            return false;
        };
        self.active_pane = id;
        if self.maximized_pane.is_some_and(|m| m != id) {
            self.maximized_pane = None;
        }
        self.touch_mru(buffer);
        true
    }

    /// The focused pane.
    ///
    /// # Panics
    ///
    /// Never in practice: the workspace always keeps its active pane.
    #[must_use]
    pub fn active_pane(&self) -> &Pane {
        &self.panes[&self.active_pane]
    }

    pub fn active_pane_mut(&mut self) -> &mut Pane {
        self.panes
            .get_mut(&self.active_pane)
            .expect("workspace always keeps its active pane")
    }

    #[must_use]
    pub fn active_buffer_id(&self) -> BufferId {
        self.active_pane().buffer_id
    }

    #[must_use]
    pub fn active_buffer(&self) -> Option<&BufferKind> {
        self.buffers.get(&self.active_buffer_id())
    }

    /// The navigable text of the active buffer.
    #[must_use]
    pub fn active_text(&self) -> Option<&DocumentText> {
        self.active_buffer().and_then(BufferKind::text)
    }

    #[must_use]
    pub fn active_document(&self) -> Option<&TextDocument> {
        self.active_buffer().and_then(BufferKind::as_text_document)
    }

    pub fn active_document_mut(&mut self) -> Option<&mut TextDocument> {
        let id = self.active_buffer_id();
        self.buffers
            .get_mut(&id)
            .and_then(BufferKind::as_text_document_mut)
    }

    /// The active pane's selections.
    #[must_use]
    pub fn selections(&self) -> &SelectionSet {
        &self.active_pane().selections
    }

    /// Replaces the active pane's selections (clamped to the text) and opens
    /// any fold that would hide one of them.
    pub fn set_selections(&mut self, mut selections: SelectionSet) {
        if let Some(t) = self.active_text() {
            selections.clamp(t.len_bytes());
        }
        self.active_pane_mut().selections = selections;
        self.reveal_folds_for_selections();
    }

    #[must_use]
    pub fn layout(&self) -> &SplitTree {
        &self.layout
    }

    pub fn layout_mut(&mut self) -> &mut SplitTree {
        &mut self.layout
    }

    // ----- split ergonomics -----

    /// Grows the active pane by `delta` (negative shrinks) within its
    /// innermost split. Ratios stay in
    /// [`SPLIT_RATIO_MIN`]`..=`[`SPLIT_RATIO_MAX`]. Returns false when the
    /// active pane is not split.
    pub fn resize_split(&mut self, delta: f32) -> bool {
        if !delta.is_finite() {
            return false;
        }
        self.layout.resize_nearest(self.active_pane, delta)
    }

    /// Gives every pane in each run of same-axis splits an equal share.
    pub fn equalize_splits(&mut self) {
        self.layout.equalize();
    }

    /// The share of its innermost split the active pane receives, or `None`
    /// when it is the only pane.
    #[must_use]
    pub fn active_split_ratio(&self) -> Option<f32> {
        self.layout.ratio_for(self.active_pane)
    }

    /// Shows the active pane alone, or restores the split layout when it is
    /// already maximized. Returns the new maximized state. A single pane
    /// cannot be maximized.
    pub fn toggle_maximize_pane(&mut self) -> bool {
        if self.maximized_pane.is_some() {
            self.maximized_pane = None;
        } else if self.layout.panes().len() > 1 {
            self.maximized_pane = Some(self.active_pane);
        }
        self.maximized_pane.is_some()
    }

    /// The pane shown alone, if one is maximized.
    #[must_use]
    pub fn maximized_pane(&self) -> Option<PaneId> {
        self.maximized_pane
    }

    /// The panes to draw in `area`: the split layout, or only the maximized
    /// pane filling `area`.
    #[must_use]
    pub fn visible_layout(&self, area: Rect) -> Vec<(PaneId, Rect)> {
        match self.maximized_pane {
            Some(p) if self.layout.contains(p) => vec![(p, area)],
            _ => self.layout.layout(area),
        }
    }

    // ----- modal state & registers -----

    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    #[must_use]
    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub fn keymap_mut(&mut self) -> &mut Keymap {
        &mut self.keymap
    }

    /// The Helix pending-key infobox entries.
    #[must_use]
    pub fn pending_hints(&self) -> Vec<(String, String)> {
        self.keymap.pending_hints()
    }

    #[must_use]
    pub fn command_line(&self) -> Option<&CommandLineState> {
        self.command_line.as_ref()
    }

    #[must_use]
    pub fn yank_register(&self) -> &[String] {
        &self.yank_register
    }

    /// Whether the yank register pastes charwise or linewise.
    #[must_use]
    pub fn yank_register_kind(&self) -> RegisterKind {
        self.yank_kind
    }

    /// Replaces the yank register. The shape is inferred: linewise when
    /// every value ends with a line break, otherwise charwise. Use
    /// [`Workspace::set_yank_register_with_kind`] to set it explicitly.
    pub fn set_yank_register(&mut self, values: Vec<String>) {
        let kind = RegisterKind::infer(&values);
        self.set_yank_register_with_kind(values, kind);
    }

    /// Replaces the yank register with an explicit paste shape.
    pub fn set_yank_register_with_kind(&mut self, values: Vec<String>, kind: RegisterKind) {
        self.write_register(values, kind);
        self.last_was_kill = false;
    }

    /// Stores yanked or deleted text for the next paste, here and in the system clipboard.
    pub(crate) fn write_register(&mut self, values: Vec<String>, kind: RegisterKind) {
        self.yank_register = values;
        self.yank_kind = kind;
        self.register_changed = true;
    }

    /// Ties the yank register to a system clipboard the host owns. Paste commands then come
    /// back as a [`HostRequest`], so the host can read the clipboard first and call
    /// [`Workspace::paste_clipboard`]; [`Workspace::take_clipboard_copy`] says what to copy.
    pub fn use_system_clipboard(&mut self) {
        self.system_clipboard = true;
        self.register_changed = false;
    }

    #[must_use]
    pub fn has_system_clipboard(&self) -> bool {
        self.system_clipboard
    }

    /// The register as clipboard text, once for each time a command wrote it.
    pub fn take_clipboard_copy(&mut self) -> Option<String> {
        (self.system_clipboard && std::mem::take(&mut self.register_changed))
            .then(|| self.register_text())
            .filter(|text| !text.is_empty())
    }

    /// The register as one text with `\n` line breaks; several selections go on lines of
    /// their own.
    fn register_text(&self) -> String {
        let text = if self.yank_kind == RegisterKind::Linewise {
            self.yank_register.concat()
        } else {
            self.yank_register.join("\n")
        };
        unix_breaks(&text)
    }

    /// Takes clipboard text into the register. Text that Zeile copied itself leaves the
    /// register alone, so whole lines and several selections paste as they were yanked.
    pub(crate) fn load_clipboard(&mut self, text: &str) {
        let text = unix_breaks(text);
        if text.is_empty() || text == self.register_text() {
            return;
        }
        let text = match self.active_text().map(|t| t.line_ending().as_str()) {
            Some(le) if le != "\n" => text.replace('\n', le),
            _ => text,
        };
        let values = vec![text];
        self.yank_kind = if self.resting_mode() == Mode::Insert {
            RegisterKind::Charwise
        } else {
            RegisterKind::infer(&values)
        };
        self.yank_register = values;
        self.register_changed = false;
    }

    #[must_use]
    pub fn last_search(&self) -> Option<&str> {
        self.last_search.as_deref()
    }

    pub fn set_last_search(&mut self, query: Option<String>) {
        self.last_search = query;
    }

    #[must_use]
    pub fn ime_preedit(&self) -> Option<&ImePreedit> {
        self.ime_preedit.as_ref()
    }

    pub fn set_ime_preedit(&mut self, preedit: Option<ImePreedit>) {
        self.ime_preedit = preedit;
    }

    #[must_use]
    pub fn status(&self) -> Option<&StatusMessage> {
        self.status.as_ref()
    }

    pub fn set_status(&mut self, severity: Severity, text: impl Into<String>) {
        self.status = Some(StatusMessage {
            severity,
            text: text.into(),
        });
    }

    pub fn clear_status(&mut self) {
        self.status = None;
    }

    /// Lines per page, used for paging and scrolling.
    #[must_use]
    pub fn viewport_lines(&self) -> usize {
        self.viewport_lines
    }

    pub fn set_viewport_lines(&mut self, lines: usize) {
        self.viewport_lines = lines.max(1);
    }

    #[must_use]
    pub fn indent_unit(&self) -> &str {
        &self.indent_unit
    }

    pub fn set_indent_unit(&mut self, unit: impl Into<String>) {
        self.indent_unit = unit.into();
    }

    /// Tells messages how to shorten paths: relative to `project`, or from `~` in `home`.
    /// Paths someone types start from the same folders.
    pub fn set_folders(&mut self, project: Option<PathBuf>, home: Option<PathBuf>) {
        self.folders = (project, home);
    }

    /// The file that `path`, typed after `:open` or `:w`, stands for. Without a project it
    /// starts from the current directory.
    pub(crate) fn typed_path(&self, path: &str) -> PathBuf {
        let (project, home) = &self.folders;
        let path = match (path.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(path),
        };
        // An absolute path replaces the folder.
        normalize_path(&project.as_ref().map_or(path.clone(), |p| p.join(path)))
    }

    /// `path` as a message shows it.
    pub(crate) fn short_path(&self, path: &Path) -> String {
        let inside = |folder: &Option<PathBuf>| {
            let folder = folder.as_deref()?;
            let rest = path.strip_prefix(folder).map(Path::to_path_buf);
            // A link on the way, such as `/tmp` on a Mac, spells the same folder differently.
            let rest = rest.or_else(|_| {
                let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
                let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.into());
                real.strip_prefix(folder).map(Path::to_path_buf)
            });
            rest.ok().filter(|rest| !rest.as_os_str().is_empty())
        };
        let (project, home) = &self.folders;
        if let Some(rest) = inside(project) {
            rest.display().to_string()
        } else if let Some(rest) = inside(home) {
            Path::new("~").join(rest).display().to_string()
        } else {
            path.display().to_string()
        }
    }

    /// True once a quit command succeeded.
    #[must_use]
    pub fn quit_requested(&self) -> bool {
        self.quit_requested
    }

    /// Takes a quit back, because the host has something to ask first. One that was forced
    /// stands. Returns whether it was taken back.
    pub fn take_back_quit(&mut self) -> bool {
        let back = self.quit_requested && !self.quit_forced;
        self.quit_requested &= self.quit_forced;
        back
    }

    /// Splits `target` along `axis` without moving focus, giving `target` a
    /// `ratio` share (see [`SplitTree::split_with_ratio`]). The new pane shows
    /// the same buffer with a copy of `target`'s view. Returns the new pane,
    /// or `None` when `target` is not in the layout. Session restore rebuilds
    /// saved layouts with it.
    pub fn split_pane(&mut self, target: PaneId, axis: SplitAxis, ratio: f32) -> Option<PaneId> {
        let mut pane = self.panes.get(&target)?.clone();
        let new_id = self.alloc_pane_id();
        if !self.layout.split_with_ratio(target, new_id, axis, ratio) {
            return None;
        }
        self.maximized_pane = None;
        pane.id = new_id;
        self.panes.insert(new_id, pane);
        Some(new_id)
    }

    pub(crate) fn alloc_pane_id(&mut self) -> PaneId {
        let id = PaneId(self.next_pane_id);
        self.next_pane_id += 1;
        id
    }

    // ----- transactions -----

    /// Applies an external transaction (formatter, completion, plugin) to a
    /// text buffer. The active pane uses `tx.next_selection` when it shows the
    /// buffer; every other pane maps its selection through the changes.
    pub fn apply_transaction(
        &mut self,
        buffer_id: BufferId,
        tx: &Transaction,
    ) -> Result<AppliedTransaction, TransactionError> {
        let editing_pane = if self.active_pane().buffer_id == buffer_id {
            Some(self.active_pane)
        } else {
            self.panes
                .values()
                .find(|p| p.buffer_id == buffer_id)
                .map(|p| p.id)
        };
        let before = editing_pane
            .and_then(|p| self.panes.get(&p))
            .or_else(|| self.left.get(&buffer_id))
            .map_or_else(
                || SelectionSet::single(ByteOffset(0)),
                |p| p.selections.clone(),
            );
        let folds = self.capture_folds(buffer_id);
        let doc = match self.buffers.get_mut(&buffer_id) {
            Some(BufferKind::Text(d)) => d,
            _ => return Err(TransactionError::ReadOnly),
        };
        let applied = doc.apply_transaction(tx, &before)?;
        if let Some(p) = editing_pane.and_then(|p| self.panes.get_mut(&p)) {
            p.selections = applied.selection.clone();
        }
        self.map_other_panes(
            buffer_id,
            editing_pane,
            std::slice::from_ref(&applied.changes),
        );
        self.remap_folds(buffer_id, folds, std::slice::from_ref(&applied.changes));
        Ok(applied)
    }

    /// Like [`Self::apply_transaction`], but never undone together with what the person
    /// types before and after it.
    pub fn apply_own_step(
        &mut self,
        buffer_id: BufferId,
        tx: &Transaction,
    ) -> Result<AppliedTransaction, TransactionError> {
        let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&buffer_id) else {
            return Err(TransactionError::ReadOnly);
        };
        let typing = doc.history.is_group_open();
        doc.end_undo_group();
        let applied = self.apply_transaction(buffer_id, tx);
        if typing && let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&buffer_id) {
            doc.begin_undo_group();
        }
        applied
    }

    /// Begins several changes that undo as one, whichever buffers they reach.
    pub fn begin_step(&mut self) -> StepMark {
        let docs = self.buffers.iter_mut().filter_map(|(id, buffer)| {
            let BufferKind::Text(doc) = buffer else {
                return None;
            };
            Some((*id, doc.history.mark()))
        });
        StepMark(docs.collect())
    }

    /// Ends what [`Self::begin_step`] began: one undo per buffer takes all of it back.
    pub fn end_step(&mut self, step: StepMark) {
        let typing = self.mode == Mode::Insert;
        for (id, mark) in step.0 {
            if let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&id) {
                doc.history.merge_since(mark, typing);
            }
        }
    }

    /// Ends `step` for now. The person goes on with other things until
    /// [`Self::resume_step`].
    pub fn pause_step(&mut self, step: StepMark) -> PausedStep {
        let marks = step.0.clone();
        self.end_step(step);
        let seen = marks.into_iter().filter_map(|(id, mark)| {
            let doc = self.buffers.get(&id)?.as_text_document()?;
            Some((id, (mark, doc.revision())))
        });
        PausedStep(seen.collect())
    }

    /// Goes on with a paused step. In a buffer whose text changed meanwhile, what comes now
    /// is a step of its own, so one undo never takes back what happened in between.
    pub fn resume_step(&mut self, paused: &PausedStep) -> StepMark {
        let docs = self.buffers.iter_mut().filter_map(|(id, buffer)| {
            let BufferKind::Text(doc) = buffer else {
                return None;
            };
            let same = paused.0.get(id).filter(|(_, at)| *at == doc.revision);
            let mark = match same {
                Some((earlier, _)) => doc.history.mark_again(*earlier),
                None => doc.history.mark(),
            };
            Some((*id, mark))
        });
        StepMark(docs.collect())
    }

    /// Applies a change made outside the editor as one step of undo, and counts the text as
    /// saved. Every view of the buffer keeps its caret and its first line where they were
    /// in the text.
    pub fn follow_change(
        &mut self,
        buffer_id: BufferId,
        changes: ChangeSet,
    ) -> Result<(), TransactionError> {
        let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&buffer_id) else {
            return Err(TransactionError::ReadOnly);
        };
        let before = doc.text.clone();
        let applied = self.apply_own_step(buffer_id, &Transaction::new(changes))?;
        let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&buffer_id) else {
            return Err(TransactionError::ReadOnly);
        };
        doc.saved_revision = doc.revision;
        self.map_tops(buffer_id, &before, &applied.changes);
        Ok(())
    }

    /// Replaces the text of a buffer with its file, as one step of undo. Every view keeps
    /// its cursors, its first line and its folds where they were in the text. A cursor in a
    /// line that changed stays in that line.
    pub fn reload_buffer(&mut self, buffer_id: BufferId) -> Result<(), ReloadError> {
        let folds = self.capture_folds(buffer_id);
        let selection = self.views(buffer_id).next().map_or_else(
            || SelectionSet::single(ByteOffset(0)),
            |view| view.selections.clone(),
        );
        let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&buffer_id) else {
            return Err(TransactionError::ReadOnly.into());
        };
        let before = doc.text.clone();
        let changes = doc.reload_from_disk(&selection)?.changes;
        let after = doc.text.clone();
        for view in self.views_mut(buffer_id) {
            view.selections
                .transform(|r| changes.carry(r, &before, &after));
        }
        self.map_tops(buffer_id, &before, &changes);
        self.remap_folds(buffer_id, folds, &[changes]);
        Ok(())
    }

    /// Every view of a buffer: the panes that show it and the one it was left with.
    fn views(&self, buffer_id: BufferId) -> impl Iterator<Item = &Pane> {
        self.panes
            .values()
            .filter(move |p| p.buffer_id == buffer_id)
            .chain(self.left.get(&buffer_id))
    }

    fn views_mut(&mut self, buffer_id: BufferId) -> impl Iterator<Item = &mut Pane> {
        self.panes
            .values_mut()
            .filter(move |p| p.buffer_id == buffer_id)
            .chain(self.left.get_mut(&buffer_id))
    }

    /// Keeps the first line of every view in place. `before` is the text before `changes`.
    fn map_tops(&mut self, buffer_id: BufferId, before: &DocumentText, changes: &ChangeSet) {
        let Some(BufferKind::Text(doc)) = self.buffers.get(&buffer_id) else {
            return;
        };
        let after = doc.text.clone();
        for view in self.views_mut(buffer_id) {
            let line = view.scroll_top_line.min(before.last_line().0);
            let top = before.line_start_byte(LineIdx(line));
            let top = changes.map_offset(top, Affinity::After);
            view.scroll_top_line = after.byte_to_line(top).0;
        }
    }

    // ----- folds -----

    /// Captures every fold on panes showing `buffer_id` as byte anchors, so
    /// [`Workspace::remap_folds`] can carry them through an edit. Call it
    /// before the buffer changes.
    pub(crate) fn capture_folds(&self, buffer_id: BufferId) -> Vec<PaneFolds> {
        let Some(text) = self.buffers.get(&buffer_id).and_then(BufferKind::text) else {
            return Vec::new();
        };
        self.views(buffer_id)
            .filter(|p| !p.folds.is_empty())
            .map(|p| PaneFolds {
                pane: p.id,
                folds: p
                    .folds
                    .iter()
                    .filter_map(|&(s, e)| FoldAnchor::capture(text, s, e))
                    .collect(),
            })
            .collect()
    }

    /// Carries folds captured by [`Workspace::capture_folds`] through
    /// `changes` (applied in order). A fold whose heading line was edited,
    /// joined, or deleted, or whose interior vanished, is dropped so it can
    /// never hide unrelated lines.
    pub(crate) fn remap_folds(
        &mut self,
        buffer_id: BufferId,
        captured: Vec<PaneFolds>,
        changes: &[ChangeSet],
    ) {
        if captured.is_empty() {
            return;
        }
        let Some(text) = self
            .buffers
            .get(&buffer_id)
            .and_then(BufferKind::text)
            .cloned()
        else {
            return;
        };
        for PaneFolds { pane, folds } in captured {
            let mut mapped: Vec<(usize, usize)> = folds
                .into_iter()
                .filter_map(|f| f.remap(&text, changes))
                .collect();
            mapped.sort_unstable();
            mapped.dedup();
            if let Some(p) = self.views_mut(buffer_id).find(|p| p.id == pane) {
                p.folds = mapped;
            }
        }
    }

    /// Opens every fold on the active pane that hides a selection's first or
    /// last line, so no cursor or selection end sits on an invisible line.
    /// Returns true when a fold was opened.
    pub fn reveal_folds_for_selections(&mut self) -> bool {
        let Some(pane) = self.panes.get_mut(&self.active_pane) else {
            return false;
        };
        if pane.folds.is_empty() {
            return false;
        }
        let Some(text) = self.buffers.get(&pane.buffer_id).and_then(BufferKind::text) else {
            return false;
        };
        let lines: Vec<usize> = pane
            .selections
            .ranges()
            .iter()
            .flat_map(|r| {
                let first = text.byte_to_line(r.start()).0;
                let last = if r.is_empty() {
                    first
                } else {
                    text.byte_to_line(text.prev_char(r.end())).0.max(first)
                };
                [first, last]
            })
            .collect();
        let before = pane.folds.len();
        pane.folds
            .retain(|&(s, e)| !lines.iter().any(|&l| l > s && l <= e));
        pane.folds.len() != before
    }

    /// Maps the selections of every view of `buffer_id` except the pane
    /// `except` through `changes`.
    pub(crate) fn map_other_panes(
        &mut self,
        buffer_id: BufferId,
        except: Option<PaneId>,
        changes: &[ChangeSet],
    ) {
        for pane in self.views_mut(buffer_id).filter(|p| Some(p.id) != except) {
            for c in changes {
                pane.selections = pane.selections.map_through(c);
            }
        }
    }
}

/// `text` with every line break as `\n`, the form other apps expect in the clipboard.
fn unix_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::{CommandId, CommandOutcome};
    use crate::transaction::Edit;

    #[test]
    fn a_change_from_outside_keeps_the_caret_and_the_first_line() {
        let mut ws = Workspace::new();
        let id = ws.open_scratch("a.mr", "one\ntwo\nthree\nfour\n", LanguageId::Morrow);
        let pane = ws.active_pane_id();
        let p = ws.pane_mut(pane).unwrap();
        p.scroll_top_line = 2;
        p.selections = SelectionSet::single(ByteOffset(10));
        let changes = ChangeSet::new(vec![
            Edit::insert(ByteOffset(0), "zero\n"),
            Edit::new(ByteOffset(14), ByteOffset(18), "vier"),
        ])
        .unwrap();
        ws.follow_change(id, changes).unwrap();
        let doc = ws.active_document().unwrap();
        assert_eq!(doc.text().to_string(), "zero\none\ntwo\nthree\nvier\n");
        assert!(!doc.is_modified());
        let p = ws.pane(pane).unwrap();
        assert_eq!(p.scroll_top_line, 3, "still at three");
        assert_eq!(
            p.selections
                .primary()
                .cursor(ws.active_document().unwrap().text()),
            ByteOffset(15)
        );
        ws.execute_command_line("undo");
        let doc = ws.active_document().unwrap();
        assert_eq!(doc.text().to_string(), "one\ntwo\nthree\nfour\n");
        assert!(doc.is_modified());
    }

    #[test]
    fn the_host_saves_what_belongs_to_it() {
        let mut ws = Workspace::new();
        let id = ws.open_scratch("a.mr", "one", LanguageId::Morrow);
        let Some(BufferKind::Text(doc)) = ws.buffer_mut(id) else {
            panic!("a text buffer");
        };
        doc.set_host_saves(true);
        doc.mark_unsaved();
        let revision = doc.revision();
        for (line, command) in [
            ("w", CommandId::Save),
            ("wq", CommandId::Save),
            ("wa", CommandId::SaveAll),
        ] {
            let CommandOutcome::Host(request) = ws.execute_command_line(line) else {
                panic!("{line} is for the host");
            };
            assert_eq!((request.command, request.buffer_id), (command, id));
        }
        assert!(ws.is_buffer_modified(id), "only the host says it is saved");
        assert!(!ws.take_back_quit(), "there is none");
        let Some(BufferKind::Text(doc)) = ws.buffer_mut(id) else {
            panic!("a text buffer");
        };
        doc.mark_saved(revision);
        assert!(!ws.is_buffer_modified(id));

        let dir = std::env::temp_dir().join(format!("zeile-host-saves-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.mr");
        assert_eq!(
            ws.execute_command_line(&format!("w {}", path.display())),
            CommandOutcome::Handled
        );
        let doc = ws.active_document().unwrap();
        assert!(!doc.host_saves(), "it is an ordinary file now");
        assert_eq!(doc.path(), Some(path.as_path()));
        ws.execute_command_line("q");
        assert!(ws.quit_requested() && ws.take_back_quit());
        assert!(!ws.quit_requested());
        ws.execute_command_line("q!");
        assert!(!ws.take_back_quit() && ws.quit_requested());

        // The host wrote `kept`, and somebody else may have written since.
        for (disk, edit, state) in [
            ("kept", "", DiskState::Clean),
            ("kept", "!", DiskState::Clean),
            ("other", "", DiskState::ExternallyModified),
            ("other", "!", DiskState::Conflict),
        ] {
            std::fs::write(&path, disk).unwrap();
            let text = format!("kept{edit}");
            let mut doc = TextDocument::scratch("a.mr (live)", text, LanguageId::Morrow);
            doc.set_host_saves(true);
            doc.continue_in_file(&path, "kept").unwrap();
            assert!(!doc.host_saves());
            assert_eq!(doc.check_disk_conflict(), state, "{disk}{edit}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn split_pane_keeps_focus_and_clamps_the_ratio() {
        let mut ws = Workspace::new();
        let first = ws.active_pane_id();
        let second = ws
            .split_pane(first, SplitAxis::Vertical, 0.99)
            .expect("split the only pane");
        assert_eq!(ws.active_pane_id(), first, "focus stays put");
        assert_eq!(ws.layout().panes(), vec![first, second]);
        assert_eq!(
            ws.pane(second).map(|p| p.buffer_id),
            Some(ws.active_buffer_id())
        );
        assert_eq!(ws.layout().ratio_for(first), Some(SPLIT_RATIO_MAX));
        let third = ws
            .split_pane(second, SplitAxis::Horizontal, f32::NAN)
            .expect("split the new pane");
        assert_eq!(ws.layout().ratio_for(second), Some(SPLIT_RATIO_DEFAULT));
        assert_eq!(ws.layout().panes(), vec![first, second, third]);
        assert!(
            ws.split_pane(PaneId(99), SplitAxis::Vertical, 0.5)
                .is_none()
        );
    }

    #[test]
    fn split_close_and_focus() {
        let (a, b, c) = (PaneId(1), PaneId(2), PaneId(3));
        let mut t = SplitTree::new(a);
        assert!(t.split_v(a, b));
        assert!(t.split_h(b, c));
        assert_eq!(t.panes(), vec![a, b, c]);
        assert_eq!(t.focus_dir(a, Direction::Right), Some(b));
        assert_eq!(t.focus_dir(b, Direction::Down), Some(c));
        assert_eq!(t.focus_dir(c, Direction::Up), Some(b));
        assert_eq!(t.focus_dir(c, Direction::Left), Some(a));
        assert_eq!(t.focus_dir(a, Direction::Left), None);
        assert_eq!(t.focus_next(c), a);
        assert!(t.resize(a, SplitAxis::Vertical, 0.2));
        assert!(!t.resize(a, SplitAxis::Horizontal, 0.2));
        assert_eq!(t.close_pane(b), Some(c));
        assert_eq!(t.panes(), vec![a, c]);
        assert_eq!(t.close_pane(c), Some(a));
        assert_eq!(t.close_pane(a), None);
    }

    #[test]
    fn open_file_stores_absolute_paths() {
        let name = format!("zeile-rel-{}-{}.md", std::process::id(), line!());
        let mut ws = Workspace::new();
        let id = ws.open_file(format!("./sub/../{name}")).expect("opens");
        let path = ws
            .buffer(id)
            .and_then(BufferKind::as_text_document)
            .and_then(TextDocument::path)
            .expect("path")
            .to_path_buf();
        assert!(path.is_absolute(), "{}", path.display());
        assert_eq!(
            path,
            std::env::current_dir().expect("cwd").join(&name),
            "relative path resolves against the current directory"
        );
        // Reopening through another spelling reuses the buffer.
        assert_eq!(ws.open_file(&name).expect("reuses"), id);
    }

    #[test]
    fn scratch_buffers_show_their_name_without_a_path() {
        let mut ws = Workspace::new();
        let id = ws.open_scratch("welcome.md", "# Hi\n", LanguageId::Markdown);
        let buffer = ws.buffer(id).expect("buffer");
        assert_eq!(buffer.title(), "welcome.md");
        let doc = buffer.as_text_document().expect("text");
        assert_eq!(doc.path(), None);
        assert_eq!(doc.display_name(), Some("welcome.md"));
        assert_eq!(doc.language(), LanguageId::Markdown);
        assert_eq!(ws.active_pane().projection, ProjectionKind::MarkdownRich);
        assert_eq!(
            BufferKind::Text(TextDocument::default()).title(),
            "[scratch]"
        );
    }

    #[test]
    fn org_buffers_open_in_the_rich_org_projection() {
        let mut ws = Workspace::new();
        ws.open_scratch("todo.org", "* TODO Ship\n", LanguageId::Org);
        assert_eq!(ws.active_pane().projection, ProjectionKind::OrgRich);
        ws.open_scratch("notes.txt", "plain\n", LanguageId::Plain);
        assert_eq!(ws.active_pane().projection, ProjectionKind::Code);
        assert!(ProjectionKind::OrgRich.is_rich());
        assert!(!ProjectionKind::RawSource.is_rich());
    }

    #[test]
    fn generated_buffer_indexes_lines() {
        let lines = vec![
            GeneratedLine {
                text: "Unstaged (2)".into(),
                section: "unstaged".into(),
                ..GeneratedLine::default()
            },
            GeneratedLine {
                text: "M src/lib.rs".into(),
                section: "unstaged".into(),
                depth: 1,
                action: Some("git.stage:src/lib.rs".into()),
                ..GeneratedLine::default()
            },
            GeneratedLine {
                text: "M multi\nline".into(),
                section: "unstaged".into(),
                depth: 1,
                ..GeneratedLine::default()
            },
            GeneratedLine {
                text: "Recent commits".into(),
                section: "log".into(),
                ..GeneratedLine::default()
            },
        ];
        let g = GeneratedBuffer::new("git", "Git status", lines);
        assert_eq!(g.text().line_count(), 4);
        let off = g.text().line_start_byte(LineIdx(1));
        assert_eq!(g.action_at(off), Some("git.stage:src/lib.rs"));
        assert_eq!(g.section_at(off), Some("unstaged"));
        assert_eq!(g.section_range("unstaged"), Some((0, 2)));
        assert_eq!(g.fold_range_at(LineIdx(0)), Some((0, 2)));
        assert_eq!(g.fold_range_at(LineIdx(3)), None);
    }
}
