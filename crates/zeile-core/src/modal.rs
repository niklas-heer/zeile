//! Helix-first modal engine: modes, keys, the command registry, the keymap
//! trie, and `Workspace::execute_command`.
//!
//! Every user action is a [`CommandId`]. Keys resolve to commands through a
//! [`Keymap`]; the UI, plugins, and tests can also call
//! [`Workspace::execute_command`] directly. Commands that need the host (file
//! pickers, LSP, plugins) return [`CommandOutcome::Host`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::document::{DiskState, DocumentText, LanguageId, normalize_path};
use crate::pos::{
    Affinity, BufferId, ByteOffset, LineIdx, PaneId, Revision, SelectionRange, SelectionSet,
};
use crate::transaction::{ChangeSet, Edit, Transaction, TransactionError};
use crate::workspace::{
    BufferKind, CommandLineState, Direction, ProjectionKind, PromptKind, ReloadError, Severity,
    SplitAxis, Workspace,
};

// ----- modes and keys ------------------------------------------------------------

/// The editing mode.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum Mode {
    #[default]
    Normal,
    Insert,
    /// Motions extend selections instead of replacing them.
    Select,
    /// A `:` command or `/` search prompt is open.
    CommandLine,
}

/// How a yank register pastes: at the cursor (`Charwise`) or as whole lines
/// above or below the cursor line (`Linewise`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum RegisterKind {
    #[default]
    Charwise,
    Linewise,
}

impl RegisterKind {
    /// Linewise when every value ends with a line break (Helix's rule for a
    /// selection yank), otherwise charwise.
    #[must_use]
    pub fn infer(values: &[String]) -> Self {
        if !values.is_empty() && values.iter().all(|v| v.ends_with(['\n', '\r'])) {
            Self::Linewise
        } else {
            Self::Charwise
        }
    }
}

impl Mode {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Insert => "insert",
            Self::Select => "select",
            Self::CommandLine => "command",
        }
    }
}

/// A key independent of physical layout. Space is `Char(' ')`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum LogicalKey {
    Char(char),
    Enter,
    Escape,
    Backspace,
    Delete,
    Tab,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
}

/// A key press with modifiers. For `Char` keys the character already carries
/// the shift state (`'A'`), so `shift` is ignored when matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct KeyInput {
    pub key: LogicalKey,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
}

impl KeyInput {
    #[must_use]
    pub const fn new(key: LogicalKey) -> Self {
        Self {
            key,
            ctrl: false,
            alt: false,
            shift: false,
            super_key: false,
        }
    }

    /// A plain character key.
    #[must_use]
    pub const fn char(c: char) -> Self {
        Self::new(LogicalKey::Char(c))
    }

    /// `Ctrl` + character.
    #[must_use]
    pub const fn ctrl(c: char) -> Self {
        let mut k = Self::char(c);
        k.ctrl = true;
        k
    }

    /// `Alt` + character.
    #[must_use]
    pub const fn alt(c: char) -> Self {
        let mut k = Self::char(c);
        k.alt = true;
        k
    }

    /// The canonical form used for keymap lookups.
    #[must_use]
    pub const fn normalized(mut self) -> Self {
        if matches!(self.key, LogicalKey::Char(_)) {
            self.shift = false;
        }
        self
    }

    /// The character this key types, if it is an unmodified character.
    #[must_use]
    pub const fn printable_char(&self) -> Option<char> {
        match self.key {
            LogicalKey::Char(c) if !self.ctrl && !self.alt && !self.super_key => Some(c),
            _ => None,
        }
    }

    /// The letter of the clipboard shortcut this key is wherever nothing is bound to it: `c`
    /// copies, `x` cuts and `v` pastes. Super holds all three, and Ctrl also pastes.
    #[must_use]
    pub const fn clipboard_letter(&self) -> Option<char> {
        let LogicalKey::Char(c) = self.key else {
            return None;
        };
        let c = c.to_ascii_lowercase();
        let held = !self.alt && ((self.super_key && !self.ctrl) || (self.ctrl && c == 'v'));
        if held && matches!(c, 'c' | 'x' | 'v') {
            Some(c)
        } else {
            None
        }
    }

    /// The edit this key makes on an active Emacs region while nothing is bound to it.
    fn region_edit(self) -> Option<CommandId> {
        if let Some(c) = self.printable_char() {
            return Some(CommandId::InsertText(c.to_string()));
        }
        if self.ctrl || self.alt || self.super_key {
            return None;
        }
        match self.key {
            LogicalKey::Enter => Some(CommandId::InsertNewline),
            LogicalKey::Backspace => Some(CommandId::Backspace),
            LogicalKey::Delete => Some(CommandId::DeleteForward),
            _ => None,
        }
    }

    const fn has_modifiers(&self) -> bool {
        self.ctrl || self.alt || self.shift || self.super_key
    }

    /// Parses one key in Helix notation: `a`, `A`, `C-s`, `A-;`, `space`,
    /// `ret`, `esc`, `backspace`, `del`, `tab`, arrows, `home`, `end`,
    /// `pageup`, `pagedown`, `F1`..`F12`. `S-` is shift and `M-` is super.
    pub fn parse(token: &str) -> Result<Self, KeymapError> {
        Self::parse_notation(token, false)
    }

    /// Parses one key in `preset`'s notation. In Emacs and Doom, `M-` is
    /// Alt (Meta) and `s-` is Super, matching [`KeymapPreset::format_key`];
    /// `A-` is accepted as Alt in every preset.
    pub fn parse_for(token: &str, preset: KeymapPreset) -> Result<Self, KeymapError> {
        Self::parse_notation(token, preset.uses_meta_notation())
    }

    /// Parses a key sequence in `preset`'s notation (see
    /// [`KeyInput::parse_for`] and [`KeyInput::parse_sequence`]).
    pub fn parse_sequence_for(input: &str, preset: KeymapPreset) -> Result<Vec<Self>, KeymapError> {
        Self::parse_sequence_notation(input, preset.uses_meta_notation())
    }

    fn parse_notation(token: &str, meta: bool) -> Result<Self, KeymapError> {
        let err = |msg: &str| KeymapError {
            input: token.to_owned(),
            message: msg.to_owned(),
        };
        let mut rest = token;
        let (mut ctrl, mut alt, mut shift, mut super_key) = (false, false, false, false);
        loop {
            let mut chars = rest.chars();
            match (chars.next(), chars.next()) {
                (Some(m @ ('C' | 'A' | 'S' | 'M' | 's')), Some('-'))
                    if rest.len() > 2 && (m != 's' || meta) =>
                {
                    match m {
                        'C' => ctrl = true,
                        'A' => alt = true,
                        'S' => shift = true,
                        'M' if meta => alt = true,
                        _ => super_key = true,
                    }
                    rest = &rest[2..];
                }
                _ => break,
            }
        }
        let key = match rest.to_ascii_lowercase().as_str() {
            "space" => LogicalKey::Char(' '),
            "ret" | "enter" => LogicalKey::Enter,
            "esc" | "escape" => LogicalKey::Escape,
            "backspace" | "bs" => LogicalKey::Backspace,
            "del" | "delete" => LogicalKey::Delete,
            "tab" => LogicalKey::Tab,
            "left" => LogicalKey::Left,
            "right" => LogicalKey::Right,
            "up" => LogicalKey::Up,
            "down" => LogicalKey::Down,
            "home" => LogicalKey::Home,
            "end" => LogicalKey::End,
            "pageup" => LogicalKey::PageUp,
            "pagedown" => LogicalKey::PageDown,
            "minus" => LogicalKey::Char('-'),
            "lt" => LogicalKey::Char('<'),
            "gt" => LogicalKey::Char('>'),
            lower => {
                let mut chars = rest.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => LogicalKey::Char(c),
                    _ => {
                        let n = lower
                            .strip_prefix('f')
                            .and_then(|n| n.parse::<u8>().ok())
                            .filter(|n| (1..=24).contains(n))
                            .ok_or_else(|| err("unknown key"))?;
                        LogicalKey::F(n)
                    }
                }
            }
        };
        // `S-` on a letter means the uppercase letter, which is what the UI
        // reports for Shift (so `C-S-p` is Ctrl+`P`, distinct from `C-p`).
        let key = match key {
            LogicalKey::Char(c) if shift && c.is_ascii_lowercase() => {
                LogicalKey::Char(c.to_ascii_uppercase())
            }
            other => other,
        };
        Ok(Self {
            key,
            ctrl,
            alt,
            shift,
            super_key,
        }
        .normalized())
    }

    /// Parses a key sequence: whitespace-separated keys, where a token that is
    /// not a single key is read as one key per character (`gg` = `g g`).
    pub fn parse_sequence(input: &str) -> Result<Vec<Self>, KeymapError> {
        Self::parse_sequence_notation(input, false)
    }

    fn parse_sequence_notation(input: &str, meta: bool) -> Result<Vec<Self>, KeymapError> {
        let mut out = Vec::new();
        for token in input.split_whitespace() {
            match Self::parse_notation(token, meta) {
                Ok(k) => out.push(k),
                Err(e) if !token.contains('-') => {
                    let _ = e;
                    out.extend(token.chars().map(Self::char));
                }
                Err(e) => return Err(e),
            }
        }
        if out.is_empty() {
            return Err(KeymapError {
                input: input.to_owned(),
                message: "empty key sequence".to_owned(),
            });
        }
        Ok(out)
    }
}

impl KeyInput {
    /// Writes the key with the given modifier prefixes. A modified uppercase
    /// letter is written as `S-` plus the lowercase letter (`C-S-p`).
    fn write_with(&self, f: &mut impl fmt::Write, alt: &str, super_key: &str) -> fmt::Result {
        let modified = self.ctrl || self.alt || self.super_key;
        let shifted_letter = match self.key {
            LogicalKey::Char(c) if modified && c.is_ascii_uppercase() => Some(c),
            _ => None,
        };
        if self.ctrl {
            f.write_str("C-")?;
        }
        if self.alt {
            f.write_str(alt)?;
        }
        if (self.shift && !matches!(self.key, LogicalKey::Char(_))) || shifted_letter.is_some() {
            f.write_str("S-")?;
        }
        if self.super_key {
            f.write_str(super_key)?;
        }
        match self.key {
            LogicalKey::Char(' ') => f.write_str("space"),
            LogicalKey::Char(c) => write!(
                f,
                "{}",
                shifted_letter.map_or(c, |u| u.to_ascii_lowercase())
            ),
            LogicalKey::Enter => f.write_str("ret"),
            LogicalKey::Escape => f.write_str("esc"),
            LogicalKey::Backspace => f.write_str("backspace"),
            LogicalKey::Delete => f.write_str("del"),
            LogicalKey::Tab => f.write_str("tab"),
            LogicalKey::Left => f.write_str("left"),
            LogicalKey::Right => f.write_str("right"),
            LogicalKey::Up => f.write_str("up"),
            LogicalKey::Down => f.write_str("down"),
            LogicalKey::Home => f.write_str("home"),
            LogicalKey::End => f.write_str("end"),
            LogicalKey::PageUp => f.write_str("pageup"),
            LogicalKey::PageDown => f.write_str("pagedown"),
            LogicalKey::F(n) => write!(f, "F{n}"),
        }
    }

    /// The key in Emacs notation: Alt is `M-` (Meta) and Super is `s-`.
    #[must_use]
    pub fn to_emacs_string(&self) -> String {
        let mut s = String::new();
        let _ = self.write_with(&mut s, "M-", "s-");
        s
    }
}

impl fmt::Display for KeyInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_with(f, "A-", "M-")
    }
}

// ----- commands ---------------------------------------------------------------------

/// Every action the editor can perform.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommandId {
    // Motions
    MoveLeft,
    MoveRight,
    MoveUp,
    MoveDown,
    WordForward,
    WordBackward,
    WordEnd,
    LineStart,
    LineEnd,
    FirstNonBlank,
    DocStart,
    DocEnd,
    PageUp,
    PageDown,
    ExtendLine,
    SelectAll,
    /// Find `char` on the current line; `true` selects through it (`f`),
    /// `false` stops before it (`t`).
    FindChar(char, bool),
    MatchBracket,
    SearchPrompt,
    SearchNext,
    SearchPrev,
    // Multi-cursor
    AddCursorBelow,
    AddCursorAbove,
    KeepPrimarySelection,
    CollapseSelection,
    FlipSelection,
    // Edits
    InsertBefore,
    InsertAfter,
    InsertLineStart,
    InsertLineEnd,
    OpenBelow,
    OpenAbove,
    DeleteSelection,
    ChangeSelection,
    Yank,
    PasteAfter,
    PasteBefore,
    Undo,
    Redo,
    InsertText(String),
    InsertNewline,
    Backspace,
    DeleteForward,
    Indent,
    Unindent,
    /// Deletes the lines the selections cover into the yank register (`dd`).
    DeleteLine,
    /// Yanks the lines the selections cover (`yy`).
    YankLine,
    /// Kills from the caret to the end of the line, or the line break when
    /// the caret is already there (Emacs `C-k`).
    KillToLineEnd,
    // Modes
    NormalMode,
    /// Toggles Select mode.
    SelectMode,
    CommandMode,
    // Workspace and UI
    Save,
    SaveAll,
    Quit,
    ClosePane,
    /// Closes the active buffer; refuses when it has unsaved changes (`:bc`).
    CloseBuffer,
    /// Closes the active buffer and discards unsaved changes (`:bc!`).
    CloseBufferForce,
    SplitHorizontal,
    SplitVertical,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    /// Focuses the next window in layout order (Emacs `C-x o`).
    FocusNextPane,
    /// Focuses the previous window in layout order.
    FocusPrevPane,
    /// Shows the next text buffer in the active window.
    CycleNextBuffer,
    /// Shows the previous text buffer in the active window.
    CyclePrevBuffer,
    OpenFilePicker,
    OpenGlobalSearch,
    OpenCommandPalette,
    OpenBufferPicker,
    ToggleMarkdownProjection,
    OpenPluginBuffer(String),
    ReloadConfig,
    ReloadPlugins,
    GotoDefinition,
    Hover,
    TriggerCompletion,
    RenameSymbol,
    FormatBuffer,
    ToggleSidebar,
    NextDiagnostic,
    PrevDiagnostic,
    PluginKeyAction(String),
    /// A named action published by an active Morrow plugin.
    PluginCommand {
        plugin: String,
        action: String,
    },
    /// Toggle a plugin's user-activated key layer for this text buffer.
    PluginMode(String),
    /// Inspect the source of the active plugin.
    InspectPlugin(String),
    /// Shows a plugin's view in the side panel instead of a window.
    OpenPluginPanel(String),
    OpenThemePicker,
    OpenKeymapPicker,
    /// Opens the Plugin & Config Inspector.
    OpenInspector,
    /// Check the current Morrow source without activating it.
    CheckPlugin,
    /// Run tests in the current Morrow source against offline mocks.
    TestPlugin,
    /// Open a pathless example with the plugin API and runnable tests.
    NewPlugin,
    SetKeymapHelix,
    SetKeymapNeovim,
    SetKeymapEmacs,
    SetKeymapDoom,
    SetKeymapVsCode,
    SetKeymapZed,
    // Notes, Org, and focus (v0.3); all host-handled.
    /// Hides chrome around the text column (zen mode).
    ToggleZenMode,
    /// Hides secondary chrome but keeps the status line (minimal mode).
    ToggleMinimalMode,
    /// Keep navigation visible with a smaller strip and tabs.
    ToggleCompactChrome,
    /// Follows the `[[wikilink]]`, Org link, or Markdown link under the cursor.
    FollowLink,
    /// Folds or unfolds the heading subtree at the cursor.
    ToggleFoldAtCursor,
    /// Cycles global folds: overview, contents, show all.
    CycleGlobalFolds,
    /// Cycles the Org TODO keyword of the heading at the cursor.
    OrgCycleTodo,
    /// Toggles the checkbox of the list item at the cursor.
    OrgToggleCheckbox,
    /// Promotes the heading at the cursor one level.
    OrgPromote,
    /// Demotes the heading at the cursor one level.
    OrgDemote,
    /// Opens the vault link graph.
    OpenVaultGraph,
    /// Opens the Org agenda.
    OpenOrgAgenda,
    // Terminal, projects, agents, stats, and plugins (v0.4); all host-handled.
    /// Shows or hides the integrated terminal.
    ToggleTerminal,
    /// Opens the multi-project switcher (`repot` checkouts).
    OpenProjects,
    /// Shows or hides the agent studio.
    ToggleAgentMode,
    /// Toggles live follow of the agent's edits.
    ToggleAgentFollow,
    /// Opens Zeile Wrapped, the editing stats view.
    OpenWrapped,
    /// Opens the plugin manager.
    OpenPluginManager,
    // Panes, navigation, and discovery (v0.5).
    /// Grows the active pane by [`SPLIT_RESIZE_STEP`](crate::SPLIT_RESIZE_STEP)
    /// within its innermost split.
    GrowSplit,
    /// Shrinks the active pane by [`SPLIT_RESIZE_STEP`](crate::SPLIT_RESIZE_STEP)
    /// within its innermost split.
    ShrinkSplit,
    /// Gives every pane in each run of same-axis splits an equal share.
    EqualizeSplits,
    /// Shows the active pane alone, or restores the split layout.
    ToggleMaximizePane,
    /// Opens the start page (host-handled).
    OpenStartPage,
    /// Opens the Ask field, to change the running window (host-handled).
    ChangeZeile,
    /// Shows or hides the workspace file tree (host-handled).
    ToggleFileTree,
    /// Switches Zeile Wrapped between its panel and the full canvas
    /// (host-handled).
    ToggleWrappedCanvas,
    /// Exports the Zeile Wrapped canvas as a PNG (host-handled).
    ExportWrappedPng,
    /// Opens the key binding cheatsheet for the active keymap (host-handled).
    OpenCheatsheet,
    // Git workbench, Config Studio, and fonts (v0.6); all host-handled.
    /// Opens the full-canvas Git workbench: status, hunks, log, branches,
    /// and stashes in the style of Magit and Lazygit.
    OpenGitWorkbench,
    /// Opens the full-canvas, searchable Config Studio.
    OpenSettings,
    /// Opens the user's `config.mr` source (`~/.config/zeile/config.mr`) in
    /// an editor window.
    EditConfigSource,
    /// Turns programming ligatures in the editor font on or off.
    ToggleLigatures,
    /// Switches between the Nerd Font and the plain monospace font.
    ToggleNerdFont,
    /// Makes the editor font one step larger.
    IncreaseFontSize,
    /// Makes the editor font one step smaller.
    DecreaseFontSize,
    /// Restores the configured editor font size.
    ResetFontSize,
    // Forge reviews (v0.7); host-handled.
    /// Opens the pull request / merge request view of the repository's forge
    /// (GitHub through `gh`, GitLab through `glab`, Gitea and Forgejo through
    /// `tea`).
    OpenReviews,
}

