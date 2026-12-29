//! Core document model, transactions, selections, undo history, and Helix modal command engine.
//! UI-agnostic and synchronous by design.
//!
//! - [`pos`]: byte-offset newtypes, anchors, selections, and UTF-16 positions.
//! - [`document`]: rope-backed text with encoding-preserving atomic file I/O.
//! - [`transaction`]: change sets, transactions, tree-sitter edits, and undo.
//! - [`workspace`]: buffers, panes, split layout, and the workspace.
//! - [`modal`]: modes, keys, commands, keymap presets (Helix, Neovim, Emacs,
//!   Doom, VS Code, Zed), the key trace, and command execution.
#![forbid(unsafe_code)]

pub mod document;
pub mod modal;
pub mod pos;
pub mod transaction;
pub mod workspace;

pub use document::{
    DiskFingerprint, DiskState, DocumentText, LanguageId, LineEnding, LoadError, SaveError,
    SaveReport, TextEncoding,
};
pub use modal::{
    CONFIG_OWNER, CommandId, CommandOutcome, Displaced, HostRequest, KeyAction, KeyBindingEntry,
    KeyInput, KeyLayer, KeyRun, KeyStep, KeyTrace, KeyTraceEntry, KeyTrie, KeyTrieNode, Keymap,
    KeymapError, KeymapPreset, KeymapResult, LayerKey, LogicalKey, Mode, Reach, RegisterKind,
    bracket_pair_at, matching_bracket, parse_binding,
};
pub use pos::{
    Affinity, Anchor, BufferId, ByteOffset, LineIdx, PaneId, Revision, SelectionRange,
    SelectionSet, Utf16Pos,
};
pub use transaction::{
    ChangeSet, ChangeSetError, Edit, HistoryReplay, Transaction, TransactionError, TreeSitterEdit,
    TreeSitterPoint, UndoHistory,
};
pub use workspace::{
    AppliedTransaction, BufferKind, CommandLineState, Direction, GeneratedBuffer, GeneratedLine,
    ImePreedit, Pane, PanelBuffer, PausedStep, ProjectionKind, PromptKind, Rect, ReloadError,
    SPLIT_RATIO_DEFAULT, SPLIT_RATIO_MAX, SPLIT_RATIO_MIN, SPLIT_RESIZE_STEP, Severity, SplitAxis,
    SplitNode, SplitTree, StatusMessage, StepMark, TextDocument, TextFaceSpan, Workspace,
};
