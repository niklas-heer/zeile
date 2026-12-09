//! Core document model, transactions, selections, undo history, and Helix modal command engine.
//! UI-agnostic and synchronous by design.
//!
//! - [`pos`]: byte-offset newtypes, anchors, selections, and UTF-16 positions.
//! - [`document`]: rope-backed text with encoding-preserving atomic file I/O.
//! - [`transaction`]: change sets, transactions, tree-sitter edits, and undo.
//! - [`workspace`]: buffers, panes, split layout, and the workspace.
//! - [`modal`]: modes, keys, commands, the keymap, and command execution.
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
    CommandId, CommandOutcome, HostRequest, KeyAction, KeyInput, KeyTrie, KeyTrieNode, Keymap,
    KeymapError, KeymapResult, LogicalKey, Mode,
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
    ImePreedit, Pane, PanelBuffer, ProjectionKind, PromptKind, Rect, ReloadError, Severity,
    SplitAxis, SplitNode, SplitTree, StatusMessage, TextDocument, TextFaceSpan, Workspace,
};