/// What a command depends on besides the window, see [`CommandId::reach`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach<'a> {
    /// It does the same wherever the person is.
    Window,
    /// The text in front: what is in it, its caret, its file, or how it is shown.
    Text,
    /// It shows something of the plugin with this name and runs none of its actions.
    View(&'a str),
    /// It runs an action of the plugin with this name.
    Action(&'a str),
    /// It works on the text in front through an action of the plugin with this name, or of
    /// whichever one knows its language.
    TextBy(Option<&'a str>),
    /// It switches on keys of the plugin with this name for the text in front.
    Keys(&'a str),
    /// It runs an action of whichever plugin is in front.
    Front,
}

/// The commands that take an argument after a colon.
const ARGUMENT_FORMS: [&str; 9] = [
    "find_char",
    "till_char",
    "insert_text",
    "open_plugin_buffer",
    "open_plugin_panel",
    "plugin_command",
    "plugin_mode",
    "inspect_plugin",
    "plugin_key_action",
];

static COMMANDS: &[(&str, CommandId, &str)] = &[
    ("move_left", CommandId::MoveLeft, "Move left"),
    ("move_right", CommandId::MoveRight, "Move right"),
    ("move_up", CommandId::MoveUp, "Move up"),
    ("move_down", CommandId::MoveDown, "Move down"),
    ("word_forward", CommandId::WordForward, "Next word start"),
    (
        "word_backward",
        CommandId::WordBackward,
        "Previous word start",
    ),
    ("word_end", CommandId::WordEnd, "Next word end"),
    ("line_start", CommandId::LineStart, "Line start"),
    ("line_end", CommandId::LineEnd, "Line end"),
    (
        "first_non_blank",
        CommandId::FirstNonBlank,
        "First non-blank in line",
    ),
    ("doc_start", CommandId::DocStart, "Document start"),
    ("doc_end", CommandId::DocEnd, "Last line"),
    ("page_up", CommandId::PageUp, "Page up"),
    ("page_down", CommandId::PageDown, "Page down"),
    ("extend_line", CommandId::ExtendLine, "Select line"),
    ("select_all", CommandId::SelectAll, "Select whole document"),
    ("match_bracket", CommandId::MatchBracket, "Matching bracket"),
    ("search_prompt", CommandId::SearchPrompt, "Search"),
    ("search_next", CommandId::SearchNext, "Next search match"),
    (
        "search_prev",
        CommandId::SearchPrev,
        "Previous search match",
    ),
    (
        "add_cursor_below",
        CommandId::AddCursorBelow,
        "Copy selection to next line",
    ),
    (
        "add_cursor_above",
        CommandId::AddCursorAbove,
        "Copy selection to previous line",
    ),
    (
        "keep_primary_selection",
        CommandId::KeepPrimarySelection,
        "Keep primary selection",
    ),
    (
        "collapse_selection",
        CommandId::CollapseSelection,
        "Collapse selection to cursor",
    ),
    (
        "flip_selection",
        CommandId::FlipSelection,
        "Flip selection direction",
    ),
    (
        "insert_before",
        CommandId::InsertBefore,
        "Insert before selection",
    ),
    (
        "insert_after",
        CommandId::InsertAfter,
        "Append after selection",
    ),
    (
        "insert_line_start",
        CommandId::InsertLineStart,
        "Insert at line start",
    ),
    (
        "insert_line_end",
        CommandId::InsertLineEnd,
        "Insert at line end",
    ),
    ("open_below", CommandId::OpenBelow, "Open line below"),
    ("open_above", CommandId::OpenAbove, "Open line above"),
    (
        "delete_selection",
        CommandId::DeleteSelection,
        "Delete selection",
    ),
    (
        "change_selection",
        CommandId::ChangeSelection,
        "Change selection",
    ),
    ("yank", CommandId::Yank, "Yank selection"),
    (
        "paste_after",
        CommandId::PasteAfter,
        "Paste after selection",
    ),
    (
        "paste_before",
        CommandId::PasteBefore,
        "Paste before selection",
    ),
    ("undo", CommandId::Undo, "Undo"),
    ("redo", CommandId::Redo, "Redo"),
    ("insert_newline", CommandId::InsertNewline, "Insert newline"),
    ("backspace", CommandId::Backspace, "Delete previous char"),
    (
        "delete_forward",
        CommandId::DeleteForward,
        "Delete next char",
    ),
    ("indent", CommandId::Indent, "Indent lines"),
    ("unindent", CommandId::Unindent, "Unindent lines"),
    ("normal_mode", CommandId::NormalMode, "Normal mode"),
    ("select_mode", CommandId::SelectMode, "Toggle select mode"),
    ("command_mode", CommandId::CommandMode, "Command line"),
    ("save", CommandId::Save, "Save"),
    ("save_all", CommandId::SaveAll, "Save all"),
    ("quit", CommandId::Quit, "Quit"),
    ("close_pane", CommandId::ClosePane, "Close window"),
    ("close_buffer", CommandId::CloseBuffer, "Close buffer"),
    (
        "close_buffer_force",
        CommandId::CloseBufferForce,
        "Close buffer, discarding changes",
    ),
    (
        "split_horizontal",
        CommandId::SplitHorizontal,
        "Horizontal split",
    ),
    ("split_vertical", CommandId::SplitVertical, "Vertical split"),
    ("focus_left", CommandId::FocusLeft, "Focus left"),
    ("focus_right", CommandId::FocusRight, "Focus right"),
    ("focus_up", CommandId::FocusUp, "Focus up"),
    ("focus_down", CommandId::FocusDown, "Focus down"),
    ("open_file_picker", CommandId::OpenFilePicker, "File picker"),
    (
        "open_global_search",
        CommandId::OpenGlobalSearch,
        "Global search",
    ),
    (
        "open_command_palette",
        CommandId::OpenCommandPalette,
        "Command palette",
    ),
    (
        "open_buffer_picker",
        CommandId::OpenBufferPicker,
        "Buffer picker",
    ),
    (
        "toggle_markdown_projection",
        CommandId::ToggleMarkdownProjection,
        "Toggle rich/raw Markdown",
    ),
    ("reload_config", CommandId::ReloadConfig, "Reload config"),
    ("reload_plugins", CommandId::ReloadPlugins, "Reload plugins"),
    (
        "goto_definition",
        CommandId::GotoDefinition,
        "Go to definition",
    ),
    ("hover", CommandId::Hover, "Hover"),
    (
        "trigger_completion",
        CommandId::TriggerCompletion,
        "Completion",
    ),
    ("rename_symbol", CommandId::RenameSymbol, "Rename symbol"),
    ("format_buffer", CommandId::FormatBuffer, "Format buffer"),
    ("toggle_sidebar", CommandId::ToggleSidebar, "Toggle sidebar"),
    (
        "next_diagnostic",
        CommandId::NextDiagnostic,
        "Next diagnostic",
    ),
    (
        "prev_diagnostic",
        CommandId::PrevDiagnostic,
        "Previous diagnostic",
    ),
    ("delete_line", CommandId::DeleteLine, "Delete line"),
    ("yank_line", CommandId::YankLine, "Yank line"),
    (
        "kill_to_line_end",
        CommandId::KillToLineEnd,
        "Kill to end of line",
    ),
    (
        "focus_next_pane",
        CommandId::FocusNextPane,
        "Focus next window",
    ),
    (
        "focus_prev_pane",
        CommandId::FocusPrevPane,
        "Focus previous window",
    ),
    ("next_buffer", CommandId::CycleNextBuffer, "Next buffer"),
    ("prev_buffer", CommandId::CyclePrevBuffer, "Previous buffer"),
    (
        "open_theme_picker",
        CommandId::OpenThemePicker,
        "Theme picker",
    ),
    (
        "open_keymap_picker",
        CommandId::OpenKeymapPicker,
        "Keymap home picker",
    ),
    (
        "check_plugin",
        CommandId::CheckPlugin,
        "Check Morrow plugin",
    ),
    (
        "test_plugin",
        CommandId::TestPlugin,
        "Run Morrow plugin tests",
    ),
    (
        "new_plugin",
        CommandId::NewPlugin,
        "New Morrow plugin from template",
    ),
    (
        "toggle_compact_chrome",
        CommandId::ToggleCompactChrome,
        "Toggle compact chrome",
    ),
    (
        "open_inspector",
        CommandId::OpenInspector,
        "Plugin & config inspector",
    ),
    (
        "keymap_helix",
        CommandId::SetKeymapHelix,
        "Switch to the Helix keymap",
    ),
    (
        "keymap_neovim",
        CommandId::SetKeymapNeovim,
        "Switch to the Neovim keymap",
    ),
    (
        "keymap_emacs",
        CommandId::SetKeymapEmacs,
        "Switch to the Emacs keymap",
    ),
    (
        "keymap_doom",
        CommandId::SetKeymapDoom,
        "Switch to the Doom Emacs keymap",
    ),
    (
        "keymap_vscode",
        CommandId::SetKeymapVsCode,
        "Switch to the VS Code keymap",
    ),
    (
        "keymap_zed",
        CommandId::SetKeymapZed,
        "Switch to the Zed keymap",
    ),
    (
        "toggle_zen_mode",
        CommandId::ToggleZenMode,
        "Toggle zen mode",
    ),
    (
        "toggle_minimal_mode",
        CommandId::ToggleMinimalMode,
        "Toggle minimal mode",
    ),
    (
        "follow_link",
        CommandId::FollowLink,
        "Follow link under cursor",
    ),
    (
        "toggle_fold",
        CommandId::ToggleFoldAtCursor,
        "Fold or unfold heading",
    ),
    (
        "cycle_global_folds",
        CommandId::CycleGlobalFolds,
        "Cycle folds: overview, contents, all",
    ),
    (
        "org_cycle_todo",
        CommandId::OrgCycleTodo,
        "Cycle TODO state",
    ),
    (
        "org_toggle_checkbox",
        CommandId::OrgToggleCheckbox,
        "Toggle checkbox",
    ),
    ("org_promote", CommandId::OrgPromote, "Promote heading"),
    ("org_demote", CommandId::OrgDemote, "Demote heading"),
    ("open_vault_graph", CommandId::OpenVaultGraph, "Vault graph"),
    ("open_org_agenda", CommandId::OpenOrgAgenda, "Org agenda"),
    (
        "toggle_terminal",
        CommandId::ToggleTerminal,
        "Toggle terminal",
    ),
    ("open_projects", CommandId::OpenProjects, "Switch project"),
    (
        "toggle_agent_mode",
        CommandId::ToggleAgentMode,
        "Toggle agent studio",
    ),
    (
        "toggle_agent_follow",
        CommandId::ToggleAgentFollow,
        "Toggle live follow of agent edits",
    ),
    (
        "open_wrapped",
        CommandId::OpenWrapped,
        "Zeile Wrapped stats",
    ),
    (
        "open_plugin_manager",
        CommandId::OpenPluginManager,
        "Plugin manager",
    ),
    ("grow_split", CommandId::GrowSplit, "Grow window"),
    ("shrink_split", CommandId::ShrinkSplit, "Shrink window"),
    (
        "equalize_splits",
        CommandId::EqualizeSplits,
        "Equalize window sizes",
    ),
    (
        "toggle_maximize_pane",
        CommandId::ToggleMaximizePane,
        "Maximize or restore window",
    ),
    ("open_start_page", CommandId::OpenStartPage, "Start page"),
    (
        "change_zeile",
        CommandId::ChangeZeile,
        // Every word here is one that people search for.
        "Change Zeile live: ask an agent to customize it",
    ),
    (
        "toggle_file_tree",
        CommandId::ToggleFileTree,
        "Toggle file tree",
    ),
    (
        "toggle_wrapped_canvas",
        CommandId::ToggleWrappedCanvas,
        "Toggle Wrapped canvas",
    ),
    (
        "export_wrapped_png",
        CommandId::ExportWrappedPng,
        "Export Wrapped as PNG",
    ),
    (
        "open_cheatsheet",
        CommandId::OpenCheatsheet,
        "Key binding cheatsheet",
    ),
    (
        "open_git_workbench",
        CommandId::OpenGitWorkbench,
        "Git workbench",
    ),
    (
        "open_settings",
        CommandId::OpenSettings,
        "Settings (Config Studio)",
    ),
    (
        "edit_config_source",
        CommandId::EditConfigSource,
        "Edit config.mr source",
    ),
    (
        "toggle_ligatures",
        CommandId::ToggleLigatures,
        "Toggle font ligatures",
    ),
    (
        "toggle_nerd_font",
        CommandId::ToggleNerdFont,
        "Toggle Nerd Font",
    ),
    (
        "increase_font_size",
        CommandId::IncreaseFontSize,
        "Increase font size",
    ),
    (
        "decrease_font_size",
        CommandId::DecreaseFontSize,
        "Decrease font size",
    ),
    (
        "reset_font_size",
        CommandId::ResetFontSize,
        "Reset font size",
    ),
    (
        "open_reviews",
        CommandId::OpenReviews,
        "Open pull / merge requests",
    ),
];

/// Helix command names accepted as aliases.
static ALIASES: &[(&str, &str)] = &[
    ("file_picker", "open_file_picker"),
    ("global_search", "open_global_search"),
    ("command_palette", "open_command_palette"),
    ("buffer_picker", "open_buffer_picker"),
    ("write", "save"),
    ("write_all", "save_all"),
    ("buffer_close", "close_buffer"),
    ("buffer_close_force", "close_buffer_force"),
    ("extend_line_below", "extend_line"),
    ("move_char_left", "move_left"),
    ("move_char_right", "move_right"),
    ("move_line_up", "move_up"),
    ("move_line_down", "move_down"),
    ("move_next_word_start", "word_forward"),
    ("move_prev_word_start", "word_backward"),
    ("move_next_word_end", "word_end"),
    ("goto_line_start", "line_start"),
    ("goto_line_end", "line_end"),
    ("goto_first_nonwhitespace", "first_non_blank"),
    ("goto_file_start", "doc_start"),
    ("goto_last_line", "doc_end"),
    ("copy_selection_on_next_line", "add_cursor_below"),
    ("copy_selection_on_prev_line", "add_cursor_above"),
    ("insert_mode", "insert_before"),
    ("append_mode", "insert_after"),
    ("delete_char_backward", "backspace"),
    ("delete_char_forward", "delete_forward"),
    ("rename", "rename_symbol"),
    ("completion", "trigger_completion"),
    ("goto_next_diag", "next_diagnostic"),
    ("goto_prev_diag", "prev_diagnostic"),
    ("theme_picker", "open_theme_picker"),
    ("keymap_picker", "open_keymap_picker"),
    ("inspector", "open_inspector"),
    ("debug_inspector", "open_inspector"),
    ("kill_line", "kill_to_line_end"),
    ("goto_next_buffer", "next_buffer"),
    ("goto_previous_buffer", "prev_buffer"),
    ("other_window", "focus_next_pane"),
    ("rotate_view", "focus_next_pane"),
    ("rotate_view_reverse", "focus_prev_pane"),
    ("zen", "toggle_zen_mode"),
    ("minimal", "toggle_minimal_mode"),
    ("compact", "toggle_compact_chrome"),
    ("plugin_check", "check_plugin"),
    ("plugin_test", "test_plugin"),
    ("org_todo", "org_cycle_todo"),
    ("org_checkbox", "org_toggle_checkbox"),
    ("graph", "open_vault_graph"),
    ("vault_graph", "open_vault_graph"),
    ("agenda", "open_org_agenda"),
    ("org_agenda", "open_org_agenda"),
    ("terminal", "toggle_terminal"),
    ("projects", "open_projects"),
    ("agent", "toggle_agent_mode"),
    ("agent_studio", "toggle_agent_mode"),
    ("agent_follow", "toggle_agent_follow"),
    ("follow_agent", "toggle_agent_follow"),
    ("wrapped", "open_wrapped"),
    ("stats", "open_wrapped"),
    ("plugins", "open_plugin_manager"),
    ("plugin_manager", "open_plugin_manager"),
    ("grow", "grow_split"),
    ("shrink", "shrink_split"),
    ("equalize", "equalize_splits"),
    ("balance_windows", "equalize_splits"),
    ("maximize", "toggle_maximize_pane"),
    ("zoom", "toggle_maximize_pane"),
    ("start", "open_start_page"),
    ("start_page", "open_start_page"),
    ("dashboard", "open_start_page"),
    ("file_tree", "toggle_file_tree"),
    ("tree", "toggle_file_tree"),
    ("explorer", "toggle_file_tree"),
    ("wrapped_canvas", "toggle_wrapped_canvas"),
    ("export_wrapped", "export_wrapped_png"),
    ("cheatsheet", "open_cheatsheet"),
    ("keys", "open_cheatsheet"),
    ("describe_bindings", "open_cheatsheet"),
    ("git", "open_git_workbench"),
    ("git_workbench", "open_git_workbench"),
    ("magit", "open_git_workbench"),
    ("lazygit", "open_git_workbench"),
    ("settings", "open_settings"),
    ("preferences", "open_settings"),
    ("config_studio", "open_settings"),
    ("edit_config", "edit_config_source"),
    ("config_source", "edit_config_source"),
    ("open_config", "edit_config_source"),
    ("ligatures", "toggle_ligatures"),
    ("nerd_font", "toggle_nerd_font"),
    ("zoom_in", "increase_font_size"),
    ("zoom_out", "decrease_font_size"),
    ("zoom_reset", "reset_font_size"),
    ("text_scale_increase", "increase_font_size"),
    ("text_scale_decrease", "decrease_font_size"),
    ("text_scale_reset", "reset_font_size"),
    ("pr", "open_reviews"),
    ("mr", "open_reviews"),
    ("prs", "open_reviews"),
    ("mrs", "open_reviews"),
    ("pull_requests", "open_reviews"),
    ("merge_requests", "open_reviews"),
    ("reviews", "open_reviews"),
];

/// User-facing commands for the command palette, grouped by category.
static PALETTE_COMMANDS: &[CommandId] = &[
    // File
    CommandId::OpenStartPage,
    CommandId::EditConfigSource,
    CommandId::OpenFilePicker,
    CommandId::OpenBufferPicker,
    CommandId::Save,
    CommandId::SaveAll,
    CommandId::CloseBuffer,
    CommandId::CloseBufferForce,
    CommandId::CycleNextBuffer,
    CommandId::CyclePrevBuffer,
    CommandId::Quit,
    // Search
    CommandId::OpenGlobalSearch,
    CommandId::SearchPrompt,
    CommandId::SearchNext,
    CommandId::SearchPrev,
    // View
    CommandId::OpenGitWorkbench,
    CommandId::OpenReviews,
    CommandId::OpenSettings,
    CommandId::ChangeZeile,
    CommandId::ToggleFileTree,
    CommandId::ToggleSidebar,
    CommandId::ToggleMarkdownProjection,
    CommandId::ToggleZenMode,
    CommandId::ToggleMinimalMode,
    CommandId::ToggleCompactChrome,
    CommandId::ToggleFoldAtCursor,
    CommandId::CycleGlobalFolds,
    CommandId::OpenVaultGraph,
    CommandId::OpenOrgAgenda,
    CommandId::ToggleTerminal,
    CommandId::OpenWrapped,
    CommandId::ToggleWrappedCanvas,
    CommandId::ExportWrappedPng,
    CommandId::OpenCheatsheet,
    CommandId::CommandMode,
    // Window
    CommandId::SplitVertical,
    CommandId::SplitHorizontal,
    CommandId::ClosePane,
    CommandId::FocusNextPane,
    CommandId::FocusPrevPane,
    CommandId::FocusLeft,
    CommandId::FocusRight,
    CommandId::FocusUp,
    CommandId::FocusDown,
    CommandId::ToggleMaximizePane,
    CommandId::EqualizeSplits,
    CommandId::GrowSplit,
    CommandId::ShrinkSplit,
    // LSP
    CommandId::GotoDefinition,
    CommandId::Hover,
    CommandId::RenameSymbol,
    CommandId::FormatBuffer,
    CommandId::TriggerCompletion,
    CommandId::NextDiagnostic,
    CommandId::PrevDiagnostic,
    // Theme
    CommandId::OpenThemePicker,
    CommandId::IncreaseFontSize,
    CommandId::DecreaseFontSize,
    CommandId::ResetFontSize,
    CommandId::ToggleLigatures,
    CommandId::ToggleNerdFont,
    // Keymap
    CommandId::OpenKeymapPicker,
    CommandId::SetKeymapHelix,
    CommandId::SetKeymapNeovim,
    CommandId::SetKeymapEmacs,
    CommandId::SetKeymapDoom,
    CommandId::SetKeymapVsCode,
    CommandId::SetKeymapZed,
    // Debug
    CommandId::OpenInspector,
    CommandId::NewPlugin,
    CommandId::CheckPlugin,
    CommandId::TestPlugin,
    CommandId::ReloadConfig,
    // Plugin
    CommandId::OpenPluginManager,
    CommandId::ReloadPlugins,
    CommandId::ToggleAgentMode,
    CommandId::ToggleAgentFollow,
    // Editing
    CommandId::Undo,
    CommandId::Redo,
    CommandId::Yank,
    CommandId::YankLine,
    CommandId::PasteAfter,
    CommandId::PasteBefore,
    CommandId::DeleteSelection,
    CommandId::DeleteLine,
    CommandId::KillToLineEnd,
    CommandId::ChangeSelection,
    CommandId::Indent,
    CommandId::Unindent,
    CommandId::OpenBelow,
    CommandId::OpenAbove,
    CommandId::OrgCycleTodo,
    CommandId::OrgToggleCheckbox,
    CommandId::OrgPromote,
    CommandId::OrgDemote,
    // Navigation
    CommandId::OpenProjects,
    CommandId::DocStart,
    CommandId::DocEnd,
    CommandId::FollowLink,
    CommandId::SelectAll,
    CommandId::ExtendLine,
    CommandId::MatchBracket,
    CommandId::AddCursorBelow,
    CommandId::AddCursorAbove,
    CommandId::KeepPrimarySelection,
    CommandId::CollapseSelection,
    CommandId::FlipSelection,
    CommandId::SelectMode,
    CommandId::NormalMode,
];

impl CommandId {
    /// The stable snake_case name, with an argument after `:` for
    /// parameterized commands (`find_char:x`, `open_plugin_buffer:git.status`).
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Self::FindChar(c, true) => format!("find_char:{c}"),
            Self::FindChar(c, false) => format!("till_char:{c}"),
            Self::InsertText(s) => format!("insert_text:{s}"),
            Self::OpenPluginBuffer(s) => format!("open_plugin_buffer:{s}"),
            Self::PluginCommand { plugin, action } => format!("plugin_command:{plugin}:{action}"),
            Self::PluginMode(plugin) => format!("plugin_mode:{plugin}"),
            Self::InspectPlugin(plugin) => format!("inspect_plugin:{plugin}"),
            Self::PluginKeyAction(s) => format!("plugin_key_action:{s}"),
            Self::OpenPluginPanel(s) => format!("open_plugin_panel:{s}"),
            other => COMMANDS
                .iter()
                .find(|(_, c, _)| c == other)
                .map(|(n, _, _)| (*n).to_owned())
                .unwrap_or_default(),
        }
    }

    /// A short human description for hints and the command palette.
    #[must_use]
    pub fn description(&self) -> String {
        match self {
            Self::FindChar(c, true) => format!("Find '{c}'"),
            Self::FindChar(c, false) => format!("Till '{c}'"),
            Self::InsertText(s) => format!("Insert {s:?}"),
            Self::OpenPluginBuffer(s) => format!("Open {s}"),
            Self::PluginCommand { plugin, action } => format!("{plugin} · {action}"),
            Self::PluginMode(plugin) => format!("Toggle {plugin} mode"),
            Self::InspectPlugin(plugin) => format!("Inspect {plugin} source"),
            Self::PluginKeyAction(s) => format!("Plugin action {s}"),
            Self::OpenPluginPanel(s) => format!("Show {s} panel"),
            other => COMMANDS
                .iter()
                .find(|(_, c, _)| c == other)
                .map(|(_, _, d)| (*d).to_owned())
                .unwrap_or_default(),
        }
    }

    /// Parses a command name produced by [`CommandId::name`] or a Helix alias.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.trim();
        if let Some((head, arg)) = name.split_once(':') {
            if !ARGUMENT_FORMS.contains(&head) {
                return None;
            }
            let first = arg.chars().next();
            return match head {
                "find_char" => first.map(|c| Self::FindChar(c, true)),
                "till_char" => first.map(|c| Self::FindChar(c, false)),
                "insert_text" => Some(Self::InsertText(arg.to_owned())),
                "open_plugin_buffer" if !arg.is_empty() => {
                    Some(Self::OpenPluginBuffer(arg.to_owned()))
                }
                "plugin_command" => {
                    let (plugin, action) = arg.split_once(':')?;
                    (!plugin.is_empty() && !action.is_empty()).then(|| Self::PluginCommand {
                        plugin: plugin.to_owned(),
                        action: action.to_owned(),
                    })
                }
                "plugin_mode" if !arg.is_empty() => Some(Self::PluginMode(arg.to_owned())),
                "inspect_plugin" if !arg.is_empty() => Some(Self::InspectPlugin(arg.to_owned())),
                "plugin_key_action" if !arg.is_empty() => {
                    Some(Self::PluginKeyAction(arg.to_owned()))
                }
                "open_plugin_panel" if !arg.is_empty() => {
                    Some(Self::OpenPluginPanel(arg.to_owned()))
                }
                _ => None,
            };
        }
        let canonical = ALIASES
            .iter()
            .find(|(a, _)| *a == name)
            .map_or(name, |(_, c)| c);
        COMMANDS
            .iter()
            .find(|(n, _, _)| *n == canonical)
            .map(|(_, c, _)| c.clone())
    }

    /// Other names of commands, each with the one it stands for.
    #[must_use]
    pub const fn aliases() -> &'static [(&'static str, &'static str)] {
        ALIASES
    }

    /// Every parameterless command, for the command palette.
    pub fn all() -> impl Iterator<Item = &'static Self> {
        COMMANDS.iter().map(|(_, c, _)| c)
    }

    /// User-facing commands for the command palette, ordered by category.
    /// Excludes [`CommandId::OpenCommandPalette`] itself and low-level
    /// keystroke commands such as single-character motions.
    #[must_use]
    pub fn all_palette_commands() -> &'static [Self] {
        PALETTE_COMMANDS
    }

    /// Whether plugins and live sessions must leave this command, and the keys that run it,
    /// alone. These are the ways out: whatever someone else changed, the person can still
    /// save, undo, leave a mode, type, quit and take the change back. `config.mr` may bind
    /// them freely.
    #[must_use]
    pub const fn is_sealed(&self) -> bool {
        matches!(
            self,
            Self::Save
                | Self::SaveAll
                | Self::Undo
                | Self::Redo
                | Self::Quit
                | Self::CloseBufferForce
                | Self::NormalMode
                | Self::InsertText(_)
                | Self::Backspace
                | Self::DeleteForward
                | Self::OpenCommandPalette
                | Self::ReloadConfig
                | Self::ReloadPlugins
                | Self::OpenPluginManager
                | Self::ChangeZeile
        )
    }

    /// Whether this throws away work that is saved nowhere, and asks nothing first.
    #[must_use]
    pub const fn can_lose_work(&self) -> bool {
        matches!(self, Self::CloseBufferForce)
    }

    /// What this depends on. Keys and notices of others are judged by it, so there is no
    /// catch-all: a new command has to be put where it belongs.
    #[must_use]
    pub fn reach(&self) -> Reach<'_> {
        match self {
            Self::PluginCommand { plugin, .. } => Reach::Action(plugin),
            Self::PluginMode(plugin) => Reach::Keys(plugin),
            Self::OpenPluginBuffer(plugin)
            | Self::OpenPluginPanel(plugin)
            | Self::InspectPlugin(plugin) => Reach::View(plugin),
            // Whatever its name says, it is Enter on the line of the view in front.
            Self::PluginKeyAction(_) => Reach::Front,
            Self::MoveLeft
            | Self::MoveRight
            | Self::MoveUp
            | Self::MoveDown
            | Self::WordForward
            | Self::WordBackward
            | Self::WordEnd
            | Self::LineStart
            | Self::LineEnd
            | Self::FirstNonBlank
            | Self::DocStart
            | Self::DocEnd
            | Self::PageUp
            | Self::PageDown
            | Self::ExtendLine
            | Self::SelectAll
            | Self::FindChar(..)
            | Self::MatchBracket
            | Self::SearchPrompt
            | Self::SearchNext
            | Self::SearchPrev
            | Self::AddCursorBelow
            | Self::AddCursorAbove
            | Self::KeepPrimarySelection
            | Self::CollapseSelection
            | Self::FlipSelection
            | Self::InsertBefore
            | Self::InsertAfter
            | Self::InsertLineStart
            | Self::InsertLineEnd
            | Self::OpenBelow
            | Self::OpenAbove
            | Self::DeleteSelection
            | Self::ChangeSelection
            | Self::Yank
            | Self::PasteAfter
            | Self::PasteBefore
            | Self::Undo
            | Self::Redo
            | Self::InsertText(_)
            | Self::InsertNewline
            | Self::Backspace
            | Self::DeleteForward
            | Self::Indent
            | Self::Unindent
            | Self::DeleteLine
            | Self::YankLine
            | Self::KillToLineEnd
            | Self::SelectMode
            | Self::Save
            | Self::CloseBuffer
            | Self::CloseBufferForce
            | Self::ToggleMarkdownProjection
            | Self::GotoDefinition
            | Self::Hover
            | Self::TriggerCompletion
            | Self::RenameSymbol
            | Self::NextDiagnostic
            | Self::PrevDiagnostic
            | Self::CheckPlugin
            | Self::TestPlugin
            | Self::FollowLink
            | Self::ToggleFoldAtCursor
            | Self::CycleGlobalFolds => Reach::Text,
            Self::FormatBuffer => Reach::TextBy(None),
            Self::OrgCycleTodo | Self::OrgToggleCheckbox | Self::OrgPromote | Self::OrgDemote => {
                Reach::TextBy(Some("org_mode"))
            }
            Self::NormalMode
            | Self::CommandMode
            | Self::SaveAll
            | Self::Quit
            | Self::ClosePane
            | Self::SplitHorizontal
            | Self::SplitVertical
            | Self::FocusLeft
            | Self::FocusRight
            | Self::FocusUp
            | Self::FocusDown
            | Self::FocusNextPane
            | Self::FocusPrevPane
            | Self::CycleNextBuffer
            | Self::CyclePrevBuffer
            | Self::OpenFilePicker
            | Self::OpenGlobalSearch
            | Self::OpenCommandPalette
            | Self::OpenBufferPicker
            | Self::ReloadConfig
            | Self::ReloadPlugins
            | Self::ToggleSidebar
            | Self::OpenThemePicker
            | Self::OpenKeymapPicker
            | Self::OpenInspector
            | Self::NewPlugin
            | Self::SetKeymapHelix
            | Self::SetKeymapNeovim
            | Self::SetKeymapEmacs
            | Self::SetKeymapDoom
            | Self::SetKeymapVsCode
            | Self::SetKeymapZed
            | Self::ToggleZenMode
            | Self::ToggleMinimalMode
            | Self::ToggleCompactChrome
            | Self::OpenVaultGraph
            | Self::OpenOrgAgenda
            | Self::ToggleTerminal
            | Self::OpenProjects
            | Self::ToggleAgentMode
            | Self::ToggleAgentFollow
            | Self::OpenWrapped
            | Self::OpenPluginManager
            | Self::GrowSplit
            | Self::ShrinkSplit
            | Self::EqualizeSplits
            | Self::ToggleMaximizePane
            | Self::OpenStartPage
            | Self::ChangeZeile
            | Self::ToggleFileTree
            | Self::ToggleWrappedCanvas
            | Self::ExportWrappedPng
            | Self::OpenCheatsheet
            | Self::OpenGitWorkbench
            | Self::OpenSettings
            | Self::EditConfigSource
            | Self::ToggleLigatures
            | Self::ToggleNerdFont
            | Self::IncreaseFontSize
            | Self::DecreaseFontSize
            | Self::ResetFontSize
            | Self::OpenReviews => Reach::Window,
        }
    }

    /// Every command there is. One that takes an argument is there once for each form that
    /// [`Self::from_name`] reads, with `arg`.
    pub fn every(arg: &str) -> impl Iterator<Item = Self> {
        let forms: Vec<Self> = ARGUMENT_FORMS
            .iter()
            .filter_map(|form| Self::from_name(&format!("{form}:{arg}")))
            .collect();
        Self::all().cloned().chain(forms)
    }

    /// The command-palette group: `"Navigation"`, `"Editing"`, `"Search"`,
    /// `"View"`, `"Window"`, `"LSP"`, `"Theme"`, `"Keymap"`, `"Plugin"`,
    /// `"Debug"`, or `"File"`.
    #[must_use]
    pub const fn category(&self) -> &'static str {
        match self {
            Self::MoveLeft
            | Self::MoveRight
            | Self::MoveUp
            | Self::MoveDown
            | Self::WordForward
            | Self::WordBackward
            | Self::WordEnd
            | Self::LineStart
            | Self::LineEnd
            | Self::FirstNonBlank
            | Self::DocStart
            | Self::DocEnd
            | Self::PageUp
            | Self::PageDown
            | Self::ExtendLine
            | Self::SelectAll
            | Self::FindChar(..)
            | Self::MatchBracket
            | Self::AddCursorBelow
            | Self::AddCursorAbove
            | Self::KeepPrimarySelection
            | Self::CollapseSelection
            | Self::FlipSelection
            | Self::NormalMode
            | Self::SelectMode
            | Self::FollowLink
            | Self::OpenProjects => "Navigation",
            Self::InsertBefore
            | Self::InsertAfter
            | Self::InsertLineStart
            | Self::InsertLineEnd
            | Self::OpenBelow
            | Self::OpenAbove
            | Self::DeleteSelection
            | Self::ChangeSelection
            | Self::Yank
            | Self::PasteAfter
            | Self::PasteBefore
            | Self::Undo
            | Self::Redo
            | Self::InsertText(_)
            | Self::InsertNewline
            | Self::Backspace
            | Self::DeleteForward
            | Self::Indent
            | Self::Unindent
            | Self::DeleteLine
            | Self::YankLine
            | Self::KillToLineEnd
            | Self::OrgCycleTodo
            | Self::OrgToggleCheckbox
            | Self::OrgPromote
            | Self::OrgDemote => "Editing",
            Self::SearchPrompt | Self::SearchNext | Self::SearchPrev | Self::OpenGlobalSearch => {
                "Search"
            }
            Self::CommandMode
            | Self::OpenCommandPalette
            | Self::ToggleMarkdownProjection
            | Self::ToggleSidebar
            | Self::ToggleZenMode
            | Self::ToggleMinimalMode
            | Self::ToggleCompactChrome
            | Self::ToggleFoldAtCursor
            | Self::CycleGlobalFolds
            | Self::OpenVaultGraph
            | Self::OpenOrgAgenda
            | Self::ToggleTerminal
            | Self::OpenWrapped
            | Self::ToggleFileTree
            | Self::ToggleWrappedCanvas
            | Self::ExportWrappedPng
            | Self::OpenCheatsheet
            | Self::OpenGitWorkbench
            | Self::OpenReviews
            | Self::ChangeZeile
            | Self::OpenSettings => "View",
            Self::ClosePane
            | Self::SplitHorizontal
            | Self::SplitVertical
            | Self::FocusLeft
            | Self::FocusRight
            | Self::FocusUp
            | Self::FocusDown
            | Self::FocusNextPane
            | Self::FocusPrevPane
            | Self::GrowSplit
            | Self::ShrinkSplit
            | Self::EqualizeSplits
            | Self::ToggleMaximizePane => "Window",
            Self::GotoDefinition
            | Self::Hover
            | Self::TriggerCompletion
            | Self::RenameSymbol
            | Self::FormatBuffer
            | Self::NextDiagnostic
            | Self::PrevDiagnostic => "LSP",
            Self::OpenThemePicker
            | Self::ToggleLigatures
            | Self::ToggleNerdFont
            | Self::IncreaseFontSize
            | Self::DecreaseFontSize
            | Self::ResetFontSize => "Theme",
            Self::OpenKeymapPicker
            | Self::SetKeymapHelix
            | Self::SetKeymapNeovim
            | Self::SetKeymapEmacs
            | Self::SetKeymapDoom
            | Self::SetKeymapVsCode
            | Self::SetKeymapZed => "Keymap",
            Self::OpenPluginBuffer(_)
            | Self::OpenPluginPanel(_)
            | Self::ReloadPlugins
            | Self::PluginCommand { .. }
            | Self::PluginMode(_)
            | Self::InspectPlugin(_)
            | Self::PluginKeyAction(_)
            | Self::ToggleAgentMode
            | Self::ToggleAgentFollow
            | Self::OpenPluginManager
            | Self::CheckPlugin
            | Self::TestPlugin
            | Self::NewPlugin => "Plugin",
            Self::OpenInspector | Self::ReloadConfig => "Debug",
            Self::Save
            | Self::SaveAll
            | Self::Quit
            | Self::CloseBuffer
            | Self::CloseBufferForce
            | Self::OpenFilePicker
            | Self::OpenBufferPicker
            | Self::CycleNextBuffer
            | Self::CyclePrevBuffer
            | Self::OpenStartPage
            | Self::EditConfigSource => "File",
        }
    }

    /// The keymap home a `SetKeymap*` command selects.
    #[must_use]
    pub const fn keymap_preset(&self) -> Option<KeymapPreset> {
        match self {
            Self::SetKeymapHelix => Some(KeymapPreset::Helix),
            Self::SetKeymapNeovim => Some(KeymapPreset::Neovim),
            Self::SetKeymapEmacs => Some(KeymapPreset::Emacs),
            Self::SetKeymapDoom => Some(KeymapPreset::Doom),
            Self::SetKeymapVsCode => Some(KeymapPreset::VsCode),
            Self::SetKeymapZed => Some(KeymapPreset::Zed),
            _ => None,
        }
    }

    /// True for commands only the host can carry out.
    #[must_use]
    pub const fn is_host_command(&self) -> bool {
        matches!(
            self,
            Self::OpenFilePicker
                | Self::OpenGlobalSearch
                | Self::OpenCommandPalette
                | Self::OpenBufferPicker
                | Self::OpenPluginBuffer(_)
                | Self::OpenPluginPanel(_)
                | Self::OpenThemePicker
                | Self::OpenKeymapPicker
                | Self::OpenInspector
                | Self::CheckPlugin
                | Self::TestPlugin
                | Self::NewPlugin
                | Self::SetKeymapHelix
                | Self::SetKeymapNeovim
                | Self::SetKeymapEmacs
                | Self::SetKeymapDoom
                | Self::SetKeymapVsCode
                | Self::SetKeymapZed
                | Self::ReloadConfig
                | Self::ReloadPlugins
                | Self::GotoDefinition
                | Self::Hover
                | Self::TriggerCompletion
                | Self::RenameSymbol
                | Self::FormatBuffer
                | Self::ToggleSidebar
                | Self::NextDiagnostic
                | Self::PrevDiagnostic
                | Self::PluginCommand { .. }
                | Self::PluginMode(_)
                | Self::InspectPlugin(_)
                | Self::PluginKeyAction(_)
                | Self::ToggleZenMode
                | Self::ToggleMinimalMode
                | Self::ToggleCompactChrome
                | Self::FollowLink
                | Self::ToggleFoldAtCursor
                | Self::CycleGlobalFolds
                | Self::OrgCycleTodo
                | Self::OrgToggleCheckbox
                | Self::OrgPromote
                | Self::OrgDemote
                | Self::OpenVaultGraph
                | Self::OpenOrgAgenda
                | Self::ToggleTerminal
                | Self::OpenProjects
                | Self::ToggleAgentMode
                | Self::ToggleAgentFollow
                | Self::OpenWrapped
                | Self::OpenPluginManager
                | Self::OpenStartPage
                | Self::ToggleFileTree
                | Self::ToggleWrappedCanvas
                | Self::ExportWrappedPng
                | Self::OpenCheatsheet
                | Self::OpenGitWorkbench
                | Self::OpenReviews
                | Self::ChangeZeile
                | Self::OpenSettings
                | Self::EditConfigSource
                | Self::ToggleLigatures
                | Self::ToggleNerdFont
                | Self::IncreaseFontSize
                | Self::DecreaseFontSize
                | Self::ResetFontSize
        )
    }
}

// ----- keymap presets ---------------------------------------------------------------

/// A built-in keymap "home": the bindings a user starts from before
/// `config.mr` overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum KeymapPreset {
    /// Selection-first modal editing.
    #[default]
    Helix,
    /// Verb-first Vim/Neovim modal editing with a Space leader.
    Neovim,
    /// Modeless Emacs chords (`C-x`, `C-h`, `M-x`).
    Emacs,
    /// Evil (Vim) motions plus the Doom Emacs Space mnemonic tree.
    Doom,
    /// VS Code shortcuts and direct typing.
    VsCode,
    /// Zed shortcuts and direct typing.
    Zed,
}

