//! The unified palette, the buffer switcher, global search, hover, and completion.
//!
//! One palette answers every "go to" question. What it lists follows the first character
//! typed: nothing lists open buffers, workspace files, and matching commands; `>` lists
//! commands; `@` the symbols of the current buffer; `:` a line to jump to; `?` the key
//! bindings of the active keymap home; `,` every setting with its live value; `#` turns it
//! into workspace search.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, CommandId, DocumentText, Edit, KeyInput,
    KeymapPreset, LanguageId, LineIdx, LogicalKey, Mode, Revision, SelectionSet, Severity,
    Transaction, Utf16Pos,
};
use zeile_display::StyledRun;
use zeile_protocol::{
    Action, SETTINGS_CATALOG, SettingControl, SettingDescriptor, setting_descriptor,
};
use zeile_services::search::PathScope;
use zeile_services::{
    FilePreview, LspCompletionItem, PickerCandidate, RequestId, SearchHit, SyntaxEngine, SyntaxSpan,
};
use zeile_ui_rune::{
    CompletionOverlay, CompletionRow, EnvironmentChooserOverlay, EnvironmentImportOverlay,
    HoverCard, KeymapPickerOverlay, KeymapRow, OpenDialog, PalettePreview, PickerKind,
    PickerOverlay, PickerRow, PreviewLine, PromptOverlay, SearchOverlay, SearchRow,
    ThemePickerOverlay, ThemeRow, UiOverlay,
};

use crate::controller::Controller;
use crate::convert::{self, fuzzy_match, palette_match};
use crate::replacements::{Surface, ToolChoice};

/// Files listed by the picker.
const PICKER_LIMIT: usize = 200;
/// Grep hits listed by global search.
const GREP_LIMIT: usize = 500;
/// Lines a palette preview shows.
const PREVIEW_LINES: usize = 28;
/// Lines shown above a previewed symbol or line.
const PREVIEW_CONTEXT: usize = 6;
/// Commands mixed into the file list of an unprefixed query.
const MIXED_COMMANDS: usize = 6;
/// File rows listed before those commands, so the commands stay in reach.
const MIXED_FILES: usize = 40;
/// Characters an unprefixed query needs before commands join the list.
const MIXED_COMMANDS_MIN_QUERY: usize = 2;
/// Settings mixed into the file list of an unprefixed query.
const MIXED_SETTINGS: usize = 4;
/// What a setting named by the query's words scores above one that only matches fuzzily.
const NAMED_SETTING_BONUS: i64 = 10_000;
/// Title of the palette with no prefix typed; a prefix names its own scope.
const PALETTE_TITLE: &str = "Go to anything";

/// What the unified palette lists, chosen by the first character of its input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaletteScope {
    /// No prefix: open buffers, workspace files, and matching commands.
    Anything,
    /// `>`: commands.
    Commands,
    /// `@`: symbols of the current buffer.
    Symbols,
    /// `:`: a line of the current buffer.
    Line,
    /// `?`: key bindings of the active keymap home.
    Keys,
    /// `,`: every setting with its live value.
    Settings,
}

/// Splits palette input into its scope and the query after the prefix. `#` is not a
/// scope: it hands the query to workspace search.
fn palette_scope(input: &str) -> (PaletteScope, &str) {
    let scope = match input.chars().next() {
        Some('>') => PaletteScope::Commands,
        Some('@') => PaletteScope::Symbols,
        Some(':') => PaletteScope::Line,
        Some('?') => PaletteScope::Keys,
        Some(',') => PaletteScope::Settings,
        _ => return (PaletteScope::Anything, input),
    };
    (scope, &input[1..])
}

/// What a palette row opens.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PaletteEntry {
    /// A workspace file by absolute path.
    File(PathBuf),
    /// An open buffer.
    Buffer(BufferId),
    Command(CommandId),
    /// A line (and byte column) of an open buffer.
    Line {
        buffer: BufferId,
        line: usize,
        col: usize,
    },
    /// A setting of the catalog, by id: a toggle flips, anything else opens in the Config
    /// Studio.
    Setting(&'static str),
    /// Opens the native environments chooser (presets + saved profiles).
    Environments,
    NewAgentThread,
    /// Opens the code of a live module.
    EditLive(String),
    /// Takes a panel off the window, or puts it back.
    ClosePanel(String),
    OpenPanel(String),
    ShortcutGuide,
    /// Asks for a file or folder with the system's dialog.
    Browse(OpenDialog),
    #[cfg(target_os = "macos")]
    CheckUpdates,
    #[cfg(target_os = "macos")]
    InstallCli,
}

/// Rows of one palette scope with what each opens and the status beside the query.
type PaletteRows = (Vec<PickerRow>, Vec<PaletteEntry>, String);

/// Matched byte ranges of a row label.
type Ranges = Vec<(usize, usize)>;

/// How well `query` names `setting`: every word of it must appear in the setting's title,
/// field, keywords, or category. Returns the score and the matched ranges of the title.
fn setting_score(query: &str, setting: &SettingDescriptor) -> Option<(i64, Ranges)> {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    let title = setting.title.to_ascii_lowercase();
    let elsewhere = |word: &str| {
        setting.id.contains(word)
            || setting.mr_field.contains(word)
            || setting.category.label().to_ascii_lowercase().contains(word)
            || setting
                .keywords
                .iter()
                .any(|k| k.to_ascii_lowercase().contains(word))
    };
    let mut score = 0;
    let mut ranges: Ranges = Vec::new();
    for word in query.split_whitespace() {
        if let Some(at) = title.find(word) {
            let word_start = at == 0 || title[..at].ends_with([' ', '-']);
            score += if word_start { 30 } else { 20 };
            ranges.push((at, at + word.len()));
        } else if elsewhere(word) {
            score += 10;
        } else {
            return None;
        }
    }
    if title.starts_with(&query) {
        score += 40;
    }
    ranges.sort_unstable();
    ranges.dedup();
    Some((score, ranges))
}

/// What a one-line prompt does with its input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PromptAction {
    /// Save this checked draft as a new user plugin and ask for approval.
    InstallCopy(BufferId, Revision),
    /// Rename the symbol at `pos` of `buffer` as it was at `revision`.
    Rename {
        buffer: BufferId,
        revision: Revision,
        pos: Utf16Pos,
    },
    /// Only the module that opened the prompt may receive the reply.
    PluginText {
        plugin: String,
        hash: String,
        generation: u64,
        action: Action,
    },
}

/// Keep the action indices paired with their rows across filtering and ranking.
fn filter_choices<'a>(
    query: &str,
    rows: impl Iterator<Item = (&'a str, &'a str, &'a str)>,
) -> (Vec<usize>, Vec<PickerRow>) {
    let mut scored: Vec<_> = rows
        .enumerate()
        .filter_map(|(i, (label, detail, category))| {
            let (score, matched) = fuzzy_match(query, label)?;
            let row = PickerRow {
                label: label.into(),
                detail: detail.into(),
                category: category.into(),
                matched,
                ..PickerRow::default()
            };
            Some((score, i, row))
        })
        .collect();
    if !query.is_empty() {
        scored.sort_by_key(|(score, i, _)| (std::cmp::Reverse(*score), *i));
    }
    scored.into_iter().map(|(_, i, row)| (i, row)).unzip()
}

/// What the selected row of the overlay refers to.
#[derive(Debug, Clone)]
enum OverlayData {
    /// The unified palette: what each row opens, the newest file index answer, and
    /// whether one has arrived yet.
    Palette {
        entries: Vec<PaletteEntry>,
        files: Vec<PickerCandidate>,
        indexed: bool,
    },
    Search(Vec<SearchHit>),
    Buffers(Vec<BufferId>),
    ToolPicker {
        surface: Surface,
        generation: u64,
        choices: Vec<ToolChoice>,
        matches: Vec<usize>,
    },
    /// A preview has no installed owner. Never resolve its row ids against open buffers.
    SandboxPicker {
        key: (BufferId, Revision),
        items: Vec<zeile_protocol::UiNode>,
        matches: Vec<usize>,
    },
    /// The immutable list belongs to a single approved version of the plugin.
    PluginPicker {
        plugin: String,
        hash: String,
        items: Vec<zeile_protocol::UiNode>,
        matches: Vec<usize>,
    },
    /// Completion items for `buffer` at `revision` (the request's revision).
    Completion {
        items: Vec<LspCompletionItem>,
        buffer: BufferId,
        revision: Revision,
    },
    Hover,
    Prompt(PromptAction),
    /// Theme ids by row, and the theme committed before the picker opened.
    Themes {
        ids: Vec<String>,
        original: String,
        choices: Vec<ThemeRow>,
    },
    /// Keymap homes by row.
    Keymaps(Vec<KeymapPreset>),
    /// Native environments chooser: presets + saved profiles by row.
    Environments(Vec<crate::environments::ChooserTarget>),
    /// Confirmation screen for an opened local `.zeile-env.json` bundle.
    EnvironmentImport {
        path: Option<PathBuf>,
        bundle: Option<crate::environments::EnvironmentBundle>,
    },
}

/// The open overlay: what the UI draws plus what its rows mean.
#[derive(Debug, Clone)]
pub struct OverlayState {
    pub ui: UiOverlay,
    data: OverlayData,
    request: Option<RequestId>,
    /// What was typed into the palette, prefix included (the UI shows it without `>`).
    input: String,
    /// What the preview shows (or is loading), so moving within the same row costs nothing.
    preview_key: Option<String>,
    /// The file preview being loaded off the UI thread.
    preview_request: Option<RequestId>,
    /// Search opened by typing `#` in the palette: Backspace on an empty query returns.
    from_palette: bool,
    design_owner: Option<(String, String)>,
    scope: PathScope,
    scope_title: Option<String>,
}

impl OverlayState {
    fn new(ui: UiOverlay, data: OverlayData) -> Self {
        Self {
            ui,
            data,
            request: None,
            input: String::new(),
            preview_key: None,
            preview_request: None,
            from_palette: false,
            design_owner: None,
            scope: PathScope::default(),
            scope_title: None,
        }
    }

    pub(crate) fn hover(card: HoverCard) -> Self {
        Self::new(UiOverlay::Hover(card), OverlayData::Hover)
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
        Self::new(
            UiOverlay::Completion(CompletionOverlay { rows, selected: 0 }),
            OverlayData::Completion {
                items,
                buffer,
                revision,
            },
        )
    }

    pub(crate) fn prompt(action: PromptAction, title: &str, label: &str, input: String) -> Self {
        Self::new(
            UiOverlay::Prompt(PromptOverlay {
                title: title.to_owned(),
                label: label.to_owned(),
                input,
                hint: "⏎ confirm · esc cancel".to_owned(),
            }),
            OverlayData::Prompt(action),
        )
    }

    /// True when typing goes into this overlay (a query or prompt input).
    pub(crate) fn takes_text(&self) -> bool {
        matches!(
            self.ui,
            UiOverlay::Picker(_)
                | UiOverlay::Search(_)
                | UiOverlay::Prompt(_)
                | UiOverlay::ThemePicker(_)
                | UiOverlay::EnvironmentImport(_)
        )
    }

    fn picker(kind: PickerKind, title: &str, data: OverlayData) -> Self {
        Self::new(
            UiOverlay::Picker(PickerOverlay {
                kind,
                title: title.to_owned(),
                query: String::new(),
                rows: Vec::new(),
                selected: 0,
                status: String::new(),
                preview: None,
            }),
            data,
        )
    }

