//! Rust mirrors of the records and enums declared in `plugins/editor.mr` (ABI version 1).
//!
//! Field order matches the Morrow declaration order exactly; [`HostCodec`] relies on it.

use std::collections::BTreeMap;

use morrow::HostValue;
use serde::{Deserialize, Serialize};

use crate::codec::{
    DecodeError, HostCodec, expect_payload, expect_record, expect_variant, field, record, variant,
};

/// Module-qualified Morrow type names as they appear in `HostValue::Record` and
/// `HostValue::Variant`. They depend on the interface being compiled as module `editor`.
pub mod type_names {
    pub const FACE: &str = "editor.Face";
    pub const ACTION: &str = "editor.Action";
    pub const EVENT: &str = "editor.Event";
    pub const SPAN: &str = "editor.Span";
    pub const GEN_LINE: &str = "editor.GenLine";
    pub const NODE_KIND: &str = "editor.NodeKind";
    pub const UI_NODE: &str = "editor.UiNode";
    pub const UI_DOCUMENT: &str = "editor.UiDocument";
    pub const PLUGIN_VIEW: &str = "editor.PluginView";
    pub const STATE_ENVELOPE: &str = "editor.StateEnvelope";
    pub const WORK_REQUEST: &str = "editor.WorkRequest";
    pub const WORK_REPLY: &str = "editor.WorkReply";
    pub const EDITOR_CONFIG: &str = "editor.EditorConfig";
}

/// Implements [`HostCodec`] for a payload-free enum, plus `ALL`, `name`, and `from_name`.
macro_rules! unit_enum {
    ($ty:ident, $type_name:expr, [$($variant:ident),+ $(,)?]) => {
        impl $ty {
            /// Every variant in declaration order.
            pub const ALL: &'static [$ty] = &[$($ty::$variant),+];

            /// The Morrow variant name.
            pub const fn name(self) -> &'static str {
                match self {
                    $($ty::$variant => stringify!($variant),)+
                }
            }

            /// Parse a Morrow variant name.
            pub fn from_name(name: &str) -> Option<Self> {
                match name {
                    $(stringify!($variant) => Some($ty::$variant),)+
                    _ => None,
                }
            }
        }

        impl HostCodec for $ty {
            fn to_host_value(&self) -> HostValue {
                variant($type_name, self.name(), Vec::new())
            }

            fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
                let (name, payload) = expect_variant(value, $type_name)?;
                let parsed = $ty::from_name(name).ok_or_else(|| {
                    DecodeError::new(format!("unknown variant `{}::{name}`", $type_name))
                })?;
                expect_payload($type_name, name, payload, 0)?;
                Ok(parsed)
            }
        }
    };
}

/// Implements [`HostCodec`] for a record whose Rust fields mirror the Morrow fields in order.
macro_rules! record_codec {
    ($ty:ident, $type_name:expr, [$($idx:literal => $field:ident),+ $(,)?]) => {
        impl HostCodec for $ty {
            fn to_host_value(&self) -> HostValue {
                record($type_name, vec![$(self.$field.to_host_value()),+])
            }

            fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
                const NAMES: &[&str] = &[$(stringify!($field)),+];
                let fields = expect_record(value, $type_name, NAMES)?;
                Ok(Self {
                    $($field: field(fields, NAMES, $idx)?,)+
                })
            }
        }
    };
}

/// Semantic text style (`editor.Face`); the host theme maps faces to colors.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
pub enum Face {
    #[default]
    Default,
    Muted,
    Accent,
    Success,
    Warning,
    Error,
    Keyword,
    Heading,
    DiffAdd,
    DiffDel,
    Code,
}

unit_enum!(
    Face,
    type_names::FACE,
    [
        Default, Muted, Accent, Success, Warning, Error, Keyword, Heading, DiffAdd, DiffDel, Code
    ]
);

/// Named plugin command (`editor.Action`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Action {
    pub name: String,
    pub int_arg: i64,
    pub text_arg: String,
}

record_codec!(Action, type_names::ACTION, [0 => name, 1 => int_arg, 2 => text_arg]);

impl Action {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn with_int(mut self, int_arg: i64) -> Self {
        self.int_arg = int_arg;
        self
    }

    #[must_use]
    pub fn with_text(mut self, text_arg: impl Into<String>) -> Self {
        self.text_arg = text_arg.into();
        self
    }