impl KeymapPreset {
    /// Every preset, in picker order.
    pub const ALL: [Self; 6] = [
        Self::Helix,
        Self::Neovim,
        Self::Emacs,
        Self::Doom,
        Self::VsCode,
        Self::Zed,
    ];

    /// Parses a preset id or alias, ignoring case and surrounding whitespace.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "helix" | "hx" => Some(Self::Helix),
            "neovim" | "nvim" | "vim" => Some(Self::Neovim),
            "emacs" => Some(Self::Emacs),
            "doom" | "doom-emacs" | "doom_emacs" => Some(Self::Doom),
            "vscode" | "vs-code" | "vs_code" | "code" => Some(Self::VsCode),
            "zed" => Some(Self::Zed),
            _ => None,
        }
    }

    /// The stable lowercase id used in config and session files.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Helix => "helix",
            Self::Neovim => "neovim",
            Self::Emacs => "emacs",
            Self::Doom => "doom",
            Self::VsCode => "vscode",
            Self::Zed => "zed",
        }
    }

    /// The display name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Helix => "Helix",
            Self::Neovim => "Neovim",
            Self::Emacs => "Emacs",
            Self::Doom => "Doom Emacs",
            Self::VsCode => "VS Code",
            Self::Zed => "Zed",
        }
    }

    /// The short status-bar badge.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Helix => "HELIX",
            Self::Neovim => "NVIM",
            Self::Emacs => "EMACS",
            Self::Doom => "DOOM",
            Self::VsCode => "VSCODE",
            Self::Zed => "ZED",
        }
    }

    /// A one-line description of the home's editing style.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Helix => "Selection-first modal editing: select, then act (space menu, gd, x, d)",
            Self::Neovim => "Verb-first Vim motions (dd, yy, gg, C-w) with a Space leader",
            Self::Emacs => "Modeless chords: C-x C-f, C-x C-s, C-k, C-y, M-x",
            Self::Doom => "Evil Vim motions plus Doom's Space mnemonic tree (SPC f f, SPC b b)",
            Self::VsCode => "Direct typing with Quick Open (C-p) and C-k shortcuts",
            Self::Zed => "Direct typing with Quick Open (C-p) and the bottom dock (C-j)",
        }
    }

    /// Every preset, in picker order.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &Self::ALL
    }

    /// Whether this home starts in Insert mode.
    #[must_use]
    pub const fn is_modeless(&self) -> bool {
        matches!(self, Self::Emacs | Self::VsCode | Self::Zed)
    }

    /// The mode the editor rests in.
    #[must_use]
    pub const fn default_mode(self) -> Mode {
        if self.is_modeless() {
            Mode::Insert
        } else {
            Mode::Normal
        }
    }

    /// The `SetKeymap*` command that selects this preset.
    #[must_use]
    pub const fn command(self) -> CommandId {
        match self {
            Self::Helix => CommandId::SetKeymapHelix,
            Self::Neovim => CommandId::SetKeymapNeovim,
            Self::Emacs => CommandId::SetKeymapEmacs,
            Self::Doom => CommandId::SetKeymapDoom,
            Self::VsCode => CommandId::SetKeymapVsCode,
            Self::Zed => CommandId::SetKeymapZed,
        }
    }

    /// True when Normal-mode motions select text (Helix). Otherwise motions
    /// only move the cursor, as in Vim and Emacs.
    #[must_use]
    pub const fn selection_first(self) -> bool {
        matches!(self, Self::Helix)
    }

    /// True when Alt is written `M-` (Meta), as in Emacs and Doom.
    #[must_use]
    pub const fn uses_meta_notation(self) -> bool {
        matches!(self, Self::Emacs | Self::Doom)
    }

    /// Formats one key in this preset's notation (`A-x` in Helix and Neovim,
    /// `M-x` in Emacs and Doom).
    #[must_use]
    pub fn format_key(self, key: &KeyInput) -> String {
        if self.uses_meta_notation() {
            key.to_emacs_string()
        } else {
            key.to_string()
        }
    }

    /// Formats a key sequence, space-separated (`space f f`, `C-x C-f`).
    #[must_use]
    pub fn format_keys(self, keys: &[KeyInput]) -> String {
        keys.iter()
            .map(|k| self.format_key(k))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl fmt::Display for KeymapPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

// ----- keymap -----------------------------------------------------------------------

/// What a key sequence resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAction {
    Command(CommandId),
    /// Waits for one more character, then runs `FindChar(char, inclusive)`.
    AwaitChar {
        inclusive: bool,
    },
}

/// A node or leaf in the keymap trie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyTrie {
    Leaf(KeyAction),
    Node(KeyTrieNode),
}

/// An inner keymap node: a labelled group of bindings.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyTrieNode {
    pub label: String,
    pub children: BTreeMap<KeyInput, KeyTrie>,
}

impl KeyTrieNode {
    fn get(&self, keys: &[KeyInput]) -> Option<&KeyTrie> {
        let (first, rest) = keys.split_first()?;
        let child = self.children.get(first)?;
        if rest.is_empty() {
            return Some(child);
        }
        match child {
            KeyTrie::Node(n) => n.get(rest),
            KeyTrie::Leaf(_) => None,
        }
    }

    fn insert(&mut self, keys: &[KeyInput], action: KeyAction) {
        let Some((first, rest)) = keys.split_first() else {
            return;
        };
        if rest.is_empty() {
            self.children.insert(*first, KeyTrie::Leaf(action));
            return;
        }
        let entry = self
            .children
            .entry(*first)
            .or_insert_with(|| KeyTrie::Node(KeyTrieNode::default()));
        if let KeyTrie::Leaf(_) = entry {
            *entry = KeyTrie::Node(KeyTrieNode::default());
        }
        if let KeyTrie::Node(n) = entry {
            n.insert(rest, action);
        }
    }

    /// Every binding below this node, with the keys that lead there after `path`.
    fn leaves(&self, path: &mut Vec<KeyInput>, out: &mut Vec<(Vec<KeyInput>, KeyAction)>) {
        for (key, child) in &self.children {
            path.push(*key);
            match child {
                KeyTrie::Leaf(action) => out.push((path.clone(), action.clone())),
                KeyTrie::Node(n) => n.leaves(path, out),
            }
            path.pop();
        }
    }

    fn node_mut(&mut self, keys: &[KeyInput]) -> Option<&mut Self> {
        let Some((first, rest)) = keys.split_first() else {
            return Some(self);
        };
        match self.children.get_mut(first)? {
            KeyTrie::Node(n) => n.node_mut(rest),
            KeyTrie::Leaf(_) => None,
        }
    }

    fn remove(&mut self, keys: &[KeyInput]) -> bool {
        let Some((last, parent)) = keys.split_last() else {
            return false;
        };
        self.node_mut(parent)
            .is_some_and(|n| n.children.remove(last).is_some())
    }
}

/// Result of feeding one key to the keymap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeymapResult {
    Matched(CommandId),
    /// The key extended a pending sequence.
    Pending,
    /// A pending sequence ended without a match.
    Cancelled,
    /// A single key with no binding.
    NotFound(KeyInput),
}

/// An invalid key or override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapError {
    pub input: String,
    pub message: String,
}

impl fmt::Display for KeymapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.input, self.message)
    }
}

impl std::error::Error for KeymapError {}

/// One binding of a keymap, ready for a which-key sheet or a cheatsheet.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyBindingEntry {
    /// The key sequence in the keymap's notation (`space f f`, `C-x C-f`).
    pub chord: String,
    /// The parsed key sequence, for matching against pending keys.
    pub keys: Vec<KeyInput>,
    /// The label of the innermost labelled prefix (`Window`, `Find`), or the
    /// command's palette category for bindings outside any group.
    pub group: String,
    /// The command's human description.
    pub description: String,
    pub command: CommandId,
    /// Who bound it: `config.mr`, a plugin or a live session. `None` for the keymap home.
    pub owner: Option<String>,
}

/// The owner of bindings that come from the person's own config.
pub const CONFIG_OWNER: &str = "config.mr";

/// Who bound a key, and what they call it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mark {
    owner: String,
    label: Option<String>,
}

/// One key of a [`KeyLayer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerKey {
    pub mode: Mode,
    pub keys: Vec<KeyInput>,
    /// `None` takes the binding away (`no_op`).
    pub command: Option<CommandId>,
    /// What the owner calls the command, for hints.
    pub label: Option<String>,
    /// The command itself needs a yes, even when the key did nothing before. True for one
    /// that is sealed or can lose work.
    pub asks: bool,
}

/// The keys one plugin or live session binds on top of everything below it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyLayer {
    /// Who the keys belong to, as the person reads it.
    pub owner: String,
    pub keys: Vec<LayerKey>,
}

impl KeyLayer {
    /// Reads a layer in the notation of `config.mr`. `resolve` turns a value into a command
    /// and what its owner calls it. One key that makes no sense fails the whole layer.
    pub fn parse<'a>(
        owner: &str,
        bindings: impl IntoIterator<Item = (&'a String, &'a String)>,
        preset: KeymapPreset,
        resolve: impl Fn(&str) -> Option<(CommandId, Option<String>)>,
    ) -> Result<Self, KeymapError> {
        let mut layer = Self {
            owner: owner.to_owned(),
            keys: Vec::new(),
        };
        for (raw_keys, raw_command) in bindings {
            let (mode, keys) = parse_binding(raw_keys, preset)?;
            let (command, label) = if raw_command.trim() == NO_OP {
                (None, None)
            } else {
                let (command, label) = resolve(raw_command).ok_or_else(|| KeymapError {
                    input: raw_keys.clone(),
                    message: format!("there is no command `{raw_command}`"),
                })?;
                (Some(command), label)
            };
            let asks = command
                .as_ref()
                .is_some_and(|c| c.is_sealed() || c.can_lose_work());
            layer.keys.push(LayerKey {
                mode,
                keys,
                command,
                label,
                asks,
            });
        }
        Ok(layer)
    }

    /// The same layer, where commands that `asks` names need a yes as well.
    #[must_use]
    pub fn asking(mut self, asks: impl Fn(&CommandId) -> bool) -> Self {
        for key in &mut self.keys {
            key.asks |= key.command.as_ref().is_some_and(&asks);
        }
        self
    }
}

/// A binding that a layer took away or gave another meaning, or a key that did nothing and now
/// runs a command that [asks](LayerKey::asks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Displaced {
    pub mode: Mode,
    /// The key the layer binds, in the notation of the home.
    pub key: String,
    /// The binding that no longer works. Longer or shorter than `key` when one hides the
    /// other.
    pub lost: String,
    /// The command that key ran. Empty when it did nothing.
    pub was: String,
    /// The command `key` runs now, or `None` when it does nothing.
    pub now: Option<CommandId>,
}

impl Displaced {
    /// Whether nothing is lost, and the question is only about what the key runs now.
    #[must_use]
    pub const fn is_new_key(&self) -> bool {
        self.was.is_empty()
    }

    /// Whether a yes to `self` is one to `other` too. Who agreed to a command on a key that
    /// did something also agreed to it on the free key.
    #[must_use]
    pub fn covers(&self, other: &Self) -> bool {
        self == other
            || other.is_new_key()
                && (self.mode, &self.key, &self.now) == (other.mode, &other.key, &other.now)
    }

    /// Whether the layer took this away with `keys` in `mode`.
    #[must_use]
    pub fn is_about(&self, mode: Mode, keys: &[KeyInput], preset: KeymapPreset) -> bool {
        self.mode == mode && self.key == preset.format_keys(keys)
    }

    /// As [`Self::is_about`], for a binding as `config.mr` writes it.
    #[must_use]
    pub fn is_of(&self, raw: &str, preset: KeymapPreset) -> bool {
        parse_binding(raw, preset).is_ok_and(|(mode, keys)| self.is_about(mode, &keys, preset))
    }

    /// The key as `config.mr` writes it.
    #[must_use]
    pub fn raw(&self) -> String {
        format!("{}:{}", self.mode.name().to_lowercase(), self.key)
    }
}

/// The value that unbinds a key.
const NO_OP: &str = "no_op";

/// `"[mode:]keys"` in the notation of `preset`. Without a mode it is Normal mode.
pub fn parse_binding(
    raw: &str,
    preset: KeymapPreset,
) -> Result<(Mode, Vec<KeyInput>), KeymapError> {
    let (mode, keys) = match raw.split_once(':') {
        Some(("normal", rest)) => (Mode::Normal, rest),
        Some(("insert", rest)) => (Mode::Insert, rest),
        Some(("select", rest)) => (Mode::Select, rest),
        _ => (Mode::Normal, raw),
    };
    let keys = KeyInput::parse_sequence_for(keys, preset)?;
    Ok((mode, keys.into_iter().map(KeyInput::normalized).collect()))
}

/// Per-mode keymap tries plus the pending-key state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    modes: BTreeMap<Mode, KeyTrieNode>,
    pending: Vec<KeyInput>,
    pending_mode: Mode,
    awaiting_char: Option<bool>,
    preset: KeymapPreset,
    /// Bindings that do not come from the home.
    marks: BTreeMap<(Mode, Vec<KeyInput>), Mark>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::helix()
    }
}

/// Parses a built-in key sequence. Every built-in table is covered by tests,
/// so a typo fails loudly in debug builds.
fn builtin_keys(s: &str) -> Vec<KeyInput> {
    let parsed = KeyInput::parse_sequence(s);
    debug_assert!(parsed.is_ok(), "invalid built-in key sequence {s:?}");
    parsed.unwrap_or_default()
}

const fn cmd(c: CommandId) -> KeyAction {
    KeyAction::Command(c)
}

fn plugin_buffer(name: &str) -> KeyAction {
    cmd(CommandId::OpenPluginBuffer(name.to_owned()))
}

fn plugin_panel(name: &str) -> KeyAction {
    cmd(CommandId::OpenPluginPanel(name.to_owned()))
}

/// Notes, Org, vault, fold, and focus bindings shared by the Space-leader
/// homes (Helix, Neovim, Doom).
fn notes_leader_bindings() -> Vec<(&'static str, KeyAction)> {
    use CommandId as C;
    vec![
        ("g f", cmd(C::FollowLink)),
        ("tab", cmd(C::ToggleFoldAtCursor)),
        ("S-tab", cmd(C::CycleGlobalFolds)),
        ("space z", cmd(C::ToggleZenMode)),
        ("space Z", cmd(C::ToggleMinimalMode)),
        ("space t z", cmd(C::ToggleZenMode)),
        ("space t d", cmd(C::ToggleCompactChrome)),
        ("space a", cmd(C::OpenOrgAgenda)),
        ("space n a", cmd(C::OpenOrgAgenda)),
        ("space n t", cmd(C::OrgCycleTodo)),
        ("space n c", cmd(C::OrgToggleCheckbox)),
        ("space n lt", cmd(C::OrgPromote)),
        ("space n gt", cmd(C::OrgDemote)),
        ("space n f", cmd(C::ToggleFoldAtCursor)),
        ("space n F", cmd(C::CycleGlobalFolds)),
        ("space n l", cmd(C::FollowLink)),
        ("space n g", cmd(C::OpenVaultGraph)),
        ("space n b", plugin_panel("vault_graph")),
        ("space v g", cmd(C::OpenVaultGraph)),
        ("space v b", plugin_panel("vault_graph")),
    ]
}

/// Terminal, project, agent, stats, and plugin bindings shared by the
/// Space-leader homes (Helix, Neovim, Doom), bound in Normal mode.
fn workbench_leader_bindings() -> Vec<(&'static str, KeyAction)> {
    use CommandId as C;
    vec![
        ("C-`", cmd(C::ToggleTerminal)),
        ("space T", cmd(C::ToggleTerminal)),
        ("space P", cmd(C::OpenProjects)),
        ("space A", cmd(C::ToggleAgentMode)),
        ("space F", cmd(C::ToggleAgentFollow)),
        ("space W", cmd(C::OpenWrapped)),
        ("space h p", cmd(C::OpenPluginManager)),
        ("space h m", cmd(C::CheckPlugin)),
        ("space h M", cmd(C::TestPlugin)),
        ("space ?", cmd(C::OpenCheatsheet)),
        ("space h s", cmd(C::OpenStartPage)),
    ]
}

/// The terminal toggle that also works while typing, in every home.
fn terminal_insert_bindings() -> Vec<(&'static str, KeyAction)> {
    vec![("C-`", cmd(CommandId::ToggleTerminal))]
}

/// Git workbench, config source, and font toggle bindings shared by the
/// Space-leader homes (Helix, Neovim, Doom), bound in Normal mode. Every
/// chord is free in all three homes; see [`Keymap::binding_conflict`].
fn studio_leader_bindings() -> Vec<(&'static str, KeyAction)> {
    use CommandId as C;
    vec![
        ("space G", cmd(C::OpenGitWorkbench)),
        ("space h c", cmd(C::EditConfigSource)),
        ("space t l", cmd(C::ToggleLigatures)),
        ("space t n", cmd(C::ToggleNerdFont)),
    ]
}

/// The pull / merge request view in the Space-leader homes (Helix, Neovim,
/// Doom), bound in Normal mode. `space R` sits next to the workbench's
/// `space G` and is free in all three homes; Neovim and Doom also get
/// `space g r` under their Git group (Helix's `space g` is a leaf, the
/// git.status plugin, so it cannot start a longer chord).
fn reviews_leader_bindings() -> Vec<(&'static str, KeyAction)> {
    vec![("space R", cmd(CommandId::OpenReviews))]
}

/// Font zoom chords (Ctrl with `=`, `+`, `-`, `0`), bound in every mode of
/// every home.
fn font_size_bindings() -> Vec<(&'static str, KeyAction)> {
    use CommandId as C;
    vec![
        ("C-=", cmd(C::IncreaseFontSize)),
        ("C-+", cmd(C::IncreaseFontSize)),
        ("C-minus", cmd(C::DecreaseFontSize)),
        ("C-0", cmd(C::ResetFontSize)),
    ]
}

const NORMAL_SELECT: &[Mode] = &[Mode::Normal, Mode::Select];
const EMACS_MODES: &[Mode] = &[Mode::Normal, Mode::Insert, Mode::Select];
const EDITING_MODES: &[Mode] = &[Mode::Normal, Mode::Insert, Mode::Select];