    fn sandbox(&self) -> bool {
        match &self.ui {
            UiOverlay::ThemePicker(p) => p.sandbox,
            UiOverlay::KeymapPicker(p) => p.sandbox,
            _ => false,
        }
    }

    fn is_palette(&self) -> bool {
        matches!(self.data, OverlayData::Palette { .. })
    }

    fn query(&self) -> String {
        match &self.ui {
            UiOverlay::Picker(_) if self.is_palette() => self.input.clone(),
            UiOverlay::Picker(p) => p.query.clone(),
            UiOverlay::Search(s) => s.query.clone(),
            UiOverlay::Prompt(p) => p.input.clone(),
            UiOverlay::ThemePicker(p) => p.query.clone(),
            UiOverlay::EnvironmentImport(p) => p.profile_name.clone(),
            _ => String::new(),
        }
    }

    fn set_query(&mut self, query: String) {
        if self.is_palette() {
            // The rows and the shown query follow in `rebuild_palette`.
            self.input = query;
            return;
        }
        match &mut self.ui {
            UiOverlay::Picker(p) => p.query = query,
            UiOverlay::Search(s) => s.query = query,
            UiOverlay::Prompt(p) => p.input = query,
            UiOverlay::ThemePicker(p) => p.query = query,
            UiOverlay::EnvironmentImport(p) => p.profile_name = query,
            _ => {}
        }
    }

    fn len(&self) -> usize {
        match &self.ui {
            UiOverlay::Picker(p) => p.rows.len(),
            UiOverlay::Search(s) => s.rows.len(),
            UiOverlay::Completion(c) => c.rows.len(),
            UiOverlay::ThemePicker(p) => p.rows.len(),
            UiOverlay::KeymapPicker(p) => p.rows.len(),
            UiOverlay::EnvironmentChooser(p) => p.rows.len(),
            UiOverlay::Hover(_) | UiOverlay::Prompt(_) | UiOverlay::EnvironmentImport(_) => 0,
        }
    }

    fn selected(&self) -> usize {
        match &self.ui {
            UiOverlay::Picker(p) => p.selected,
            UiOverlay::Search(s) => s.selected,
            UiOverlay::Completion(c) => c.selected,
            UiOverlay::ThemePicker(p) => p.selected,
            UiOverlay::KeymapPicker(p) => p.selected,
            UiOverlay::EnvironmentChooser(p) => p.selected,
            UiOverlay::Hover(_) | UiOverlay::Prompt(_) | UiOverlay::EnvironmentImport(_) => 0,
        }
    }

    fn select(&mut self, index: usize) {
        let index = index.min(self.len().saturating_sub(1));
        match &mut self.ui {
            UiOverlay::Picker(p) => p.selected = index,
            UiOverlay::Search(s) => s.selected = index,
            UiOverlay::Completion(c) => c.selected = index,
            UiOverlay::ThemePicker(p) => {
                let next = if index < p.selected {
                    (0..=index).rev().find(|&i| p.visible(i))
                } else {
                    (index..p.rows.len()).find(|&i| p.visible(i))
                };
                if let Some(i) = next {
                    p.selected = i;
                }
            }
            UiOverlay::KeymapPicker(p) => p.selected = index,
            UiOverlay::EnvironmentChooser(p) => p.selected = index,
            UiOverlay::Hover(_) | UiOverlay::Prompt(_) | UiOverlay::EnvironmentImport(_) => {}
        }
    }

    fn set_status(&mut self, status: String) {
        match &mut self.ui {
            UiOverlay::Picker(p) => p.status = status,
            UiOverlay::Search(s) => s.status = status,
            UiOverlay::ThemePicker(p) => p.status = status,
            _ => {}
        }
    }
}

/// Signature chords shown for each keymap home in the picker.
fn signature_chords(preset: KeymapPreset) -> &'static [&'static str] {
    match preset {
        KeymapPreset::Helix => &["space f", "x", "g d"],
        KeymapPreset::Neovim => &["dd", "C-p", ":w"],
        KeymapPreset::Emacs => &["C-x C-f", "M-x", "C-k"],
        KeymapPreset::Doom => &["SPC f f", "SPC g g", "SPC :"],
        KeymapPreset::VsCode => &["Ctrl+P", "Ctrl+Shift+P", "Ctrl+S"],
        KeymapPreset::Zed => &["Ctrl+P", "Ctrl+J", "Ctrl+Shift+A"],
    }
}

/// Extra palette entries that open the built-in plugins, with their labels.
fn plugin_palette_entries() -> Vec<(CommandId, &'static str)> {
    vec![
        (CommandId::OpenPluginBuffer("outline".into()), "Outline"),
        (
            CommandId::OpenPluginBuffer("diagnostics".into()),
            "Diagnostics",
        ),
        (
            CommandId::OpenPluginBuffer("git_status".into()),
            "Git Status",
        ),
    ]
}