    /// Whether either argument is set (`int_arg != 0` or `text_arg != ""`).
    pub const fn has_args(&self) -> bool {
        self.int_arg != 0 || !self.text_arg.is_empty()
    }

    /// Apply the cursor-target rule from `editor.mr` to a key binding.
    ///
    /// A binding without arguments takes both arguments from the action of the generated
    /// line under the cursor (if any); a binding with arguments is returned unchanged.
    pub fn resolve_key_binding(binding: &Self, line_action: Option<&Self>) -> Self {
        match line_action {
            Some(target) if !binding.has_args() => Self {
                name: binding.name.clone(),
                int_arg: target.int_arg,
                text_arg: target.text_arg.clone(),
            },
            _ => binding.clone(),
        }
    }
}

/// Input to a plugin's `update` export (`editor.Event`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginEvent {
    Action(Action),
    Key(String),
    BufferChanged(i64),
    WorkDone { id: String, payload_json: String },
}

impl HostCodec for PluginEvent {
    fn to_host_value(&self) -> HostValue {
        let ty = type_names::EVENT;
        match self {
            Self::Action(a) => variant(ty, "Action", vec![a.to_host_value()]),
            Self::Key(k) => variant(ty, "Key", vec![k.to_host_value()]),
            Self::BufferChanged(id) => variant(ty, "BufferChanged", vec![id.to_host_value()]),
            Self::WorkDone { id, payload_json } => variant(
                ty,
                "WorkDone",
                vec![id.to_host_value(), payload_json.to_host_value()],
            ),
        }
    }

    fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
        let ty = type_names::EVENT;
        let (name, payload) = expect_variant(value, ty)?;
        let one = |p: &[HostValue]| -> Result<HostValue, DecodeError> {
            Ok(expect_payload(ty, name, p, 1)?[0].clone())
        };
        let decoded = match name {
            "Action" => Self::Action(Action::from_host_value(&one(payload)?)?),
            "Key" => Self::Key(String::from_host_value(&one(payload)?)?),
            "BufferChanged" => Self::BufferChanged(i64::from_host_value(&one(payload)?)?),
            "WorkDone" => {
                let p = expect_payload(ty, name, payload, 2)?;
                Self::WorkDone {
                    id: String::from_host_value(&p[0])?,
                    payload_json: String::from_host_value(&p[1])?,
                }
            }
            other => return Err(DecodeError::new(format!("unknown variant `{ty}::{other}`"))),
        };
        Ok(decoded)
    }
}

/// Styled byte range `[start, end)` over a generated line (`editor.Span`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProtoSpan {
    pub start: usize,
    pub end: usize,
    pub face: Face,
}

record_codec!(ProtoSpan, type_names::SPAN, [0 => start, 1 => end, 2 => face]);

/// One line of a generated read-only buffer (`editor.GenLine`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GenLine {
    pub text: String,
    pub spans: Vec<ProtoSpan>,
    pub depth: usize,
    pub section: String,
    pub action: Option<Action>,
}

record_codec!(
    GenLine,
    type_names::GEN_LINE,
    [0 => text, 1 => spans, 2 => depth, 3 => section, 4 => action]
);

/// Panel node kind (`editor.NodeKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum NodeKind {
    Header,
    Section,
    Row,
    Col,
    Text,
    Metric,
    Button,
    Badge,
    Divider,
}

unit_enum!(
    NodeKind,
    type_names::NODE_KIND,
    [
        Header, Section, Row, Col, Text, Metric, Button, Badge, Divider
    ]
);

/// Flat-arena panel node (`editor.UiNode`); `children` index into [`UiDocument::nodes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiNode {
    pub id: String,
    pub kind: NodeKind,
    pub children: Vec<usize>,
    pub text: String,
    pub detail: String,
    pub face: Face,
    pub active: bool,
    pub action: Option<Action>,
}

record_codec!(
    UiNode,
    type_names::UI_NODE,
    [
        0 => id,
        1 => kind,
        2 => children,
        3 => text,
        4 => detail,
        5 => face,
        6 => active,
        7 => action,
    ]
);

impl UiNode {
    /// A node with Morrow's field defaults.
    pub fn new(id: impl Into<String>, kind: NodeKind) -> Self {
        Self {
            id: id.into(),
            kind,
            children: Vec::new(),
            text: String::new(),
            detail: String::new(),
            face: Face::Default,
            active: false,
            action: None,
        }
    }
}