impl Keymap {
    /// A keymap with no bindings.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            modes: BTreeMap::new(),
            pending: Vec::new(),
            pending_mode: Mode::Normal,
            awaiting_char: None,
            preset: KeymapPreset::Helix,
            marks: BTreeMap::new(),
        }
    }

    fn empty_for(preset: KeymapPreset) -> Self {
        Self {
            preset,
            ..Self::empty()
        }
    }

    /// The built-in bindings of `preset`.
    #[must_use]
    pub fn for_preset(preset: KeymapPreset) -> Self {
        match preset {
            KeymapPreset::Helix => Self::helix(),
            KeymapPreset::Neovim => Self::neovim(),
            KeymapPreset::Emacs => Self::emacs(),
            KeymapPreset::Doom => Self::doom(),
            KeymapPreset::VsCode => Self::vscode(),
            KeymapPreset::Zed => Self::zed(),
        }
    }

    /// The preset these bindings started from.
    #[must_use]
    pub const fn preset(&self) -> KeymapPreset {
        self.preset
    }

    fn bind_table(&mut self, modes: &[Mode], table: &[(&str, KeyAction)]) {
        for mode in modes {
            for (keys, action) in table {
                self.bind_action(*mode, &builtin_keys(keys), action.clone());
            }
        }
    }

    /// Like `bind_table`, for chords that must be free: in debug builds a
    /// chord that would replace or shadow an existing binding panics, so a
    /// new built-in binding can never silently steal a key.
    fn bind_free_table(&mut self, modes: &[Mode], table: &[(&str, KeyAction)]) {
        for mode in modes {
            for (keys, action) in table {
                let keys = builtin_keys(keys);
                let conflict = self.binding_conflict(*mode, &keys);
                debug_assert!(
                    conflict.is_none(),
                    "{} {mode:?}: {}",
                    self.preset.id(),
                    conflict.unwrap_or_default()
                );
                self.bind_action(*mode, &keys, action.clone());
            }
        }
    }

    /// Why binding `keys` in `mode` would replace or shadow an existing
    /// binding, or `None` when the chord is free. A chord is taken when it
    /// is bound itself, names a group of longer chords, or starts with a
    /// shorter chord that is already bound.
    #[must_use]
    pub fn binding_conflict(&self, mode: Mode, keys: &[KeyInput]) -> Option<String> {
        let keys: Vec<KeyInput> = keys.iter().map(|k| k.normalized()).collect();
        if keys.is_empty() {
            return Some("empty key sequence".to_owned());
        }
        let root = self.modes.get(&mode)?;
        for end in 1..=keys.len() {
            let chord = self.preset.format_keys(&keys[..end]);
            match root.get(&keys[..end])? {
                KeyTrie::Leaf(action) => {
                    let what = match action {
                        KeyAction::Command(c) => c.name(),
                        KeyAction::AwaitChar { inclusive: true } => "find_char".to_owned(),
                        KeyAction::AwaitChar { inclusive: false } => "till_char".to_owned(),
                    };
                    return Some(if end == keys.len() {
                        format!("{chord} is already bound to {what}")
                    } else {
                        format!("{chord} is bound to {what}, so it cannot start a longer chord")
                    });
                }
                KeyTrie::Node(n) if end == keys.len() => {
                    let label = if n.label.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", n.label)
                    };
                    return Some(format!("{chord} is a key group{label}"));
                }
                KeyTrie::Node(_) => {}
            }
        }
        None
    }

    fn label_table(&mut self, modes: &[Mode], labels: &[(&str, &str)]) {
        for mode in modes {
            for (keys, label) in labels {
                self.set_group_label(*mode, &builtin_keys(keys), label);
            }
        }
    }

    /// The default Helix-style bindings. Same as [`Keymap::helix`].
    #[must_use]
    pub fn helix_default() -> Self {
        Self::helix()
    }

    /// The Helix home: selection-first modal editing with the Space menu.
    #[must_use]
    pub fn helix() -> Self {
        use CommandId as C;
        let mut km = Self::empty_for(KeymapPreset::Helix);
        let k = builtin_keys;

        let normal: Vec<(&str, KeyAction)> = vec![
            ("h", cmd(C::MoveLeft)),
            ("left", cmd(C::MoveLeft)),
            ("l", cmd(C::MoveRight)),
            ("right", cmd(C::MoveRight)),
            ("j", cmd(C::MoveDown)),
            ("down", cmd(C::MoveDown)),
            ("k", cmd(C::MoveUp)),
            ("up", cmd(C::MoveUp)),
            ("w", cmd(C::WordForward)),
            ("b", cmd(C::WordBackward)),
            ("e", cmd(C::WordEnd)),
            ("x", cmd(C::ExtendLine)),
            ("%", cmd(C::SelectAll)),
            ("v", cmd(C::SelectMode)),
            ("i", cmd(C::InsertBefore)),
            ("a", cmd(C::InsertAfter)),
            ("I", cmd(C::InsertLineStart)),
            ("A", cmd(C::InsertLineEnd)),
            ("o", cmd(C::OpenBelow)),
            ("O", cmd(C::OpenAbove)),
            ("d", cmd(C::DeleteSelection)),
            ("c", cmd(C::ChangeSelection)),
            ("y", cmd(C::Yank)),
            ("p", cmd(C::PasteAfter)),
            ("P", cmd(C::PasteBefore)),
            ("u", cmd(C::Undo)),
            ("U", cmd(C::Redo)),
            ("C", cmd(C::AddCursorBelow)),
            ("A-C", cmd(C::AddCursorAbove)),
            (",", cmd(C::KeepPrimarySelection)),
            (";", cmd(C::CollapseSelection)),
            ("A-;", cmd(C::FlipSelection)),
            ("gt", cmd(C::Indent)),
            ("lt", cmd(C::Unindent)),
            ("f", KeyAction::AwaitChar { inclusive: true }),
            ("t", KeyAction::AwaitChar { inclusive: false }),
            ("/", cmd(C::SearchPrompt)),
            ("n", cmd(C::SearchNext)),
            ("N", cmd(C::SearchPrev)),
            (":", cmd(C::CommandMode)),
            ("=", cmd(C::FormatBuffer)),
            ("home", cmd(C::LineStart)),
            ("end", cmd(C::LineEnd)),
            ("pageup", cmd(C::PageUp)),
            ("pagedown", cmd(C::PageDown)),
            ("C-b", cmd(C::PageUp)),
            ("C-f", cmd(C::PageDown)),
            ("esc", cmd(C::NormalMode)),
            ("C-S-p", cmd(C::OpenCommandPalette)),
            ("g g", cmd(C::DocStart)),
            ("g e", cmd(C::DocEnd)),
            ("g h", cmd(C::LineStart)),
            ("g l", cmd(C::LineEnd)),
            ("g s", cmd(C::FirstNonBlank)),
            ("g d", cmd(C::GotoDefinition)),
            ("m m", cmd(C::MatchBracket)),
            ("] d", cmd(C::NextDiagnostic)),
            ("[ d", cmd(C::PrevDiagnostic)),
            ("space f", cmd(C::OpenFilePicker)),
            ("space /", cmd(C::OpenGlobalSearch)),
            ("space b", cmd(C::OpenBufferPicker)),
            ("space p", cmd(C::OpenCommandPalette)),
            ("space m", cmd(C::ToggleMarkdownProjection)),
            ("space g", plugin_buffer("git.status")),
            ("space o", plugin_buffer("outline")),
            ("space d", plugin_buffer("diagnostics")),
            ("space k", cmd(C::Hover)),
            ("space r", cmd(C::RenameSymbol)),
            ("space e", cmd(C::ToggleFileTree)),
            ("space E", cmd(C::ToggleSidebar)),
            ("space t t", cmd(C::OpenThemePicker)),
            ("space t k", cmd(C::OpenKeymapPicker)),
            ("space t m", cmd(C::ToggleMarkdownProjection)),
            ("space h d", cmd(C::OpenInspector)),
            ("space h r", cmd(C::ReloadConfig)),
        ];
        let normal: Vec<(&str, KeyAction)> = normal
            .into_iter()
            .chain(notes_leader_bindings())
            .chain(workbench_leader_bindings())
            .collect();
        let window: Vec<(&str, CommandId)> = vec![
            ("v", C::SplitVertical),
            ("s", C::SplitHorizontal),
            ("h", C::FocusLeft),
            ("j", C::FocusDown),
            ("k", C::FocusUp),
            ("l", C::FocusRight),
            ("q", C::ClosePane),
            ("=", C::EqualizeSplits),
            ("m", C::ToggleMaximizePane),
            ("+", C::GrowSplit),
            ("minus", C::ShrinkSplit),
        ];
        km.bind_table(NORMAL_SELECT, &normal);
        for mode in [Mode::Normal, Mode::Select] {
            for prefix in ["space w", "C-w"] {
                for (key, c) in &window {
                    let mut seq = k(prefix);
                    seq.extend(k(key));
                    km.bind(mode, &seq, c.clone());
                }
            }
        }
        km.label_table(
            NORMAL_SELECT,
            &[
                ("g", "Goto"),
                ("m", "Match"),
                ("]", "Next"),
                ("[", "Previous"),
                ("space", "Space"),
                ("space w", "Window"),
                ("space t", "Theme / Toggle"),
                ("space h", "Help / Debug"),
                ("space n", "Notes / Org"),
                ("space v", "Vault / Graph"),
                ("C-w", "Window"),
            ],
        );
        km.bind(Mode::Select, &k("v"), C::NormalMode);

        let insert: Vec<(&str, KeyAction)> = vec![
            ("esc", cmd(C::NormalMode)),
            ("ret", cmd(C::InsertNewline)),
            ("backspace", cmd(C::Backspace)),
            ("del", cmd(C::DeleteForward)),
            ("tab", cmd(C::InsertText("    ".into()))),
            ("left", cmd(C::MoveLeft)),
            ("right", cmd(C::MoveRight)),
            ("up", cmd(C::MoveUp)),
            ("down", cmd(C::MoveDown)),
            ("home", cmd(C::LineStart)),
            ("end", cmd(C::LineEnd)),
            ("C-x", cmd(C::TriggerCompletion)),
            ("C-S-p", cmd(C::OpenCommandPalette)),
        ];
        km.bind_table(&[Mode::Insert], &insert);
        km.bind_table(&[Mode::Insert], &terminal_insert_bindings());
        // `space g` stays on the git.status plugin, so the workbench takes
        // `space G`.
        km.bind_free_table(NORMAL_SELECT, &studio_leader_bindings());
        km.bind_free_table(NORMAL_SELECT, &[("space ,", cmd(C::OpenSettings))]);
        km.bind_free_table(NORMAL_SELECT, &reviews_leader_bindings());
        km.bind_free_table(EDITING_MODES, &font_size_bindings());
        km
    }

    /// Vim motions and verbs shared by the Neovim and Doom homes.
    fn vim_core(preset: KeymapPreset) -> Self {
        use CommandId as C;
        let mut km = Self::empty_for(preset);

        // Motions extend in Select (Visual) mode and move in Normal mode.
        let motions: Vec<(&str, KeyAction)> = vec![
            ("h", cmd(C::MoveLeft)),
            ("left", cmd(C::MoveLeft)),
            ("l", cmd(C::MoveRight)),
            ("right", cmd(C::MoveRight)),
            ("j", cmd(C::MoveDown)),
            ("down", cmd(C::MoveDown)),
            ("k", cmd(C::MoveUp)),
            ("up", cmd(C::MoveUp)),
            ("w", cmd(C::WordForward)),
            ("b", cmd(C::WordBackward)),
            ("e", cmd(C::WordEnd)),
            ("0", cmd(C::LineStart)),
            ("home", cmd(C::LineStart)),
            ("$", cmd(C::LineEnd)),
            ("end", cmd(C::LineEnd)),
            ("^", cmd(C::FirstNonBlank)),
            ("g g", cmd(C::DocStart)),
            ("G", cmd(C::DocEnd)),
            ("%", cmd(C::MatchBracket)),
            ("f", KeyAction::AwaitChar { inclusive: true }),
            ("t", KeyAction::AwaitChar { inclusive: false }),
            ("C-d", cmd(C::PageDown)),
            ("C-u", cmd(C::PageUp)),
            ("pagedown", cmd(C::PageDown)),
            ("pageup", cmd(C::PageUp)),
            ("n", cmd(C::SearchNext)),
            ("N", cmd(C::SearchPrev)),
            (":", cmd(C::CommandMode)),
            ("C-S-p", cmd(C::OpenCommandPalette)),
        ];
        km.bind_table(NORMAL_SELECT, &motions);

        let normal: Vec<(&str, KeyAction)> = vec![
            ("i", cmd(C::InsertBefore)),
            ("a", cmd(C::InsertAfter)),
            ("I", cmd(C::InsertLineStart)),
            ("A", cmd(C::InsertLineEnd)),
            ("o", cmd(C::OpenBelow)),
            ("O", cmd(C::OpenAbove)),
            ("x", cmd(C::DeleteSelection)),
            ("D", cmd(C::KillToLineEnd)),
            ("d d", cmd(C::DeleteLine)),
            ("y y", cmd(C::YankLine)),
            ("p", cmd(C::PasteAfter)),
            ("P", cmd(C::PasteBefore)),
            ("u", cmd(C::Undo)),
            ("C-r", cmd(C::Redo)),
            ("v", cmd(C::SelectMode)),
            ("/", cmd(C::SearchPrompt)),
            ("esc", cmd(C::NormalMode)),
            ("> >", cmd(C::Indent)),
            ("< <", cmd(C::Unindent)),
            ("K", cmd(C::Hover)),
            ("g d", cmd(C::GotoDefinition)),
            ("] d", cmd(C::NextDiagnostic)),
            ("[ d", cmd(C::PrevDiagnostic)),
            ("] b", cmd(C::CycleNextBuffer)),
            ("[ b", cmd(C::CyclePrevBuffer)),
            ("C-w v", cmd(C::SplitVertical)),
            ("C-w s", cmd(C::SplitHorizontal)),
            ("C-w h", cmd(C::FocusLeft)),
            ("C-w j", cmd(C::FocusDown)),
            ("C-w k", cmd(C::FocusUp)),
            ("C-w l", cmd(C::FocusRight)),
            ("C-w w", cmd(C::FocusNextPane)),
            ("C-w C-w", cmd(C::FocusNextPane)),
            ("C-w q", cmd(C::ClosePane)),
            ("C-w =", cmd(C::EqualizeSplits)),
            ("C-w m", cmd(C::ToggleMaximizePane)),
            ("C-w +", cmd(C::GrowSplit)),
            ("C-w minus", cmd(C::ShrinkSplit)),
        ];
        km.bind_table(&[Mode::Normal], &normal);
        km.label_table(
            &[Mode::Normal],
            &[
                ("g", "Goto"),
                ("d", "Delete"),
                ("y", "Yank"),
                (">", "Indent"),
                ("<", "Unindent"),
                ("]", "Next"),
                ("[", "Previous"),
                ("C-w", "Window"),
            ],
        );
        km.label_table(&[Mode::Select], &[("g", "Goto")]);

        let visual: Vec<(&str, KeyAction)> = vec![
            ("d", cmd(C::DeleteSelection)),
            ("x", cmd(C::DeleteSelection)),
            ("y", cmd(C::Yank)),
            ("c", cmd(C::ChangeSelection)),
            (">", cmd(C::Indent)),
            ("<", cmd(C::Unindent)),
            ("o", cmd(C::FlipSelection)),
            ("v", cmd(C::NormalMode)),
            ("esc", cmd(C::NormalMode)),
        ];
        km.bind_table(&[Mode::Select], &visual);

        let insert: Vec<(&str, KeyAction)> = vec![
            ("esc", cmd(C::NormalMode)),
            ("ret", cmd(C::InsertNewline)),
            ("backspace", cmd(C::Backspace)),
            ("del", cmd(C::DeleteForward)),
            ("tab", cmd(C::InsertText("    ".into()))),
            ("left", cmd(C::MoveLeft)),
            ("right", cmd(C::MoveRight)),
            ("up", cmd(C::MoveUp)),
            ("down", cmd(C::MoveDown)),
            ("home", cmd(C::LineStart)),
            ("end", cmd(C::LineEnd)),
            ("C-n", cmd(C::TriggerCompletion)),
            ("C-x C-o", cmd(C::TriggerCompletion)),
            ("C-S-p", cmd(C::OpenCommandPalette)),
        ];
        km.bind_table(&[Mode::Insert], &insert);
        km.bind_table(&[Mode::Insert], &terminal_insert_bindings());
        km.label_table(&[Mode::Insert], &[("C-x", "Completion")]);
        km
    }

    /// The Neovim home: verb-first Vim editing with a Space leader in the
    /// style of popular Neovim distributions.
    #[must_use]
    pub fn neovim() -> Self {
        use CommandId as C;
        let mut km = Self::vim_core(KeymapPreset::Neovim);
        let leader: Vec<(&str, KeyAction)> = vec![
            ("C-p", cmd(C::OpenFilePicker)),
            ("space f f", cmd(C::OpenFilePicker)),
            ("space f g", cmd(C::OpenGlobalSearch)),
            ("space f b", cmd(C::OpenBufferPicker)),
            ("space b b", cmd(C::OpenBufferPicker)),
            ("space b d", cmd(C::CloseBuffer)),
            ("space b n", cmd(C::CycleNextBuffer)),
            ("space b p", cmd(C::CyclePrevBuffer)),
            ("space p", cmd(C::OpenCommandPalette)),
            ("space g g", plugin_buffer("git_status")),
            ("space o", plugin_panel("outline")),
            ("space d", plugin_panel("diagnostics")),
            ("space e", cmd(C::ToggleFileTree)),
            ("space E", cmd(C::ToggleSidebar)),
            ("space r n", cmd(C::RenameSymbol)),
            ("space c f", cmd(C::FormatBuffer)),
            ("space t t", cmd(C::OpenThemePicker)),
            ("space t k", cmd(C::OpenKeymapPicker)),
            ("space t m", cmd(C::ToggleMarkdownProjection)),
            ("space h d", cmd(C::OpenInspector)),
            ("space h r", cmd(C::ReloadConfig)),
        ];
        km.bind_table(&[Mode::Normal], &leader);
        km.bind_table(&[Mode::Normal], &notes_leader_bindings());
        km.bind_table(&[Mode::Normal], &workbench_leader_bindings());
        km.label_table(
            &[Mode::Normal],
            &[
                ("space n", "Notes / Org"),
                ("space v", "Vault / Graph"),
                ("space", "Leader"),
                ("space f", "Find"),
                ("space b", "Buffer"),
                ("space g", "Git"),
                ("space r", "Refactor"),
                ("space c", "Code"),
                ("space t", "Theme / Toggle"),
                ("space h", "Debug / Help"),
            ],
        );
        km.bind_free_table(&[Mode::Normal], &studio_leader_bindings());
        km.bind_free_table(
            &[Mode::Normal],
            &[
                ("space g G", cmd(C::OpenGitWorkbench)),
                ("space ,", cmd(C::OpenSettings)),
            ],
        );
        km.bind_free_table(&[Mode::Normal], &reviews_leader_bindings());
        km.bind_free_table(&[Mode::Normal], &[("space g r", cmd(C::OpenReviews))]);
        km.bind_free_table(EDITING_MODES, &font_size_bindings());
        km
    }

    /// The Doom Emacs home: Evil (Vim) motions plus Doom's Space mnemonic
    /// leader tree.
    #[must_use]
    pub fn doom() -> Self {
        use CommandId as C;
        let mut km = Self::vim_core(KeymapPreset::Doom);
        let leader: Vec<(&str, KeyAction)> = vec![
            ("A-x", cmd(C::OpenCommandPalette)),
            ("space :", cmd(C::OpenCommandPalette)),
            ("space space", cmd(C::OpenFilePicker)),
            ("space .", cmd(C::OpenFilePicker)),
            ("space ,", cmd(C::OpenBufferPicker)),
            ("space /", cmd(C::OpenGlobalSearch)),
            ("space f f", cmd(C::OpenFilePicker)),
            ("space f s", cmd(C::Save)),
            ("space b b", cmd(C::OpenBufferPicker)),
            ("space b k", cmd(C::CloseBuffer)),
            ("space b d", cmd(C::CloseBuffer)),
            ("space b n", cmd(C::CycleNextBuffer)),
            ("space b p", cmd(C::CyclePrevBuffer)),
            ("space g g", plugin_buffer("git_status")),
            ("space s p", cmd(C::OpenGlobalSearch)),
            ("space s s", cmd(C::SearchPrompt)),
            ("space o o", plugin_panel("outline")),
            ("space o d", plugin_panel("diagnostics")),
            ("space o p", cmd(C::ToggleFileTree)),
            ("space o s", cmd(C::ToggleSidebar)),
            ("space c r", cmd(C::RenameSymbol)),
            ("space c f", cmd(C::FormatBuffer)),
            ("space c d", cmd(C::GotoDefinition)),
            ("space c k", cmd(C::Hover)),
            ("space c x", plugin_panel("diagnostics")),
            ("space w v", cmd(C::SplitVertical)),
            ("space w s", cmd(C::SplitHorizontal)),
            ("space w h", cmd(C::FocusLeft)),
            ("space w j", cmd(C::FocusDown)),
            ("space w k", cmd(C::FocusUp)),
            ("space w l", cmd(C::FocusRight)),
            ("space w w", cmd(C::FocusNextPane)),
            ("space w q", cmd(C::ClosePane)),
            ("space w d", cmd(C::ClosePane)),
            ("space w =", cmd(C::EqualizeSplits)),
            ("space w m m", cmd(C::ToggleMaximizePane)),
            ("space w +", cmd(C::GrowSplit)),
            ("space w minus", cmd(C::ShrinkSplit)),
            ("space t t", cmd(C::OpenThemePicker)),
            ("space t k", cmd(C::OpenKeymapPicker)),
            ("space t m", cmd(C::ToggleMarkdownProjection)),
            ("space h d", cmd(C::OpenInspector)),
            ("space h r", cmd(C::ReloadConfig)),
            ("space h t", cmd(C::OpenThemePicker)),
            ("space q q", cmd(C::Quit)),
            // Doom's projectile prefix.
            ("space p p", cmd(C::OpenProjects)),
        ];
        km.bind_table(&[Mode::Normal], &leader);
        km.bind_table(&[Mode::Normal], &notes_leader_bindings());
        km.bind_table(&[Mode::Normal], &workbench_leader_bindings());
        km.bind_table(
            &[Mode::Select, Mode::Insert],
            &[("A-x", cmd(C::OpenCommandPalette))],
        );
        km.label_table(
            &[Mode::Normal],
            &[
                ("space", "leader"),
                ("space f", "file"),
                ("space b", "buffer"),
                ("space g", "git"),
                ("space s", "search"),
                ("space o", "open"),
                ("space c", "code"),
                ("space w", "window"),
                ("space w m", "maximize"),
                ("space t", "toggle"),
                ("space h", "help"),
                ("space n", "notes"),
                ("space v", "vault"),
                ("space q", "quit"),
                ("space p", "project"),
            ],
        );
        // Doom's `SPC ,` switches buffers, so settings follow Doom's private
        // config chords instead (`SPC f p`, `SPC f P`).
        km.bind_free_table(&[Mode::Normal], &studio_leader_bindings());
        km.bind_free_table(
            &[Mode::Normal],
            &[
                ("space g G", cmd(C::OpenGitWorkbench)),
                ("space f p", cmd(C::OpenSettings)),
                ("space f P", cmd(C::EditConfigSource)),
            ],
        );
        km.bind_free_table(&[Mode::Normal], &reviews_leader_bindings());
        km.bind_free_table(&[Mode::Normal], &[("space g r", cmd(C::OpenReviews))]);
        km.bind_free_table(EDITING_MODES, &font_size_bindings());
        km
    }

    /// The Emacs home: modeless chords. The editor rests in Insert mode, and
    /// Normal and Select mode honor the same chords.
    #[must_use]
    pub fn emacs() -> Self {
        use CommandId as C;
        let mut km = Self::empty_for(KeymapPreset::Emacs);
        let chords: Vec<(&str, KeyAction)> = vec![
            // Motion
            ("C-f", cmd(C::MoveRight)),
            ("C-b", cmd(C::MoveLeft)),
            ("C-n", cmd(C::MoveDown)),
            ("C-p", cmd(C::MoveUp)),
            ("C-a", cmd(C::LineStart)),
            ("C-e", cmd(C::LineEnd)),
            ("A-f", cmd(C::WordForward)),
            ("A-b", cmd(C::WordBackward)),
            ("A-<", cmd(C::DocStart)),
            ("A->", cmd(C::DocEnd)),
            ("C-v", cmd(C::PageDown)),
            ("A-v", cmd(C::PageUp)),
            ("left", cmd(C::MoveLeft)),
            ("right", cmd(C::MoveRight)),
            ("up", cmd(C::MoveUp)),
            ("down", cmd(C::MoveDown)),
            ("home", cmd(C::LineStart)),
            ("end", cmd(C::LineEnd)),
            ("pageup", cmd(C::PageUp)),
            ("pagedown", cmd(C::PageDown)),
            // Editing and the region
            ("C-k", cmd(C::KillToLineEnd)),
            ("C-y", cmd(C::PasteBefore)),
            ("C-/", cmd(C::Undo)),
            ("C-_", cmd(C::Undo)),
            // `C-?` is what Ctrl+Shift+/ reports; `C-M-_` is the Emacs 28
            // `undo-redo` chord.
            ("C-?", cmd(C::Redo)),
            ("C-A-_", cmd(C::Redo)),
            ("C-g", cmd(C::NormalMode)),
            ("C-space", cmd(C::SelectMode)),
            ("A-w", cmd(C::Yank)),
            ("C-w", cmd(C::DeleteSelection)),
            ("C-s", cmd(C::OpenGlobalSearch)),
            ("A-s", cmd(C::SearchPrompt)),
            ("A-.", cmd(C::GotoDefinition)),
            ("A-x", cmd(C::OpenCommandPalette)),
            ("C-S-p", cmd(C::OpenCommandPalette)),
            // C-x: files, buffers, windows
            ("C-x C-f", cmd(C::OpenFilePicker)),
            ("C-x C-s", cmd(C::Save)),
            ("C-x s", cmd(C::SaveAll)),
            ("C-x b", cmd(C::OpenBufferPicker)),
            ("C-x C-b", cmd(C::OpenBufferPicker)),
            ("C-x k", cmd(C::CloseBuffer)),
            ("C-x left", cmd(C::CyclePrevBuffer)),
            ("C-x right", cmd(C::CycleNextBuffer)),
            ("C-x 2", cmd(C::SplitHorizontal)),
            ("C-x 3", cmd(C::SplitVertical)),
            ("C-x 0", cmd(C::ClosePane)),
            ("C-x o", cmd(C::FocusNextPane)),
            ("C-x 1", cmd(C::ToggleMaximizePane)),
            ("C-x +", cmd(C::EqualizeSplits)),
            ("C-x ^", cmd(C::GrowSplit)),
            ("C-x minus", cmd(C::ShrinkSplit)),
            ("C-x d", cmd(C::ToggleFileTree)),
            ("C-x g", plugin_buffer("git_status")),
            ("C-x h", cmd(C::SelectAll)),
            ("C-x u", cmd(C::Undo)),
            ("C-x C-c", cmd(C::Quit)),
            // C-h: help and debugging
            ("C-h d", cmd(C::OpenInspector)),
            ("C-h t", cmd(C::OpenThemePicker)),
            ("C-h k", cmd(C::OpenKeymapPicker)),
            ("C-h r", cmd(C::ReloadConfig)),
            ("C-h o", plugin_panel("outline")),
            ("C-h e", plugin_panel("diagnostics")),
            ("C-h b", cmd(C::OpenCheatsheet)),
            ("C-h ?", cmd(C::OpenCheatsheet)),
            ("C-h s", cmd(C::OpenStartPage)),
            // C-c: notes, Org, vault, and focus
            ("C-c z", cmd(C::ToggleZenMode)),
            ("C-c Z", cmd(C::ToggleMinimalMode)),
            ("C-c o", cmd(C::FollowLink)),
            ("C-c t", cmd(C::OrgCycleTodo)),
            ("C-c c", cmd(C::OrgToggleCheckbox)),
            ("C-c lt", cmd(C::OrgPromote)),
            ("C-c gt", cmd(C::OrgDemote)),
            ("C-c a", cmd(C::OpenOrgAgenda)),
            ("C-c g", cmd(C::OpenVaultGraph)),
            ("C-c b", plugin_panel("vault_graph")),
            ("C-c f", cmd(C::ToggleFoldAtCursor)),
            ("S-tab", cmd(C::CycleGlobalFolds)),
            // Terminal, projects, agents, stats, and plugins
            ("C-`", cmd(C::ToggleTerminal)),
            ("C-c T", cmd(C::ToggleTerminal)),
            ("C-x p", cmd(C::OpenProjects)),
            ("C-c A", cmd(C::ToggleAgentMode)),
            ("C-c F", cmd(C::ToggleAgentFollow)),
            ("C-c W", cmd(C::OpenWrapped)),
            ("C-h p", cmd(C::OpenPluginManager)),
            ("C-h m", cmd(C::CheckPlugin)),
            ("C-h M", cmd(C::TestPlugin)),
            ("C-c d", cmd(C::ToggleCompactChrome)),
        ];
        km.bind_table(EMACS_MODES, &chords);
        km.label_table(
            EMACS_MODES,
            &[
                ("C-x", "File / Window"),
                ("C-h", "Help / Debug"),
                ("C-c", "Notes / Tools"),
            ],
        );

        let insert: Vec<(&str, KeyAction)> = vec![
            ("C-d", cmd(C::DeleteForward)),
            ("ret", cmd(C::InsertNewline)),
            ("backspace", cmd(C::Backspace)),
            ("del", cmd(C::DeleteForward)),
            ("tab", cmd(C::InsertText("    ".into()))),
            ("esc", cmd(C::NormalMode)),
        ];
        km.bind_table(&[Mode::Insert], &insert);

        // Normal and Select are only reached from the palette or the region;
        // they delete the block cursor and return to typing on `esc`/`i`.
        let modal: Vec<(&str, KeyAction)> = vec![
            ("C-d", cmd(C::DeleteSelection)),
            ("del", cmd(C::DeleteSelection)),
            ("esc", cmd(C::NormalMode)),
        ];
        km.bind_table(NORMAL_SELECT, &modal);
        km.bind_table(&[Mode::Normal], &[("i", cmd(C::InsertBefore))]);

        // `C-x g` stays on the git_status plugin; the workbench takes Magit's
        // dispatch chord `C-x M-g`. `C-x C-=`/`C-x C--`/`C-x C-0` are Emacs's
        // own text-scale chords.
        let studio: Vec<(&str, KeyAction)> = vec![
            ("C-x A-g", cmd(C::OpenGitWorkbench)),
            ("C-c G", cmd(C::OpenGitWorkbench)),
            ("C-c ,", cmd(C::OpenSettings)),
            ("C-h c", cmd(C::EditConfigSource)),
            ("C-c L", cmd(C::ToggleLigatures)),
            ("C-c N", cmd(C::ToggleNerdFont)),
            ("C-x C-=", cmd(C::IncreaseFontSize)),
            ("C-x C-+", cmd(C::IncreaseFontSize)),
            ("C-x C-minus", cmd(C::DecreaseFontSize)),
            ("C-x C-0", cmd(C::ResetFontSize)),
        ];
        km.bind_free_table(EMACS_MODES, &studio);
        // Pull / merge requests sit next to the workbench: `C-x M-r` beside
        // `C-x M-g`, and `C-c R` beside `C-c G`.
        km.bind_free_table(
            EMACS_MODES,
            &[
                ("C-x A-r", cmd(C::OpenReviews)),
                ("C-c R", cmd(C::OpenReviews)),
            ],
        );
        km.bind_free_table(EMACS_MODES, &font_size_bindings());
        km
    }

    /// The VS Code home, with Quick Open and Ctrl+K chords.
    #[must_use]
    pub fn vscode() -> Self {
        Self::direct_typing(KeymapPreset::VsCode)
    }

    /// The Zed home, with Quick Open and the Ctrl+J bottom dock shortcut.
    #[must_use]
    pub fn zed() -> Self {
        use CommandId as C;
        let mut km = Self::direct_typing(KeymapPreset::Zed);
        km.bind_free_table(
            EDITING_MODES,
            &[
                ("C-j", cmd(C::ToggleTerminal)),
                ("C-A-a", cmd(C::ToggleAgentMode)),
                ("C-k right", cmd(C::SplitVertical)),
                ("C-k left", cmd(C::SplitVertical)),
            ],
        );
        km
    }

    /// Shortcuts shared by VS Code and Zed when typing or selecting text.
    fn direct_typing(preset: KeymapPreset) -> Self {
        use CommandId as C;
        let mut km = Self::empty_for(preset);
        km.bind_free_table(
            EDITING_MODES,
            &[
                ("C-p", cmd(C::OpenFilePicker)),
                ("C-S-p", cmd(C::OpenCommandPalette)),
                ("F1", cmd(C::OpenCommandPalette)),
                ("C-b", cmd(C::ToggleSidebar)),
                ("C-S-f", cmd(C::OpenGlobalSearch)),
                ("C-f", cmd(C::SearchPrompt)),
                ("C-s", cmd(C::Save)),
                ("C-S-s", cmd(C::SaveAll)),
                ("C-z", cmd(C::Undo)),
                ("C-S-z", cmd(C::Redo)),
                ("C-y", cmd(C::Redo)),
                ("C-w", cmd(C::CloseBuffer)),
                ("C-,", cmd(C::OpenSettings)),
                ("C-S-g", cmd(C::OpenGitWorkbench)),
                ("C-S-r", cmd(C::OpenReviews)),
                ("C-S-a", cmd(C::ToggleAgentMode)),
                ("C-S-o", plugin_panel("outline")),
                // The command prompt accepts a 1-based line number.
                ("C-g", cmd(C::CommandMode)),
                ("C-`", cmd(C::ToggleTerminal)),
                ("C-k C-t", cmd(C::OpenThemePicker)),
                ("C-k C-s", cmd(C::OpenKeymapPicker)),
                ("C-k C-b", cmd(C::OpenCheatsheet)),
                ("C-k C-e", cmd(C::EditConfigSource)),
                ("C-k C-l", cmd(C::ToggleLigatures)),
                ("C-k C-n", cmd(C::ToggleNerdFont)),
                ("F12", cmd(C::GotoDefinition)),
                ("F2", cmd(C::RenameSymbol)),
                ("C-\\", cmd(C::SplitVertical)),
                ("C-a", cmd(C::SelectAll)),
                ("C-c", cmd(C::Yank)),
                ("C-x", cmd(C::DeleteSelection)),
                ("C-v", cmd(C::PasteBefore)),
                ("C-space", cmd(C::TriggerCompletion)),
                ("esc", cmd(C::CollapseSelection)),
                ("left", cmd(C::MoveLeft)),
                ("right", cmd(C::MoveRight)),
                ("up", cmd(C::MoveUp)),
                ("down", cmd(C::MoveDown)),
                ("home", cmd(C::LineStart)),
                ("end", cmd(C::LineEnd)),
                ("pageup", cmd(C::PageUp)),
                ("pagedown", cmd(C::PageDown)),
            ],
        );
        km.label_table(EDITING_MODES, &[("C-k", "Editor")]);
        km.bind_free_table(EDITING_MODES, &font_size_bindings());
        km.bind_free_table(
            &[Mode::Insert],
            &[
                ("ret", cmd(C::InsertNewline)),
                ("backspace", cmd(C::Backspace)),
                ("del", cmd(C::DeleteForward)),
                ("tab", cmd(C::InsertText("    ".into()))),
            ],
        );
        km.bind_free_table(&[Mode::Normal], &[("i", cmd(C::InsertBefore))]);
        km
    }

    /// Binds `keys` in `mode` to `cmd`, replacing any existing binding.
    pub fn bind(&mut self, mode: Mode, keys: &[KeyInput], cmd: CommandId) {
        self.bind_action(mode, keys, KeyAction::Command(cmd));
    }

    pub fn bind_action(&mut self, mode: Mode, keys: &[KeyInput], action: KeyAction) {
        let keys: Vec<KeyInput> = keys.iter().map(|k| k.normalized()).collect();
        self.modes.entry(mode).or_default().insert(&keys, action);
    }

    /// Removes a binding or group. Returns whether something was removed.
    pub fn unbind(&mut self, mode: Mode, keys: &[KeyInput]) -> bool {
        let keys: Vec<KeyInput> = keys.iter().map(|k| k.normalized()).collect();
        self.modes.get_mut(&mode).is_some_and(|n| n.remove(&keys))
    }

    /// Sets the infobox title of a key group.
    pub fn set_group_label(&mut self, mode: Mode, keys: &[KeyInput], label: &str) {
        if let Some(n) = self.modes.get_mut(&mode).and_then(|n| n.node_mut(keys)) {
            label.clone_into(&mut n.label);
        }
    }

    /// Looks up a key sequence.
    #[must_use]
    pub fn lookup(&self, mode: Mode, keys: &[KeyInput]) -> Option<&KeyTrie> {
        let keys: Vec<KeyInput> = keys.iter().map(|k| k.normalized()).collect();
        self.modes.get(&mode)?.get(&keys)
    }

    /// Feeds one key press.
    pub fn feed(&mut self, mode: Mode, key: KeyInput) -> KeymapResult {
        let key = key.normalized();
        if self.pending_mode != mode {
            self.reset_pending();
            self.pending_mode = mode;
        }
        if let Some(inclusive) = self.awaiting_char.take() {
            self.pending.clear();
            return match key.printable_char() {
                Some(c) => KeymapResult::Matched(CommandId::FindChar(c, inclusive)),
                None => KeymapResult::Cancelled,
            };
        }
        self.pending.push(key);
        let found = self
            .modes
            .get(&mode)
            .and_then(|n| n.get(&self.pending))
            .cloned();
        match found {
            Some(KeyTrie::Leaf(KeyAction::Command(cmd))) => {
                self.pending.clear();
                KeymapResult::Matched(cmd)
            }
            Some(KeyTrie::Leaf(KeyAction::AwaitChar { inclusive })) => {
                self.awaiting_char = Some(inclusive);
                KeymapResult::Pending
            }
            Some(KeyTrie::Node(_)) => KeymapResult::Pending,
            None => {
                let single = self.pending.len() == 1;
                self.pending.clear();
                if single {
                    KeymapResult::NotFound(key)
                } else {
                    KeymapResult::Cancelled
                }
            }
        }
    }

    /// Drops any pending key sequence.
    pub fn reset_pending(&mut self) {
        self.pending.clear();
        self.awaiting_char = None;
    }

    #[must_use]
    pub fn pending_keys(&self) -> &[KeyInput] {
        &self.pending
    }

    #[must_use]
    pub fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// The title of the pending group, for the infobox header.
    #[must_use]
    pub fn pending_label(&self) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        if let Some(inclusive) = self.awaiting_char {
            return Some(if inclusive { "Find char" } else { "Till char" }.to_owned());
        }
        match self.modes.get(&self.pending_mode)?.get(&self.pending)? {
            KeyTrie::Node(n) => Some(n.label.clone()),
            KeyTrie::Leaf(_) => None,
        }
    }

    /// `(key, description)` pairs for the Helix pending-key infobox. Empty
    /// when no sequence is pending.
    #[must_use]
    pub fn pending_hints(&self) -> Vec<(String, String)> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        if let Some(inclusive) = self.awaiting_char {
            let what = if inclusive {
                "Select through the next <char>"
            } else {
                "Select up to the next <char>"
            };
            return vec![("<char>".to_owned(), what.to_owned())];
        }
        let Some(KeyTrie::Node(node)) = self
            .modes
            .get(&self.pending_mode)
            .and_then(|n| n.get(&self.pending))
        else {
            return Vec::new();
        };
        node.children
            .iter()
            .map(|(k, t)| {
                let desc = match t {
                    KeyTrie::Leaf(KeyAction::Command(c)) => {
                        let mut keys = self.pending.clone();
                        keys.push(*k);
                        match self.mark(self.pending_mode, &keys) {
                            // The person knows what they wrote themselves.
                            Some(m) if m.owner != CONFIG_OWNER => {
                                let what = m.label.clone().unwrap_or_else(|| c.description());
                                format!("{what} · {}", m.owner)
                            }
                            _ => c.description(),
                        }
                    }
                    KeyTrie::Leaf(KeyAction::AwaitChar { inclusive: true }) => "Find char".into(),
                    KeyTrie::Leaf(KeyAction::AwaitChar { inclusive: false }) => "Till char".into(),
                    KeyTrie::Node(n) if n.label.is_empty() => "…".into(),
                    KeyTrie::Node(n) => n.label.clone(),
                };
                (self.preset.format_key(k), desc)
            })
            .collect()
    }

    /// The shortest key sequence bound to `cmd` in `mode`, formatted for
    /// humans in the active preset's notation (`space f f`, `C-x C-f`,
    /// `M-x`). Reflects `config.mr` overrides. Ties prefer the shorter text.
    #[must_use]
    pub fn binding_for(&self, mode: Mode, cmd: CommandId) -> Option<String> {
        self.binding_for_action(mode, &KeyAction::Command(cmd))
    }

    /// Like [`Keymap::binding_for`], for any [`KeyAction`].
    #[must_use]
    pub fn binding_for_action(&self, mode: Mode, action: &KeyAction) -> Option<String> {
        self.bindings(mode)
            .into_iter()
            .filter(|(_, a)| a == action)
            .map(|(keys, _)| {
                let text = self.preset.format_keys(&keys);
                (keys.len(), text.len(), text)
            })
            .min()
            .map(|(_, _, text)| text)
    }

    /// Every binding in `mode` as `(keys, action)`, in key order.
    #[must_use]
    pub fn bindings(&self, mode: Mode) -> Vec<(Vec<KeyInput>, KeyAction)> {
        let mut out = Vec::new();
        if let Some(root) = self.modes.get(&mode) {
            root.leaves(&mut Vec::new(), &mut out);
        }
        out
    }

    /// Every command binding of the home's resting mode (Normal, or Insert
    /// for Emacs), for the which-key sheet and the cheatsheet. Reflects
    /// overrides. Character-awaiting keys (`f`, `t`) are left out because
    /// they bind no single command.
    #[must_use]
    pub fn bindings_summary(&self) -> Vec<KeyBindingEntry> {
        self.bindings_summary_for(self.preset.default_mode())
    }

    /// Like [`Keymap::bindings_summary`], for `mode`. Entries are in key
    /// order.
    #[must_use]
    pub fn bindings_summary_for(&self, mode: Mode) -> Vec<KeyBindingEntry> {
        fn walk(
            km: &Keymap,
            mode: Mode,
            node: &KeyTrieNode,
            group: Option<&str>,
            path: &mut Vec<KeyInput>,
            out: &mut Vec<KeyBindingEntry>,
        ) {
            for (key, child) in &node.children {
                path.push(*key);
                match child {
                    KeyTrie::Leaf(KeyAction::Command(c)) => {
                        let mark = km.mark(mode, path);
                        out.push(KeyBindingEntry {
                            chord: km.preset.format_keys(path),
                            keys: path.clone(),
                            group: group.map_or_else(|| c.category().to_owned(), str::to_owned),
                            description: mark
                                .and_then(|m| m.label.clone())
                                .unwrap_or_else(|| c.description()),
                            command: c.clone(),
                            owner: mark.map(|m| m.owner.clone()),
                        });
                    }
                    KeyTrie::Leaf(KeyAction::AwaitChar { .. }) => {}
                    KeyTrie::Node(n) => {
                        let label = if n.label.is_empty() {
                            group
                        } else {
                            Some(n.label.as_str())
                        };
                        walk(km, mode, n, label, path, out);
                    }
                }
                path.pop();
            }
        }
        let mut out = Vec::new();
        if let Some(root) = self.modes.get(&mode) {
            walk(self, mode, root, None, &mut Vec::new(), &mut out);
        }
        out
    }

    /// Formats keys in this keymap's preset notation.
    #[must_use]
    pub fn format_keys(&self, keys: &[KeyInput]) -> String {
        self.preset.format_keys(keys)
    }

    fn mark(&self, mode: Mode, keys: &[KeyInput]) -> Option<&Mark> {
        if self.marks.is_empty() {
            return None;
        }
        self.marks.get(&(mode, keys.to_vec()))
    }

    /// Whether a plugin or a live session bound the keys that `key` completes in `mode`.
    /// Ask before [`Self::feed`], which forgets the keys before it.
    #[must_use]
    pub fn bound_by_others(&self, mode: Mode, key: KeyInput) -> bool {
        if self.marks.is_empty() {
            return false;
        }
        let mut keys = if self.pending_mode == mode {
            self.pending.clone()
        } else {
            Vec::new()
        };
        keys.push(key.normalized());
        self.marks
            .get(&(mode, keys))
            .is_some_and(|mark| mark.owner != CONFIG_OWNER)
    }

    /// Applies user overrides from `config.mr`. Keys are `"[mode:]keys"`
    /// (mode is `normal`, `insert`, or `select`; default `normal`) in the
    /// home's notation (`M-x` is Alt+x in Emacs and Doom), values are
    /// command names (see [`CommandId::from_name`]) or `no_op` to unbind.
    /// Valid entries apply even when others fail; returns the number applied.
    pub fn apply_overrides(
        &mut self,
        overrides: &BTreeMap<String, String>,
    ) -> Result<usize, Vec<KeymapError>> {
        self.override_keys(overrides, None)
    }

    /// [`Self::apply_overrides`] for the bindings the person wrote, so that lists of keys
    /// can say so.
    pub fn apply_config(
        &mut self,
        overrides: &BTreeMap<String, String>,
    ) -> Result<usize, Vec<KeymapError>> {
        self.override_keys(overrides, Some(CONFIG_OWNER))
    }

    fn override_keys(
        &mut self,
        overrides: &BTreeMap<String, String>,
        owner: Option<&str>,
    ) -> Result<usize, Vec<KeymapError>> {
        let mut errors = Vec::new();
        let mut applied = 0;
        for (raw_keys, raw_cmd) in overrides {
            let (mode, keys) = match parse_binding(raw_keys, self.preset) {
                Ok(k) => k,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            if raw_cmd.trim() == NO_OP {
                self.unbind(mode, &keys);
                applied += 1;
                continue;
            }
            match CommandId::from_name(raw_cmd) {
                Some(cmd) => {
                    self.bind(mode, &keys, cmd);
                    if let Some(owner) = owner {
                        let mark = Mark {
                            owner: owner.to_owned(),
                            label: None,
                        };
                        self.marks.insert((mode, keys), mark);
                    }
                    applied += 1;
                }
                None => errors.push(KeymapError {
                    input: raw_cmd.clone(),
                    message: format!("unknown command for {raw_keys}"),
                }),
            }
        }
        if errors.is_empty() {
            Ok(applied)
        } else {
            Err(errors)
        }
    }

    /// Puts `layer` on top, all of it or nothing, and says which bindings it displaced.
    ///
    /// A layer leaves the ways out alone: Escape, typing, and every key that runs a sealed
    /// command ([`CommandId::is_sealed`]). What a key does without a binding counts too, such
    /// as pasting.
    pub fn apply_layer(&mut self, layer: &KeyLayer) -> Result<Vec<Displaced>, KeymapError> {
        let mut next = self.clone();
        let mut lost = Vec::new();
        let mut own: Vec<(Mode, &[KeyInput])> = Vec::new();
        for LayerKey {
            mode,
            keys,
            command,
            label,
            asks,
        } in &layer.keys
        {
            let shown = self.preset.format_keys(keys);
            let (known, mut same) = (lost.len(), false);
            let refuse = |message: String| KeymapError {
                input: shown.clone(),
                message,
            };
            if keys.is_empty() {
                return Err(refuse("an empty key".to_owned()));
            }
            if keys.iter().any(|k| k.key == LogicalKey::Escape) {
                return Err(refuse("Escape always means the same".to_owned()));
            }
            if self.types_text(*mode, keys[0]) {
                return Err(refuse(format!(
                    "`{}` types text in {} mode",
                    self.preset.format_key(&keys[0]),
                    mode.name()
                )));
            }
            if let Some((_, other)) = own
                .iter()
                .find(|(m, k)| m == mode && (k.starts_with(keys) || keys.starts_with(k)))
            {
                let other = self.preset.format_keys(other);
                return Err(refuse(format!("it hides `{other}` of the same layer")));
            }
            own.push((*mode, keys));
            let always = |keys: &[KeyInput], was: &str| {
                refuse(format!(
                    "`{}` runs `{was}`, and that key always works",
                    self.preset.format_keys(keys)
                ))
            };
            if let Some(command) = command
                && let Some((was, runs)) = self.without_binding(*mode, keys[0])
            {
                if runs.as_ref().is_some_and(CommandId::is_sealed) {
                    return Err(always(&keys[..1], &was));
                }
                if keys.len() > 1 || runs.as_ref() != Some(command) {
                    lost.push(Displaced {
                        mode: *mode,
                        key: shown.clone(),
                        lost: self.preset.format_key(&keys[0]),
                        was,
                        now: Some(command.clone()),
                    });
                } else {
                    same = true;
                }
            }
            // Against what is beneath, so that no key of the layer hides what another takes.
            for (hidden, action) in self.hidden_by(*mode, keys) {
                let was = match &action {
                    KeyAction::Command(c) if c.is_sealed() => {
                        return Err(always(&hidden, &c.name()));
                    }
                    KeyAction::Command(c) if Some(c) == command.as_ref() && hidden == *keys => {
                        same = true;
                        continue;
                    }
                    KeyAction::Command(c) => c.name(),
                    KeyAction::AwaitChar { inclusive: true } => "find_char".to_owned(),
                    KeyAction::AwaitChar { inclusive: false } => "till_char".to_owned(),
                };
                lost.push(Displaced {
                    mode: *mode,
                    key: shown.clone(),
                    lost: self.preset.format_keys(&hidden),
                    was,
                    now: command.clone(),
                });
            }
            if *asks && !same && lost.len() == known {
                lost.push(Displaced {
                    mode: *mode,
                    key: shown.clone(),
                    lost: shown.clone(),
                    was: String::new(),
                    now: command.clone(),
                });
            }
            next.marks
                .retain(|(m, k), _| m != mode || !(k.starts_with(keys) || keys.starts_with(k)));
            if let Some(command) = command {
                next.bind(*mode, keys, command.clone());
                let mark = Mark {
                    owner: layer.owner.clone(),
                    label: label.clone(),
                };
                next.marks.insert((*mode, keys.clone()), mark);
            } else {
                next.unbind(*mode, keys);
            }
        }
        *self = next;
        Ok(lost)
    }

    /// What `key` does in `mode` although nothing is bound to it, by name, and the command if
    /// a binding to that one does the same. A binding that starts with `key` ends that.
    fn without_binding(&self, mode: Mode, key: KeyInput) -> Option<(String, Option<CommandId>)> {
        if self.lookup(mode, &[key]).is_some() {
            return None;
        }
        let only = |what: &str| Some((what.to_owned(), None));
        let region = mode == Mode::Select && self.preset.default_mode() == Mode::Insert;
        let command = match key.clipboard_letter() {
            // It pastes at the caret, which no command does.
            Some('v') => return only("paste"),
            Some('c') => CommandId::Yank,
            Some(_) => CommandId::DeleteSelection,
            None if region => match key.region_edit()? {
                // The command alone leaves the text of the region where it is.
                CommandId::InsertNewline => return only("replace_region_with_newline"),
                command => command,
            },
            // It runs what the marked line of a plugin's buffer offers.
            None if mode == Mode::Select
                && key.key == LogicalKey::Enter
                && !key.has_modifiers() =>
            {
                return only("run_plugin_line");
            }
            None => return None,
        };
        Some((command.name(), Some(command)))
    }

    /// Whether `key` writes into the text in `mode` as long as nothing is bound to it.
    fn types_text(&self, mode: Mode, key: KeyInput) -> bool {
        let types = mode == Mode::Insert
            || (mode == Mode::Select && self.preset.default_mode() == Mode::Insert);
        types && key.printable_char().is_some()
    }

    /// The bindings that stop working once `keys` is bound: itself, longer chords that start
    /// with it, and a shorter one it starts with.
    fn hidden_by(&self, mode: Mode, keys: &[KeyInput]) -> Vec<(Vec<KeyInput>, KeyAction)> {
        let mut out = Vec::new();
        let Some(root) = self.modes.get(&mode) else {
            return out;
        };
        for end in 1..=keys.len() {
            match root.get(&keys[..end]) {
                Some(KeyTrie::Leaf(action)) => {
                    out.push((keys[..end].to_vec(), action.clone()));
                    break;
                }
                Some(KeyTrie::Node(n)) if end == keys.len() => {
                    n.leaves(&mut keys.to_vec(), &mut out);
                }
                Some(KeyTrie::Node(_)) => {}
                None => break,
            }
        }
        out
    }

    /// Goes on with the chord typed in `old`, if its keys still lead somewhere here.
    fn keep_pending(&mut self, old: &Self) {
        self.reset_pending();
        let found = self
            .modes
            .get(&old.pending_mode)
            .and_then(|n| n.get(&old.pending));
        let goes_on = match found {
            Some(KeyTrie::Node(_)) => old.awaiting_char.is_none(),
            Some(KeyTrie::Leaf(KeyAction::AwaitChar { inclusive })) => {
                old.awaiting_char == Some(*inclusive)
            }
            _ => false,
        };
        if goes_on {
            self.pending.clone_from(&old.pending);
            self.pending_mode = old.pending_mode;
            self.awaiting_char = old.awaiting_char;
        }
    }
}