/// `0xRRGGBB` of a catalog color, black when it does not parse.
fn swatch_hex(color: &str) -> u32 {
    zeile_display::parse_hex_rgb(color).map_or(0, |(r, g, b)| {
        (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
    })
}

/// The short kind shown as a symbol row's pill.
fn symbol_kind(kind: &str) -> &str {
    match kind {
        "function" | "method" => "fn",
        "heading" => "section",
        other => other,
    }
}

/// Highlight spans of `lines` read as a snippet of `language`, keyed by line.
fn snippet_spans(
    engine: &mut SyntaxEngine,
    language: LanguageId,
    lines: &[String],
) -> BTreeMap<usize, Vec<SyntaxSpan>> {
    if lines.is_empty() {
        return BTreeMap::new();
    }
    let mut joined = lines.join("\n");
    joined.push('\n');
    let doc = DocumentText::from(joined.as_str());
    let id = BufferId(u64::MAX);
    engine.parse(id, language, Revision(0), &doc);
    let spans = engine.highlight_range(id, &doc, 0..lines.len());
    engine.remove(id);
    spans
}

/// Preview lines from source lines and their highlight spans.
fn preview_lines(lines: Vec<String>, spans: &BTreeMap<usize, Vec<SyntaxSpan>>) -> Vec<PreviewLine> {
    lines
        .into_iter()
        .enumerate()
        .map(|(i, text)| PreviewLine {
            runs: spans
                .get(&i)
                .into_iter()
                .flatten()
                .filter_map(|s| {
                    convert::token_face(s.kind)
                        .map(|face| StyledRun::new(s.start_byte, s.end_byte, face))
                })
                .collect(),
            text,
        })
        .collect()
}

/// A file preview loaded by the services, as the palette draws it.
fn file_preview(preview: FilePreview) -> PalettePreview {
    PalettePreview {
        title: preview.rel_path,
        lines: preview_lines(preview.lines, &preview.spans),
        focus: None,
        first_line: 1,
    }
}

impl Controller {
    // ----- opening -------------------------------------------------------------------

    /// Shows `state`, dropping any half-typed key sequence and IME composition so the Space
    /// infobox and preedit never linger under an overlay.
    pub(crate) fn set_overlay(&mut self, state: OverlayState) {
        self.revert_theme_preview();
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
        if matches!(state.data, OverlayData::EnvironmentImport { .. }) {
            let mut q = state.query();
            q.push_str(text);
            state.set_query(q);
            self.sync_environment_import_name();
            self.bump();
            return;
        }
        let mut q = state.query();
        q.push_str(text);
        state.set_query(q);
        if !matches!(state.data, OverlayData::Prompt(_)) {
            self.requery();
            self.preview_selected_theme();
        }
        self.bump();
    }

    /// Opens the unified palette with `input` already typed: `""` for files and open
    /// buffers, `>` for commands, `@` symbols, `:` a line, `?` key bindings, `#` search.
    pub(crate) fn open_palette(&mut self, input: &str) {
        self.scoped_palette(input, PathScope::default(), None);
    }

    fn scoped_palette(&mut self, input: &str, scope: PathScope, title: Option<String>) {
        let mut state = OverlayState::picker(
            PickerKind::Files,
            PALETTE_TITLE,
            OverlayData::Palette {
                entries: Vec::new(),
                files: Vec::new(),
                indexed: false,
            },
        );
        state.scope = scope;
        state.scope_title = title;
        input.clone_into(&mut state.input);
        self.set_overlay(state);
        self.requery();
    }

    pub(crate) fn open_file_picker(&mut self) {
        // No folder to list and nothing open yet: the system's dialog can find a file.
        if !self.opts.project && self.start.is_some() {
            self.open_dialog = Some(OpenDialog::Files);
            self.bump();
            return;
        }
        if self.open_replacement(crate::replacements::Surface::FilePicker) {
            return;
        }
        if !self.show_builtin_search(Surface::FilePicker) {
            self.open_palette("");
        }
    }

    fn show_builtin_search(&mut self, surface: Surface) -> bool {
        self.builtin_design(surface).is_some_and(|view| {
            self.present_search_design(surface, &view, surface.builtin_plugin())
        })
    }

    /// Plugins contribute path rules once per opening. The worker keeps both
    /// the query and all matches private, even for an installed replacement.
    pub(crate) fn present_search_design(
        &mut self,
        surface: Surface,
        view: &zeile_protocol::PluginView,
        owner: Option<&str>,
    ) -> bool {
        if view.panel.layout != "picker" || view.panel.roots.len() > 16 {
            return false;
        }
        let mut scope = PathScope::default();
        for &idx in &view.panel.roots {
            let Some(row) = view.panel.nodes.get(idx) else {
                return false;
            };
            if row.text.is_empty() || row.text.len() > 128 || row.text.chars().any(char::is_control)
            {
                return false;
            }
            match row.action.as_ref().map(|a| a.name.as_str()) {
                Some("suffix") => scope.suffixes.push(row.text.clone()),
                Some("exclude") => scope.excluded.push(row.text.clone()),
                _ => return false,
            }
        }
        let Some(name) = owner else {
            let Some(key) = self.plugin_draft() else {
                return false;
            };
            let mut sample = view.clone();
            sample.panel.nodes = [
                "src/main.rs",
                "tools/panel.mr",
                "tests/demo.rs",
                "docs/guide.md",
                "notes.txt",
            ]
            .iter()
            .filter(|path| scope.allows(path))
            .enumerate()
            .map(|(i, path)| {
                zeile_protocol::UiNode::list_item(format!("demo{i}"), *path, "Sample")
                    .with_action(Action::new("sample"))
            })
            .collect();
            sample.panel.roots = (0..sample.panel.nodes.len()).collect();
            self.try_draft_picker(key, &sample);
            return true;
        };
        if surface == Surface::FilePicker {
            self.scoped_palette("", scope, Some(view.title.clone()));
        } else {
            self.revert_theme_preview();
            self.ws.keymap_mut().reset_pending();
            let mut state = Self::search_overlay(String::new());
            state.scope = scope;
            if !state.scope.excluded.is_empty() || !state.scope.suffixes.is_empty() {
                state.scope_title = Some(view.title.clone());
                state.set_status(format!("{} · filtered paths", view.title));
            }
            self.overlay = Some(state);
            self.bump();
        }
        self.pin_appearance_picker(name);
        true
    }

    /// `space ?`: every key binding of the active keymap home, searchable.
    pub(crate) fn open_cheatsheet(&mut self) {
        self.open_palette("?");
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

    /// Only user actions on a running plugin may open a host prompt. Automatic
    /// hooks and the sandbox never take this path.
    pub(crate) fn prompt_for_action(&mut self, plugin: &str, action: &Action) -> bool {
        if !action.text_arg.trim().is_empty() {
            return false;
        }
        let Some(p) = self.plugins.plugin(plugin).filter(|p| p.is_runnable()) else {
            return false;
        };
        let Some(spec) = p
            .module
            .as_ref()
            .and_then(|m| m.extensions.prompts.get(&action.name))
        else {
            return false;
        };
        if p.has_pending_reload() || self.prompt.is_some() || self.quit_confirm.is_some() {
            self.status(Severity::Warning, "Finish the pending dialog first");
            return true;
        }
        self.set_overlay(OverlayState::prompt(
            PromptAction::PluginText {
                plugin: plugin.to_owned(),
                hash: p.sha256.clone(),
                generation: p.generation,
                action: spec.submission(action.clone()),
            },
            &format!("{plugin} · {}", spec.title),
            &spec.label,
            String::new(),
        ));
        true
    }

    pub(crate) fn open_global_search(&mut self) {
        if self.open_replacement(Surface::GlobalSearch)
            || self.show_builtin_search(Surface::GlobalSearch)
        {
            return;
        }
        self.revert_theme_preview();
        self.ws.keymap_mut().reset_pending();
        self.overlay = Some(Self::search_overlay(String::new()));
        self.bump();
    }

    fn search_overlay(query: String) -> OverlayState {
        OverlayState::new(
            UiOverlay::Search(SearchOverlay {
                query,
                rows: Vec::new(),
                selected: 0,
                status: "type to search the workspace".into(),
            }),
            OverlayData::Search(Vec::new()),
        )
    }

    pub(crate) fn open_command_palette(&mut self) {
        self.open_palette(">");
    }

    /// The live theme picker, starting on the active theme.
    pub(crate) fn open_theme_picker(&mut self) {
        if self.open_replacement(crate::replacements::Surface::ThemePicker) {
            return;
        }
        let rows = self
            .builtin_design(Surface::ThemePicker)
            .filter(|_| self.themes.all().len() <= 256)
            .and_then(|v| self.appearance_rows(Surface::ThemePicker, &v, false));
        self.show_theme_choices(rows, false);
    }

    pub(crate) fn show_theme_choices(
        &mut self,
        design: Option<Vec<zeile_protocol::UiNode>>,
        sandbox: bool,
    ) {
        self.revert_theme_preview();
        let original = self.theme_id.clone();
        // Keep the result of one view call while the user types or previews.
        let catalog = if sandbox {
            crate::appearance::sample_themes()
        } else {
            &self.themes
        };
        let row = |p: &zeile_display::ThemePalette| ThemeRow {
            source_node: String::new(),
            palette: Some(zeile_ui_rune::ThemePalette::from_display_palette(p)),
            id: p.id.clone(),
            name: p.name.clone(),
            family: p.family.clone(),
            is_light: p.is_light,
            is_custom: catalog.is_custom(&p.id),
            active: p.id == original,
            swatches: p.swatches().map(swatch_hex),
            matched: Vec::new(),
        };
        let choices = match design {
            None => catalog.all().iter().map(row).collect(),
            Some(nodes) => nodes
                .into_iter()
                .filter_map(|n| {
                    let mut r = row(catalog.get(&n.action?.text_arg)?);
                    r.source_node = n.id;
                    r.name = n.text;
                    r.family = n.detail;
                    Some(r)
                })
                .collect(),
        };
        let state = OverlayState::new(
            UiOverlay::ThemePicker(ThemePickerOverlay {
                filter: Default::default(),
                sandbox,
                query: String::new(),
                rows: Vec::new(),
                selected: 0,
                status: String::new(),
            }),
            OverlayData::Themes {
                ids: Vec::new(),
                original: original.clone(),
                choices,
            },
        );
        self.set_overlay(state);
        self.requery();
        if let Some(state) = self.overlay.as_mut()
            && let OverlayData::Themes { ids, .. } = &state.data
            && let Some(i) = ids.iter().position(|id| *id == original)
        {
            state.select(i);
        }
        self.bump();
    }

    /// The keymap home picker, starting on the active home.
    pub(crate) fn open_keymap_picker(&mut self) {
        if self.open_replacement(crate::replacements::Surface::KeymapPicker) {
            return;
        }
        let rows = self
            .builtin_design(Surface::KeymapPicker)
            .and_then(|v| self.appearance_rows(Surface::KeymapPicker, &v, false));
        self.show_keymap_choices(rows, false);
    }

    pub(crate) fn show_keymap_choices(
        &mut self,
        design: Option<Vec<zeile_protocol::UiNode>>,
        sandbox: bool,
    ) {
        let active = self.ws.keymap().preset();
        let presets = match &design {
            Some(nodes) => nodes
                .iter()
                .filter_map(|n| KeymapPreset::parse(&n.action.as_ref()?.text_arg))
                .collect(),
            None => KeymapPreset::all().to_vec(),
        };
        let rows = presets
            .iter()
            .enumerate()
            .map(|(i, p)| KeymapRow {
                source_node: design.as_ref().map(|d| d[i].id.clone()).unwrap_or_default(),
                label: design
                    .as_ref()
                    .map_or_else(|| p.label().to_owned(), |d| d[i].text.clone()),
                badge: p.badge().to_owned(),
                description: design
                    .as_ref()
                    .map_or_else(|| p.description().to_owned(), |d| d[i].detail.clone()),
                chords: signature_chords(*p)
                    .iter()
                    .map(|c| (*c).to_owned())
                    .collect(),
                active: *p == active,
            })
            .collect();
        let selected = presets.iter().position(|p| *p == active).unwrap_or(0);
        let state = OverlayState::new(
            UiOverlay::KeymapPicker(KeymapPickerOverlay {
                rows,
                selected,
                sandbox,
            }),
            OverlayData::Keymaps(presets),
        );
        self.set_overlay(state);
    }

    /// Closes the overlay; a theme picker restores the theme it opened with.
    pub(crate) fn close_overlay(&mut self) {
        if let Some(OverlayState {
            data: OverlayData::Themes { original, .. },
            ..
        }) = self.overlay.take()
        {
            self.set_theme(&original);
        }
        self.bump();
    }

    /// Closes an open theme picker without restoring the theme it opened with: a config
    /// reload is about to replace the catalog, so that theme (or the previewed one) may be
    /// stale or gone, and a later `Esc` must not bring it back.
    pub(crate) fn dismiss_theme_picker(&mut self) {
        if matches!(
            self.overlay.as_ref().map(|o| &o.data),
            Some(OverlayData::Themes { .. })
        ) {
            self.overlay = None;
            self.bump();
        }
    }

    /// An open theme picker gives way: its preview reverts to the theme it opened with.
    fn revert_theme_preview(&mut self) {
        if matches!(
            self.overlay.as_ref().map(|o| &o.data),
            Some(OverlayData::Themes { .. })
        ) {
            self.close_overlay();
        }
    }

    pub(crate) fn pin_appearance_picker(&mut self, name: &str) {
        if let Some(state) = self.overlay.as_mut()
            && let Some(p) = self.plugins.plugin(name)
        {
            state.design_owner = Some((name.to_owned(), p.sha256.clone()));
        }
    }

    pub(crate) fn filter_themes(&mut self, filter: zeile_ui_rune::ThemeFilter) {
        if let Some(UiOverlay::ThemePicker(p)) = self.overlay.as_mut().map(|state| &mut state.ui) {
            p.set_filter(filter);
            self.preview_selected_theme();
            self.bump();
        }
    }

    /// Paints the theme under the theme picker's selection.
    fn preview_selected_theme(&mut self) {
        let Some(state) = self.overlay.as_ref() else {
            return;
        };
        if state.sandbox() {
            return;
        }
        let OverlayData::Themes { ids, original, .. } = &state.data else {
            return;
        };
        let id = ids
            .get(state.selected())
            .filter(|_| matches!(&state.ui, UiOverlay::ThemePicker(p) if p.visible(p.selected)))
            .cloned()
            .unwrap_or_else(|| original.clone());
        self.set_theme(&id);
    }

    pub(crate) fn choose_tool(&mut self, surface: Surface) {
        let data = OverlayData::ToolPicker {
            surface,
            generation: self.config.generation(),
            choices: self.tool_choices(surface),
            matches: Vec::new(),
        };
        self.set_overlay(OverlayState::picker(
            PickerKind::Choices,
            surface.label(),
            data,
        ));
        self.requery();
    }

    pub(crate) fn try_draft_picker(
        &mut self,
        key: (BufferId, Revision),
        view: &zeile_protocol::PluginView,
    ) {
        let items: Vec<_> = view
            .panel
            .roots
            .iter()
            .filter_map(|&i| view.panel.nodes.get(i))
            .filter(|n| {
                n.kind == zeile_protocol::NodeKind::ListItem
                    && n.action.is_some()
                    && !n.text.is_empty()
            })
            .cloned()
            .collect();
        if items.len() != view.panel.roots.len() {
            self.status(Severity::Info, "The preview has no selectable rows");
            return;
        }
        let data = OverlayData::SandboxPicker {
            key,
            items,
            matches: Vec::new(),
        };
        self.set_overlay(OverlayState::picker(
            PickerKind::Choices,
            &format!("Sandbox · {}", view.title),
            data,
        ));
        self.requery();
    }

    pub(crate) fn present_picker(
        &mut self,
        plugin: &str,
        view: &zeile_protocol::PluginView,
    ) -> bool {
        if view.panel.layout != "picker" {
            return false;
        }
        let Some(owner) = self.plugins.plugin(plugin).filter(|p| p.is_runnable()) else {
            return false;
        };
        let items: Vec<_> = view
            .panel
            .roots
            .iter()
            .filter_map(|&i| view.panel.nodes.get(i))
            .filter(|n| {
                n.kind == zeile_protocol::NodeKind::ListItem
                    && n.action.is_some()
                    && !n.text.is_empty()
            })
            .cloned()
            .collect();
        if items.len() != view.panel.roots.len() {
            self.status(
                Severity::Warning,
                "Every picker row needs a label and an action",
            );
            return false;
        }
        let data = OverlayData::PluginPicker {
            plugin: plugin.to_owned(),
            hash: owner.sha256.clone(),
            items,
            matches: Vec::new(),
        };
        self.set_overlay(OverlayState::picker(PickerKind::Buffers, &view.title, data));
        self.requery();
        true
    }

    pub(crate) fn open_buffer_picker(&mut self) {
        if self.open_replacement(crate::replacements::Surface::BufferPicker) {
            return;
        }
        // The native fallback also covers workspaces beyond the plugin's row budget.
        let count = self.ws.buffers().count();
        if count <= 256
            && self
                .plugins
                .plugin("buffers")
                .is_some_and(|p| p.is_runnable())
            && let Some(view) = self.render_view("buffers")
            && view.panel.roots.len() == count
            && self.present_picker("buffers", &view)
        {
            return;
        }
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
    /// `C-g` cancels like `Escape` in every overlay (the Emacs keyboard-quit), including
    /// reverting a theme picker's live preview.
    pub(crate) fn overlay_key(&mut self, key: KeyInput) -> Option<bool> {
        let state = self.overlay.as_mut()?;
        let key = if key.ctrl && !key.alt && key.key == LogicalKey::Char('g') {
            KeyInput::new(LogicalKey::Escape)
        } else {
            key
        };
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
            OverlayData::Keymaps(presets) => {
                let digit = key
                    .printable_char()
                    .and_then(|c| c.to_digit(10))
                    .and_then(|d| usize::try_from(d).ok())
                    .filter(|d| (1..=presets.len()).contains(d));
                if key.key == LogicalKey::Escape {
                    self.overlay = None;
                } else if key.key == LogicalKey::Enter {
                    self.overlay_pick(selected);
                } else if let Some(d) = digit {
                    self.overlay_pick(d - 1);
                } else if down || key.printable_char() == Some('j') {
                    state.select(selected + 1);
                } else if up || key.printable_char() == Some('k') {
                    state.select(selected.saturating_sub(1));
                }
                self.bump();
                return Some(true);
            }
            OverlayData::Environments(targets) => {
                if key.printable_char() == Some('g') {
                    self.browse_gallery();
                    return Some(true);
                }
                let count = targets.len();
                let digit = key
                    .printable_char()
                    .and_then(|c| c.to_digit(10))
                    .and_then(|d| usize::try_from(d).ok())
                    .filter(|d| (1..=count).contains(d));
                if key.key == LogicalKey::Escape {
                    self.overlay = None;
                } else if key.key == LogicalKey::Enter {
                    self.launch_environment(selected);
                } else if let Some(d) = digit {
                    state.select(d - 1);
                } else if down || key.printable_char() == Some('j') {
                    state.select(selected + 1);
                } else if up || key.printable_char() == Some('k') {
                    state.select(selected.saturating_sub(1));
                }
                self.bump();
                return Some(true);
            }
            OverlayData::EnvironmentImport { .. } => {
                match key.key {
                    LogicalKey::Escape => self.overlay = None,
                    LogicalKey::Enter => self.environment_import_confirm(true),
                    LogicalKey::Backspace => {
                        let mut q = state.query();
                        q.pop();
                        state.set_query(q);
                        self.sync_environment_import_name();
                    }
                    _ => {
                        if let Some(c) = key.printable_char()
                            && !key.ctrl
                            && !key.alt
                        {
                            let mut q = state.query();
                            q.push(c);
                            state.set_query(q);
                            self.sync_environment_import_name();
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
        let themes = matches!(state.data, OverlayData::Themes { .. });
        match key.key {
            LogicalKey::Escape => {
                self.close_overlay();
                return Some(true);
            }
            LogicalKey::Enter => self.overlay_pick(selected),
            LogicalKey::Backspace => {
                let mut q = state.query();
                if q.is_empty() && state.from_palette {
                    // `#` came from the palette: deleting past it goes back there.
                    self.open_palette("");
                    return Some(true);
                }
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
        if themes {
            self.preview_selected_theme();
        }
        self.update_preview();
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
            OverlayData::Palette { .. } => {
                if let Some(rest) = query.strip_prefix('#') {
                    let mut search = Self::search_overlay(rest.to_owned());
                    search.from_palette = true;
                    self.overlay = Some(search);
                    self.requery();
                    return;
                }
                // Only the unprefixed scope lists workspace files.
                let request = (palette_scope(&query).0 == PaletteScope::Anything).then(|| {
                    self.hub
                        .request_picker_in(&query, PICKER_LIMIT, state.scope.clone())
                });
                if let Some(s) = self.overlay.as_mut() {
                    s.request = request;
                }
                self.rebuild_palette(false);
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
                let id = self
                    .hub
                    .request_grep_in(&query, GREP_LIMIT, state.scope.clone());
                if let Some(s) = self.overlay.as_mut() {
                    s.request = Some(id);
                    s.set_status("searching…".into());
                }
            }
            OverlayData::Themes { choices, .. } => {
                let mut scored: Vec<(i64, usize, Ranges)> = Vec::new();
                for (i, p) in choices.iter().enumerate() {
                    let custom = p.is_custom;
                    let tags = format!(
                        "{} {} {} {}",
                        p.id,
                        p.family,
                        if p.is_light { "light" } else { "dark" },
                        if custom { "custom" } else { "" }
                    );
                    if let Some((score, ranges)) = palette_match(&query, &p.name) {
                        scored.push((score + 1, i, ranges));
                    } else if let Some((score, _)) = palette_match(&query, &tags) {
                        scored.push((score, i, Vec::new()));
                    }
                }
                if !query.trim().is_empty() {
                    scored.sort_by_key(|(s, i, _)| (-s, *i));
                }
                let rows: Vec<ThemeRow> = scored
                    .into_iter()
                    .map(|(_, i, matched)| ThemeRow {
                        matched,
                        ..choices[i].clone()
                    })
                    .collect();
                let ids = rows.iter().map(|r| r.id.clone()).collect();
                let customs = choices.iter().filter(|p| p.is_custom).count();
                let mut status = format!("{} of {} themes", rows.len(), choices.len());
                if customs > 0 {
                    status.push_str(&format!(" · {customs} custom"));
                }
                if state.sandbox() {
                    status.push_str(" · Sandbox");
                }
                if let Some(state) = self.overlay.as_mut() {
                    if let UiOverlay::ThemePicker(p) = &mut state.ui {
                        p.rows = rows;
                        p.selected = 0;
                        p.set_filter(p.filter);
                        p.status = status;
                    }
                    if let OverlayData::Themes { ids: current, .. } = &mut state.data {
                        *current = ids;
                    }
                }
            }
            OverlayData::ToolPicker { choices, .. } => {
                let rows = choices.iter().map(|c| {
                    (
                        c.label.as_str(),
                        c.detail.as_str(),
                        if c.current { "Current" } else { "" },
                    )
                });
                self.set_choice_rows(filter_choices(&query, rows));
            }
            OverlayData::SandboxPicker { items, .. } | OverlayData::PluginPicker { items, .. } => {
                let rows = items
                    .iter()
                    .map(|n| (n.text.as_str(), n.detail.as_str(), ""));
                self.set_choice_rows(filter_choices(&query, rows));
                self.update_preview();
            }
            OverlayData::Buffers(_) => {
                // Switcher order: the previous buffer first, the active one last, so
                // `space b` then Enter flips between the two most recent buffers.
                let mut scored: Vec<(i64, usize, BufferId, String, String, Ranges)> = self
                    .ws
                    .recent_buffers()
                    .into_iter()
                    .enumerate()
                    .filter_map(|(order, id)| {
                        let b = self.ws.buffer(id)?;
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
                        Some((score, order, id, title, detail, ranges))
                    })
                    .collect();
                if !query.is_empty() {
                    scored.sort_by_key(|(s, order, ..)| (-s, *order));
                }
                let rows = scored
                    .iter()
                    .map(|(_, _, _, title, detail, ranges)| PickerRow {
                        label: title.clone(),
                        detail: detail.clone(),
                        matched: ranges.clone(),
                        ..PickerRow::default()
                    })
                    .collect();
                let ids = scored.into_iter().map(|(_, _, id, ..)| id).collect();
                self.set_picker_rows(rows, OverlayData::Buffers(ids));
                self.update_preview();
            }
            OverlayData::Completion { .. }
            | OverlayData::Hover
            | OverlayData::Prompt(_)
            | OverlayData::Keymaps(_)
            | OverlayData::Environments(_)
            | OverlayData::EnvironmentImport { .. } => {}
        }
        self.bump();
    }

    // ----- the unified palette --------------------------------------------------------

    /// Rebuilds the palette's rows for its input. With `keep_selection` (a file index
    /// answer arriving under the user's hands) a row the user moved to stays selected;
    /// an untouched selection goes to the new best row.
    fn rebuild_palette(&mut self, keep_selection: bool) {
        let Some(mut state) = self.overlay.take() else {
            return;
        };
        let OverlayData::Palette {
            entries,
            files,
            indexed,
        } = &mut state.data
        else {
            self.overlay = Some(state);
            return;
        };
        let previous = keep_selection
            .then(|| match &state.ui {
                UiOverlay::Picker(p) if p.selected > 0 => entries.get(p.selected).cloned(),
                _ => None,
            })
            .flatten();
        let (scope, query) = palette_scope(&state.input);
        let (kind, title, shown, (rows, found, status)) = match scope {
            PaletteScope::Anything => (
                PickerKind::Files,
                state.scope_title.as_deref().unwrap_or(PALETTE_TITLE),
                state.input.clone(),
                self.anything_rows(query, files, *indexed, &state.scope),
            ),
            // The `>` pill already says "commands": the query shows without it.
            PaletteScope::Commands => (
                PickerKind::Commands,
                "Command palette",
                query.to_owned(),
                self.command_rows(query),
            ),
            PaletteScope::Symbols => (
                PickerKind::Files,
                "Go to symbol",
                state.input.clone(),
                self.symbol_rows(query),
            ),
            PaletteScope::Line => (
                PickerKind::Files,
                "Go to line",
                state.input.clone(),
                self.line_rows(query),
            ),
            PaletteScope::Keys => (
                PickerKind::Commands,
                "Key bindings",
                state.input.clone(),
                self.key_rows(query),
            ),
            PaletteScope::Settings => (
                PickerKind::Commands,
                "Settings",
                state.input.clone(),
                self.setting_rows(query),
            ),
        };
        let selected = previous
            .and_then(|p| found.iter().position(|e| *e == p))
            .unwrap_or(0);
        *entries = found;
        if let UiOverlay::Picker(p) = &mut state.ui {
            p.kind = kind;
            title.clone_into(&mut p.title);
            p.query = shown;
            p.rows = rows;
            p.selected = selected;
            p.status = status;
        }
        self.overlay = Some(state);
        self.update_preview();
        self.bump();
    }

    /// File names for the palette's file list in a scene, where no index answers.
    pub(crate) fn set_palette_files(&mut self, rel_paths: &[&str]) {
        let found: Vec<PickerCandidate> = rel_paths
            .iter()
            .map(|rel| PickerCandidate {
                path: self.root.join(rel),
                rel_path: (*rel).to_owned(),
                score: 0,
            })
            .collect();
        if let Some(OverlayData::Palette { files, indexed, .. }) =
            self.overlay.as_mut().map(|s| &mut s.data)
        {
            *files = found;
            *indexed = true;
        }
        self.rebuild_palette(false);
    }

    /// No prefix: open buffers (most recently used first), then workspace files, then the
    /// commands the query matches.
    fn anything_rows(
        &self,
        query: &str,
        files: &[PickerCandidate],
        indexed: bool,
        scope: &PathScope,
    ) -> PaletteRows {
        let mut open: Vec<(i64, usize, PickerRow, BufferId)> = self
            .ws
            .recent_buffers()
            .into_iter()
            .enumerate()
            .filter_map(|(order, id)| {
                let doc = self.text_doc(id)?;
                if doc.path().is_none() && doc.text().len_bytes() == 0 {
                    return None;
                }
                let label = doc.path().map_or_else(|| doc.title(), |p| self.rel_path(p));
                if !scope.allows(&label) {
                    return None;
                }
                let (score, matched) = fuzzy_match(query, &label)?;
                let row = PickerRow {
                    label,
                    detail: if doc.is_modified() {
                        "unsaved".to_owned()
                    } else {
                        String::new()
                    },
                    category: "Open".to_owned(),
                    matched,
                    ..PickerRow::default()
                };
                Some((score, order, row, id))
            })
            .collect();
        if !query.is_empty() {
            open.sort_by_key(|(score, order, ..)| (-score, *order));
        }
        let commands: Vec<(PickerRow, PaletteEntry)> =
            if query.trim().chars().count() >= MIXED_COMMANDS_MIN_QUERY {
                let mut rows = self.every_command_row(query);
                rows.truncate(MIXED_COMMANDS);
                rows
            } else {
                Vec::new()
            };
        // A query that names a setting (`ligatures`, `font size`) lists it too.
        let settings: Vec<(PickerRow, &'static str)> =
            if query.trim().chars().count() >= MIXED_COMMANDS_MIN_QUERY {
                let mut rows = self.matching_settings(query, false);
                rows.truncate(MIXED_SETTINGS);
                rows
            } else {
                Vec::new()
            };
        // Until the index answers the new query, the previous answer is filtered by it.
        let file_limit = if commands.is_empty() && settings.is_empty() {
            PICKER_LIMIT
        } else {
            MIXED_FILES
        };
        let listed: Vec<(PickerRow, PathBuf)> = files
            .iter()
            .filter(|c| scope.allows(&c.rel_path))
            .filter(|c| !open.iter().any(|(_, _, row, _)| row.label == c.rel_path))
            .filter_map(|c| {
                let (_, matched) = fuzzy_match(query, &c.rel_path)?;
                let row = PickerRow {
                    label: c.rel_path.clone(),
                    matched,
                    ..PickerRow::default()
                };
                Some((row, c.path.clone()))
            })
            .take(file_limit)
            .collect();
        let mut status: Vec<String> = Vec::new();
        if !open.is_empty() {
            status.push(format!("{} open", open.len()));
        }
        if !indexed && !self.offline {
            status.push("indexing…".to_owned());
        } else if !self.opts.project {
            status.push("no folder open".to_owned());
        } else if !listed.is_empty() || open.is_empty() {
            status.push(format!("{} files", listed.len()));
        }
        if !commands.is_empty() {
            status.push(format!("{} commands", commands.len()));
        }
        if !settings.is_empty() {
            status.push(format!("{} settings", settings.len()));
        }
        let mut rows = Vec::new();
        let mut entries = Vec::new();
        for (_, _, row, id) in open {
            rows.push(row);
            entries.push(PaletteEntry::Buffer(id));
        }
        for (row, path) in listed {
            rows.push(row);
            entries.push(PaletteEntry::File(path));
        }
        for (row, entry) in commands {
            rows.push(row);
            entries.push(entry);
        }
        for (row, id) in settings {
            rows.push(row);
            entries.push(PaletteEntry::Setting(id));
        }
        (rows, entries, status.join(" · "))
    }

    /// [`Self::palette_rows`] and [`Self::application_rows`], best match first.
    fn every_command_row(&self, query: &str) -> Vec<(PickerRow, PaletteEntry)> {
        let commands = self.palette_rows(query).into_iter().map(|(row, command)| {
            let score = palette_match(query, &row.label).map_or(0, |(s, _)| s + 1);
            (score, row, PaletteEntry::Command(command))
        });
        let mut rows: Vec<_> = commands.collect();
        for new in self.application_rows(query) {
            let better = rows.iter().position(|(score, ..)| *score < new.0);
            let at = better.filter(|_| !query.trim().is_empty());
            rows.insert(at.unwrap_or(rows.len()), new);
        }
        rows.into_iter()
            .map(|(_, row, entry)| (row, entry))
            .collect()
    }

    /// `>`: every palette command, best match first, then the settings the query names.
    fn command_rows(&self, query: &str) -> PaletteRows {
        let (mut rows, mut entries): (Vec<PickerRow>, Vec<PaletteEntry>) =
            self.every_command_row(query).into_iter().unzip();
        if query.trim().chars().count() >= MIXED_COMMANDS_MIN_QUERY {
            for (row, id) in self.matching_settings(query, false) {
                rows.push(row);
                entries.push(PaletteEntry::Setting(id));
            }
        }
        let status = format!("{} items", rows.len());
        (rows, entries, status)
    }

    /// [`application_rows`], one row for each live module whose code can be edited, and the
    /// [`Self::panel_rows`].
    fn application_rows(&self, query: &str) -> Vec<(i64, PickerRow, PaletteEntry)> {
        let live = self.plugins.live_modules().into_iter().filter_map(|m| {
            let name = crate::live::bare(&m.name);
            application_row(
                query,
                &format!("Edit live module: {name}"),
                &format!("live edit {name}"),
                "live module code source",
                "Live",
                PaletteEntry::EditLive(m.name.clone()),
            )
        });
        let kept = self.plugins.active_plugins();
        let kept = kept.filter(|p| p.live().is_none() && self.plugins.lockfile().is_kept(&p.name));
        let kept = kept.filter_map(|p| {
            application_row(
                query,
                &format!("Edit kept module: {}", p.name),
                &format!("live edit {}", p.name),
                "live module plugin code source",
                "Plugin",
                PaletteEntry::EditLive(p.name.clone()),
            )
        });
        application_rows(query)
            .chain(live)
            .chain(kept)
            .chain(self.panel_rows(query))
            .collect()
    }

    /// One row for each panel: what can be done with it now. Closed ones come before other
    /// plugins that have a panel to open.
    fn panel_rows(&self, query: &str) -> Vec<(i64, PickerRow, PaletteEntry)> {
        let row = |verb: &str, detail: &str, words: &str, entry| {
            let (PaletteEntry::OpenPanel(plugin) | PaletteEntry::ClosePanel(plugin)) = &entry
            else {
                return None;
            };
            let name = crate::live::bare(plugin);
            let command = CommandId::OpenPluginPanel(plugin.clone());
            let opens = matches!(entry, PaletteEntry::OpenPanel(_));
            let hint = opens.then(|| self.shortcut_for(&command)).flatten();
            // The name can also come before the words.
            let (score, mut row, entry) = application_row(
                query,
                &format!("{verb} panel: {name}"),
                &format!("{detail} {name}"),
                &format!("{name} {words}"),
                "Panels",
                entry,
            )?;
            row.hint = hint.unwrap_or_default();
            Some((score, row, entry))
        };
        let open = self.open_panels();
        let closing = open.iter().cloned().filter_map(|plugin| {
            let words = "close hide panel dock";
            row(
                "Close",
                "panel close",
                words,
                PaletteEntry::ClosePanel(plugin),
            )
        });
        let words = "open show closed panel dock";
        let closed: Vec<_> = self
            .closed_panels
            .iter()
            .filter_map(|p| row("Open", "panel", words, PaletteEntry::OpenPanel(p.clone())))
            .collect();
        let least = closed.iter().map(|(score, ..)| *score).min();
        let others = self.plugins.active_plugins().filter(|p| {
            let shown = open.contains(&p.name) || self.is_closed(&p.name);
            !p.builtin && !shown && self.extension(&p.name).is_some()
        });
        let others = others.filter_map(|p| {
            let name = p.name.clone();
            let (score, row, entry) = row("Open", "panel", words, PaletteEntry::OpenPanel(name))?;
            Some((least.map_or(score, |least| score.min(least)), row, entry))
        });
        // Not every open panel is in view.
        let docked = open.iter().filter(|name| self.docked_view(name).is_some());
        let docked = docked.filter_map(|p| {
            let words = "show open panel tab front";
            row("Show", "panel", words, PaletteEntry::OpenPanel(p.clone()))
        });
        let docked = docked
            .map(|(score, row, entry)| (least.map_or(score, |least| score.min(least)), row, entry));
        let rows = closing.chain(closed.iter().cloned());
        rows.chain(others).chain(docked).collect()
    }

    /// `,`: every setting of the catalog with its live value, best match first.
    fn setting_rows(&self, query: &str) -> PaletteRows {
        let (rows, ids): (Vec<PickerRow>, Vec<&'static str>) =
            self.matching_settings(query, true).into_iter().unzip();
        let status = format!("{} settings", rows.len());
        let entries = ids.into_iter().map(PaletteEntry::Setting).collect();
        (rows, entries, status)
    }

    /// The settings `query` names, best first: the title, the `config.mr` field, the
    /// category, and the live value (`ON`, `14pt`). With `fuzzy`, a setting whose title
    /// only matches loosely is listed after the named ones.
    fn matching_settings(&self, query: &str, fuzzy: bool) -> Vec<(PickerRow, &'static str)> {
        let config = self.config.config();
        let mut scored: Vec<(i64, usize, PickerRow, &'static str)> = SETTINGS_CATALOG
            .iter()
            .enumerate()
            .filter_map(|(i, setting)| {
                let (score, matched) = setting_score(query, setting)
                    .map(|(score, ranges)| (score + NAMED_SETTING_BONUS, ranges))
                    .or_else(|| fuzzy.then(|| palette_match(query, setting.title)).flatten())?;
                let row = PickerRow {
                    label: setting.title.to_owned(),
                    detail: setting.mr_field.to_owned(),
                    hint: config.get_setting_display(setting.id),
                    category: setting.category.label().to_owned(),
                    matched,
                };
                Some((score, i, row, setting.id))
            })
            .collect();
        if !query.trim().is_empty() {
            scored.sort_by_key(|(score, i, ..)| (-score, *i));
        }
        scored
            .into_iter()
            .map(|(_, _, row, id)| (row, id))
            .collect()
    }

    /// The text buffer `@` and `:` describe: the one the palette opened over.
    fn palette_buffer(&self) -> Option<(BufferId, String)> {
        let id = self
            .source
            .filter(|id| self.text_doc(*id).is_some())
            .or_else(|| {
                let active = self.ws.active_buffer_id();
                self.text_doc(active).map(|_| active)
            })?;
        let doc = self.text_doc(id)?;
        let name = doc.path().map_or_else(|| doc.title(), |p| self.rel_path(p));
        Some((id, name))
    }

    /// `@`: the outline symbols of the current buffer, in document order until a query
    /// ranks them.
    fn symbol_rows(&self, query: &str) -> PaletteRows {
        let Some((buffer, name)) = self.palette_buffer() else {
            return (Vec::new(), Vec::new(), "no buffer".to_owned());
        };
        let symbols = self.buffer_symbols(buffer);
        let mut scored: Vec<(i64, usize, PickerRow, PaletteEntry)> = symbols
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let (score, matched) = fuzzy_match(query, &s.name)?;
                let row = PickerRow {
                    label: s.name.clone(),
                    // The file name last, so the row carries the file's icon.
                    detail: format!("line {} · {name}", s.line + 1),
                    category: symbol_kind(&s.kind).to_owned(),
                    matched,
                    ..PickerRow::default()
                };
                let entry = PaletteEntry::Line {
                    buffer,
                    line: s.line,
                    col: 0,
                };
                Some((score, i, row, entry))
            })
            .collect();
        if !query.is_empty() {
            scored.sort_by_key(|(score, i, ..)| (-score, *i));
        }
        let status = if symbols.is_empty() {
            format!("no symbols in {name}")
        } else {
            format!("{} of {} symbols", scored.len(), symbols.len())
        };
        let (rows, entries) = scored.into_iter().map(|(_, _, r, e)| (r, e)).unzip();
        (rows, entries, status)
    }

    /// `:`: `:42` or `:42:7` jumps to a line (and column) of the current buffer.
    fn line_rows(&self, query: &str) -> PaletteRows {
        let Some((buffer, name)) = self.palette_buffer() else {
            return (Vec::new(), Vec::new(), "no buffer".to_owned());
        };
        let count = self
            .text_doc(buffer)
            .map_or(1, |d| d.text().line_count().max(1));
        let mut parts = query.trim().splitn(2, ':');
        let number = |part: Option<&str>| part.and_then(|n| n.trim().parse::<usize>().ok());
        let Some(line) = number(parts.next()).filter(|n| *n >= 1) else {
            return (
                Vec::new(),
                Vec::new(),
                format!("type a line number, 1–{count}"),
            );
        };
        let line = line.min(count);
        let col = number(parts.next()).unwrap_or(1).max(1);
        let row = PickerRow {
            label: format!("Go to line {line}"),
            detail: name,
            ..PickerRow::default()
        };
        let entry = PaletteEntry::Line {
            buffer,
            line: line - 1,
            col: col - 1,
        };
        (vec![row], vec![entry], format!("of {count} lines"))
    }

    /// `?`: every binding of the active keymap home with its chord, searchable by what it
    /// does, by its keys, or by its group.
    fn key_rows(&self, query: &str) -> PaletteRows {
        let keymap = self.ws.keymap();
        let bindings = keymap.bindings_summary();
        let total = bindings.len();
        let mut scored: Vec<(i64, usize, PickerRow, PaletteEntry)> = bindings
            .into_iter()
            .enumerate()
            .filter_map(|(i, b)| {
                let name = b.command.name();
                let label = if b.description.is_empty() {
                    name.clone()
                } else {
                    b.description
                };
                let (score, matched) = palette_match(query, &label)
                    .map(|(s, r)| (s + 2, r))
                    .or_else(|| palette_match(query, &b.chord).map(|(s, _)| (s + 1, Vec::new())))
                    .or_else(|| palette_match(query, &b.group).map(|(s, _)| (s, Vec::new())))
                    .or_else(|| {
                        let owner = palette_match(query, b.owner.as_deref()?);
                        owner.map(|(s, _)| (s, Vec::new()))
                    })?;
                let row = PickerRow {
                    label,
                    // Whoever took a key has to stand behind it.
                    detail: match b.owner {
                        Some(owner) => format!("{name} · {owner}"),
                        None => name,
                    },
                    hint: b.chord,
                    category: b.group,
                    matched,
                };
                Some((score, i, row, PaletteEntry::Command(b.command)))
            })
            .collect();
        if !query.trim().is_empty() {
            scored.sort_by_key(|(score, i, ..)| (-score, *i));
        }
        let status = format!(
            "{} of {total} keys · {}",
            scored.len(),
            keymap.preset().label()
        );
        let (rows, entries) = scored.into_iter().map(|(_, _, r, e)| (r, e)).unzip();
        (rows, entries, status)
    }

    // ----- the live preview -----------------------------------------------------------

    /// Shows the selected row in the preview pane: an open buffer straight away, a
    /// workspace file once the services have loaded it off the UI thread.
    fn update_preview(&mut self) {
        let Some(state) = self.overlay.as_ref() else {
            return;
        };
        let target = match &state.data {
            OverlayData::Palette { entries, .. } => entries.get(state.selected()).cloned(),
            OverlayData::PluginPicker { items, matches, .. } => matches
                .get(state.selected())
                .and_then(|&i| items.get(i))
                .filter(|n| n.value > 0)
                .map(|n| BufferId(n.value as u64))
                .filter(|id| self.ws.buffer(*id).is_some())
                .map(PaletteEntry::Buffer),
            OverlayData::Buffers(ids) => ids
                .get(state.selected())
                .map(|id| PaletteEntry::Buffer(*id)),
            _ => return,
        };
        let revision = |id: &BufferId| self.ws.buffer(*id).map_or(0, |b| b.revision().0);
        let key = match &target {
            Some(PaletteEntry::File(path)) => Some(format!("file:{}", path.display())),
            Some(PaletteEntry::Buffer(id)) => Some(format!("buffer:{}:{}", id.0, revision(id))),
            Some(PaletteEntry::Line { buffer, line, .. }) => {
                Some(format!("line:{}:{}:{line}", buffer.0, revision(buffer)))
            }
            _ => None,
        };
        if key.is_some() && state.preview_key == key {
            return;
        }
        let mut preview = None;
        let mut request = None;
        match target {
            Some(PaletteEntry::Buffer(id)) => preview = self.buffer_preview(id, None),
            Some(PaletteEntry::Line { buffer, line, .. }) => {
                preview = self.buffer_preview(buffer, Some(line));
            }
            Some(PaletteEntry::File(path)) => {
                if let Some(id) = self.buffer_for_path(&path) {
                    preview = self.buffer_preview(id, None);
                } else if !self.offline {
                    let rel = self.rel_path(&path);
                    request = Some(self.hub.request_file_preview(&rel, PREVIEW_LINES));
                }
            }
            _ => {}
        }
        let Some(state) = self.overlay.as_mut() else {
            return;
        };
        state.preview_key = key;
        state.preview_request = request;
        // While a file loads, the previous preview stays instead of flashing empty.
        if request.is_none()
            && let UiOverlay::Picker(p) = &mut state.ui
        {
            p.preview = preview;
        }
    }

    /// A preview of an open buffer: from the top, or around `focus` with that line marked.
    fn buffer_preview(&mut self, id: BufferId, focus: Option<usize>) -> Option<PalettePreview> {
        let buffer = self.ws.buffer(id)?;
        let text = buffer.text()?;
        let count = text.line_count();
        let focus = focus.map(|l| l.min(count.saturating_sub(1)));
        let first = focus.map_or(0, |l| l.saturating_sub(PREVIEW_CONTEXT));
        let last = (first + PREVIEW_LINES).min(count);
        let lines: Vec<String> = (first..last)
            .map(|l| text.line_text_without_newline(LineIdx(l)).to_string())
            .collect();
        let doc = buffer.as_text_document();
        let language = doc.map_or(LanguageId::Plain, |d| d.language());
        let title = doc
            .and_then(|d| d.path())
            .map_or_else(|| buffer.title(), |p| self.rel_path(p));
        let engine = self.preview_syntax.get_or_insert_with(SyntaxEngine::new);
        let spans = snippet_spans(engine, language, &lines);
        Some(PalettePreview {
            title,
            lines: preview_lines(lines, &spans),
            focus: focus.map(|l| l - first),
            first_line: first + 1,
        })
    }

    /// Puts a loaded file preview on screen when it still answers the selected row.
    pub(crate) fn poll_file_preview(&mut self) {
        let Some(reply) = self.hub.poll_file_preview() else {
            return;
        };
        let Some(state) = self.overlay.as_mut() else {
            return;
        };
        if state.preview_request != Some(reply.request_id) {
            return;
        }
        state.preview_request = None;
        if let UiOverlay::Picker(p) = &mut state.ui {
            p.preview = reply.result.ok().map(file_preview);
        }
        self.bump();
    }

    /// The mode whose bindings the palette shows: the mode the editor is in, or the
    /// keymap home's resting mode while a prompt is open.
    fn palette_mode(&self) -> Mode {
        match self.ws.mode() {
            Mode::CommandLine => self.ws.resting_mode(),
            m => m,
        }
    }

    /// The live shortcut of `cmd` in the active keymap home, if any.
    pub(crate) fn shortcut_for(&self, cmd: &CommandId) -> Option<String> {
        let km = self.ws.keymap();
        let mode = self.palette_mode();
        let variants: Vec<CommandId> = match cmd {
            CommandId::OpenPluginBuffer(name) | CommandId::OpenPluginPanel(name) => {
                let dotted = name.replace('_', ".");
                vec![
                    CommandId::OpenPluginBuffer(name.clone()),
                    CommandId::OpenPluginBuffer(dotted.clone()),
                    CommandId::OpenPluginPanel(name.clone()),
                    CommandId::OpenPluginPanel(dotted),
                ]
            }
            other => vec![other.clone()],
        };
        let keys = variants.into_iter().find_map(|c| {
            km.binding_for(mode, c.clone())
                .or_else(|| km.binding_for(self.ws.resting_mode(), c))
        })?;
        // Emacs-style homes write the leader as `SPC`, as Doom's own docs do.
        Some(if km.preset().uses_meta_notation() {
            keys.split(' ')
                .map(|k| if k == "space" { "SPC" } else { k })
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            keys
        })
    }

    /// Command palette rows for `query`, best match first: every palette command plus the
    /// built-in plugin views, with their category and live shortcut.
    pub(crate) fn palette_rows(&self, query: &str) -> Vec<(PickerRow, CommandId)> {
        let mut entries: Vec<(CommandId, String)> = CommandId::all_palette_commands()
            .iter()
            .filter(|c| **c != CommandId::ChangeZeile || self.live_ui().is_some())
            .map(|c| {
                let d = c.description();
                (c.clone(), if d.is_empty() { c.name() } else { d })
            })
            .collect();
        entries.extend(
            plugin_palette_entries()
                .into_iter()
                .map(|(c, label)| (c, label.to_owned())),
        );
        self.extend_palette(&mut entries);
        let mut scored: Vec<(i64, usize, PickerRow, CommandId)> = entries
            .into_iter()
            .enumerate()
            .filter_map(|(i, (cmd, label))| {
                let name = cmd.name();
                let (score, matched) = palette_match(query, &label)
                    .map(|(s, r)| (s + 1, r))
                    .or_else(|| palette_match(query, &name).map(|(s, _)| (s, Vec::new())))?;
                let row = PickerRow {
                    label,
                    detail: name,
                    hint: match cmd {
                        // The window's own chord, which no keymap holds.
                        CommandId::ChangeZeile => zeile_ui_rune::LIVE_ASK_KEYS.to_owned(),
                        _ => self.shortcut_for(&cmd).unwrap_or_default(),
                    },
                    category: cmd.category().to_owned(),
                    matched,
                };
                Some((score, i, row, cmd))
            })
            .collect();
        if !query.trim().is_empty() {
            scored.sort_by_key(|(s, i, ..)| (-s, *i));
        }
        scored.into_iter().map(|(_, _, r, c)| (r, c)).collect()
    }

    fn set_choice_rows(&mut self, (indices, rows): (Vec<usize>, Vec<PickerRow>)) {
        if let Some(OverlayState {
            data:
                OverlayData::SandboxPicker { matches, .. }
                | OverlayData::PluginPicker { matches, .. }
                | OverlayData::ToolPicker { matches, .. },
            ui: UiOverlay::Picker(p),
            ..
        }) = &mut self.overlay
        {
            *matches = indices;
            p.rows = rows;
            p.selected = 0;
            p.status = format!("{} items", p.rows.len());
        }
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
        let Some(state) = self.overlay.as_mut() else {
            return;
        };
        if state.request != Some(request) {
            return;
        }
        let OverlayData::Palette { files, indexed, .. } = &mut state.data else {
            return;
        };
        *files = candidates;
        *indexed = true;
        self.rebuild_palette(true);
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
                    s.status = if let Some(title) = &state.scope_title {
                        format!("{title} · {} matches in filtered paths", rows.len())
                    } else {
                        format!("{} matches", rows.len())
                    };
                    s.rows = rows;
                    s.selected = 0;
                }
                state.data = OverlayData::Search(hits);
            }
            Err(e) => state.set_status(e),
        }
    }

    // ----- picking -------------------------------------------------------------------

    /// Moves the selection to overlay row `index`, as the arrow keys do.
    pub(crate) fn overlay_select(&mut self, index: usize) {
        if let Some(state) = self.overlay.as_mut() {
            state.select(index);
            self.update_preview();
            self.bump();
        }
    }

    /// What palette row `index` opens or runs, with every argument.
    pub(crate) fn overlay_row_action(&self, index: usize) -> String {
        match self.overlay.as_ref().map(|state| &state.data) {
            Some(OverlayData::Palette { entries, .. }) => entries
                .get(index)
                .map_or_else(String::new, |entry| format!("{entry:?}")),
            _ => String::new(),
        }
    }

    /// Activates overlay row `index` and closes the overlay.
    pub(crate) fn overlay_pick(&mut self, index: usize) {
        let Some(state) = self.overlay.take() else {
            return;
        };
        if let Some((name, hash)) = &state.design_owner
            && !self
                .plugins
                .plugin(name)
                .is_some_and(|p| p.is_runnable() && p.sha256 == *hash)
        {
            if let OverlayData::Themes { original, .. } = &state.data {
                self.set_theme(original);
            }
            self.status(Severity::Warning, "Plugin changed. Open the picker again.");
            self.bump();
            return;
        }
        if state.sandbox() {
            self.status(
                Severity::Info,
                "Sandbox · selection left your settings unchanged",
            );
            self.bump();
            return;
        }
        match state.data {
            OverlayData::Palette { entries, .. } => match entries.get(index) {
                Some(PaletteEntry::File(path)) => {
                    self.close_canvases();
                    if let Err(e) = self.open_user_path(path) {
                        self.status(Severity::Error, e);
                    }
                }
                Some(PaletteEntry::Buffer(id)) => {
                    self.close_canvases();
                    self.show_text_buffer(*id);
                    self.start = None;
                }
                Some(PaletteEntry::Command(cmd)) => self.run_command(cmd.clone()),
                Some(PaletteEntry::Line { buffer, line, col }) => {
                    self.close_canvases();
                    self.show_text_buffer(*buffer);
                    self.goto(*line, *col);
                    self.start = None;
                }
                Some(PaletteEntry::Setting(id)) => self.pick_setting(id),
                Some(PaletteEntry::ShortcutGuide) => self.shortcuts_requested = true,
                Some(PaletteEntry::Browse(dialog)) => self.open_dialog = Some(*dialog),
                #[cfg(target_os = "macos")]
                Some(PaletteEntry::CheckUpdates) => {
                    if self.opts.system {
                        zeile_app::check_mac_updates();
                    }
                }
                Some(PaletteEntry::NewAgentThread) => self.start_studio_draft(),
                Some(PaletteEntry::EditLive(name)) => {
                    self.edit_live(Some(name));
                }
                Some(PaletteEntry::ClosePanel(name)) => self.close_panel(name),
                Some(PaletteEntry::OpenPanel(name)) => self.open_panel(name),
                Some(PaletteEntry::Environments) => self.open_environments(),
                #[cfg(target_os = "macos")]
                Some(PaletteEntry::InstallCli) if self.opts.system => zeile_app::install_mac_cli(),
                #[cfg(target_os = "macos")]
                Some(PaletteEntry::InstallCli) => {}
                None => {}
            },
            OverlayData::Search(hits) => {
                if let Some(hit) = hits.get(index) {
                    self.close_canvases();
                    match self.open_path(&hit.path) {
                        Ok(_) => self.goto(hit.line, hit.col),
                        Err(e) => self.status(Severity::Error, e),
                    }
                }
            }
            OverlayData::ToolPicker {
                surface,
                generation,
                choices,
                matches,
            } => {
                if let Some(choice) = matches.get(index).and_then(|i| choices.get(*i)) {
                    self.apply_tool_choice(surface, generation, choice);
                }
            }
            OverlayData::SandboxPicker {
                key,
                items,
                matches,
            } => {
                if self.plugin_draft() == Some(key)
                    && self.authoring.preview(key).is_some_and(|p| p.key == key)
                    && let Some(action) = matches
                        .get(index)
                        .and_then(|&i| items.get(i))
                        .and_then(|n| n.action.clone())
                {
                    self.preview_action(action);
                } else {
                    self.status(Severity::Info, "Preview changed. Try this picker again.");
                }
            }
            OverlayData::PluginPicker {
                plugin,
                hash,
                items,
                matches,
            } => {
                if !self
                    .plugins
                    .plugin(&plugin)
                    .is_some_and(|p| p.is_runnable() && p.sha256 == hash)
                {
                    self.status(Severity::Warning, "Plugin changed. Open the picker again.");
                } else if let Some(action) = matches
                    .get(index)
                    .and_then(|&i| items.get(i))
                    .and_then(|n| n.action.clone())
                {
                    self.start = None;
                    self.plugin_action(&plugin, action);
                }
            }
            OverlayData::Buffers(ids) => {
                if let Some(id) = ids.get(index).copied() {
                    if let Some(p) = self.pane_showing(id) {
                        self.ws.focus_pane(p);
                    } else {
                        self.ws.show_buffer(id);
                    }
                    self.start = None;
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
            OverlayData::Themes { ids, original, .. } => match ids
                .get(index)
                .filter(|_| matches!(&state.ui, UiOverlay::ThemePicker(p) if p.visible(index)))
            {
                // Picked from the Config Studio, the theme is a setting: it goes into
                // `config.mr` and the studio stays open underneath.
                Some(id) if self.config_studio.view.is_some() && self.set_theme(id) => {
                    self.persist_theme_pick(&original);
                }
                Some(id) if self.set_theme(id) => {
                    self.chosen_theme = Some(self.theme_id.clone());
                    let name = self.theme_name();
                    self.status(Severity::Info, format!("Theme: {name}"));
                }
                _ => {
                    self.set_theme(&original);
                }
            },
            OverlayData::Keymaps(presets) => {
                if let Some(p) = presets.get(index) {
                    self.switch_keymap(*p);
                }
            }
            OverlayData::Environments(_) => {
                self.overlay = Some(state);
                self.launch_environment(index);
            }
            OverlayData::EnvironmentImport { .. } => {
                self.overlay = Some(state);
            }
        }
        self.note_focus();
        self.bump();
    }

    /// A setting row of the palette: a toggle flips at once (written to `config.mr`, applied,
    /// and confirmed by a toast); anything else opens the Config Studio on that setting.
    fn pick_setting(&mut self, id: &str) {
        match setting_descriptor(id).map(|d| d.control) {
            Some(SettingControl::Toggle) => {
                self.toggle_setting(id);
            }
            Some(_) => self.open_settings(Some(id)),
            None => {}
        }
    }

    /// Runs the open prompt with its input and closes it. A blank plugin response keeps
    /// the prompt open.
    fn submit_prompt(&mut self) {
        let Some(state) = self.overlay.as_ref() else {
            return;
        };
        let input = state.query();
        let OverlayData::Prompt(action) = &state.data else {
            return;
        };
        if matches!(action, PromptAction::PluginText { .. }) && input.trim().is_empty() {
            self.status(Severity::Warning, "Type something first, or press Esc");
            return;
        }
        let action = action.clone();
        self.overlay = None;
        match action {
            PromptAction::InstallCopy(buffer, revision) => {
                if let Err(message) = self.install_copy((buffer, revision), input.trim()) {
                    self.status(Severity::Error, message);
                }
            }
            PromptAction::Rename {
                buffer,
                revision,
                pos,
            } => self.rename_at(buffer, revision, pos, &input),
            PromptAction::PluginText {
                plugin,
                hash,
                generation,
                action,
            } => {
                if self.plugins.plugin(&plugin).is_some_and(|p| {
                    p.is_runnable()
                        && !p.has_pending_reload()
                        && p.generation == generation
                        && p.sha256 == hash
                }) {
                    self.dispatch_plugin_action(&plugin, action.with_text(input.trim()));
                } else {
                    self.status(Severity::Warning, "Plugin changed. Input discarded.");
                }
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

    /// The identifier before the insertion point (the selection head in Insert mode), as
    /// its byte range in `buffer` and its text.
    fn word_before_caret(&self, buffer: BufferId) -> Option<(ByteOffset, ByteOffset, String)> {
        let text = self.text_doc(buffer)?.text();
        let sel = self.ws.active_pane().selections.primary();
        let cursor = if self.ws.mode() == Mode::Insert {
            sel.head
        } else {
            sel.cursor(text)
        };
        let (line, col) = text.line_col_bytes(cursor);
        let line_text = text.line_text_without_newline(line);
        let before = &line_text[..col.min(line_text.len())];
        let word = before
            .char_indices()
            .rev()
            .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
            .last()
            .map_or(before.len(), |(i, _)| i);
        let start = ByteOffset(cursor.0 - (col - word));
        Some((start, cursor, before[word..].to_owned()))
    }

    /// Shows the active language plugin's completions for the identifier before the caret.
    /// False when no plugin offers a match at the current revision, so the language server
    /// can answer instead.
    pub(crate) fn complete_with_plugin(&mut self) -> bool {
        let buffer = self.ws.active_buffer_id();
        if self.source != Some(buffer) {
            return false;
        }
        let Some(revision) = self.text_doc(buffer).map(|d| d.revision()) else {
            return false;
        };
        let Some((_, _, prefix)) = self.word_before_caret(buffer) else {
            return false;
        };
        let items: Vec<LspCompletionItem> = self
            .plugin_completions(buffer, &prefix)
            .into_iter()
            .map(|c| LspCompletionItem {
                insert_text: c.insert_text().to_owned(),
                label: c.label,
                detail: (!c.detail.is_empty()).then_some(c.detail),
                kind: c.kind,
                text_edit: None,
                additional_text_edits: Vec::new(),
            })
            .collect();
        if items.is_empty() {
            return false;
        }
        self.set_overlay(OverlayState::completion(items, buffer, revision));
        true
    }

    /// Replaces the word before the insertion point (the selection head in Insert mode) with
    /// `insert`.
    fn insert_completion(&mut self, buffer: BufferId, insert: &str) {
        let Some((start, cursor, _)) = self.word_before_caret(buffer) else {
            return;
        };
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

    // ----- native environments chooser & bundle import -------------------------------

    /// Opens the native environments chooser listing the 5 presets and any saved profiles,
    /// with a live static permission summary for the selected entry.
    pub(crate) fn open_environments(&mut self) {
        let paths = crate::environments::EnvPaths::from_controller(&self.opts);
        let (rows, targets, status) = crate::environments::chooser_entries(paths.as_ref());
        self.set_overlay(OverlayState::new(
            UiOverlay::EnvironmentChooser(EnvironmentChooserOverlay {
                gallery_pending: false,
                rows,
                selected: 0,
                status,
            }),
            OverlayData::Environments(targets),
        ));
    }

    /// Fetch only on request. Reuse an in-flight check if the chooser reopened.
    pub(crate) fn browse_gallery(&mut self) {
        let Some(state) = self.overlay.as_mut() else {
            return;
        };
        let UiOverlay::EnvironmentChooser(ui) = &mut state.ui else {
            return;
        };
        if ui
            .rows
            .first()
            .is_some_and(|r| r.preview.origin == "gallery")
        {
            self.open_environments();
            return;
        }
        let online = self.opts.system && !self.offline;
        if self.gallery_job.is_none() {
            match crate::gallery::GalleryJob::start(online, self.waker.clone()) {
                Ok(job) => self.gallery_job = Some(job),
                Err(e) => return self.status(Severity::Error, e),
            }
        }
        ui.gallery_pending = true;
        ui.status = "Checking gallery…".into();
        self.poll_gallery();
        self.bump();
    }

    pub(crate) fn poll_gallery(&mut self) {
        let Some(reply) = self.gallery_job.as_ref().and_then(|job| job.poll()) else {
            return;
        };
        self.gallery_job = None;
        let Some(state) = self.overlay.as_mut() else {
            return;
        };
        let UiOverlay::EnvironmentChooser(ui) = &mut state.ui else {
            return;
        };
        if !std::mem::take(&mut ui.gallery_pending) {
            return;
        }
        match reply {
            Ok((entries, origin)) => {
                let paths = crate::environments::EnvPaths::from_controller(&self.opts);
                let (mut rows, targets): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
                for row in &mut rows {
                    row.has_profile =
                        crate::environments::profile_exists(paths.as_ref(), &row.name);
                    if row.has_profile {
                        row.badge = "Already saved".into();
                    }
                }
                ui.rows = rows;
                ui.selected = 0;
                ui.status = origin.into();
                state.data = OverlayData::Environments(targets);
            }
            Err(e) => ui.status = e,
        }
        self.bump();
    }

    pub(crate) fn select_environment(&mut self, index: usize) {
        if let Some(state) = self.overlay.as_mut()
            && matches!(state.data, OverlayData::Environments(_))
        {
            state.select(index);
            self.bump();
        }
    }

    // A delayed click on Launch must never install a profile that replaced that row.
    pub(crate) fn choose_environment_button(
        &mut self,
        launch: Option<usize>,
        install: Option<&str>,
    ) {
        let Some(UiOverlay::EnvironmentChooser(ui)) = self.overlay_ui() else {
            return;
        };
        let Some(row) = ui.rows.get(ui.selected) else {
            return;
        };
        let current = if row.preview.origin == "gallery" {
            install == Some(row.name.as_str())
        } else {
            launch == Some(ui.selected)
        };
        if current {
            self.launch_environment(ui.selected);
        }
    }

    /// Launches row `index` of the environments chooser in an isolated window without
    /// modifying the user's own configuration.
    pub(crate) fn launch_environment(&mut self, index: usize) {
        if matches!(self.overlay_ui(),Some(UiOverlay::EnvironmentChooser(ui)) if ui.gallery_pending)
        {
            return;
        }
        let target = match self.overlay.as_ref().map(|s| &s.data) {
            Some(OverlayData::Environments(targets)) => targets.get(index).cloned(),
            _ => None,
        };
        let Some(target) = target else {
            return;
        };
        let Some(paths) = crate::environments::EnvPaths::from_controller(&self.opts) else {
            self.status(
                Severity::Warning,
                "No config directory available to create an isolated environment profile",
            );
            return;
        };
        if let crate::environments::ChooserTarget::Gallery(bundle) = target {
            let Some(UiOverlay::EnvironmentChooser(ui)) = self.overlay_ui() else {
                return;
            };
            let Some(row) = ui.rows.get(index).filter(|r| {
                r.name == bundle.name && r.preview.error.is_none() && ui.selected == index
            }) else {
                return;
            };
            let exists = crate::environments::profile_exists(Some(&paths), &bundle.name);
            self.set_overlay(OverlayState::new(
                UiOverlay::EnvironmentImport(EnvironmentImportOverlay {
                    source_path: format!("Zeile gallery · {}", ui.status),
                    profile_name: bundle.name.clone(),
                    name_exists: exists,
                    preview: Some(Box::new(row.preview.clone())),
                    ..Default::default()
                }),
                OverlayData::EnvironmentImport {
                    path: None,
                    bundle: Some(*bundle),
                },
            ));
            if !exists {
                self.environment_import_confirm(false);
            }
            return;
        }
        match crate::environments::prepare_launch_target(&paths, &target).and_then(|prepared| {
            let spawned = crate::environments::spawn_isolated_window(
                &prepared,
                &self.root,
                self.opts.system,
            )?;
            Ok((prepared, spawned))
        }) {
            Ok((prepared, spawned)) => {
                let msg = format!(
                    "Launched environment `{}` in an isolated window. Your config is untouched.",
                    prepared.name
                );
                self.last_env_launch =
                    Some(crate::controller::EnvLaunchRecord { prepared, spawned });
                self.overlay = None;
                self.status(Severity::Info, msg);
            }
            Err(e) => {
                self.status(
                    Severity::Error,
                    format!("Could not launch environment: {e}"),
                );
            }
        }
    }

    /// Opens the static confirmation screen for a local `.zeile-env.json` bundle.
    /// Never executes bundled plugin code or writes to disk.
    pub(crate) fn open_environment_import(&mut self, path: &Path) {
        let path = path.to_path_buf();
        let display = self.rel_path(&path);
        let paths = crate::environments::EnvPaths::from_controller(&self.opts);
        match crate::environments::inspect_bundle_file(paths.as_ref(), &path) {
            Ok((bundle, preview)) => {
                let profile_name = bundle.name.clone();
                let name_exists =
                    crate::environments::profile_exists(paths.as_ref(), &profile_name);
                self.set_overlay(OverlayState::new(
                    UiOverlay::EnvironmentImport(EnvironmentImportOverlay {
                        source_path: display,
                        profile_name,
                        name_exists,
                        name_error: None,
                        error: None,
                        preview: Some(Box::new(preview)),
                    }),
                    OverlayData::EnvironmentImport {
                        path: Some(path),
                        bundle: Some(bundle),
                    },
                ));
            }
            Err(err) => {
                self.set_overlay(OverlayState::new(
                    UiOverlay::EnvironmentImport(EnvironmentImportOverlay {
                        source_path: display,
                        profile_name: String::new(),
                        name_exists: false,
                        name_error: None,
                        error: Some(err),
                        preview: None,
                    }),
                    OverlayData::EnvironmentImport {
                        path: Some(path),
                        bundle: None,
                    },
                ));
            }
        }
    }

    /// Re-validates the editable profile name in the bundle confirmation screen.
    fn sync_environment_import_name(&mut self) {
        let paths = crate::environments::EnvPaths::from_controller(&self.opts);
        let Some(OverlayState {
            ui: UiOverlay::EnvironmentImport(ui),
            ..
        }) = self.overlay.as_mut()
        else {
            return;
        };
        let trimmed = ui.profile_name.trim().to_ascii_lowercase();
        match crate::environments::validate_env_name(&trimmed) {
            Ok(()) => {
                ui.name_error = None;
                ui.name_exists = crate::environments::profile_exists(paths.as_ref(), &trimmed);
            }
            Err(e) => {
                ui.name_error = Some(e);
                ui.name_exists = false;
            }
        }
    }

    /// Confirms importing the previewed `.zeile-env.json` bundle into an isolated profile,
    /// optionally launching it in an isolated window. Refuses to overwrite existing profiles
    /// or the user's own config.
    pub(crate) fn environment_import_confirm(&mut self, launch: bool) {
        let (bundle, profile_name) = match self.overlay.as_ref() {
            Some(OverlayState {
                ui: UiOverlay::EnvironmentImport(ui),
                data:
                    OverlayData::EnvironmentImport {
                        bundle: Some(b), ..
                    },
                ..
            }) if ui.error.is_none() => (b.clone(), ui.profile_name.trim().to_ascii_lowercase()),
            _ => return,
        };
        if let Err(e) = crate::environments::validate_env_name(&profile_name) {
            self.sync_environment_import_name();
            self.status(Severity::Warning, e);
            return;
        }
        let Some(paths) = crate::environments::EnvPaths::from_controller(&self.opts) else {
            self.status(
                Severity::Warning,
                "No config directory available to import this environment profile",
            );
            return;
        };
        if crate::environments::profile_exists(Some(&paths), &profile_name) {
            self.sync_environment_import_name();
            self.status(
                Severity::Warning,
                format!("Profile `{profile_name}` already exists; choose a different name"),
            );
            return;
        }
        let prepared =
            match crate::environments::import_bundle_profile(&paths, &bundle, &profile_name) {
                Ok(p) => p,
                Err(e) => {
                    self.status(Severity::Error, format!("Import failed: {e}"));
                    return;
                }
            };
        if launch {
            match crate::environments::spawn_isolated_window(
                &prepared,
                &self.root,
                self.opts.system,
            ) {
                Ok(spawned) => {
                    let msg = format!(
                        "Imported and launched `{}` in an isolated window. Your config is untouched.",
                        prepared.name
                    );
                    self.last_env_launch =
                        Some(crate::controller::EnvLaunchRecord { prepared, spawned });
                    self.overlay = None;
                    self.status(Severity::Info, msg);
                }
                Err(e) => {
                    self.overlay = None;
                    self.status(
                        Severity::Error,
                        format!(
                            "Imported `{}` but could not launch window: {e}",
                            prepared.name
                        ),
                    );
                }
            }
        } else {
            let name = prepared.name;
            self.overlay = None;
            self.status(
                Severity::Info,
                format!("Imported profile `{name}`. Nothing ran and your config is untouched."),
            );
        }
    }

    /// Leaves the bundle confirmation screen and opens the `.zeile-env.json` file as an
    /// ordinary raw JSON buffer.
    pub(crate) fn environment_import_open_raw(&mut self) {
        let path = match self.overlay.take() {
            Some(OverlayState {
                data:
                    OverlayData::EnvironmentImport {
                        path: None,
                        bundle: Some(bundle),
                    },
                ..
            }) => {
                self.open_scratch(
                    "gallery.zeile-env.json",
                    &bundle.to_json(),
                    LanguageId::Json,
                );
                return;
            }
            Some(OverlayState {
                data:
                    OverlayData::EnvironmentImport {
                        path: Some(path), ..
                    },
                ..
            }) => path,
            other => {
                self.overlay = other;
                return;
            }
        };
        self.close_canvases();
        if let Err(e) = self.open_path(&path) {
            self.status(Severity::Error, e);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn mac_cli_installer_is_searchable() {
    assert!(
        application_rows("check for updates")
            .any(|(_, _, e)| matches!(e, PaletteEntry::CheckUpdates))
    );
    assert!(
        application_rows("keyboard shortcuts")
            .any(|(_, _, e)| matches!(e, PaletteEntry::ShortcutGuide))
    );
    for query in ["install cli", "install zeile", "install_cli"] {
        assert!(
            application_rows(query).any(|(_, _, entry)| matches!(entry, PaletteEntry::InstallCli))
        );
    }
}

/// Native actions that aren't editor key bindings.
fn application_rows(query: &str) -> impl Iterator<Item = (i64, PickerRow, PaletteEntry)> + '_ {
    [
        (
            "Keyboard shortcuts",
            "keyboard_shortcuts",
            "shortcut guide cheat sheet learn keys",
            "Help",
            PaletteEntry::ShortcutGuide,
        ),
        (
            "Open file…",
            "open_file_dialog",
            "browse choose file finder",
            "File",
            PaletteEntry::Browse(OpenDialog::Files),
        ),
        (
            "Open folder…",
            "open_folder_dialog",
            "browse choose folder directory project workspace",
            "File",
            PaletteEntry::Browse(OpenDialog::Folder),
        ),
        #[cfg(target_os = "macos")]
        (
            "Check for Updates…",
            "check_updates",
            "check for updates download upgrade homebrew",
            "Application",
            PaletteEntry::CheckUpdates,
        ),
        (
            "New agent thread",
            "agent-new",
            "Agent Studio new thread",
            "Agents",
            PaletteEntry::NewAgentThread,
        ),
        (
            "Choose environment",
            "open_environments",
            "environments",
            "Environment",
            PaletteEntry::Environments,
        ),
        #[cfg(target_os = "macos")]
        (
            "Install zeile Command in PATH…",
            "install_cli",
            "install cli shell command",
            "Application",
            PaletteEntry::InstallCli,
        ),
    ]
    .into_iter()
    .filter_map(move |(label, detail, alias, category, entry)| {
        application_row(query, label, detail, alias, category, entry)
    })
}

/// A row that is no command, if `query` names it.
fn application_row(
    query: &str,
    label: &str,
    detail: &str,
    alias: &str,
    category: &str,
    entry: PaletteEntry,
) -> Option<(i64, PickerRow, PaletteEntry)> {
    let (score, matched) = palette_match(query, label)
        .map(|(s, r)| (s + 1, r))
        .or_else(|| palette_match(query, alias).map(|(s, _)| (s, Vec::new())))
        .or_else(|| palette_match(query, detail).map(|(s, _)| (s, Vec::new())))?;
    Some((
        score,
        PickerRow {
            label: label.to_owned(),
            detail: detail.to_owned(),
            category: category.to_owned(),
            matched,
            ..PickerRow::default()
        },
        entry,
    ))
}