/// Structured panel: a forest over a flat node arena (`editor.UiDocument`).
/// Call [`UiDocument::validate`] before rendering one received from a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UiDocument {
    pub roots: Vec<usize>,
    pub nodes: Vec<UiNode>,
}

record_codec!(UiDocument, type_names::UI_DOCUMENT, [0 => roots, 1 => nodes]);

/// Everything a plugin's `view` export returns (`editor.PluginView`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PluginView {
    pub title: String,
    pub mode_name: String,
    pub lines: Vec<GenLine>,
    pub panel: UiDocument,
    pub keys: BTreeMap<String, Action>,
}

record_codec!(
    PluginView,
    type_names::PLUGIN_VIEW,
    [0 => title, 1 => mode_name, 2 => lines, 3 => panel, 4 => keys]
);

/// Opaque versioned plugin state (`editor.StateEnvelope`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StateEnvelope {
    pub version: i64,
    pub json: String,
}

record_codec!(StateEnvelope, type_names::STATE_ENVELOPE, [0 => version, 1 => json]);

impl Default for StateEnvelope {
    fn default() -> Self {
        Self {
            version: 1,
            json: "{}".to_owned(),
        }
    }
}

/// Slow work queued through `editor.request_work` (`editor.WorkRequest`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkRequest {
    pub id: String,
    pub kind: String,
    pub payload_json: String,
}

record_codec!(
    WorkRequest,
    type_names::WORK_REQUEST,
    [0 => id, 1 => kind, 2 => payload_json]
);

/// Result of a plugin's `work` export (`editor.WorkReply`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkReply {
    pub id: String,
    pub ok: bool,
    pub payload_json: String,
}

record_codec!(WorkReply, type_names::WORK_REPLY, [0 => id, 1 => ok, 2 => payload_json]);

/// Typed user configuration returned by the pure `config()` export (`editor.EditorConfig`).
/// [`Default`] matches the Morrow field defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorConfig {
    pub theme: String,
    pub font_size: u32,
    pub line_height_pct: u32,
    pub tab_width: u32,
    pub show_line_numbers: bool,
    pub markdown_live_conceal: bool,
    pub keybindings: BTreeMap<String, String>,
    pub plugins: Vec<String>,
}

record_codec!(
    EditorConfig,
    type_names::EDITOR_CONFIG,
    [
        0 => theme,
        1 => font_size,
        2 => line_height_pct,
        3 => tab_width,
        4 => show_line_numbers,
        5 => markdown_live_conceal,
        6 => keybindings,
        7 => plugins,
    ]
);

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            theme: "dark".to_owned(),
            font_size: 14,
            line_height_pct: 140,
            tab_width: 4,
            show_line_numbers: true,
            markdown_live_conceal: true,
            keybindings: BTreeMap::new(),
            plugins: vec![
                "outline".to_owned(),
                "diagnostics".to_owned(),
                "git_status".to_owned(),
            ],
        }
    }
}

// ---------------------------------------------------------------------------------------
// JSON payloads behind `symbols_json`, `diagnostics_json`, `git_status_json`, `git_diff_json`.
// Serialize these with `serde_json` to answer the extern; field names match `editor.mr`.
// ---------------------------------------------------------------------------------------

/// Element of `editor.symbols_json()` (`editor.SymbolInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolInfo {
    pub name: String,
    pub kind: String,
    /// Zero-based line.
    pub line: usize,
    /// Nesting depth, 0 for top level.
    pub depth: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

/// Element of `editor.diagnostics_json()` (`editor.DiagnosticInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticInfo {
    pub path: String,
    /// Zero-based line.
    pub line: usize,
    /// Zero-based column (UTF-8 bytes).
    pub col: usize,
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub source: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitFileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
}

/// Element of `editor.git_status_json()` (`editor.GitStatusEntry`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatusEntry {
    pub path: String,
    pub staged: bool,
    pub unstaged: bool,
    pub status: GitFileStatus,
}

/// Result of `editor.git_diff_json(path)` (`editor.GitDiff`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiff {
    pub path: String,
    pub lines: Vec<String>,
}

/// Serialize a payload for a `*_json` extern answer, such as `&[SymbolInfo]` for
/// `editor.symbols_json` or a [`GitDiff`] for `editor.git_diff_json`.
pub fn json_payload<T: Serialize + ?Sized>(value: &T) -> Result<String, serde_json::Error> {
    serde_json::to_string(value)
}