// ----- command outcomes -----------------------------------------------------------

/// A command the host must carry out, with the context it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRequest {
    pub command: CommandId,
    pub pane_id: PaneId,
    pub buffer_id: BufferId,
    pub revision: Revision,
    /// The primary cursor, when the buffer has text.
    pub cursor: Option<ByteOffset>,
}

/// The result of a key or command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutcome {
    /// Fully handled inside the core.
    Handled,
    /// Waiting for more keys.
    Pending,
    /// Nothing is bound or the command does not apply here.
    Unhandled,
    /// The host must act (pickers, LSP, plugins, quitting).
    Host(HostRequest),
    /// The command failed; the message is also the status message.
    Failed(String),
}

/// What a key press asks for, before a command ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyStep {
    /// The key runs a command. [`Workspace::run_key`] does it.
    Run(KeyRun),
    /// Nothing is left to run: the key wrote text, waits for more keys or means nothing.
    Done(CommandOutcome),
}

/// A command that a key is about to run. It can run once.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct KeyRun {
    command: CommandId,
    by: RunBy,
    /// For the key trace.
    key: KeyInput,
    mode: Mode,
    /// A plugin or a live session bound the key.
    by_others: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RunBy {
    Binding,
    /// It replaces the active Emacs region.
    Region,
    /// The `:` line, which may name the command in its own way.
    Line(String),
    /// Enter in the search prompt.
    Search,
}

impl KeyRun {
    #[must_use]
    pub const fn command(&self) -> &CommandId {
        &self.command
    }

    /// Whether a plugin or a live session gave the key this command.
    #[must_use]
    pub const fn by_others(&self) -> bool {
        self.by_others
    }
}

impl CommandOutcome {
    #[must_use]
    pub const fn is_handled(&self) -> bool {
        matches!(self, Self::Handled | Self::Host(_))
    }
}

// ----- key trace --------------------------------------------------------------------

/// One key press and what it did, for the Plugin & Config Inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTraceEntry {
    /// The key in the active preset's notation (`C-x`, `space`, `M-x`).
    pub key: String,
    /// The mode the key was pressed in.
    pub mode: Mode,
    /// What happened: a command name with its result, `pending …`,
    /// `cancelled`, or `unbound`.
    pub outcome: String,
}

/// A capped ring buffer of recent key presses, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTrace {
    entries: VecDeque<KeyTraceEntry>,
    capacity: usize,
}

impl Default for KeyTrace {
    fn default() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }
}

impl KeyTrace {
    /// The number of entries kept by default.
    pub const DEFAULT_CAPACITY: usize = 24;

    /// An empty trace keeping [`KeyTrace::DEFAULT_CAPACITY`] entries.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty trace keeping at most `capacity` entries (at least one).
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            entries: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Appends an entry, dropping the oldest when full.
    pub fn push(&mut self, entry: KeyTraceEntry) {
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// The entries, oldest first. Use `.rev()` for newest first.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = &KeyTraceEntry> + ExactSizeIterator {
        self.entries.iter()
    }

    /// The most recent entry.
    #[must_use]
    pub fn latest(&self) -> Option<&KeyTraceEntry> {
        self.entries.back()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// The trace text for a command and its outcome.
fn trace_outcome(cmd: &CommandId, outcome: &CommandOutcome) -> String {
    let name = cmd.name();
    match outcome {
        CommandOutcome::Handled | CommandOutcome::Pending => name,
        CommandOutcome::Host(_) => format!("{name} -> host"),
        CommandOutcome::Unhandled => format!("{name} (no effect)"),
        CommandOutcome::Failed(m) => format!("{name} failed: {m}"),
    }
}

// ----- text helpers -----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Eol,
    Space,
    Word,
    Punct,
}

fn class(c: Option<char>) -> Option<CharClass> {
    c.map(|c| match c {
        '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}' => CharClass::Eol,
        c if c.is_whitespace() => CharClass::Space,
        c if c.is_alphanumeric() || c == '_' => CharClass::Word,
        _ => CharClass::Punct,
    })
}

fn last_cursor(text: &DocumentText) -> ByteOffset {
    text.prev_grapheme(ByteOffset(text.len_bytes()))
}

fn clamp_cursor(text: &DocumentText, pos: ByteOffset) -> ByteOffset {
    pos.min(last_cursor(text))
}

/// The last line a cursor can sit on (not the phantom line after a trailing
/// line break).
fn last_navigable_line(text: &DocumentText) -> LineIdx {
    let last = text.last_line();
    if last.0 > 0 && text.line_start_byte(last).0 == text.len_bytes() {
        LineIdx(last.0 - 1)
    } else {
        last
    }
}

/// Moves a vertical-motion `target` line out of folded interiors: past the
/// fold when moving down (or onto its heading when the fold reaches the last
/// line), onto the heading when moving up. Folds are inclusive `(start, end)`
/// line ranges whose lines `start + 1..=end` are hidden.
fn skip_folded(folds: &[(usize, usize)], mut target: usize, down: bool, last: usize) -> usize {
    // Each step moves strictly up or down a fold, so this ends; the bound
    // guards against malformed fold lists.
    for _ in 0..=folds.len() {
        let Some(&(start, end)) = folds
            .iter()
            .filter(|&&(s, e)| target > s && target <= e)
            .max_by_key(|&&(s, e)| if down { e } else { usize::MAX - s })
        else {
            break;
        };
        target = if !down || end >= last { start } else { end + 1 };
    }
    target
}

fn grapheme_col(text: &DocumentText, pos: ByteOffset) -> usize {
    let line = text.byte_to_line(pos);
    let mut p = text.line_start_byte(line);
    let mut col = 0;
    while p < pos {
        p = text.next_grapheme(p);
        col += 1;
    }
    col
}

fn pos_at_col(text: &DocumentText, line: LineIdx, col: usize) -> ByteOffset {
    let end = text.line_end_byte(line);
    let mut p = text.line_start_byte(line);
    for _ in 0..col {
        if p >= end {
            break;
        }
        p = text.next_grapheme(p);
    }
    p.min(end)
}

fn line_indent(text: &DocumentText, line: LineIdx) -> String {
    text.line_text_without_newline(line)
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

fn first_non_blank(text: &DocumentText, line: LineIdx) -> ByteOffset {
    let start = text.line_start_byte(line);
    let indent = line_indent(text, line).len();
    ByteOffset(start.0 + indent).min(text.line_end_byte(line))
}

fn line_end_cursor(text: &DocumentText, line: LineIdx) -> ByteOffset {
    let start = text.line_start_byte(line);
    let end = text.line_end_byte(line);
    if end > start {
        text.prev_grapheme(end)
    } else {
        start
    }
}

/// Lines covered by a range (a non-empty range ending at a line start does
/// not cover that line).
fn covered_lines(text: &DocumentText, r: SelectionRange) -> (LineIdx, LineIdx) {
    let first = text.byte_to_line(r.start());
    let last = if r.is_empty() {
        first
    } else {
        text.byte_to_line(text.prev_char(r.end()))
    };
    (first, last.max(first))
}

#[derive(Debug, Clone, Copy)]
struct MotionCtx {
    extend: bool,
    insert: bool,
    /// An Emacs region: exclusive endpoints, point moves like a caret.
    region: bool,
}

fn set_cursor(
    text: &DocumentText,
    r: SelectionRange,
    pos: ByteOffset,
    ctx: MotionCtx,
) -> SelectionRange {
    let pos = if ctx.insert {
        pos
    } else {
        clamp_cursor(text, pos)
    };
    r.put_cursor(text, pos, ctx.extend)
}

fn word_forward(text: &DocumentText, r: SelectionRange, ctx: MotionCtx) -> SelectionRange {
    let len = ByteOffset(text.len_bytes());
    let mut s = r.cursor(text);
    let next = text.next_char(s);
    if class(text.char_at(s)) != class(text.char_at(next)) && next < len {
        s = next;
    }
    if s >= len {
        return r;
    }
    let c0 = class(text.char_at(s));
    let mut p = s;
    while p < len && class(text.char_at(p)) == c0 {
        p = text.next_char(p);
    }
    while p < len && class(text.char_at(p)) == Some(CharClass::Space) {
        p = text.next_char(p);
    }
    if ctx.extend {
        r.put_cursor(text, text.prev_grapheme(p), true)
    } else {
        SelectionRange::new(s, p)
    }
}

fn word_backward(text: &DocumentText, r: SelectionRange, ctx: MotionCtx) -> SelectionRange {
    let mut s = r.cursor(text);
    if s.0 == 0 {
        return r;
    }
    let cur = text.char_at(s);
    if cur.is_none() || class(text.char_before(s)) != class(cur) {
        s = text.prev_char(s);
    }
    let anchor = text.next_char(s);
    while s.0 > 0
        && matches!(
            class(text.char_at(s)),
            Some(CharClass::Space | CharClass::Eol)
        )
    {
        s = text.prev_char(s);
    }
    let c0 = class(text.char_at(s));
    while s.0 > 0 && class(text.char_before(s)) == c0 {
        s = text.prev_char(s);
    }
    if ctx.extend {
        r.put_cursor(text, s, true)
    } else {
        SelectionRange::new(anchor, s)
    }
}

fn word_end(text: &DocumentText, r: SelectionRange, ctx: MotionCtx) -> SelectionRange {
    let len = ByteOffset(text.len_bytes());
    let mut s = r.cursor(text);
    let next = text.next_char(s);
    if class(text.char_at(s)) != class(text.char_at(next)) && next < len {
        s = next;
    }
    let mut p = s;
    while p < len
        && matches!(
            class(text.char_at(p)),
            Some(CharClass::Space | CharClass::Eol)
        )
    {
        p = text.next_char(p);
    }
    if p >= len {
        return r;
    }
    let c0 = class(text.char_at(p));
    while p < len && class(text.char_at(p)) == c0 {
        p = text.next_char(p);
    }
    if ctx.extend {
        r.put_cursor(text, text.prev_grapheme(p), true)
    } else {
        SelectionRange::new(s, p)
    }
}

fn extend_line(text: &DocumentText, r: SelectionRange) -> SelectionRange {
    let (first, last) = covered_lines(text, r);
    let start = text.line_start_byte(first);
    let mut end = text.line_end_byte_with_newline(last);
    if r.start() == start && r.end() == end && end.0 < text.len_bytes() {
        end = text.line_end_byte_with_newline(LineIdx(last.0 + 1));
    }
    SelectionRange::new(start, end)
}

fn find_char(
    text: &DocumentText,
    r: SelectionRange,
    ch: char,
    inclusive: bool,
    ctx: MotionCtx,
) -> SelectionRange {
    let cur = r.cursor(text);
    let end = text.line_end_byte(text.byte_to_line(cur));
    let mut p = text.next_char(cur);
    while p < end {
        if text.char_at(p) == Some(ch) {
            let target = if inclusive { p } else { text.prev_grapheme(p) };
            return if ctx.extend {
                r.put_cursor(text, target, true)
            } else {
                SelectionRange::new(cur, text.next_grapheme(target).max(text.next_grapheme(cur)))
            };
        }
        p = text.next_char(p);
    }
    r
}

fn match_bracket(text: &DocumentText, pos: ByteOffset) -> Option<ByteOffset> {
    matching_bracket(text, pos, usize::MAX)
}

/// The offset of the bracket that matches the `()`, `[]`, or `{}` bracket at
/// `pos`, looking at most `max_scan` bytes away. `None` when `pos` is not on
/// a bracket or the match is missing or too far.
#[must_use]
pub fn matching_bracket(
    text: &DocumentText,
    pos: ByteOffset,
    max_scan: usize,
) -> Option<ByteOffset> {
    let c = text.char_at(pos)?;
    let (open, close, forward) = match c {
        '(' => ('(', ')', true),
        '[' => ('[', ']', true),
        '{' => ('{', '}', true),
        ')' => ('(', ')', false),
        ']' => ('[', ']', false),
        '}' => ('{', '}', false),
        _ => return None,
    };
    let rope = text.rope();
    let ci = rope.byte_to_char(pos.0);
    let mut depth: i64 = 0;
    if forward {
        let mut b = pos.0;
        for ch in rope.chars_at(ci) {
            if b - pos.0 > max_scan {
                return None;
            }
            if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    return Some(ByteOffset(b));
                }
            }
            b += ch.len_utf8();
        }
    } else {
        let mut chars = rope.chars_at(ci + 1);
        let mut b = pos.0 + c.len_utf8();
        while let Some(ch) = chars.prev() {
            b -= ch.len_utf8();
            if pos.0 - b > max_scan {
                return None;
            }
            if ch == close {
                depth += 1;
            } else if ch == open {
                depth -= 1;
                if depth == 0 {
                    return Some(ByteOffset(b));
                }
            }
        }
    }
    None
}

/// The matched bracket pair a caret at `pos` touches, as `(open, close)`
/// offsets: the bracket at `pos` wins, then the one just before `pos` (a bar
/// caret after a closing bracket). Looks at most `max_scan` bytes away.
#[must_use]
pub fn bracket_pair_at(
    text: &DocumentText,
    pos: ByteOffset,
    max_scan: usize,
) -> Option<(ByteOffset, ByteOffset)> {
    let pair = |p: ByteOffset| matching_bracket(text, p, max_scan).map(|m| (p.min(m), p.max(m)));
    pair(pos).or_else(|| (pos.0 > 0).then(|| text.prev_char(pos)).and_then(pair))
}

/// Copies each selection to the lines below (or above) it.
fn copy_selections_vertically(text: &DocumentText, sel: &SelectionSet, down: bool) -> SelectionSet {
    let last = last_navigable_line(text).0;
    let mut all: Vec<SelectionRange> = sel.ranges().to_vec();
    let mut primary = sel.primary_index();
    for (i, r) in sel.ranges().iter().enumerate() {
        let start = r.start();
        let end_cursor = if r.is_empty() {
            start
        } else {
            text.prev_grapheme(r.end())
        };
        let (sl, sc) = (text.byte_to_line(start).0, grapheme_col(text, start));
        let (el, ec) = (
            text.byte_to_line(end_cursor).0,
            grapheme_col(text, end_cursor),
        );
        let height = el - sl + 1;
        let (tsl, tel) = if down {
            (sl + height, el + height)
        } else if sl >= height {
            (sl - height, el - height)
        } else {
            continue;
        };
        if tel > last {
            continue;
        }
        let ns = pos_at_col(text, LineIdx(tsl), sc);
        let new = if r.is_empty() {
            SelectionRange::point(ns)
        } else {
            let ne = pos_at_col(text, LineIdx(tel), ec);
            let ne = text.next_grapheme(ne).max(text.next_grapheme(ns));
            let fwd = SelectionRange::new(ns, ne);
            if r.is_reversed() { fwd.flip() } else { fwd }
        };
        if i == sel.primary_index() {
            primary = all.len();
        }
        all.push(new);
    }
    SelectionSet::from_ranges(all, primary).unwrap_or_else(|| sel.clone())
}

type EditPlan = Option<(ChangeSet, Option<SelectionSet>)>;

/// Inserts text at every head; heads (and empty anchors) move past it.
fn insert_at_heads(
    text: &DocumentText,
    sel: &SelectionSet,
    mut f: impl FnMut(&DocumentText, SelectionRange) -> String,
) -> EditPlan {
    let edits: Vec<Edit> = sel
        .ranges()
        .iter()
        .map(|r| Edit::insert(r.head, f(text, *r)))
        .collect();
    let changes = ChangeSet::new(edits).ok()?;
    let mut next = sel.clone();
    next.transform(|r| {
        SelectionRange::new(
            changes.map_offset(r.anchor, Affinity::After),
            changes.map_offset(r.head, Affinity::After),
        )
    });
    Some((changes, Some(next)))
}

fn delete_at_heads(
    text: &DocumentText,
    sel: &SelectionSet,
    range_for: impl Fn(&DocumentText, ByteOffset) -> Option<(ByteOffset, ByteOffset)>,
) -> EditPlan {
    let edits: Vec<Edit> = sel
        .ranges()
        .iter()
        .filter_map(|r| range_for(text, r.head))
        .filter(|(s, e)| s < e)
        .map(|(s, e)| Edit::delete(s, e))
        .collect();
    if edits.is_empty() {
        return None;
    }
    let changes = ChangeSet::new_dedup(edits);
    let mut next = sel.clone();
    next.transform(|r| {
        SelectionRange::new(
            changes.map_offset(r.anchor, Affinity::After),
            changes.map_offset(r.head, Affinity::After),
        )
    });
    Some((changes, Some(next)))
}

