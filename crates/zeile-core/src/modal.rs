//! Helix-first modal engine: modes, keys, the command registry, the keymap
//! trie, and `Workspace::execute_command`.
//!
//! Every user action is a [`CommandId`]. Keys resolve to commands through a
//! [`Keymap`]; the UI, plugins, and tests can also call
//! [`Workspace::execute_command`] directly. Commands that need the host (file
//! pickers, LSP, plugins) return [`CommandOutcome::Host`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::document::{DiskState, DocumentText, LanguageId, normalize_path};
use crate::pos::{
    Affinity, BufferId, ByteOffset, LineIdx, PaneId, Revision, SelectionRange, SelectionSet,
};
use crate::transaction::{ChangeSet, Edit, Transaction};
use crate::workspace::{
    BufferKind, CommandLineState, Direction, ProjectionKind, PromptKind, Severity, SplitAxis,
    Workspace,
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

    const fn has_modifiers(&self) -> bool {
        self.ctrl || self.alt || self.shift || self.super_key
    }

    /// Parses one key in Helix notation: `a`, `A`, `C-s`, `A-;`, `space`,
    /// `ret`, `esc`, `backspace`, `del`, `tab`, arrows, `home`, `end`,
    /// `pageup`, `pagedown`, `F1`..`F12`. `S-` is shift and `M-` is super.
    pub fn parse(token: &str) -> Result<Self, KeymapError> {
        let err = |msg: &str| KeymapError {
            input: token.to_owned(),
            message: msg.to_owned(),
        };
        let mut rest = token;
        let (mut ctrl, mut alt, mut shift, mut super_key) = (false, false, false, false);
        loop {
            let mut chars = rest.chars();
            match (chars.next(), chars.next()) {
                (Some(m @ ('C' | 'A' | 'S' | 'M')), Some('-')) if rest.len() > 2 => {
                    match m {
                        'C' => ctrl = true,
                        'A' => alt = true,
                        'S' => shift = true,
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
        let mut out = Vec::new();
        for token in input.split_whitespace() {
            match Self::parse(token) {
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

impl fmt::Display for KeyInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ctrl {
            f.write_str("C-")?;
        }
        if self.alt {
            f.write_str("A-")?;
        }
        if self.shift && !matches!(self.key, LogicalKey::Char(_)) {
            f.write_str("S-")?;
        }
        if self.super_key {
            f.write_str("M-")?;
        }
        match self.key {
            LogicalKey::Char(' ') => f.write_str("space"),
            LogicalKey::Char(c) => write!(f, "{c}"),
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
}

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
            Self::PluginKeyAction(s) => format!("plugin_key_action:{s}"),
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
            Self::PluginKeyAction(s) => format!("Plugin action {s}"),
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
            let first = arg.chars().next();
            return match head {
                "find_char" => first.map(|c| Self::FindChar(c, true)),
                "till_char" => first.map(|c| Self::FindChar(c, false)),
                "insert_text" => Some(Self::InsertText(arg.to_owned())),
                "open_plugin_buffer" if !arg.is_empty() => {
                    Some(Self::OpenPluginBuffer(arg.to_owned()))
                }
                "plugin_key_action" if !arg.is_empty() => {
                    Some(Self::PluginKeyAction(arg.to_owned()))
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

    /// Every parameterless command, for the command palette.
    pub fn all() -> impl Iterator<Item = &'static Self> {
        COMMANDS.iter().map(|(_, c, _)| c)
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
                | Self::PluginKeyAction(_)
        )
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

/// Per-mode keymap tries plus the pending-key state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    modes: BTreeMap<Mode, KeyTrieNode>,
    pending: Vec<KeyInput>,
    pending_mode: Mode,
    awaiting_char: Option<bool>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::helix_default()
    }
}

impl Keymap {
    /// A keymap with no bindings.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            modes: BTreeMap::new(),
            pending: Vec::new(),
            pending_mode: Mode::Normal,
            awaiting_char: None,
        }
    }

    /// The default Helix-style bindings.
    #[must_use]
    pub fn helix_default() -> Self {
        use CommandId as C;
        let mut km = Self::empty();
        let k = |s: &str| KeyInput::parse_sequence(s).unwrap_or_default();

        let normal: Vec<(&str, KeyAction)> = vec![
            ("h", KeyAction::Command(C::MoveLeft)),
            ("left", KeyAction::Command(C::MoveLeft)),
            ("l", KeyAction::Command(C::MoveRight)),
            ("right", KeyAction::Command(C::MoveRight)),
            ("j", KeyAction::Command(C::MoveDown)),
            ("down", KeyAction::Command(C::MoveDown)),
            ("k", KeyAction::Command(C::MoveUp)),
            ("up", KeyAction::Command(C::MoveUp)),
            ("w", KeyAction::Command(C::WordForward)),
            ("b", KeyAction::Command(C::WordBackward)),
            ("e", KeyAction::Command(C::WordEnd)),
            ("x", KeyAction::Command(C::ExtendLine)),
            ("%", KeyAction::Command(C::SelectAll)),
            ("v", KeyAction::Command(C::SelectMode)),
            ("i", KeyAction::Command(C::InsertBefore)),
            ("a", KeyAction::Command(C::InsertAfter)),
            ("I", KeyAction::Command(C::InsertLineStart)),
            ("A", KeyAction::Command(C::InsertLineEnd)),
            ("o", KeyAction::Command(C::OpenBelow)),
            ("O", KeyAction::Command(C::OpenAbove)),
            ("d", KeyAction::Command(C::DeleteSelection)),
            ("c", KeyAction::Command(C::ChangeSelection)),
            ("y", KeyAction::Command(C::Yank)),
            ("p", KeyAction::Command(C::PasteAfter)),
            ("P", KeyAction::Command(C::PasteBefore)),
            ("u", KeyAction::Command(C::Undo)),
            ("U", KeyAction::Command(C::Redo)),
            ("C", KeyAction::Command(C::AddCursorBelow)),
            ("A-C", KeyAction::Command(C::AddCursorAbove)),
            (",", KeyAction::Command(C::KeepPrimarySelection)),
            (";", KeyAction::Command(C::CollapseSelection)),
            ("A-;", KeyAction::Command(C::FlipSelection)),
            ("gt", KeyAction::Command(C::Indent)),
            ("lt", KeyAction::Command(C::Unindent)),
            ("f", KeyAction::AwaitChar { inclusive: true }),
            ("t", KeyAction::AwaitChar { inclusive: false }),
            ("/", KeyAction::Command(C::SearchPrompt)),
            ("n", KeyAction::Command(C::SearchNext)),
            ("N", KeyAction::Command(C::SearchPrev)),
            (":", KeyAction::Command(C::CommandMode)),
            ("=", KeyAction::Command(C::FormatBuffer)),
            ("home", KeyAction::Command(C::LineStart)),
            ("end", KeyAction::Command(C::LineEnd)),
            ("pageup", KeyAction::Command(C::PageUp)),
            ("pagedown", KeyAction::Command(C::PageDown)),
            ("C-b", KeyAction::Command(C::PageUp)),
            ("C-f", KeyAction::Command(C::PageDown)),
            ("esc", KeyAction::Command(C::NormalMode)),
            ("g g", KeyAction::Command(C::DocStart)),
            ("g e", KeyAction::Command(C::DocEnd)),
            ("g h", KeyAction::Command(C::LineStart)),
            ("g l", KeyAction::Command(C::LineEnd)),
            ("g s", KeyAction::Command(C::FirstNonBlank)),
            ("g d", KeyAction::Command(C::GotoDefinition)),
            ("m m", KeyAction::Command(C::MatchBracket)),
            ("] d", KeyAction::Command(C::NextDiagnostic)),
            ("[ d", KeyAction::Command(C::PrevDiagnostic)),
            ("space f", KeyAction::Command(C::OpenFilePicker)),
            ("space /", KeyAction::Command(C::OpenGlobalSearch)),
            ("space b", KeyAction::Command(C::OpenBufferPicker)),
            ("space p", KeyAction::Command(C::OpenCommandPalette)),
            ("space m", KeyAction::Command(C::ToggleMarkdownProjection)),
            (
                "space g",
                KeyAction::Command(C::OpenPluginBuffer("git.status".into())),
            ),
            (
                "space o",
                KeyAction::Command(C::OpenPluginBuffer("outline".into())),
            ),
            (
                "space d",
                KeyAction::Command(C::OpenPluginBuffer("diagnostics".into())),
            ),
            ("space k", KeyAction::Command(C::Hover)),
            ("space r", KeyAction::Command(C::RenameSymbol)),
            ("space e", KeyAction::Command(C::ToggleSidebar)),
            (":", KeyAction::Command(C::CommandMode)),
        ];
        let window: Vec<(&str, CommandId)> = vec![
            ("v", C::SplitVertical),
            ("s", C::SplitHorizontal),
            ("h", C::FocusLeft),
            ("j", C::FocusDown),
            ("k", C::FocusUp),
            ("l", C::FocusRight),
            ("q", C::ClosePane),
        ];
        for mode in [Mode::Normal, Mode::Select] {
            for (keys, action) in &normal {
                km.bind_action(mode, &k(keys), action.clone());
            }
            for prefix in ["space w", "C-w"] {
                for (key, cmd) in &window {
                    let mut seq = k(prefix);
                    seq.extend(k(key));
                    km.bind(mode, &seq, cmd.clone());
                }
            }
            km.set_group_label(mode, &k("g"), "Goto");
            km.set_group_label(mode, &k("m"), "Match");
            km.set_group_label(mode, &k("]"), "Next");
            km.set_group_label(mode, &k("["), "Previous");
            km.set_group_label(mode, &k("space"), "Space");
            km.set_group_label(mode, &k("space w"), "Window");
            km.set_group_label(mode, &k("C-w"), "Window");
        }
        km.bind(Mode::Select, &k("v"), C::NormalMode);

        let insert: Vec<(&str, CommandId)> = vec![
            ("esc", C::NormalMode),
            ("ret", C::InsertNewline),
            ("backspace", C::Backspace),
            ("del", C::DeleteForward),
            ("tab", C::InsertText("    ".into())),
            ("left", C::MoveLeft),
            ("right", C::MoveRight),
            ("up", C::MoveUp),
            ("down", C::MoveDown),
            ("home", C::LineStart),
            ("end", C::LineEnd),
            ("C-x", C::TriggerCompletion),
        ];
        for (keys, cmd) in insert {
            km.bind(Mode::Insert, &k(keys), cmd);
        }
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
                    KeyTrie::Leaf(KeyAction::Command(c)) => c.description(),
                    KeyTrie::Leaf(KeyAction::AwaitChar { inclusive: true }) => "Find char".into(),
                    KeyTrie::Leaf(KeyAction::AwaitChar { inclusive: false }) => "Till char".into(),
                    KeyTrie::Node(n) if n.label.is_empty() => "…".into(),
                    KeyTrie::Node(n) => n.label.clone(),
                };
                (k.to_string(), desc)
            })
            .collect()
    }

    /// Applies user overrides from `config.mr`. Keys are `"[mode:]keys"`
    /// (mode is `normal`, `insert`, or `select`; default `normal`), values are
    /// command names (see [`CommandId::from_name`]) or `no_op` to unbind.
    /// Valid entries apply even when others fail; returns the number applied.
    pub fn apply_overrides(
        &mut self,
        overrides: &BTreeMap<String, String>,
    ) -> Result<usize, Vec<KeymapError>> {
        let mut errors = Vec::new();
        let mut applied = 0;
        for (raw_keys, raw_cmd) in overrides {
            let (mode, keys) = match raw_keys.split_once(':') {
                Some(("normal", rest)) => (Mode::Normal, rest),
                Some(("insert", rest)) => (Mode::Insert, rest),
                Some(("select", rest)) => (Mode::Select, rest),
                _ => (Mode::Normal, raw_keys.as_str()),
            };
            let keys = match KeyInput::parse_sequence(keys) {
                Ok(k) => k,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            if raw_cmd.trim() == "no_op" {
                self.unbind(mode, &keys);
                applied += 1;
                continue;
            }
            match CommandId::from_name(raw_cmd) {
                Some(cmd) => {
                    self.bind(mode, &keys, cmd);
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

impl CommandOutcome {
    #[must_use]
    pub const fn is_handled(&self) -> bool {
        matches!(self, Self::Handled | Self::Host(_))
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
    before: bool,
) -> EditPlan {
    if values.is_empty() {
        return None;
    }
    let le = text.line_ending().as_str();
    let joined = values.join(le);
    let ends_with_break = matches!(
        text.char_before(ByteOffset(text.len_bytes())),
        Some('\n' | '\r')
    );
    let mut inserts: Vec<(ByteOffset, String)> = Vec::new();
    for (i, r) in sel.ranges().iter().enumerate() {
        let value = if values.len() == sel.len() {
            values[i].clone()
        } else {
            joined.clone()
        };
        let linewise = value.ends_with('\n') || value.ends_with('\r');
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
        inserts.push((pos, value));
    }
    let changes = ChangeSet::new(
        inserts
            .iter()
            .map(|(p, v)| Edit::insert(*p, v.clone()))
            .collect(),
    )
    .ok()?;
    let ranges: Vec<SelectionRange> = inserts
        .iter()
        .map(|(p, v)| {
            let start = changes.map_offset(*p, Affinity::Before);
            SelectionRange::new(start, ByteOffset(start.0 + v.len()))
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
    pub fn handle_key(&mut self, key: KeyInput) -> CommandOutcome {
        if self.mode == Mode::CommandLine {
            return self.command_line_key(key);
        }
        match self.keymap.feed(self.mode, key) {
            KeymapResult::Matched(cmd) => self.execute_command(cmd),
            KeymapResult::Pending => CommandOutcome::Pending,
            KeymapResult::Cancelled => CommandOutcome::Unhandled,
            KeymapResult::NotFound(k) => {
                if self.mode == Mode::Insert
                    && let Some(c) = k.printable_char()
                {
                    return self.execute_command(CommandId::InsertText(c.to_string()));
                }
                if k.key == LogicalKey::Enter && !k.has_modifiers() {
                    let action = match self.active_buffer() {
                        Some(BufferKind::Generated(g)) => g
                            .action_at(self.active_pane().selections.primary().cursor(g.text()))
                            .map(str::to_owned),
                        _ => None,
                    };
                    if let Some(a) = action {
                        return self.execute_command(CommandId::PluginKeyAction(a));
                    }
                }
                CommandOutcome::Unhandled
            }
        }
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
        let outcome = self.dispatch(cmd);
        self.finish_command();
        outcome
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
            "e" | "o" | "open" | "edit" if !arg.is_empty() => match self.open_file(arg) {
                Ok(_) => CommandOutcome::Handled,
                Err(e) => self.fail(e.to_string()),
            },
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
        let mut used_col = None;
        pane.selections.transform(|r| {
            let cur = r.cursor(text);
            let line = text.byte_to_line(cur).0;
            let col = preferred.unwrap_or_else(|| grapheme_col(text, cur));
            used_col = Some(col);
            let target = if down {
                (line + lines).min(last)
            } else {
                line.saturating_sub(lines)
            };
            let pos = pos_at_col(text, LineIdx(target), col);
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
        let pane_id = self.active_pane;
        let Some(pane) = self.panes.get(&pane_id) else {
            return CommandOutcome::Unhandled;
        };
        let buffer_id = pane.buffer_id;
        let before = pane.selections.clone();
        let indent = self.indent_unit.clone();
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
            self.yank_register = values;
        }
        n
    }

    fn undo_redo(&mut self, redo: bool) -> CommandOutcome {
        let pane_id = self.active_pane;
        let buffer_id = self.active_buffer_id();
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
                Mode::Normal
            }
            _ => Mode::Normal,
        };
        self.command_line = Some(CommandLineState {
            kind,
            input: String::new(),
            return_mode,
        });
        self.mode = Mode::CommandLine;
        CommandOutcome::Handled
    }

    fn command_line_key(&mut self, key: KeyInput) -> CommandOutcome {
        let Some(state) = self.command_line.as_mut() else {
            self.mode = Mode::Normal;
            return CommandOutcome::Unhandled;
        };
        match key.key {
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
                    PromptKind::Command => self.execute_command_line(&input),
                    PromptKind::Search => {
                        if !input.is_empty() {
                            self.last_search = Some(input);
                        }
                        self.execute_command(CommandId::SearchNext)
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
        }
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
                    report.path.display(),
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
        let target = normalize_path(Path::new(path));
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
                    report.path.display(),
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
        if failures.is_empty() {
            self.set_status(Severity::Info, format!("written {} buffers", ids.len()));
            CommandOutcome::Handled
        } else {
            self.fail(failures.join("; "))
        }
    }

    fn reload_active(&mut self) -> CommandOutcome {
        let pane_id = self.active_pane;
        let buffer_id = self.active_buffer_id();
        let sel = self.active_pane().selections.clone();
        let Some(BufferKind::Text(doc)) = self.buffers.get_mut(&buffer_id) else {
            return self.fail("buffer is read-only");
        };
        match doc.reload_from_disk(&sel) {
            Ok(applied) => {
                if let Some(p) = self.panes.get_mut(&pane_id) {
                    p.selections = applied.selection;
                }
                self.map_other_panes(
                    buffer_id,
                    Some(pane_id),
                    std::slice::from_ref(&applied.changes),
                );
                CommandOutcome::Handled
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
        self.host(CommandId::Quit)
    }

    fn close_pane(&mut self) -> CommandOutcome {
        match self.layout.close_pane(self.active_pane) {
            Some(focus) => {
                self.panes.remove(&self.active_pane);
                self.active_pane = focus;
                CommandOutcome::Handled
            }
            None => self.fail("cannot close the last window"),
        }
    }

    fn split(&mut self, axis: SplitAxis) -> CommandOutcome {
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

    fn toggle_markdown(&mut self) -> CommandOutcome {
        let is_markdown = self
            .active_document()
            .is_some_and(|d| d.language() == LanguageId::Markdown);
        if !is_markdown {
            return self.fail("rich Markdown needs a Markdown buffer");
        }
        let pane = self.active_pane_mut();
        pane.projection = match pane.projection {
            ProjectionKind::MarkdownRich => ProjectionKind::RawSource,
            _ => ProjectionKind::MarkdownRich,
        };
        CommandOutcome::Handled
    }

    /// Keeps Normal/Select ranges at least one grapheme wide and in bounds,
    /// and scrolls the primary cursor into view.
    fn finish_command(&mut self) {
        let mode = self.mode;
        let vp = self.viewport_lines.max(1);
        let Some(pane) = self.panes.get_mut(&self.active_pane) else {
            return;
        };
        let Some(text) = self.buffers.get(&pane.buffer_id).and_then(BufferKind::text) else {
            return;
        };
        let len = text.len_bytes();
        pane.selections.clamp(len);
        if matches!(mode, Mode::Normal | Mode::Select) && len > 0 {
            pane.selections.transform(|r| {
                if r.is_empty() {
                    let p = clamp_cursor(text, r.head);
                    SelectionRange::new(p, text.next_grapheme(p))
                } else {
                    r
                }
            });
        }
        let line = text.byte_to_line(pane.selections.primary().cursor(text)).0;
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
            C::CollapseSelection => self.reselect(|t, s, mode| {
                let mut s = s.clone();
                s.transform(|r| {
                    let c = r.cursor(t);
                    if mode == Mode::Insert {
                        SelectionRange::point(r.head)
                    } else {
                        SelectionRange::new(c, t.next_grapheme(c))
                    }
                });
                Some(s)
            }),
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
            C::PasteAfter | C::PasteBefore => {
                if self.yank_register.is_empty() {
                    return self.fail("nothing to paste");
                }
                let values = self.yank_register.clone();
                let before = cmd == C::PasteBefore;
                self.edit(|t, s, _| paste_plan(t, s, &values, before))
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
                self.mode = Mode::Normal;
                CommandOutcome::Handled
            }
            C::SelectMode => {
                self.mode = if self.mode == Mode::Select {
                    Mode::Normal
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
            C::ToggleMarkdownProjection => self.toggle_markdown(),
            host @ (C::OpenFilePicker
            | C::OpenGlobalSearch
            | C::OpenCommandPalette
            | C::OpenBufferPicker
            | C::OpenPluginBuffer(_)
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
            | C::PluginKeyAction(_)) => self.host(host),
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
}