fn paste_plan(
    text: &DocumentText,
    sel: &SelectionSet,
    values: &[String],
    linewise: bool,
    before: bool,
    replace_selection: bool,
) -> EditPlan {
    if values.is_empty() {
        return None;
    }
    let le = text.line_ending().as_str();
    let values: Vec<String> = if linewise {
        values
            .iter()
            .map(|v| {
                if v.ends_with(['\n', '\r']) {
                    v.clone()
                } else {
                    format!("{v}{le}")
                }
            })
            .collect()
    } else {
        values.to_vec()
    };
    let joined = if linewise {
        values.concat()
    } else {
        values.join(le)
    };
    let ends_with_break = matches!(
        text.char_before(ByteOffset(text.len_bytes())),
        Some('\n' | '\r')
    );
    let mut edits = Vec::new();
    for (i, r) in sel.ranges().iter().enumerate() {
        let value = if values.len() == sel.len() {
            values[i].clone()
        } else {
            joined.clone()
        };
        if replace_selection {
            edits.push(Edit::new(r.start(), r.end(), value));
            continue;
        }
        let (first, last) = covered_lines(text, *r);
        let (pos, value) = match (before, linewise) {
            (true, true) => (text.line_start_byte(first), value),
            (true, false) => (r.start(), value),
            (false, true) => {
                let pos = text.line_end_byte_with_newline(last);
                if pos.0 == text.len_bytes() && !ends_with_break && !text.is_empty() {
                    (pos, format!("{le}{}", value.trim_end_matches(['\n', '\r'])))
                } else {
                    (pos, value)
                }
            }
            (false, false) => (r.end(), value),
        };
        edits.push(Edit::insert(pos, value));
    }
    let changes = ChangeSet::new(edits).ok()?;
    let ranges: Vec<SelectionRange> = changes
        .edits()
        .iter()
        .map(|edit| {
            let start = changes.map_offset(edit.start, Affinity::Before);
            SelectionRange::new(start, ByteOffset(start.0 + edit.insert.len()))
        })
        .collect();
    let next = SelectionSet::from_ranges(ranges, sel.primary_index());
    Some((changes, next))
}

fn lines_of(text: &DocumentText, sel: &SelectionSet) -> BTreeSet<usize> {
    let mut lines = BTreeSet::new();
    for r in sel.ranges() {
        let (first, last) = covered_lines(text, *r);
        lines.extend(first.0..=last.0);
    }
    lines
}

// ----- workspace command execution -------------------------------------------------

impl Workspace {
    /// Feeds a key press through the keymap and runs the resulting command.
    /// Every key is recorded in [`Workspace::key_trace`].
    pub fn handle_key(&mut self, key: KeyInput) -> CommandOutcome {
        self.handle_key_with_filter(key, std::convert::identity)
    }

    /// Transform only unbound printable input in Insert mode. Bound commands,
    /// prompts and key traces still see the original key.
    pub fn handle_key_with_filter(
        &mut self,
        key: KeyInput,
        filter: impl FnOnce(String) -> String,
    ) -> CommandOutcome {
        match self.resolve_key(key, filter) {
            KeyStep::Run(run) => self.run_key(run),
            KeyStep::Done(outcome) => outcome,
        }
    }

    /// Finds out what a key press means and stops short of running a command, so that the
    /// host can step in between. Text goes straight into the buffer.
    pub fn resolve_key(&mut self, key: KeyInput, filter: impl FnOnce(String) -> String) -> KeyStep {
        let mode = self.mode;
        let by_others = mode != Mode::CommandLine && self.keymap.bound_by_others(mode, key);
        let done = match self.key_meaning(key, filter) {
            Ok((command, by)) => {
                return KeyStep::Run(KeyRun {
                    command,
                    by,
                    key,
                    mode,
                    by_others,
                });
            }
            Err(done) => done,
        };
        let (outcome, what) = done;
        self.trace_key(key, mode, what);
        KeyStep::Done(outcome)
    }

    /// Runs what [`Self::resolve_key`] found.
    pub fn run_key(&mut self, run: KeyRun) -> CommandOutcome {
        let KeyRun {
            command,
            by,
            key,
            mode,
            by_others: _,
        } = run;
        let mut what = None;
        let outcome = match by {
            RunBy::Binding => self.execute_command(command.clone()),
            RunBy::Region => {
                let deleted = self.replace_region();
                if deleted && matches!(command, CommandId::Backspace | CommandId::DeleteForward) {
                    self.last_was_kill = false;
                    self.finish_command();
                    CommandOutcome::Handled
                } else {
                    self.execute_command(command.clone())
                }
            }
            RunBy::Line(line) => {
                what = Some("command line".to_owned());
                self.execute_command_line(&line)
            }
            RunBy::Search => {
                what = Some("command line".to_owned());
                self.execute_command(command.clone())
            }
        };
        let what = what.unwrap_or_else(|| trace_outcome(&command, &outcome));
        self.trace_key(key, mode, what);
        outcome
    }

    /// The host did something else instead of `run`.
    pub fn skip_key(&mut self, run: &KeyRun, why: &str) {
        self.last_was_kill = false;
        let what = format!("{} {why}", run.command.name());
        self.trace_key(run.key, run.mode, what);
    }

    fn trace_key(&mut self, key: KeyInput, mode: Mode, outcome: String) {
        let key = self.keymap.preset().format_key(&key.normalized());
        self.key_trace.push(KeyTraceEntry { key, mode, outcome });
    }

    /// The recent keystrokes and what they resolved to.
    #[must_use]
    pub fn key_trace(&self) -> &KeyTrace {
        &self.key_trace
    }

    pub fn key_trace_mut(&mut self) -> &mut KeyTrace {
        &mut self.key_trace
    }

    /// The mode the active keymap home rests in.
    #[must_use]
    pub fn resting_mode(&self) -> Mode {
        self.keymap.preset().default_mode()
    }

    /// Whether the caret stands between characters, at a selection's head, and does not cover
    /// one: in Insert mode, and always in keymap homes that rest there.
    #[must_use]
    pub fn has_bar_caret(&self) -> bool {
        self.mode == Mode::Insert || self.emacs_region()
    }

    /// Installs a new keymap (for example a different preset with the user's
    /// overrides applied). A chord in progress goes on when its keys still lead
    /// somewhere in the same home, and is dropped otherwise. When the preset changes, it
    /// also moves to the new home's resting mode (unless a prompt is open)
    /// and collapses selections for homes where motions do not select. When
    /// the preset is unchanged, as on a config hot reload, the mode and
    /// selections are kept.
    pub fn set_keymap(&mut self, keymap: Keymap) {
        let old_preset = self.keymap.preset();
        let new_preset = keymap.preset();
        let old = std::mem::replace(&mut self.keymap, keymap);
        if new_preset == old_preset {
            self.keymap.keep_pending(&old);
            return;
        }
        self.keymap.reset_pending();
        let rest = new_preset.default_mode();
        if self.mode == Mode::CommandLine {
            if let Some(state) = self.command_line.as_mut() {
                state.return_mode = rest;
            }
            return;
        }
        if self.mode == Mode::Insert
            && rest != Mode::Insert
            && let Some(d) = self.active_document_mut()
        {
            d.end_undo_group();
        }
        self.mode = rest;
        if rest == Mode::Insert || !new_preset.selection_first() {
            let _ = self.reselect(|t, s, _| {
                let mut s = s.clone();
                s.transform(|r| SelectionRange::point(r.cursor(t)));
                Some(s)
            });
        }
        self.finish_command();
    }

    /// True in the Emacs home while a region is active: Select mode with
    /// exclusive `(anchor, head)` endpoints that may be empty.
    fn emacs_region(&self) -> bool {
        self.mode == Mode::Select && self.resting_mode() == Mode::Insert
    }

    /// The edit an unbound key makes on an active Emacs region: typing,
    /// Enter, Backspace, and Delete replace the region and return to typing.
    fn region_key_command(&self, k: KeyInput) -> Option<CommandId> {
        self.emacs_region().then(|| k.region_edit())?
    }

    /// Deletes the active Emacs region (without touching the yank register),
    /// leaves a caret where it was, and returns to Insert mode. Returns true
    /// when text was deleted.
    fn replace_region(&mut self) -> bool {
        let deleted = self.selections().ranges().iter().any(|r| !r.is_empty());
        if deleted && self.active_is_editable() {
            let _ = self.edit(|_, s, _| {
                let edits: Vec<Edit> = s
                    .ranges()
                    .iter()
                    .filter(|r| !r.is_empty())
                    .map(|r| Edit::delete(r.start(), r.end()))
                    .collect();
                let changes = ChangeSet::new_dedup(edits);
                let mut next = s.clone();
                next.transform(|r| {
                    SelectionRange::point(changes.map_offset(r.start(), Affinity::Before))
                });
                Some((changes, Some(next)))
            });
        } else {
            let _ = self.reselect(|_, s, _| {
                let mut s = s.clone();
                s.transform(|r| SelectionRange::point(r.head));
                Some(s)
            });
        }
        self.mode = Mode::Insert;
        deleted
    }

    /// The command `key` runs, or the outcome and the trace text of a key that runs none.
    fn key_meaning(
        &mut self,
        key: KeyInput,
        filter: impl FnOnce(String) -> String,
    ) -> Result<(CommandId, RunBy), (CommandOutcome, String)> {
        if self.mode == Mode::CommandLine {
            self.last_was_kill = false;
            return self
                .command_line_key(key)
                .map_err(|outcome| (outcome, "command line".to_owned()));
        }
        match self.keymap.feed(self.mode, key) {
            KeymapResult::Matched(cmd) => {
                if matches!(cmd, CommandId::InsertText(_)) {
                    return Err(self.type_now(cmd));
                }
                Ok((cmd, RunBy::Binding))
            }
            KeymapResult::Pending => {
                let label = self.keymap.pending_label().filter(|l| !l.is_empty());
                let keys = self.keymap.format_keys(self.keymap.pending_keys());
                let what = match label {
                    Some(l) => format!("pending {keys} ({l})"),
                    None => format!("pending {keys}"),
                };
                Err((CommandOutcome::Pending, what))
            }
            KeymapResult::Cancelled => {
                self.last_was_kill = false;
                Err((CommandOutcome::Unhandled, "cancelled".to_owned()))
            }
            KeymapResult::NotFound(k) => {
                if let Some(cmd) = self.region_key_command(k) {
                    return Ok((cmd, RunBy::Region));
                }
                match self.unbound_key_command(k) {
                    Some(CommandId::InsertText(text)) => {
                        Err(self.type_now(CommandId::InsertText(filter(text))))
                    }
                    Some(cmd) => Ok((cmd, RunBy::Binding)),
                    None => {
                        self.last_was_kill = false;
                        Err((CommandOutcome::Unhandled, "unbound".to_owned()))
                    }
                }
            }
        }
    }

    fn type_now(&mut self, cmd: CommandId) -> (CommandOutcome, String) {
        let outcome = self.execute_command(cmd.clone());
        let what = trace_outcome(&cmd, &outcome);
        (outcome, what)
    }

    /// The command for a key with no binding: typing in Insert mode, and
    /// Enter on a generated buffer's action line.
    fn unbound_key_command(&self, k: KeyInput) -> Option<CommandId> {
        if self.mode == Mode::Insert
            && let Some(c) = k.printable_char()
        {
            return Some(CommandId::InsertText(c.to_string()));
        }
        if k.key == LogicalKey::Enter && !k.has_modifiers() {
            return match self.active_buffer() {
                Some(BufferKind::Generated(g)) => g
                    .action_at(self.active_pane().selections.primary().cursor(g.text()))
                    .map(|a| CommandId::PluginKeyAction(a.to_owned())),
                _ => None,
            };
        }
        None
    }

    // ----- mouse selection -----

    /// The offset of `(line, col)` in the active text, where `col` is a
    /// UTF-8 byte column. The column clamps to the line's content and snaps
    /// back to a grapheme boundary; lines past the end clamp to the last.
    #[must_use]
    pub fn offset_at(&self, line: usize, col: usize) -> Option<ByteOffset> {
        let text = self.active_text()?;
        let li = LineIdx(line.min(text.last_line().0));
        let start = text.line_start_byte(li);
        let end = text.line_end_byte(li);
        let p = text.snap(ByteOffset((start.0 + col).min(end.0)));
        Some(if p >= end {
            end
        } else {
            text.prev_grapheme(text.next_grapheme(p)).max(start)
        })
    }

    /// Double-click: selects the word (or run of punctuation or spaces)
    /// under `(line, col)` and enters Select mode. Past the end of a line it
    /// takes the line's last run; an empty line selects its line break.
    /// Returns false when the active buffer has no text.
    pub fn select_word_at(&mut self, line: usize, col: usize) -> bool {
        self.offset_at(line, col)
            .is_some_and(|p| self.select_word_at_offset(p))
    }

    /// Like [`Workspace::select_word_at`], at an absolute offset.
    pub fn select_word_at_offset(&mut self, offset: ByteOffset) -> bool {
        let Some(text) = self.active_text() else {
            return false;
        };
        let pos = text.snap(offset);
        let li = text.byte_to_line(pos);
        let (ls, le) = (text.line_start_byte(li), text.line_end_byte(li));
        let range = if ls == le {
            SelectionRange::point(ls).min_width_1(text)
        } else {
            let p = if pos >= le {
                text.prev_grapheme(le)
            } else {
                pos
            };
            let cls = class(text.char_at(p));
            let mut start = p;
            while start > ls && class(text.char_before(start)) == cls {
                start = text.prev_grapheme(start);
            }
            let mut end = text.next_grapheme(p);
            while end < le && class(text.char_at(end)) == cls {
                end = text.next_grapheme(end);
            }
            SelectionRange::new(start, end.min(le))
        };
        self.mouse_select(range);
        true
    }

    /// Triple-click: selects `line` with its line break and enters Select
    /// mode. Lines past the end select the last line. Returns false when the
    /// active buffer has no text.
    pub fn select_line_at(&mut self, line: usize) -> bool {
        let Some(text) = self.active_text() else {
            return false;
        };
        let li = LineIdx(line.min(last_navigable_line(text).0));
        let range = SelectionRange::new(
            text.line_start_byte(li),
            text.line_end_byte_with_newline(li),
        )
        .min_width_1(text);
        self.mouse_select(range);
        true
    }

    /// Drag or Shift+click: keeps the primary selection's anchor, moves its
    /// head to `(line, col)`, drops other selections, and enters Select
    /// mode. Selection-first and Vim homes include the grapheme under the
    /// pointer; the Emacs region ends exactly at the pointer.
    pub fn extend_selection_to(&mut self, line: usize, col: usize) -> bool {
        self.offset_at(line, col)
            .is_some_and(|p| self.extend_selection_to_offset(p))
    }

    /// Like [`Workspace::extend_selection_to`], at an absolute offset.
    pub fn extend_selection_to_offset(&mut self, offset: ByteOffset) -> bool {
        let region_home = self.resting_mode() == Mode::Insert;
        let Some(text) = self.active_text() else {
            return false;
        };
        let pos = text.snap(offset);
        let r = self.selections().primary();
        let range = if region_home {
            SelectionRange::new(r.anchor, pos)
        } else {
            r.put_cursor(text, clamp_cursor(text, pos), true)
        };
        self.mouse_select(range);
        true
    }

    /// Puts one cursor at `offset` and ends Select mode, as a click or a jump does.
    pub fn place_cursor(&mut self, offset: ByteOffset) {
        self.end_select();
        let Some(text) = self.active_text() else {
            return;
        };
        let range = SelectionRange::point(text.snap(offset));
        let range = if self.mode == Mode::Insert {
            range
        } else {
            range.min_width_1(text)
        };
        self.set_selections(SelectionSet::from_range(range));
    }

    /// Ends Select mode, if it is on. Where motions do not select, only the cursors stay.
    pub fn end_select(&mut self) {
        if self.mode != Mode::Select {
            return;
        }
        self.keymap.reset_pending();
        self.mode = self.resting_mode();
        if !self.keymap.preset().selection_first() {
            let caret = self.mode == Mode::Insert;
            let _ = self.reselect(|t, s, _| {
                let mut s = s.clone();
                s.transform(|r| {
                    if caret {
                        SelectionRange::point(r.head)
                    } else {
                        SelectionRange::point(r.cursor(t)).min_width_1(t)
                    }
                });
                Some(s)
            });
        }
    }

    /// Selects exactly `range` and enters Select mode.
    pub fn select_range(&mut self, range: SelectionRange) -> bool {
        let Some(text) = self.active_text() else {
            return false;
        };
        let range = SelectionRange::new(text.snap(range.anchor), text.snap(range.head));
        self.mouse_select(range);
        true
    }

    /// Puts `text` in place of `range`, as one edit, with the caret behind it.
    pub fn replace_range(&mut self, range: SelectionRange, text: &str) -> CommandOutcome {
        let outcome = self.edit(|t, _, _| {
            let edit = Edit::new(t.snap(range.start()), t.snap(range.end()), text);
            let behind = ByteOffset(edit.start.0 + text.len());
            let changes = ChangeSet::new(vec![edit]).ok()?;
            Some((changes, Some(SelectionSet::single(behind))))
        });
        if self.mode == Mode::Select {
            self.mode = self.resting_mode();
        }
        self.finish_command();
        outcome
    }

    /// Replaces the selections with `range` and enters Select mode, closing
    /// an Insert-mode undo group or an open prompt first.
    fn mouse_select(&mut self, range: SelectionRange) {
        match self.mode {
            Mode::Insert if self.resting_mode() != Mode::Insert => {
                if let Some(d) = self.active_document_mut() {
                    d.end_undo_group();
                }
            }
            Mode::CommandLine => self.command_line = None,
            _ => {}
        }
        self.keymap.reset_pending();
        self.mode = Mode::Select;
        self.active_pane_mut().preferred_col = None;
        self.set_selections(SelectionSet::from_range(range));
        let buffer = self.active_buffer_id();
        self.touch_mru(buffer);
    }

    /// Runs one command against the active pane.
    pub fn execute_command(&mut self, cmd: CommandId) -> CommandOutcome {
        let vertical = matches!(
            cmd,
            CommandId::MoveUp | CommandId::MoveDown | CommandId::PageUp | CommandId::PageDown
        );
        if !vertical && let Some(p) = self.panes.get_mut(&self.active_pane) {
            p.preferred_col = None;
        }
        let mode_before = self.mode;
        let continuing_kill = std::mem::take(&mut self.last_was_kill);
        let outcome = if cmd == CommandId::KillToLineEnd {
            self.kill_to_line_end(continuing_kill)
        } else if self.system_clipboard
            && matches!(cmd, CommandId::PasteAfter | CommandId::PasteBefore)
        {
            return self.host(cmd);
        } else {
            self.dispatch(cmd.clone())
        };
        if !self.keymap.preset().selection_first() {
            self.settle_cursor_motion(&cmd, mode_before);
        }
        self.finish_command();
        outcome
    }

    /// Runs a paste command the host was asked for, with what the system clipboard holds
    /// (`None` when it has no text, which pastes the register as it is).
    pub fn paste_clipboard(&mut self, cmd: CommandId, text: Option<&str>) -> CommandOutcome {
        self.load_clipboard(text.unwrap_or_default());
        let linked = std::mem::take(&mut self.system_clipboard);
        let outcome = self.execute_command(cmd);
        self.system_clipboard = linked;
        outcome
    }

    /// Pastes the way the desktop's own shortcut (`Cmd+V`) does in every keymap home: at the
    /// caret while typing, over a selection someone made, and before the cursor otherwise.
    /// The caret ends up behind the text, so pasting again continues there.
    pub fn paste_clipboard_at_caret(&mut self, text: Option<&str>) -> CommandOutcome {
        let resting = self.mode == Mode::Normal;
        if self.mode == Mode::CommandLine || (resting && self.keymap.preset().selection_first()) {
            return self.paste_clipboard(CommandId::PasteBefore, text);
        }
        self.load_clipboard(text.unwrap_or_default());
        self.last_was_kill = false;
        if self.yank_register.is_empty() {
            return self.fail("nothing to paste");
        }
        if !self.active_is_editable() {
            return self.fail("buffer is read-only");
        }
        let values = self.yank_register.clone();
        let over = self.mode == Mode::Select;
        let linewise = resting && self.yank_kind == RegisterKind::Linewise;
        let outcome = self.edit(|t, s, _| {
            let mut s = s.clone();
            if !over && !resting {
                s.transform(|r| SelectionRange::point(r.head));
            }
            paste_plan(t, &s, &values, linewise, true, !resting)
        });
        if over {
            self.mode = self.resting_mode();
        }
        let _ = self.reselect(|_, s, _| {
            let mut s = s.clone();
            s.transform(|r| SelectionRange::point(r.end()));
            Some(s)
        });
        self.finish_command();
        outcome
    }

    /// Vim and Emacs homes: a Visual-mode verb returns to the resting mode,
    /// and every command that ends in Normal mode leaves single cursors, so
    /// motions, paste, and search move the cursor instead of selecting.
    fn settle_cursor_motion(&mut self, cmd: &CommandId, mode_before: Mode) {
        use CommandId as C;
        let rest = self.resting_mode();
        let keep_selection = *cmd == C::Yank
            && matches!(
                self.keymap.preset(),
                KeymapPreset::VsCode | KeymapPreset::Zed
            );
        if mode_before == Mode::Select
            && self.mode == Mode::Select
            && matches!(cmd, C::DeleteSelection | C::Yank | C::Indent | C::Unindent)
            && !keep_selection
        {
            self.mode = rest;
            // Emacs `M-w` leaves point where it was; Vim returns to the start.
            let at_head = rest == Mode::Insert;
            let _ = self.reselect(|_, s, _| {
                let mut s = s.clone();
                s.transform(|r| SelectionRange::point(if at_head { r.head } else { r.start() }));
                Some(s)
            });
            return;
        }
        if rest == Mode::Insert && self.mode == Mode::Insert && *cmd == C::SelectAll {
            // Emacs `C-x h` activates the region over the whole buffer.
            self.mode = Mode::Select;
            return;
        }
        if self.mode != Mode::Normal {
            return;
        }
        if mode_before == Mode::Normal && matches!(cmd, C::SelectAll | C::ExtendLine) {
            // A whole-buffer or whole-line selection is a Visual selection.
            self.mode = Mode::Select;
            return;
        }
        let to_head = matches!(cmd, C::WordForward);
        let to_start = matches!(cmd, C::SearchNext | C::SearchPrev);
        let line_paste = matches!(cmd, C::PasteAfter | C::PasteBefore)
            && self.yank_kind == RegisterKind::Linewise;
        let _ = self.reselect(|t, s, _| {
            let mut s = s.clone();
            s.transform(|r| {
                let pos = if to_head {
                    clamp_cursor(t, r.head)
                } else if to_start {
                    r.start()
                } else if line_paste {
                    first_non_blank(t, t.byte_to_line(r.start()))
                } else {
                    r.cursor(t)
                };
                SelectionRange::point(pos)
            });
            Some(s)
        });
    }

    /// The command that `:` line `line` runs, when it is one that keys can run too.
    #[must_use]
    pub fn line_command(line: &str) -> Option<CommandId> {
        let line = line.trim();
        let (cmd, arg) = line
            .split_once(char::is_whitespace)
            .map_or((line, ""), |(c, a)| (c, a.trim()));
        Some(match cmd {
            "w" | "write" | "w!" | "write!" if !arg.is_empty() => return None,
            "w" | "write" | "w!" | "write!" => CommandId::Save,
            "wa" | "write-all" => CommandId::SaveAll,
            "q" | "quit" | "q!" | "quit!" | "qa" | "quit-all" | "qa!" | "quit-all!" | "wq"
            | "x" | "write-quit" => CommandId::Quit,
            "vs" | "vsplit" => CommandId::SplitVertical,
            "hs" | "hsplit" | "sp" | "split" => CommandId::SplitHorizontal,
            "bc" | "bclose" | "buffer-close" => CommandId::CloseBuffer,
            "bc!" | "bclose!" | "buffer-close!" => CommandId::CloseBufferForce,
            "config-reload" => CommandId::ReloadConfig,
            "plugins-reload" | "reload-plugins" => CommandId::ReloadPlugins,
            "fmt" | "format" => CommandId::FormatBuffer,
            "u" | "undo" => CommandId::Undo,
            "redo" => CommandId::Redo,
            // A file to open and a line to go to are no commands of their own.
            "e" | "o" | "open" | "edit" if !arg.is_empty() => return None,
            "" | "reload" => return None,
            n if n.parse::<usize>().is_ok() => return None,
            other => CommandId::from_name(other)?,
        })
    }

    /// Runs a `:` command line, such as `w`, `q!`, `vsplit`, `open path`, a
    /// line number, or any command name.
    pub fn execute_command_line(&mut self, line: &str) -> CommandOutcome {
        let line = line.trim();
        let (cmd, arg) = line
            .split_once(char::is_whitespace)
            .map_or((line, ""), |(c, a)| (c, a.trim()));
        let outcome = match cmd {
            "" => CommandOutcome::Handled,
            "w" | "write" if !arg.is_empty() => self.save_active_as(arg, false),
            "w!" | "write!" if !arg.is_empty() => self.save_active_as(arg, true),
            "w" | "write" => self.save_active(false),
            "w!" | "write!" => self.save_active(true),
            "wa" | "write-all" => self.save_all(),
            "q" | "quit" => self.quit(false),
            "q!" | "quit!" => self.quit(true),
            "qa" | "quit-all" => self.quit_all(false),
            "qa!" | "quit-all!" => self.quit_all(true),
            "wq" | "x" | "write-quit" => match self.save_active(false) {
                CommandOutcome::Handled => self.quit(false),
                other => other,
            },
            "vs" | "vsplit" => self.split(SplitAxis::Vertical),
            "hs" | "hsplit" | "sp" | "split" => self.split(SplitAxis::Horizontal),
            "e" | "o" | "open" | "edit" if !arg.is_empty() => {
                match self.open_file(self.typed_path(arg)) {
                    Ok(_) => CommandOutcome::Handled,
                    Err(e) => self.fail(e.to_string()),
                }
            }
            "reload" => self.reload_active(),
            "bc" | "bclose" | "buffer-close" => self.close_active_buffer(false),
            "bc!" | "bclose!" | "buffer-close!" => self.close_active_buffer(true),
            "config-reload" => self.host(CommandId::ReloadConfig),
            "plugins-reload" | "reload-plugins" => self.host(CommandId::ReloadPlugins),
            "fmt" | "format" => self.host(CommandId::FormatBuffer),
            "u" | "undo" => self.undo_redo(false),
            "redo" => self.undo_redo(true),
            n if n.parse::<usize>().is_ok() => {
                let line_no = n.parse::<usize>().unwrap_or(1).saturating_sub(1);
                self.goto_line(LineIdx(line_no))
            }
            other => match CommandId::from_name(other) {
                Some(c) => return self.execute_command(c),
                None => self.fail(format!("unknown command: {other}")),
            },
        };
        self.finish_command();
        outcome
    }

    fn fail(&mut self, message: impl Into<String>) -> CommandOutcome {
        let message = message.into();
        self.set_status(Severity::Error, message.clone());
        CommandOutcome::Failed(message)
    }

    fn host(&self, command: CommandId) -> CommandOutcome {
        let pane = self.active_pane();
        let buffer = self.buffers.get(&pane.buffer_id);
        let cursor = buffer
            .and_then(BufferKind::text)
            .map(|t| pane.selections.primary().cursor(t));
        CommandOutcome::Host(HostRequest {
            command,
            pane_id: pane.id,
            buffer_id: pane.buffer_id,
            revision: buffer.map_or(Revision(0), BufferKind::revision),
            cursor,
        })
    }

    fn ctx(&self) -> MotionCtx {
        MotionCtx {
            extend: self.mode == Mode::Select,
            insert: self.mode == Mode::Insert,
            region: self.emacs_region(),
        }
    }

    /// Applies `f` to every range of the active pane.
    fn motion(
        &mut self,
        mut f: impl FnMut(&DocumentText, SelectionRange, MotionCtx) -> SelectionRange,
    ) -> CommandOutcome {
        let ctx = self.ctx();
        let Some(pane) = self.panes.get_mut(&self.active_pane) else {
            return CommandOutcome::Unhandled;
        };
        let Some(text) = self.buffers.get(&pane.buffer_id).and_then(BufferKind::text) else {
            return CommandOutcome::Unhandled;
        };
        pane.selections.transform(|r| {
            if ctx.region {
                // Emacs region: move point like a caret, keep the mark.
                let caret = MotionCtx {
                    extend: false,
                    insert: true,
                    region: false,
                };
                let n = f(text, SelectionRange::point(r.head), caret);
                return SelectionRange::new(r.anchor, n.cursor(text));
            }
            let n = f(text, r, ctx);
            if ctx.insert {
                SelectionRange::point(n.cursor(text))
            } else {
                n
            }
        });
        CommandOutcome::Handled
    }

    /// Replaces the active pane's whole selection set.
    fn reselect(
        &mut self,
        f: impl FnOnce(&DocumentText, &SelectionSet, Mode) -> Option<SelectionSet>,
    ) -> CommandOutcome {
        let mode = self.mode;
        let Some(pane) = self.panes.get_mut(&self.active_pane) else {
            return CommandOutcome::Unhandled;
        };
        let Some(text) = self.buffers.get(&pane.buffer_id).and_then(BufferKind::text) else {
            return CommandOutcome::Unhandled;
        };
        if let Some(s) = f(text, &pane.selections, mode) {
            pane.selections = s;
        }
        CommandOutcome::Handled
    }

    fn vertical(&mut self, lines: usize, down: bool) -> CommandOutcome {
        let ctx = self.ctx();
        let Some(pane) = self.panes.get_mut(&self.active_pane) else {
            return CommandOutcome::Unhandled;
        };
        let Some(text) = self.buffers.get(&pane.buffer_id).and_then(BufferKind::text) else {
            return CommandOutcome::Unhandled;
        };
        let single = pane.selections.len() == 1;
        let preferred = if single { pane.preferred_col } else { None };
        let last = last_navigable_line(text).0;
        let folds = &pane.folds;
        let mut used_col = None;
        pane.selections.transform(|r| {
            let cur = if ctx.region { r.head } else { r.cursor(text) };
            let line = text.byte_to_line(cur).0;
            let col = preferred.unwrap_or_else(|| grapheme_col(text, cur));
            used_col = Some(col);
            let target = if down {
                (line + lines).min(last)
            } else {
                line.saturating_sub(lines)
            };
            let target = skip_folded(folds, target, down, last);
            let pos = pos_at_col(text, LineIdx(target), col);
            if ctx.region {
                return SelectionRange::new(r.anchor, pos);
            }
            let n = set_cursor(text, r, pos, ctx);
            if ctx.insert {
                SelectionRange::point(pos)
            } else {
                n
            }
        });
        if single {
            pane.preferred_col = used_col;
        }
        CommandOutcome::Handled
    }

    fn page(&mut self, down: bool) -> CommandOutcome {
        let vp = self.viewport_lines;
        let outcome = self.vertical(vp, down);
        if let Some(pane) = self.panes.get_mut(&self.active_pane) {
            pane.scroll_top_line = if down {
                pane.scroll_top_line + vp
            } else {
                pane.scroll_top_line.saturating_sub(vp)
            };
        }
        outcome
    }

    fn goto_line(&mut self, line: LineIdx) -> CommandOutcome {
        self.motion(|t, r, ctx| {
            let line = line.min(last_navigable_line(t));
            set_cursor(t, r, t.line_start_byte(line), ctx)
        })
    }

    /// Runs `build` on the active text document and applies the result.
    fn edit(
        &mut self,
        build: impl FnOnce(&DocumentText, &SelectionSet, &str) -> EditPlan,
    ) -> CommandOutcome {
        // Never edit a hidden line silently: open any fold a selection is in.
        self.reveal_folds_for_selections();
        let pane_id = self.active_pane;
        let Some(pane) = self.panes.get(&pane_id) else {
            return CommandOutcome::Unhandled;
        };
        let buffer_id = pane.buffer_id;
        let before = pane.selections.clone();
        let indent = self.indent_unit.clone();
        let folds = self.capture_folds(buffer_id);
        let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&buffer_id) else {
            return self.fail("buffer is read-only");
        };
        let Some((changes, next)) = build(doc.text(), &before, &indent) else {
            return CommandOutcome::Handled;
        };
        if changes.is_empty() {
            if let Some(n) = next
                && let Some(p) = self.panes.get_mut(&pane_id)
            {
                p.selections = n;
            }
            return CommandOutcome::Handled;
        }
        let tx = Transaction {
            expected_revision: Some(doc.revision()),
            changes,
            next_selection: next,
        };
        match doc.apply_transaction(&tx, &before) {
            Ok(applied) => {
                if let Some(p) = self.panes.get_mut(&pane_id) {
                    p.selections = applied.selection;
                }
                self.map_other_panes(
                    buffer_id,
                    Some(pane_id),
                    std::slice::from_ref(&applied.changes),
                );
                self.remap_folds(buffer_id, folds, std::slice::from_ref(&applied.changes));
                CommandOutcome::Handled
            }
            Err(e) => self.fail(e.to_string()),
        }
    }

    fn active_is_editable(&self) -> bool {
        matches!(self.active_buffer(), Some(BufferKind::Text(_)))
    }

    fn enter_insert(
        &mut self,
        f: impl FnMut(&DocumentText, SelectionRange) -> SelectionRange,
    ) -> CommandOutcome {
        if !self.active_is_editable() {
            return self.fail("buffer is read-only");
        }
        if let Some(doc) = self.active_document_mut() {
            doc.begin_undo_group();
        }
        self.mode = Mode::Insert;
        let mut f = f;
        self.reselect(|t, s, _| {
            let mut s = s.clone();
            s.transform(|r| f(t, r));
            Some(s)
        })
    }

    fn yank_selections(&mut self) -> usize {
        let pane = self.active_pane();
        let Some(text) = self.buffers.get(&pane.buffer_id).and_then(BufferKind::text) else {
            return 0;
        };
        let values: Vec<String> = pane
            .selections
            .ranges()
            .iter()
            .map(|r| text.slice_str(r.start(), r.end()).into_owned())
            .collect();
        let n = values.len();
        if values.iter().any(|v| !v.is_empty()) {
            // Emacs regions are always charwise; Helix and Vim treat a
            // selection that ends in a line break as whole lines.
            let kind = if self.resting_mode() == Mode::Insert {
                RegisterKind::Charwise
            } else {
                RegisterKind::infer(&values)
            };
            self.write_register(values, kind);
        }
        n
    }

    fn undo_redo(&mut self, redo: bool) -> CommandOutcome {
        let pane_id = self.active_pane;
        let buffer_id = self.active_buffer_id();
        let folds = self.capture_folds(buffer_id);
        let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&buffer_id) else {
            return self.fail("buffer is read-only");
        };
        let result = if redo { doc.redo() } else { doc.undo() };
        match result {
            Ok(Some(replay)) => {
                if let Some(p) = self.panes.get_mut(&pane_id) {
                    p.selections = replay.selection;
                }
                self.map_other_panes(buffer_id, Some(pane_id), &replay.applied);
                self.remap_folds(buffer_id, folds, &replay.applied);
                CommandOutcome::Handled
            }
            Ok(None) => {
                let msg = if redo {
                    "Already at newest change"
                } else {
                    "Already at oldest change"
                };
                self.set_status(Severity::Info, msg);
                CommandOutcome::Handled
            }
            Err(e) => self.fail(e.to_string()),
        }
    }

    fn open_prompt(&mut self, kind: PromptKind) -> CommandOutcome {
        let return_mode = match self.mode {
            Mode::Select => Mode::Select,
            Mode::Insert => {
                if let Some(d) = self.active_document_mut() {
                    d.end_undo_group();
                }
                self.resting_mode()
            }
            _ => self.resting_mode(),
        };
        self.command_line = Some(CommandLineState {
            kind,
            input: String::new(),
            return_mode,
        });
        self.mode = Mode::CommandLine;
        CommandOutcome::Handled
    }

    /// One key on the `:` or `/` line. `Ok` is the command that Enter runs.
    fn command_line_key(&mut self, key: KeyInput) -> Result<(CommandId, RunBy), CommandOutcome> {
        let Some(state) = self.command_line.as_mut() else {
            self.mode = self.resting_mode();
            return Err(CommandOutcome::Unhandled);
        };
        Err(match key.key {
            LogicalKey::Escape => {
                self.mode = state.return_mode;
                self.command_line = None;
                CommandOutcome::Handled
            }
            LogicalKey::Enter => {
                let CommandLineState {
                    kind,
                    input,
                    return_mode,
                } = state.clone();
                self.command_line = None;
                self.mode = return_mode;
                match kind {
                    PromptKind::Command => match Self::line_command(&input) {
                        Some(command) => return Ok((command, RunBy::Line(input))),
                        None => self.execute_command_line(&input),
                    },
                    PromptKind::Search => {
                        if !input.is_empty() {
                            self.last_search = Some(input);
                        }
                        return Ok((CommandId::SearchNext, RunBy::Search));
                    }
                }
            }
            LogicalKey::Backspace => {
                if state.input.pop().is_none() {
                    self.mode = state.return_mode;
                    self.command_line = None;
                }
                CommandOutcome::Handled
            }
            _ => match key.printable_char() {
                Some(c) => {
                    state.input.push(c);
                    CommandOutcome::Handled
                }
                None => CommandOutcome::Unhandled,
            },
        })
    }

    fn search(&mut self, forward: bool) -> CommandOutcome {
        let Some(query) = self.last_search.clone().filter(|q| !q.is_empty()) else {
            return self.fail("no search pattern");
        };
        let extend = self.mode == Mode::Select;
        let Some(pane) = self.panes.get_mut(&self.active_pane) else {
            return CommandOutcome::Unhandled;
        };
        let Some(text) = self.buffers.get(&pane.buffer_id).and_then(BufferKind::text) else {
            return CommandOutcome::Unhandled;
        };
        let hay = text.to_string();
        let primary = pane.selections.primary();
        let mut wrapped = false;
        let found = if forward {
            let from = primary.end().0;
            hay.get(from..)
                .and_then(|h| h.find(&query))
                .map(|i| from + i)
                .or_else(|| {
                    wrapped = true;
                    hay.find(&query)
                })
        } else {
            let to = primary.start().0;
            hay.get(..to).and_then(|h| h.rfind(&query)).or_else(|| {
                wrapped = true;
                hay.rfind(&query)
            })
        };
        let Some(m) = found else {
            return self.fail(format!("pattern not found: {query}"));
        };
        let range = SelectionRange::new(ByteOffset(m), ByteOffset(m + query.len()));
        if extend {
            pane.selections.add_range(range);
        } else {
            pane.selections = SelectionSet::from_range(range);
        }
        if wrapped {
            self.set_status(Severity::Info, "search wrapped around");
        }
        CommandOutcome::Handled
    }

    fn save_active(&mut self, force: bool) -> CommandOutcome {
        let id = self.active_buffer_id();
        self.save_buffer(id, force)
    }

    fn save_buffer(&mut self, id: BufferId, force: bool) -> CommandOutcome {
        let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&id) else {
            return self.fail("buffer is read-only");
        };
        if doc.host_saves() {
            let revision = doc.revision();
            return match self.host(CommandId::Save) {
                CommandOutcome::Host(request) => CommandOutcome::Host(HostRequest {
                    buffer_id: id,
                    revision,
                    ..request
                }),
                other => other,
            };
        }
        if doc.path().is_none() {
            return self.fail("No file path; use :w <path>");
        }
        if !force
            && matches!(
                doc.check_disk_conflict(),
                DiskState::ExternallyModified | DiskState::Conflict
            )
        {
            return self.fail("file changed on disk; use :w! to overwrite or :reload");
        }
        match doc.save() {
            Ok(report) => {
                let msg = format!(
                    "written {} ({} bytes)",
                    self.short_path(&report.path),
                    report.bytes_written
                );
                self.set_status(Severity::Info, msg);
                CommandOutcome::Handled
            }
            Err(e) => self.fail(e.to_string()),
        }
    }

    /// `:w <path>` and `:w! <path>`. Writing to the buffer's own file keeps
    /// the disk-conflict check; writing over a different existing file needs
    /// `force`.
    fn save_active_as(&mut self, path: &str, force: bool) -> CommandOutcome {
        let id = self.active_buffer_id();
        let target = self.typed_path(path);
        let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&id) else {
            return self.fail("buffer is read-only");
        };
        if doc.path().is_some_and(|own| same_file(own, &target)) {
            return self.save_buffer(id, force);
        }
        if !force && std::fs::symlink_metadata(&target).is_ok() {
            return self.fail("File already exists; use :w! <path> to overwrite");
        }
        match doc.save_as(&target) {
            Ok(report) => {
                let msg = format!(
                    "written {} ({} bytes)",
                    self.short_path(&report.path),
                    report.bytes_written
                );
                self.set_status(Severity::Info, msg);
                CommandOutcome::Handled
            }
            Err(e) => self.fail(e.to_string()),
        }
    }

    /// Closes the active buffer, refusing when it has unsaved changes unless
    /// `force` is set.
    fn close_active_buffer(&mut self, force: bool) -> CommandOutcome {
        let id = self.active_buffer_id();
        if !force && self.is_buffer_modified(id) {
            return self.fail("Buffer has unsaved changes (use :bc! to force close)");
        }
        self.close_buffer(id);
        CommandOutcome::Handled
    }

    fn save_all(&mut self) -> CommandOutcome {
        let ids: Vec<BufferId> = self
            .buffers
            .iter()
            .filter_map(|(id, b)| {
                let d = b.as_text_document()?;
                (d.is_modified() && d.path().is_some()).then_some(*id)
            })
            .collect();
        let mut failures = Vec::new();
        for id in &ids {
            if let CommandOutcome::Failed(m) = self.save_buffer(*id, false) {
                failures.push(m);
            }
        }
        let outcome = if failures.is_empty() {
            self.set_status(Severity::Info, format!("written {} buffers", ids.len()));
            CommandOutcome::Handled
        } else {
            self.fail(failures.join("; "))
        };
        let mut docs = self.buffers.values().filter_map(|b| b.as_text_document());
        if docs.any(|d| d.host_saves() && d.is_modified()) {
            return self.host(CommandId::SaveAll);
        }
        outcome
    }

    fn reload_active(&mut self) -> CommandOutcome {
        match self.reload_buffer(self.active_buffer_id()) {
            Ok(()) => CommandOutcome::Handled,
            Err(ReloadError::Transaction(TransactionError::ReadOnly)) => {
                self.fail("buffer is read-only")
            }
            Err(e) => self.fail(e.to_string()),
        }
    }

    fn any_modified(&self) -> bool {
        self.buffers
            .values()
            .filter_map(BufferKind::as_text_document)
            .any(super::workspace::TextDocument::is_modified)
    }

    fn quit(&mut self, force: bool) -> CommandOutcome {
        if self.layout.panes().len() > 1 {
            return self.close_pane();
        }
        self.quit_all(force)
    }

    fn quit_all(&mut self, force: bool) -> CommandOutcome {
        if !force && self.any_modified() {
            return self.fail("unsaved changes; use :q! to discard them");
        }
        self.quit_requested = true;
        self.quit_forced = force;
        self.host(CommandId::Quit)
    }

    fn close_pane(&mut self) -> CommandOutcome {
        match self.layout.close_pane(self.active_pane) {
            Some(focus) => {
                self.leave(self.active_pane);
                self.panes.remove(&self.active_pane);
                self.active_pane = focus;
                CommandOutcome::Handled
            }
            None => self.fail("cannot close the last window"),
        }
    }

    fn resize_active_split(&mut self, delta: f32) -> CommandOutcome {
        if !self.resize_split(delta) {
            self.set_status(Severity::Info, "only one window");
        }
        CommandOutcome::Handled
    }

    fn split(&mut self, axis: SplitAxis) -> CommandOutcome {
        self.maximized_pane = None;
        let new_id = self.alloc_pane_id();
        let mut pane = self.active_pane().clone();
        pane.id = new_id;
        if !self.layout.split(self.active_pane, new_id, axis) {
            return self.fail("could not split window");
        }
        self.panes.insert(new_id, pane);
        self.active_pane = new_id;
        CommandOutcome::Handled
    }

    fn focus(&mut self, dir: Direction) -> CommandOutcome {
        if let Some(p) = self.layout.focus_dir(self.active_pane, dir) {
            self.active_pane = p;
        }
        CommandOutcome::Handled
    }

    /// Focuses the next (or previous) window in layout order, wrapping.
    fn focus_cycle(&mut self, forward: bool) -> CommandOutcome {
        let panes = self.layout.panes();
        let Some(i) = panes.iter().position(|p| *p == self.active_pane) else {
            return CommandOutcome::Unhandled;
        };
        let n = panes.len();
        let next = if forward {
            (i + 1) % n
        } else {
            (i + n - 1) % n
        };
        self.active_pane = panes[next];
        CommandOutcome::Handled
    }

    /// Shows the next (or previous) text buffer in the active window,
    /// wrapping around in buffer-id order.
    fn cycle_buffer(&mut self, forward: bool) -> CommandOutcome {
        let ids: Vec<BufferId> = self
            .buffers
            .iter()
            .filter(|(_, b)| matches!(b, BufferKind::Text(_)))
            .map(|(id, _)| *id)
            .collect();
        let current = self.active_buffer_id();
        let target = match ids.iter().position(|id| *id == current) {
            Some(_) if ids.len() < 2 => {
                self.set_status(Severity::Info, "no other buffer");
                return CommandOutcome::Handled;
            }
            Some(i) if forward => ids[(i + 1) % ids.len()],
            Some(i) => ids[(i + ids.len() - 1) % ids.len()],
            None if forward => match ids.first() {
                Some(id) => *id,
                None => return self.fail("no text buffers"),
            },
            None => match ids.last() {
                Some(id) => *id,
                None => return self.fail("no text buffers"),
            },
        };
        if self.mode == Mode::Insert
            && let Some(d) = self.active_document_mut()
        {
            d.end_undo_group();
        }
        self.show_buffer(target);
        CommandOutcome::Handled
    }

    /// Whole-line yank values, one per selection; each ends with a line
    /// break so it pastes linewise.
    fn line_values(text: &DocumentText, sel: &SelectionSet) -> Vec<String> {
        let le = text.line_ending().as_str();
        sel.ranges()
            .iter()
            .map(|r| {
                let (first, last) = covered_lines(text, *r);
                let mut v = text
                    .slice_str(
                        text.line_start_byte(first),
                        text.line_end_byte_with_newline(last),
                    )
                    .into_owned();
                if !v.ends_with(['\n', '\r']) {
                    v.push_str(le);
                }
                v
            })
            .collect()
    }

    fn yank_lines(&mut self) -> usize {
        let pane = self.active_pane();
        let Some(text) = self.buffers.get(&pane.buffer_id).and_then(BufferKind::text) else {
            return 0;
        };
        let values = Self::line_values(text, &pane.selections);
        let lines = lines_of(text, &pane.selections).len();
        if !values.is_empty() {
            self.write_register(values, RegisterKind::Linewise);
        }
        lines
    }

    /// Deletes every line the selections cover into the yank register.
    fn delete_lines(&mut self) -> CommandOutcome {
        if !self.active_is_editable() {
            return self.fail("buffer is read-only");
        }
        let n = self.yank_lines();
        if self.mode == Mode::Insert
            && let Some(d) = self.active_document_mut()
        {
            d.end_undo_group();
        }
        let outcome = self.edit(|t, sel, _| {
            let lines: Vec<usize> = lines_of(t, sel).into_iter().collect();
            let mut blocks: Vec<(usize, usize)> = Vec::new();
            for l in lines {
                match blocks.last_mut() {
                    Some((_, end)) if *end + 1 == l => *end = l,
                    _ => blocks.push((l, l)),
                }
            }
            let edits: Vec<Edit> = blocks
                .into_iter()
                .map(|(a, b)| {
                    let mut start = t.line_start_byte(LineIdx(a));
                    let end = t.line_end_byte_with_newline(LineIdx(b));
                    let ends_in_break = matches!(t.char_before(end), Some('\n' | '\r'));
                    if !ends_in_break && a > 0 {
                        // The last line has no break: take the one before it.
                        start = t.line_end_byte(LineIdx(a - 1));
                    }
                    Edit::delete(start, end)
                })
                .filter(|e| e.deleted_len() > 0)
                .collect();
            Some((ChangeSet::new_dedup(edits), None))
        });
        if matches!(outcome, CommandOutcome::Handled) {
            let _ = self.reselect(|t, s, mode| {
                let mut s = s.clone();
                s.transform(|r| {
                    let line = t.byte_to_line(r.head.min(ByteOffset(t.len_bytes())));
                    let line = line.min(last_navigable_line(t));
                    let pos = if mode == Mode::Insert {
                        t.line_start_byte(line)
                    } else {
                        first_non_blank(t, line)
                    };
                    SelectionRange::point(pos)
                });
                Some(s)
            });
            self.set_status(Severity::Info, format!("deleted {n} line(s)"));
        }
        outcome
    }

    /// Kills from each caret to its line end (or the line break when the
    /// caret is at the end) into the yank register, charwise. In the Emacs
    /// home, consecutive kills (`append`) extend the register instead of
    /// replacing it, so `C-k C-k` collects a line and its break.
    fn kill_to_line_end(&mut self, append: bool) -> CommandOutcome {
        if !self.active_is_editable() {
            return self.fail("buffer is read-only");
        }
        let insert = self.mode == Mode::Insert;
        let pane = self.active_pane();
        let Some(text) = self.buffers.get(&pane.buffer_id).and_then(BufferKind::text) else {
            return CommandOutcome::Unhandled;
        };
        let spans: Vec<(ByteOffset, ByteOffset)> = pane
            .selections
            .ranges()
            .iter()
            .map(|r| {
                let pos = if insert { r.head } else { r.cursor(text) };
                let line = text.byte_to_line(pos);
                let end = text.line_end_byte(line);
                let end = if pos >= end {
                    text.line_end_byte_with_newline(line)
                } else {
                    end
                };
                (pos, end)
            })
            .collect();
        let values: Vec<String> = spans
            .iter()
            .map(|(s, e)| text.slice_str(*s, *e).into_owned())
            .collect();
        if values.iter().all(String::is_empty) {
            self.last_was_kill = append;
            return CommandOutcome::Handled;
        }
        let append = append
            && self.resting_mode() == Mode::Insert
            && self.yank_kind == RegisterKind::Charwise
            && self.yank_register.len() == values.len();
        if append {
            for (reg, v) in self.yank_register.iter_mut().zip(&values) {
                reg.push_str(v);
            }
            self.register_changed = true;
        } else {
            self.write_register(values, RegisterKind::Charwise);
        }
        self.last_was_kill = true;
        self.edit(|_, sel, _| {
            let edits: Vec<Edit> = spans
                .iter()
                .filter(|(s, e)| s < e)
                .map(|(s, e)| Edit::delete(*s, *e))
                .collect();
            let changes = ChangeSet::new_dedup(edits);
            let mut next = sel.clone();
            let mut i = 0;
            next.transform(|_| {
                let pos = spans.get(i).map_or(ByteOffset(0), |(s, _)| *s);
                i += 1;
                SelectionRange::point(changes.map_offset(pos, Affinity::Before))
            });
            Some((changes, Some(next)))
        })
    }

    /// Toggles a prose buffer between its rich and source projections:
    /// Markdown cycles `MarkdownRich -> RawSource`, Org cycles
    /// `OrgRich -> Code`.
    fn toggle_markdown(&mut self) -> CommandOutcome {
        let language = self.active_document().map(|d| d.language());
        let (rich, source) = match language {
            Some(LanguageId::Markdown) => (ProjectionKind::MarkdownRich, ProjectionKind::RawSource),
            Some(LanguageId::Org) => (ProjectionKind::OrgRich, ProjectionKind::Code),
            _ => return self.fail("rich view needs a Markdown or Org buffer"),
        };
        let pane = self.active_pane_mut();
        pane.projection = if pane.projection == rich {
            source
        } else {
            rich
        };
        CommandOutcome::Handled
    }

    /// Keeps Normal/Select ranges at least one grapheme wide and in bounds,
    /// and scrolls the primary cursor into view. An Emacs region keeps its
    /// exclusive endpoints and may be empty.
    fn finish_command(&mut self) {
        // The active pane's buffer is the most recently used one, however the
        // command got there (focus moves, splits, closes).
        let active_buffer = self.active_buffer_id();
        self.touch_mru(active_buffer);
        if self
            .maximized_pane
            .is_some_and(|m| m != self.active_pane || !self.layout.contains(m))
        {
            self.maximized_pane = None;
        }
        // Wherever the command put the cursor (search, goto, jump), keep it
        // on a visible line.
        self.reveal_folds_for_selections();
        let mode = self.mode;
        let region = self.emacs_region();
        let vp = self.viewport_lines.max(1);
        let Some(pane) = self.panes.get_mut(&self.active_pane) else {
            return;
        };
        let Some(text) = self.buffers.get(&pane.buffer_id).and_then(BufferKind::text) else {
            return;
        };
        let len = text.len_bytes();
        pane.selections.clamp(len);
        if matches!(mode, Mode::Normal | Mode::Select) && !region && len > 0 {
            pane.selections.transform(|r| {
                if r.is_empty() {
                    let p = clamp_cursor(text, r.head);
                    SelectionRange::new(p, text.next_grapheme(p))
                } else {
                    r
                }
            });
        }
        let primary = pane.selections.primary();
        let caret = if region {
            primary.head
        } else {
            primary.cursor(text)
        };
        if pane.is_as_left() {
            return;
        }
        let line = text.byte_to_line(caret).0;
        if line < pane.scroll_top_line {
            pane.scroll_top_line = line;
        } else if line >= pane.scroll_top_line + vp {
            pane.scroll_top_line = line + 1 - vp;
        }
    }

    #[allow(clippy::too_many_lines)]
    fn dispatch(&mut self, cmd: CommandId) -> CommandOutcome {
        use CommandId as C;
        match cmd {
            // ----- motions -----
            C::MoveLeft => self.motion(|t, r, c| set_cursor(t, r, t.prev_grapheme(r.cursor(t)), c)),
            C::MoveRight => {
                self.motion(|t, r, c| set_cursor(t, r, t.next_grapheme(r.cursor(t)), c))
            }
            C::MoveUp => self.vertical(1, false),
            C::MoveDown => self.vertical(1, true),
            C::PageUp => self.page(false),
            C::PageDown => self.page(true),
            C::WordForward => self.motion(word_forward),
            C::WordBackward => self.motion(word_backward),
            C::WordEnd => self.motion(word_end),
            C::LineStart => self.motion(|t, r, c| {
                let line = t.byte_to_line(r.cursor(t));
                set_cursor(t, r, t.line_start_byte(line), c)
            }),
            C::LineEnd => self.motion(|t, r, c| {
                let line = t.byte_to_line(r.cursor(t));
                let pos = if c.insert {
                    t.line_end_byte(line)
                } else {
                    line_end_cursor(t, line)
                };
                set_cursor(t, r, pos, c)
            }),
            C::FirstNonBlank => self.motion(|t, r, c| {
                let line = t.byte_to_line(r.cursor(t));
                set_cursor(t, r, first_non_blank(t, line), c)
            }),
            C::DocStart => self.motion(|t, r, c| set_cursor(t, r, ByteOffset(0), c)),
            C::DocEnd => self
                .motion(|t, r, c| set_cursor(t, r, t.line_start_byte(last_navigable_line(t)), c)),
            C::ExtendLine => self.motion(|t, r, _| extend_line(t, r)),
            C::SelectAll => self.reselect(|t, _, _| {
                Some(SelectionSet::from_range(SelectionRange::new(
                    ByteOffset(0),
                    ByteOffset(t.len_bytes()),
                )))
            }),
            C::FindChar(ch, inclusive) => self.motion(|t, r, c| find_char(t, r, ch, inclusive, c)),
            C::MatchBracket => self.motion(|t, r, c| match match_bracket(t, r.cursor(t)) {
                Some(p) => set_cursor(t, r, p, c),
                None => r,
            }),
            C::SearchPrompt => self.open_prompt(PromptKind::Search),
            C::SearchNext => self.search(true),
            C::SearchPrev => self.search(false),

            // ----- multi-cursor -----
            C::AddCursorBelow => {
                self.reselect(|t, s, _| Some(copy_selections_vertically(t, s, true)))
            }
            C::AddCursorAbove => {
                self.reselect(|t, s, _| Some(copy_selections_vertically(t, s, false)))
            }
            C::KeepPrimarySelection => self.reselect(|_, s, _| {
                let mut s = s.clone();
                s.keep_primary();
                Some(s)
            }),
            C::CollapseSelection => {
                if self.mode == Mode::Select
                    && matches!(
                        self.keymap.preset(),
                        KeymapPreset::VsCode | KeymapPreset::Zed
                    )
                {
                    self.mode = Mode::Insert;
                }
                self.reselect(|t, s, mode| {
                    let mut s = s.clone();
                    s.transform(|r| {
                        if mode == Mode::Insert {
                            SelectionRange::point(r.head)
                        } else {
                            let c = r.cursor(t);
                            SelectionRange::new(c, t.next_grapheme(c))
                        }
                    });
                    Some(s)
                })
            }
            C::FlipSelection => self.reselect(|_, s, _| {
                let mut s = s.clone();
                s.transform(SelectionRange::flip);
                Some(s)
            }),

            // ----- entering insert mode -----
            C::InsertBefore => self.enter_insert(|_, r| r.backward()),
            C::InsertAfter => self.enter_insert(|_, r| r.forward()),
            C::InsertLineStart => self.enter_insert(|t, r| {
                SelectionRange::point(first_non_blank(t, t.byte_to_line(r.cursor(t))))
            }),
            C::InsertLineEnd => self.enter_insert(|t, r| {
                SelectionRange::point(t.line_end_byte(t.byte_to_line(r.cursor(t))))
            }),
            C::OpenBelow | C::OpenAbove => {
                if !self.active_is_editable() {
                    return self.fail("buffer is read-only");
                }
                if let Some(d) = self.active_document_mut() {
                    d.begin_undo_group();
                }
                let below = cmd == C::OpenBelow;
                let outcome = self.edit(|t, s, _| {
                    let le = t.line_ending().as_str();
                    let mut seen = BTreeSet::new();
                    let mut inserts = Vec::new();
                    for r in s.ranges() {
                        let (first, last) = covered_lines(t, *r);
                        let line = if below { last } else { first };
                        if !seen.insert(line.0) {
                            continue;
                        }
                        let indent = line_indent(t, line);
                        if below {
                            inserts.push((
                                t.line_end_byte(line),
                                format!("{le}{indent}"),
                                indent.len(),
                            ));
                        } else {
                            inserts.push((
                                t.line_start_byte(line),
                                format!("{indent}{le}"),
                                indent.len(),
                            ));
                        }
                    }
                    let changes = ChangeSet::new(
                        inserts
                            .iter()
                            .map(|(p, v, _)| Edit::insert(*p, v.clone()))
                            .collect(),
                    )
                    .ok()?;
                    let cursors: Vec<SelectionRange> = inserts
                        .iter()
                        .map(|(p, _, indent_len)| {
                            let pos = if below {
                                changes.map_offset(*p, Affinity::After)
                            } else {
                                ByteOffset(changes.map_offset(*p, Affinity::Before).0 + indent_len)
                            };
                            SelectionRange::point(pos)
                        })
                        .collect();
                    let primary = s.primary_index().min(cursors.len().saturating_sub(1));
                    Some((changes, SelectionSet::from_ranges(cursors, primary)))
                });
                if matches!(outcome, CommandOutcome::Handled) {
                    self.mode = Mode::Insert;
                }
                outcome
            }

            // ----- edits -----
            C::DeleteSelection => {
                if !self.active_is_editable() {
                    return self.fail("buffer is read-only");
                }
                self.yank_selections();
                self.edit(|_, s, _| {
                    let edits: Vec<Edit> = s
                        .ranges()
                        .iter()
                        .filter(|r| !r.is_empty())
                        .map(|r| Edit::delete(r.start(), r.end()))
                        .collect();
                    Some((ChangeSet::new_dedup(edits), None))
                })
            }
            C::ChangeSelection => {
                if !self.active_is_editable() {
                    return self.fail("buffer is read-only");
                }
                self.yank_selections();
                if let Some(d) = self.active_document_mut() {
                    d.begin_undo_group();
                }
                let outcome = self.edit(|_, s, _| {
                    let edits: Vec<Edit> = s
                        .ranges()
                        .iter()
                        .filter(|r| !r.is_empty())
                        .map(|r| Edit::delete(r.start(), r.end()))
                        .collect();
                    Some((ChangeSet::new_dedup(edits), None))
                });
                self.mode = Mode::Insert;
                let _ = self.reselect(|_, s, _| {
                    let mut s = s.clone();
                    s.transform(|r| SelectionRange::point(r.start()));
                    Some(s)
                });
                outcome
            }
            C::Yank => {
                let n = self.yank_selections();
                self.set_status(Severity::Info, format!("yanked {n} selection(s)"));
                CommandOutcome::Handled
            }
            C::YankLine => {
                let n = self.yank_lines();
                self.set_status(Severity::Info, format!("yanked {n} line(s)"));
                CommandOutcome::Handled
            }
            C::DeleteLine => self.delete_lines(),
            C::KillToLineEnd => self.kill_to_line_end(false),
            C::PasteAfter | C::PasteBefore => {
                if self.yank_register.is_empty() {
                    return self.fail("nothing to paste");
                }
                let values = self.yank_register.clone();
                let replace_selection = matches!(self.mode, Mode::Insert | Mode::Select)
                    && matches!(
                        self.keymap.preset(),
                        KeymapPreset::VsCode | KeymapPreset::Zed
                    );
                let linewise = self.yank_kind == RegisterKind::Linewise && !replace_selection;
                let before = cmd == C::PasteBefore;
                let outcome = self
                    .edit(|t, s, _| paste_plan(t, s, &values, linewise, before, replace_selection));
                if replace_selection && matches!(outcome, CommandOutcome::Handled) {
                    self.mode = Mode::Insert;
                }
                if self.mode == Mode::Insert {
                    // Keep the caret after the pasted text.
                    let _ = self.reselect(|_, s, _| {
                        let mut s = s.clone();
                        s.transform(|r| SelectionRange::point(r.end()));
                        Some(s)
                    });
                }
                outcome
            }
            C::Undo => self.undo_redo(false),
            C::Redo => self.undo_redo(true),
            C::InsertText(s) => self.edit(|t, sel, _| insert_at_heads(t, sel, |_, _| s.clone())),
            C::InsertNewline => self.edit(|t, sel, _| {
                insert_at_heads(t, sel, |t, r| {
                    let line = t.byte_to_line(r.head);
                    let start = t.line_start_byte(line);
                    let indent: String = t
                        .slice_str(start, r.head)
                        .chars()
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .collect();
                    format!("{}{indent}", t.line_ending().as_str())
                })
            }),
            C::Backspace => self.edit(|t, sel, _| {
                delete_at_heads(t, sel, |t, h| (h.0 > 0).then(|| (t.prev_grapheme(h), h)))
            }),
            C::DeleteForward => self.edit(|t, sel, _| {
                delete_at_heads(t, sel, |t, h| {
                    (h.0 < t.len_bytes()).then(|| (h, t.next_grapheme(h)))
                })
            }),
            C::Indent => self.edit(|t, sel, unit| {
                let edits: Vec<Edit> = lines_of(t, sel)
                    .into_iter()
                    .map(LineIdx)
                    .filter(|l| t.line_end_byte(*l) > t.line_start_byte(*l))
                    .map(|l| Edit::insert(t.line_start_byte(l), unit))
                    .collect();
                Some((ChangeSet::new(edits).ok()?, None))
            }),
            C::Unindent => self.edit(|t, sel, unit| {
                let width = unit.len().max(1);
                let edits: Vec<Edit> = lines_of(t, sel)
                    .into_iter()
                    .map(LineIdx)
                    .filter_map(|l| {
                        let text = t.line_text_without_newline(l);
                        let n = if text.starts_with('\t') {
                            1
                        } else {
                            text.chars().take(width).take_while(|c| *c == ' ').count()
                        };
                        let start = t.line_start_byte(l);
                        (n > 0).then(|| Edit::delete(start, ByteOffset(start.0 + n)))
                    })
                    .collect();
                Some((ChangeSet::new(edits).ok()?, None))
            }),

            // ----- modes -----
            C::NormalMode => {
                match self.mode {
                    Mode::Insert => {
                        if let Some(d) = self.active_document_mut() {
                            d.end_undo_group();
                        }
                    }
                    Mode::CommandLine => self.command_line = None,
                    Mode::Normal | Mode::Select => {}
                }
                self.keymap.reset_pending();
                self.mode = if self.keymap.preset() == KeymapPreset::Emacs {
                    // Emacs `C-g`: drop the region and keep typing.
                    let _ = self.reselect(|_, s, _| {
                        let mut s = s.clone();
                        s.transform(|r| SelectionRange::point(r.head));
                        Some(s)
                    });
                    Mode::Insert
                } else {
                    Mode::Normal
                };
                CommandOutcome::Handled
            }
            C::SelectMode => {
                let rest = self.resting_mode();
                if rest == Mode::Insert {
                    // Emacs `C-space`: set the mark at point (an empty
                    // region), or drop the region when one is active.
                    let _ = self.reselect(|_, s, _| {
                        let mut s = s.clone();
                        s.transform(|r| SelectionRange::point(r.head));
                        Some(s)
                    });
                }
                self.mode = if self.mode == Mode::Select {
                    rest
                } else {
                    Mode::Select
                };
                CommandOutcome::Handled
            }
            C::CommandMode => self.open_prompt(PromptKind::Command),

            // ----- workspace -----
            C::Save => self.save_active(false),
            C::SaveAll => self.save_all(),
            C::Quit => self.quit(false),
            C::ClosePane => self.close_pane(),
            C::CloseBuffer => self.close_active_buffer(false),
            C::CloseBufferForce => self.close_active_buffer(true),
            C::SplitHorizontal => self.split(SplitAxis::Horizontal),
            C::SplitVertical => self.split(SplitAxis::Vertical),
            C::FocusLeft => self.focus(Direction::Left),
            C::FocusRight => self.focus(Direction::Right),
            C::FocusUp => self.focus(Direction::Up),
            C::FocusDown => self.focus(Direction::Down),
            C::FocusNextPane => self.focus_cycle(true),
            C::FocusPrevPane => self.focus_cycle(false),
            C::CycleNextBuffer => self.cycle_buffer(true),
            C::CyclePrevBuffer => self.cycle_buffer(false),
            C::ToggleMarkdownProjection => self.toggle_markdown(),
            C::GrowSplit => self.resize_active_split(crate::SPLIT_RESIZE_STEP),
            C::ShrinkSplit => self.resize_active_split(-crate::SPLIT_RESIZE_STEP),
            C::EqualizeSplits => {
                self.equalize_splits();
                CommandOutcome::Handled
            }
            C::ToggleMaximizePane => {
                if self.layout.panes().len() < 2 {
                    self.set_status(Severity::Info, "only one window");
                } else {
                    self.toggle_maximize_pane();
                }
                CommandOutcome::Handled
            }
            host @ (C::OpenFilePicker
            | C::OpenGlobalSearch
            | C::OpenCommandPalette
            | C::OpenBufferPicker
            | C::OpenPluginBuffer(_)
            | C::OpenPluginPanel(_)
            | C::OpenThemePicker
            | C::OpenKeymapPicker
            | C::OpenInspector
            | C::CheckPlugin
            | C::TestPlugin
            | C::NewPlugin
            | C::SetKeymapHelix
            | C::SetKeymapNeovim
            | C::SetKeymapEmacs
            | C::SetKeymapDoom
            | C::SetKeymapVsCode
            | C::SetKeymapZed
            | C::ReloadConfig
            | C::ReloadPlugins
            | C::GotoDefinition
            | C::Hover
            | C::TriggerCompletion
            | C::RenameSymbol
            | C::FormatBuffer
            | C::ToggleSidebar
            | C::NextDiagnostic
            | C::PrevDiagnostic
            | C::PluginCommand { .. }
            | C::PluginMode(_)
            | C::InspectPlugin(_)
            | C::PluginKeyAction(_)
            | C::ToggleZenMode
            | C::ToggleMinimalMode
            | C::ToggleCompactChrome
            | C::FollowLink
            | C::ToggleFoldAtCursor
            | C::CycleGlobalFolds
            | C::OrgCycleTodo
            | C::OrgToggleCheckbox
            | C::OrgPromote
            | C::OrgDemote
            | C::OpenVaultGraph
            | C::OpenOrgAgenda
            | C::ToggleTerminal
            | C::OpenProjects
            | C::ToggleAgentMode
            | C::ToggleAgentFollow
            | C::OpenWrapped
            | C::OpenPluginManager
            | C::OpenStartPage
            | C::ChangeZeile
            | C::ToggleFileTree
            | C::ToggleWrappedCanvas
            | C::ExportWrappedPng
            | C::OpenCheatsheet
            | C::OpenGitWorkbench
            | C::OpenReviews
            | C::OpenSettings
            | C::EditConfigSource
            | C::ToggleLigatures
            | C::ToggleNerdFont
            | C::IncreaseFontSize
            | C::DecreaseFontSize
            | C::ResetFontSize) => self.host(host),
        }
    }
}

/// True when `a` and `b` name the same file: equal after normalization, or
/// equal after resolving symbolic links when both exist.
fn same_file(a: &Path, b: &Path) -> bool {
    if normalize_path(a) == normalize_path(b) {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_keys() {
        assert_eq!(KeyInput::parse("C-s").expect("valid"), KeyInput::ctrl('s'));
        assert_eq!(KeyInput::parse("A-;").expect("valid"), KeyInput::alt(';'));
        assert_eq!(
            KeyInput::parse("space").expect("valid"),
            KeyInput::char(' ')
        );
        assert_eq!(KeyInput::parse("A").expect("valid"), KeyInput::char('A'));
        assert_eq!(
            KeyInput::parse("ret").expect("valid"),
            KeyInput::new(LogicalKey::Enter)
        );
        assert_eq!(
            KeyInput::parse_sequence("gg").expect("valid"),
            vec![KeyInput::char('g'), KeyInput::char('g')]
        );
        assert_eq!(
            KeyInput::parse_sequence("space w v").expect("valid").len(),
            3
        );
        assert!(KeyInput::parse("C-nonsense").is_err());
        assert_eq!(KeyInput::ctrl('w').to_string(), "C-w");
        assert_eq!(KeyInput::char(' ').to_string(), "space");
    }

    #[test]
    fn command_names_round_trip() {
        for c in CommandId::all() {
            assert_eq!(CommandId::from_name(&c.name()).as_ref(), Some(c));
        }
        for c in [
            CommandId::FindChar('x', true),
            CommandId::FindChar(':', false),
            CommandId::InsertText("a b".into()),
            CommandId::OpenPluginBuffer("git.status".into()),
            CommandId::PluginCommand {
                plugin: "board".into(),
                action: "task:add".into(),
            },
            CommandId::PluginMode("board".into()),
            CommandId::InspectPlugin("board".into()),
            CommandId::PluginKeyAction("git.stage".into()),
        ] {
            assert_eq!(CommandId::from_name(&c.name()), Some(c));
        }
        assert_eq!(
            CommandId::from_name("file_picker"),
            Some(CommandId::OpenFilePicker)
        );
        assert_eq!(CommandId::from_name("nope"), None);
    }

    /// `every` is what others are checked against, so nothing may be missing from it.
    #[test]
    fn every_command_with_an_argument_is_listed() {
        let forms: Vec<_> = CommandId::every("board:mark").collect();
        assert_eq!(forms.len(), CommandId::all().count() + ARGUMENT_FORMS.len());
        for c in &forms {
            assert_eq!(CommandId::from_name(&c.name()).as_ref(), Some(c));
        }
        let board = |c: &CommandId| match c.reach() {
            Reach::View(p) | Reach::Keys(p) | Reach::Action(p) => p.starts_with("board"),
            Reach::Front => true,
            Reach::Window | Reach::Text | Reach::TextBy(_) => false,
        };
        assert_eq!(forms.iter().filter(|c| board(c)).count(), 6);
    }

    const STUDIO_COMMANDS: [(CommandId, &str, &str); 8] = [
        (CommandId::OpenGitWorkbench, "open_git_workbench", "View"),
        (CommandId::OpenSettings, "open_settings", "View"),
        (CommandId::EditConfigSource, "edit_config_source", "File"),
        (CommandId::ToggleLigatures, "toggle_ligatures", "Theme"),
        (CommandId::ToggleNerdFont, "toggle_nerd_font", "Theme"),
        (CommandId::IncreaseFontSize, "increase_font_size", "Theme"),
        (CommandId::DecreaseFontSize, "decrease_font_size", "Theme"),
        (CommandId::ResetFontSize, "reset_font_size", "Theme"),
    ];

    fn bound(km: &Keymap, mode: Mode, keys: &str) -> Option<CommandId> {
        let keys = KeyInput::parse_sequence(keys).expect("valid keys");
        match km.lookup(mode, &keys)? {
            KeyTrie::Leaf(KeyAction::Command(c)) => Some(c.clone()),
            _ => None,
        }
    }

    /// Feeds `keys` one by one and returns the final result.
    fn fed(km: &Keymap, mode: Mode, keys: &str) -> KeymapResult {
        let mut km = km.clone();
        let mut last = KeymapResult::Pending;
        for key in KeyInput::parse_sequence(keys).expect("valid keys") {
            last = km.feed(mode, key);
        }
        last
    }

    #[test]
    fn studio_commands_are_named_categorized_and_host_routed() {
        let palette = CommandId::all_palette_commands();
        for (cmd, name, category) in STUDIO_COMMANDS {
            assert_eq!(cmd.name(), name);
            assert_eq!(CommandId::from_name(name), Some(cmd.clone()));
            assert_eq!(cmd.category(), category, "{name}");
            assert!(!cmd.description().is_empty(), "{name}");
            assert!(cmd.is_host_command(), "{name}");
            assert!(palette.contains(&cmd), "{name} in palette");
            let mut ws = crate::Workspace::with_text("x");
            assert!(
                matches!(ws.execute_command(cmd.clone()), CommandOutcome::Host(r) if r.command == cmd),
                "{name}"
            );
        }
        for (alias, cmd) in [
            ("git", CommandId::OpenGitWorkbench),
            ("magit", CommandId::OpenGitWorkbench),
            ("lazygit", CommandId::OpenGitWorkbench),
            ("settings", CommandId::OpenSettings),
            ("config_studio", CommandId::OpenSettings),
            ("edit_config", CommandId::EditConfigSource),
            ("ligatures", CommandId::ToggleLigatures),
            ("nerd_font", CommandId::ToggleNerdFont),
            ("zoom_in", CommandId::IncreaseFontSize),
            ("zoom_out", CommandId::DecreaseFontSize),
            ("zoom_reset", CommandId::ResetFontSize),
        ] {
            assert_eq!(CommandId::from_name(alias), Some(cmd), "{alias}");
        }
        // Existing aliases keep their meaning.
        assert_eq!(
            CommandId::from_name("zoom"),
            Some(CommandId::ToggleMaximizePane)
        );
    }

    /// The new chords of every home, by the modes they are bound in.
    fn studio_bindings(preset: KeymapPreset) -> Vec<(&'static [Mode], &'static str, CommandId)> {
        use CommandId as C;
        let fonts = [
            ("C-=", C::IncreaseFontSize),
            ("C-+", C::IncreaseFontSize),
            ("C-minus", C::DecreaseFontSize),
            ("C-0", C::ResetFontSize),
        ];
        let mut out: Vec<(&'static [Mode], &'static str, CommandId)> = fonts
            .into_iter()
            .map(|(k, c)| (EDITING_MODES, k, c))
            .collect();
        let leader_modes: &'static [Mode] = match preset {
            KeymapPreset::Helix => NORMAL_SELECT,
            _ => &[Mode::Normal],
        };
        let specific: Vec<(&'static str, CommandId)> = match preset {
            KeymapPreset::Helix => vec![
                ("space G", C::OpenGitWorkbench),
                ("space ,", C::OpenSettings),
                ("space h c", C::EditConfigSource),
                ("space t l", C::ToggleLigatures),
                ("space t n", C::ToggleNerdFont),
            ],
            KeymapPreset::Neovim => vec![
                ("space G", C::OpenGitWorkbench),
                ("space g G", C::OpenGitWorkbench),
                ("space ,", C::OpenSettings),
                ("space h c", C::EditConfigSource),
                ("space t l", C::ToggleLigatures),
                ("space t n", C::ToggleNerdFont),
            ],
            KeymapPreset::Doom => vec![
                ("space G", C::OpenGitWorkbench),
                ("space g G", C::OpenGitWorkbench),
                ("space f p", C::OpenSettings),
                ("space f P", C::EditConfigSource),
                ("space h c", C::EditConfigSource),
                ("space t l", C::ToggleLigatures),
                ("space t n", C::ToggleNerdFont),
            ],
            KeymapPreset::Emacs => vec![
                ("C-x A-g", C::OpenGitWorkbench),
                ("C-c G", C::OpenGitWorkbench),
                ("C-c ,", C::OpenSettings),
                ("C-h c", C::EditConfigSource),
                ("C-c L", C::ToggleLigatures),
                ("C-c N", C::ToggleNerdFont),
                ("C-x C-=", C::IncreaseFontSize),
                ("C-x C-+", C::IncreaseFontSize),
                ("C-x C-minus", C::DecreaseFontSize),
                ("C-x C-0", C::ResetFontSize),
            ],
            KeymapPreset::VsCode | KeymapPreset::Zed => vec![
                ("C-S-g", C::OpenGitWorkbench),
                ("C-,", C::OpenSettings),
                ("C-k C-e", C::EditConfigSource),
                ("C-k C-l", C::ToggleLigatures),
                ("C-k C-n", C::ToggleNerdFont),
            ],
        };
        let modes = if preset.is_modeless() {
            EDITING_MODES
        } else {
            leader_modes
        };
        out.extend(specific.into_iter().map(|(k, c)| (modes, k, c)));
        out
    }

    #[test]
    fn studio_bindings_resolve_in_every_home() {
        for preset in KeymapPreset::all() {
            // Building a home runs the debug-build conflict check of every
            // new chord, so this also proves none of them shadows a key.
            let km = Keymap::for_preset(*preset);
            for (modes, keys, cmd) in studio_bindings(*preset) {
                for mode in modes {
                    assert_eq!(
                        bound(&km, *mode, keys).as_ref(),
                        Some(&cmd),
                        "{} {mode:?} {keys}",
                        preset.id()
                    );
                    assert_eq!(
                        fed(&km, *mode, keys),
                        KeymapResult::Matched(cmd.clone()),
                        "{} {mode:?} {keys}",
                        preset.id()
                    );
                }
            }
        }
    }

    #[test]
    fn studio_bindings_keep_every_existing_chord() {
        use CommandId as C;
        let git_status = |n: &str| C::OpenPluginBuffer(n.to_owned());
        let kept: [(KeymapPreset, Mode, &str, CommandId); 14] = [
            (
                KeymapPreset::Helix,
                Mode::Normal,
                "space g",
                git_status("git.status"),
            ),
            (
                KeymapPreset::Helix,
                Mode::Normal,
                ",",
                C::KeepPrimarySelection,
            ),
            (
                KeymapPreset::Helix,
                Mode::Normal,
                "space t t",
                C::OpenThemePicker,
            ),
            (
                KeymapPreset::Helix,
                Mode::Normal,
                "space h d",
                C::OpenInspector,
            ),
            (
                KeymapPreset::Neovim,
                Mode::Normal,
                "space g g",
                git_status("git_status"),
            ),
            (KeymapPreset::Neovim, Mode::Normal, "0", C::LineStart),
            (
                KeymapPreset::Neovim,
                Mode::Normal,
                "space f f",
                C::OpenFilePicker,
            ),
            (
                KeymapPreset::Doom,
                Mode::Normal,
                "space g g",
                git_status("git_status"),
            ),
            (
                KeymapPreset::Doom,
                Mode::Normal,
                "space ,",
                C::OpenBufferPicker,
            ),
            (KeymapPreset::Doom, Mode::Normal, "space f s", C::Save),
            (
                KeymapPreset::Emacs,
                Mode::Insert,
                "C-x g",
                git_status("git_status"),
            ),
            (KeymapPreset::Emacs, Mode::Insert, "C-_", C::Undo),
            (
                KeymapPreset::Emacs,
                Mode::Insert,
                "C-x minus",
                C::ShrinkSplit,
            ),
            (
                KeymapPreset::Emacs,
                Mode::Insert,
                "C-c g",
                C::OpenVaultGraph,
            ),
        ];
        for (preset, mode, keys, cmd) in kept {
            let km = Keymap::for_preset(preset);
            assert_eq!(
                bound(&km, mode, keys),
                Some(cmd),
                "{} {mode:?} {keys}",
                preset.id()
            );
        }
    }

    #[test]
    fn binding_conflict_reports_taken_chords() {
        let keys = |s: &str| KeyInput::parse_sequence(s).expect("valid keys");
        let helix = Keymap::helix();
        let msg = helix
            .binding_conflict(Mode::Normal, &keys("space g g"))
            .expect("space g is a leaf");
        assert!(msg.contains("cannot start a longer chord"), "{msg}");
        assert!(msg.contains("open_plugin_buffer:git.status"), "{msg}");
        let msg = helix
            .binding_conflict(Mode::Normal, &keys("space f"))
            .expect("bound");
        assert!(msg.contains("already bound to open_file_picker"), "{msg}");
        let msg = helix
            .binding_conflict(Mode::Normal, &keys("space w"))
            .expect("group");
        assert!(msg.contains("key group (Window)"), "{msg}");
        assert!(helix.binding_conflict(Mode::Normal, &keys("f x")).is_some());
        assert!(
            helix
                .binding_conflict(Mode::Normal, &keys("space j"))
                .is_none()
        );
        assert!(helix.binding_conflict(Mode::Normal, &[]).is_some());
        assert!(
            Keymap::empty()
                .binding_conflict(Mode::Normal, &keys("x"))
                .is_none()
        );
        let doom = Keymap::doom();
        assert!(
            doom.binding_conflict(Mode::Normal, &keys("space ,"))
                .is_some()
        );
        let emacs = Keymap::emacs();
        let msg = emacs
            .binding_conflict(Mode::Insert, &keys("C-x g"))
            .expect("bound");
        assert!(msg.starts_with("C-x g "), "{msg}");
        // Every new chord is now taken, so binding it again would conflict.
        for preset in KeymapPreset::all() {
            let km = Keymap::for_preset(*preset);
            for (modes, chord, _) in studio_bindings(*preset) {
                for mode in modes {
                    assert!(
                        km.binding_conflict(*mode, &keys(chord)).is_some(),
                        "{} {mode:?} {chord}",
                        preset.id()
                    );
                }
            }
        }
    }

    #[test]
    fn bindings_summary_lists_studio_commands_in_every_home() {
        for preset in KeymapPreset::all() {
            let km = Keymap::for_preset(*preset);
            let summary = km.bindings_summary();
            for (cmd, name, _) in STUDIO_COMMANDS {
                let entry = summary
                    .iter()
                    .find(|e| e.command == cmd)
                    .unwrap_or_else(|| panic!("{} lists {name}", preset.id()));
                assert_eq!(entry.description, cmd.description());
                assert!(!entry.group.is_empty());
                assert_eq!(entry.chord, km.format_keys(&entry.keys));
            }
        }
        let emacs = Keymap::emacs().bindings_summary();
        assert!(
            emacs
                .iter()
                .any(|e| e.chord == "C-x M-g" && e.command == CommandId::OpenGitWorkbench),
            "Emacs notation for the Magit dispatch chord"
        );
        let helix = Keymap::helix().bindings_summary();
        let settings = helix
            .iter()
            .find(|e| e.command == CommandId::OpenSettings)
            .expect("settings");
        assert_eq!(settings.chord, "space ,");
        assert_eq!(settings.group, "Space");
    }

    /// The chords of [`CommandId::OpenReviews`] in every home, by mode.
    fn review_bindings(preset: KeymapPreset) -> Vec<(&'static [Mode], &'static str)> {
        match preset {
            KeymapPreset::Helix => vec![(NORMAL_SELECT, "space R")],
            KeymapPreset::Neovim | KeymapPreset::Doom => {
                vec![(&[Mode::Normal], "space R"), (&[Mode::Normal], "space g r")]
            }
            KeymapPreset::Emacs => vec![(EMACS_MODES, "C-x A-r"), (EMACS_MODES, "C-c R")],
            KeymapPreset::VsCode | KeymapPreset::Zed => vec![(EDITING_MODES, "C-S-r")],
        }
    }

    #[test]
    fn open_reviews_is_named_categorized_aliased_and_host_routed() {
        let cmd = CommandId::OpenReviews;
        assert_eq!(cmd.name(), "open_reviews");
        assert_eq!(CommandId::from_name("open_reviews"), Some(cmd.clone()));
        assert_eq!(cmd.category(), "View");
        assert_eq!(cmd.description(), "Open pull / merge requests");
        assert!(cmd.is_host_command());
        assert!(CommandId::all_palette_commands().contains(&cmd));
        assert!(CommandId::all().any(|c| *c == cmd));
        for alias in [
            "pr",
            "mr",
            "prs",
            "mrs",
            "pull_requests",
            "merge_requests",
            "reviews",
        ] {
            assert_eq!(CommandId::from_name(alias), Some(cmd.clone()), "{alias}");
        }
        let mut ws = crate::Workspace::with_text("x");
        assert!(
            matches!(ws.execute_command(cmd.clone()), CommandOutcome::Host(r) if r.command == cmd)
        );
        // Neighbouring aliases keep their meaning.
        assert_eq!(
            CommandId::from_name("git"),
            Some(CommandId::OpenGitWorkbench)
        );
    }

    #[test]
    fn open_reviews_is_bound_without_conflicts_in_every_home() {
        use CommandId as C;
        let keys = |s: &str| KeyInput::parse_sequence(s).expect("valid keys");
        for preset in KeymapPreset::all() {
            // Building a home runs the debug-build conflict check of every
            // new chord (`bind_free_table`).
            let km = Keymap::for_preset(*preset);
            for (modes, chord) in review_bindings(*preset) {
                for mode in modes {
                    let ctx = format!("{} {mode:?} {chord}", preset.id());
                    assert_eq!(bound(&km, *mode, chord), Some(C::OpenReviews), "{ctx}");
                    assert_eq!(
                        fed(&km, *mode, chord),
                        KeymapResult::Matched(C::OpenReviews),
                        "{ctx}"
                    );
                    assert!(km.binding_conflict(*mode, &keys(chord)).is_some(), "{ctx}");
                }
            }
        }
        // The chords around the new ones keep their meaning.
        let git_status = |n: &str| C::OpenPluginBuffer(n.to_owned());
        let kept: [(KeymapPreset, Mode, &str, CommandId); 12] = [
            (
                KeymapPreset::Helix,
                Mode::Normal,
                "space g",
                git_status("git.status"),
            ),
            (
                KeymapPreset::Helix,
                Mode::Normal,
                "space r",
                C::RenameSymbol,
            ),
            (
                KeymapPreset::Helix,
                Mode::Normal,
                "space G",
                C::OpenGitWorkbench,
            ),
            (
                KeymapPreset::Neovim,
                Mode::Normal,
                "space g g",
                git_status("git_status"),
            ),
            (
                KeymapPreset::Neovim,
                Mode::Normal,
                "space g G",
                C::OpenGitWorkbench,
            ),
            (
                KeymapPreset::Neovim,
                Mode::Normal,
                "space r n",
                C::RenameSymbol,
            ),
            (
                KeymapPreset::Doom,
                Mode::Normal,
                "space g g",
                git_status("git_status"),
            ),
            (
                KeymapPreset::Doom,
                Mode::Normal,
                "space g G",
                C::OpenGitWorkbench,
            ),
            (
                KeymapPreset::Emacs,
                Mode::Insert,
                "C-x g",
                git_status("git_status"),
            ),
            (
                KeymapPreset::Emacs,
                Mode::Insert,
                "C-x A-g",
                C::OpenGitWorkbench,
            ),
            (
                KeymapPreset::Emacs,
                Mode::Insert,
                "C-c G",
                C::OpenGitWorkbench,
            ),
            (
                KeymapPreset::Emacs,
                Mode::Insert,
                "C-c g",
                C::OpenVaultGraph,
            ),
        ];
        for (preset, mode, chord, cmd) in kept {
            let km = Keymap::for_preset(preset);
            assert_eq!(
                bound(&km, mode, chord),
                Some(cmd),
                "{} {mode:?} {chord}",
                preset.id()
            );
        }
    }

    #[test]
    fn bindings_summary_lists_open_reviews_in_every_home() {
        for preset in KeymapPreset::all() {
            let km = Keymap::for_preset(*preset);
            let entries: Vec<KeyBindingEntry> = km
                .bindings_summary()
                .into_iter()
                .filter(|e| e.command == CommandId::OpenReviews)
                .collect();
            assert!(!entries.is_empty(), "{} lists open_reviews", preset.id());
            for entry in &entries {
                assert_eq!(entry.description, "Open pull / merge requests");
                assert!(!entry.group.is_empty());
                assert_eq!(entry.chord, km.format_keys(&entry.keys));
            }
        }
        let emacs = Keymap::emacs().bindings_summary();
        for chord in ["C-x M-r", "C-c R"] {
            assert!(
                emacs
                    .iter()
                    .any(|e| e.chord == chord && e.command == CommandId::OpenReviews),
                "Emacs lists {chord}"
            );
        }
        let helix = Keymap::helix();
        assert_eq!(
            helix.binding_for(Mode::Normal, CommandId::OpenReviews),
            Some("space R".to_owned())
        );
        // The two-key leader chord wins over `space g r`.
        let doom = Keymap::doom();
        let space_r = KeyInput::parse_sequence("space R").expect("valid keys");
        assert_eq!(
            doom.binding_for(Mode::Normal, CommandId::OpenReviews),
            Some(doom.format_keys(&space_r))
        );
    }
}
