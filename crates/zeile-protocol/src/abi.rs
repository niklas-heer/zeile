//! Rust mirrors of the records and enums declared in `plugins/editor.mr` (ABI version 1).
//!
//! Field order matches the Morrow declaration order exactly; [`HostCodec`] relies on it.

use std::collections::BTreeMap;

use morrow::HostValue;
use serde::{Deserialize, Serialize};

use crate::overrides::Advice;
use crate::style::StyleSheet;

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
    pub const GRAPH_NODE: &str = "editor.GraphNode";
    pub const GRAPH_EDGE: &str = "editor.GraphEdge";
    pub const UI_DOCUMENT: &str = "editor.UiDocument";
    pub const PLUGIN_VIEW: &str = "editor.PluginView";
    pub const STATE_ENVELOPE: &str = "editor.StateEnvelope";
    pub const WORK_REQUEST: &str = "editor.WorkRequest";
    pub const WORK_REPLY: &str = "editor.WorkReply";
    pub const EDITOR_CONFIG: &str = "editor.EditorConfig";
    pub const THEME_DEF: &str = "editor.ThemeDef";
    pub const BAR_POSITION: &str = "editor.BarPosition";
    pub const SIDEBAR_SIDE: &str = "editor.SidebarSide";
    pub const EDITOR_LAYOUT: &str = "editor.EditorLayout";
    pub const STYLE_RULE: &str = "editor.StyleRule";
    pub const STYLE_SHEET: &str = "editor.StyleSheet";
    pub const POPUP_DATA: &str = "editor.PopupData";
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
        record_codec!($ty, $type_name, [$($idx => $field),+], not in Morrow: []);
    };
    // Fields a Morrow source can neither set nor see.
    ($ty:ident, $type_name:expr, [$($idx:literal => $field:ident),+ $(,)?], not in Morrow: [$($own:ident),*]) => {
        impl HostCodec for $ty {
            fn to_host_value(&self) -> HostValue {
                record($type_name, vec![$(self.$field.to_host_value()),+])
            }

            fn from_host_value(value: &HostValue) -> Result<Self, DecodeError> {
                const NAMES: &[&str] = &[$(stringify!($field)),+];
                let fields = expect_record(value, $type_name, NAMES)?;
                Ok(Self {
                    $($field: field(fields, NAMES, $idx)?,)+
                    $($own: Default::default(),)*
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

/// One available display choice for a Morrow tool.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AppearanceChoice {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub active: bool,
    pub light: bool,
    pub custom: bool,
}
record_codec!(AppearanceChoice, "editor.AppearanceChoice", [0 => id, 1 => label, 2 => detail, 3 => active, 4 => light, 5 => custom]);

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
    /// Compact pill: `text` (and `detail`), tinted by `face`.
    Badge,
    /// Subtle horizontal rule.
    Divider,
    /// Labeled progress bar: `text` label, `value` of `max`, `detail` on the right,
    /// tinted by `face`. Use [`UiNode::meter_fraction`] to render it.
    Meter,
    /// Compact bar chart of [`UiNode::values`] (oldest first, at most
    /// [`crate::MAX_SPARKLINE_VALUES`]) with a `text` label and a `detail` summary, tinted
    /// by `face`. Use [`UiNode::sparkline_fractions`] to render it.
    Sparkline,
    /// Prominent summary card: `text` headline, `detail` subtitle, tinted by `face`, drawn
    /// with subtle depth; pressable when `action` is set.
    HeroCard,
    /// Row of a list or tree: `text` label, muted `detail` on the right, a leading
    /// [`UiNode::icon`], nesting from [`UiNode::indent_level`], highlighted when `active`,
    /// pressable when `action` is set.
    ListItem,
    /// Quiet one-line summary in `text` (`"9 notes · 21 links · 2 broken"`).
    StatLine,
    /// Calm empty-state placeholder: optional [`UiNode::icon`], `text` headline, optional
    /// `detail` hint; pressable when `action` is set.
    Empty,
    /// Interactive boolean switch: `text` label, optional `detail` hint, optional
    /// [`UiNode::icon`], `active` checked state, tinted by `face`, dispatches `action`.
    Toggle,
    /// Single-line native text field: `text` initial/controlled value, `detail` placeholder,
    /// optional [`UiNode::icon`], optional length cap via `max > 0`, submits `action` with
    /// `text_arg` set to the field's current text.
    TextInput,
    /// Horizontal tab container whose `children` are [`NodeKind::Tab`] nodes.
    Tabs,
    /// One tab inside [`NodeKind::Tabs`]: `text` label, optional `detail` badge, optional
    /// [`UiNode::icon`], `active` selected state, optional `action`, and optional `children`
    /// rendered as the tab panel while `active`.
    Tab,
    /// Column-aligned table whose `children` are [`NodeKind::TableRow`] nodes; optional
    /// `text` caption, `detail` summary, and `values` column weights.
    Table,
    /// One row of a [`NodeKind::Table`]: `children` are cells (or fallback two-column `text`
    /// and `detail` when empty). `face == Face::Heading` marks a header row; `active` marks
    /// the selected row; `action` makes the row pressable.
    TableRow,
    /// Responsive grid container: `value > 0` fixes equal columns (clamped via
    /// [`UiNode::grid_columns`]); `value <= 0` auto-fits columns using
    /// [`UiNode::grid_min_width`] from `max`.
    Grid,
    /// Progress indicator: determinate bar when `max > 0` (use [`UiNode::progress_fraction`]),
    /// indeterminate when `max <= 0` (`active` marks ongoing busy state).
    Progress,
    /// Interactive range slider: `text` label, `detail` readout, `value` in `min..=max`
    /// (optional `values` `[min, step]`, see [`UiNode::slider_bounds`]), dispatches `action`
    /// with `int_arg` set to the new value.
    Slider,
    /// Bounded declarative vector graphics container whose `children` are drawing primitives
    /// ([`NodeKind::is_drawing_primitive`]) painted in child order inside a `value × max`
    /// viewBox (see [`UiNode::drawing_view_box`] and [`UiNode::drawing_height`]).
    Drawing,
    /// Rectangle or rounded rectangle primitive inside [`NodeKind::Drawing`]:
    /// `values = [x, y, w, h]` or `[x, y, w, h, radius]`.
    DrawRect,
    /// Circle or ellipse primitive inside [`NodeKind::Drawing`]:
    /// `values = [cx, cy, r]` or `[cx, cy, rx, ry]`.
    DrawCircle,
    /// Line, open polyline, or closed polygon primitive inside [`NodeKind::Drawing`]:
    /// `values = [x1, y1, x2, y2, ...]`.
    DrawLine,
    /// Declarative SVG 2 path primitive inside [`NodeKind::Drawing`]:
    /// `detail` holds bounded SVG path data (`M/L/H/V/C/S/Q/T/A/Z`), `text` is the label.
    DrawPath,
    /// Positioned text annotation inside [`NodeKind::Drawing`]:
    /// `values = [x, y]` or `[x, y, align]`, `text` is the rendered label.
    DrawText,
    /// User-resizable split layout of 2 to [`UiNode::MAX_SPLIT_PANES`] pane `children`
    /// separated by draggable, keyboard-focusable gutters. `value` is the axis
    /// ([`UiNode::split_axis`]), `values` optional pane weights
    /// ([`UiNode::split_fractions`]), `max` the minimum pane size
    /// ([`UiNode::split_min_pane`]), `indent` an optional fixed height
    /// ([`UiNode::split_height`]), and `action` is dispatched when a resize ends with
    /// `int_arg` = gutter index (`-1` for a reset) and `text_arg` = per-mille weights.
    Split,
}

unit_enum!(
    NodeKind,
    type_names::NODE_KIND,
    [
        Header, Section, Row, Col, Text, Metric, Button, Badge, Divider, Meter, Sparkline,
        HeroCard, ListItem, StatLine, Empty, Toggle, TextInput, Tabs, Tab, Table, TableRow, Grid,
        Progress, Slider, Drawing, DrawRect, DrawCircle, DrawLine, DrawPath, DrawText, Split
    ]
);

/// Layout axis of a [`NodeKind::Split`] (`UiNode::value`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SplitAxis {
    /// Panes side by side, left to right, with vertical gutters (`value == 0`).
    Row,
    /// Panes stacked top to bottom, with horizontal gutters (`value == 1`).
    Column,
}

impl SplitAxis {
    /// The `UiNode::value` that selects this axis.
    pub const fn value(self) -> i64 {
        match self {
            Self::Row => 0,
            Self::Column => 1,
        }
    }
}

/// Deepest nesting a [`NodeKind::ListItem`] is drawn at; see [`UiNode::indent_level`].
pub const MAX_LIST_INDENT: usize = 8;

/// Longest [`UiNode::icon`] name in bytes.
pub const MAX_ICON_BYTES: usize = 48;

impl NodeKind {
    /// Whether nodes of this kind lay out children. Leaf kinds must have none
    /// ([`crate::UiDocumentError::LeafWithChildren`]).
    pub const fn is_container(self) -> bool {
        matches!(
            self,
            Self::Header
                | Self::Section
                | Self::Row
                | Self::Col
                | Self::Tabs
                | Self::Tab
                | Self::Table
                | Self::TableRow
                | Self::Grid
                | Self::Drawing
                | Self::Split
        )
    }

    /// Whether this kind is a declarative vector primitive valid only inside
    /// [`NodeKind::Drawing`].
    pub const fn is_drawing_primitive(self) -> bool {
        matches!(
            self,
            Self::DrawRect | Self::DrawCircle | Self::DrawLine | Self::DrawPath | Self::DrawText
        )
    }
}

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
    /// Current amount of a [`NodeKind::Meter`], [`NodeKind::Progress`], or
    /// [`NodeKind::Slider`], fixed column count of a [`NodeKind::Grid`], viewBox width of a
    /// [`NodeKind::Drawing`], or stroke width / font size of a `Draw*` primitive.
    pub value: i64,
    /// Full-scale amount of a [`NodeKind::Meter`], [`NodeKind::Progress`], or
    /// [`NodeKind::Slider`], fixed scale of a [`NodeKind::Sparkline`], length cap of a
    /// [`NodeKind::TextInput`], minimum column width of an auto-fit [`NodeKind::Grid`],
    /// viewBox height of a [`NodeKind::Drawing`], or fill opacity percent / font weight of a
    /// `Draw*` primitive.
    pub max: i64,
    /// Bars of a [`NodeKind::Sparkline`], column weights of a [`NodeKind::Table`],
    /// `[min, step]` bounds of a [`NodeKind::Slider`], or geometry / style parameters of a
    /// `Draw*` primitive.
    pub values: Vec<i64>,
    /// Lucide-style icon name of a [`NodeKind::ListItem`], [`NodeKind::Empty`],
    /// [`NodeKind::Toggle`], [`NodeKind::TextInput`], [`NodeKind::Tab`], or two-column
    /// [`NodeKind::TableRow`] in lowercase kebab-case, or `""` for none. Validated by
    /// [`UiNode::icon_is_valid`]; draw nothing for a name the host does not know.
    #[serde(default)]
    pub icon: String,
    /// Nesting depth of a [`NodeKind::ListItem`] (render with [`UiNode::indent_level`]),
    /// optional display height of a [`NodeKind::Drawing`], dash length of a vector primitive,
    /// or monospace flag of [`NodeKind::DrawText`].
    #[serde(default)]
    pub indent: i64,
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
        8 => value,
        9 => max,
        10 => values,
        11 => icon,
        12 => indent,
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
            value: 0,
            max: 0,
            values: Vec::new(),
            icon: String::new(),
            indent: 0,
        }
    }

    /// Set the action dispatched when the node is pressed (`Button`, `HeroCard`,
    /// `ListItem`, `Empty`).
    #[must_use]
    pub fn with_action(mut self, action: Action) -> Self {
        self.action = Some(action);
        self
    }

    /// Set the icon name (`ListItem`, `Empty`).
    #[must_use]
    pub fn with_icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = icon.into();
        self
    }

    /// Set the nesting depth of a `ListItem`.
    #[must_use]
    pub const fn with_indent(mut self, indent: i64) -> Self {
        self.indent = indent;
        self
    }

    /// A [`NodeKind::ListItem`]: `label` with muted `detail` on the right. Add an icon,
    /// nesting, and a click target with [`Self::with_icon`], [`Self::with_indent`], and
    /// [`Self::with_action`].
    pub fn list_item(
        id: impl Into<String>,
        label: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            text: label.into(),
            detail: detail.into(),
            ..Self::new(id, NodeKind::ListItem)
        }
    }

    /// A [`NodeKind::StatLine`] showing `text`.
    pub fn stat_line(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            face: Face::Muted,
            ..Self::new(id, NodeKind::StatLine)
        }
    }

    /// A [`NodeKind::Empty`] placeholder: `icon` (or `""`), a `headline`, and a `hint`.
    pub fn empty_state(
        id: impl Into<String>,
        icon: impl Into<String>,
        headline: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            text: headline.into(),
            detail: hint.into(),
            icon: icon.into(),
            face: Face::Muted,
            ..Self::new(id, NodeKind::Empty)
        }
    }

    /// `indent` clamped into `0..=`[`MAX_LIST_INDENT`]. Safe for any plugin number.
    pub fn indent_level(&self) -> usize {
        usize::try_from(self.indent).map_or(0, |n| n.min(MAX_LIST_INDENT))
    }

    /// Whether `icon` is empty or a lowercase kebab-case name (`[a-z0-9]` words joined by
    /// single `-`) of at most [`MAX_ICON_BYTES`] bytes. Anything else, such as a path, is
    /// rejected by [`UiDocument::validate`], so hosts can look icons up by name safely.
    pub fn icon_is_valid(&self) -> bool {
        let icon = self.icon.as_bytes();
        if icon.is_empty() {
            return true;
        }
        icon.len() <= MAX_ICON_BYTES
            && icon.split(|b| *b == b'-').all(|word| {
                !word.is_empty()
                    && word
                        .iter()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
    }

    /// A [`NodeKind::Sparkline`]: `label` above bars of `values` (oldest first), a
    /// right-aligned `detail`, tinted by `tone`. Bars scale to the largest value.
    pub fn sparkline(
        id: impl Into<String>,
        label: impl Into<String>,
        values: Vec<i64>,
        detail: impl Into<String>,
        tone: Face,
    ) -> Self {
        Self {
            text: label.into(),
            detail: detail.into(),
            face: tone,
            values,
            ..Self::new(id, NodeKind::Sparkline)
        }
    }

    /// A [`NodeKind::HeroCard`]: a `headline` with a `subtitle` below, tinted by `tone`.
    /// Add a click target with [`Self::with_action`].
    pub fn hero_card(
        id: impl Into<String>,
        headline: impl Into<String>,
        subtitle: impl Into<String>,
        tone: Face,
    ) -> Self {
        Self {
            text: headline.into(),
            detail: subtitle.into(),
            face: tone,
            ..Self::new(id, NodeKind::HeroCard)
        }
    }

    /// Bar heights of a sparkline in `0.0..=1.0`, one per value: negative values are `0.0`,
    /// and values scale to `max` when it is positive (clamped at `1.0`), otherwise to the
    /// largest value. All zeros when nothing is positive. Safe for any plugin numbers.
    #[allow(clippy::cast_precision_loss)]
    pub fn sparkline_fractions(&self) -> Vec<f32> {
        let scale = if self.max > 0 {
            self.max
        } else {
            self.values.iter().copied().max().unwrap_or(0)
        };
        self.values
            .iter()
            .map(|&v| {
                if scale <= 0 || v <= 0 {
                    0.0
                } else {
                    (v.min(scale) as f64 / scale as f64) as f32
                }
            })
            .collect()
    }

    /// A [`NodeKind::Divider`].
    pub fn divider(id: impl Into<String>) -> Self {
        Self::new(id, NodeKind::Divider)
    }

    /// A [`NodeKind::Badge`] showing `text`, tinted by `tone`.
    pub fn badge(id: impl Into<String>, text: impl Into<String>, tone: Face) -> Self {
        Self {
            text: text.into(),
            face: tone,
            ..Self::new(id, NodeKind::Badge)
        }
    }

    /// A [`NodeKind::Meter`]: `label`, `value` of `max`, a right-aligned `detail`, tinted
    /// by `tone`. `value` is clamped into `0..=max` (see [`Self::meter_fraction`]).
    pub fn meter(
        id: impl Into<String>,
        label: impl Into<String>,
        value: i64,
        max: i64,
        detail: impl Into<String>,
        tone: Face,
    ) -> Self {
        Self {
            text: label.into(),
            detail: detail.into(),
            face: tone,
            value,
            max,
            ..Self::new(id, NodeKind::Meter)
        }
    }

    /// `value` clamped into `0..=max`; `0` when `max <= 0`.
    pub const fn meter_value(&self) -> i64 {
        if self.max <= 0 || self.value < 0 {
            0
        } else if self.value > self.max {
            self.max
        } else {
            self.value
        }
    }

    /// Fill of a meter in `0.0..=1.0`: `value / max` after clamping, `0.0` when
    /// `max <= 0`. Safe for any plugin-supplied numbers.
    #[allow(clippy::cast_precision_loss)]
    pub fn meter_fraction(&self) -> f32 {
        if self.max <= 0 {
            return 0.0;
        }
        (self.meter_value() as f64 / self.max as f64) as f32
    }

    /// Maximum explicit columns a [`NodeKind::Grid`] is drawn with.
    pub const MAX_GRID_COLUMNS: usize = 12;

    /// Clamped bounds for a [`NodeKind::Grid`]'s auto-fit minimum column width in points.
    pub const MIN_GRID_COL_WIDTH: i64 = 60;
    pub const MAX_GRID_COL_WIDTH: i64 = 480;

    /// Maximum column weight factor a [`NodeKind::Table`] applies to any column.
    pub const MAX_TABLE_COL_WEIGHT: i64 = 100;

    /// A [`NodeKind::Toggle`]: `label` with `active` checked state. Add a click action with
    /// [`Self::with_action`] and an optional icon with [`Self::with_icon`].
    pub fn toggle(id: impl Into<String>, label: impl Into<String>, active: bool) -> Self {
        Self {
            text: label.into(),
            active,
            ..Self::new(id, NodeKind::Toggle)
        }
    }

    /// A [`NodeKind::TextInput`]: initial/controlled `value` with `placeholder`. Attach a
    /// submit action with [`Self::with_action`]; on submit the host sets `action.text_arg`
    /// to the field's current text.
    pub fn text_input(
        id: impl Into<String>,
        value: impl Into<String>,
        placeholder: impl Into<String>,
    ) -> Self {
        Self {
            text: value.into(),
            detail: placeholder.into(),
            ..Self::new(id, NodeKind::TextInput)
        }
    }

    /// A [`NodeKind::Tabs`] container holding [`NodeKind::Tab`] children.
    pub fn tabs(id: impl Into<String>, children: Vec<usize>) -> Self {
        Self {
            children,
            ..Self::new(id, NodeKind::Tabs)
        }
    }

    /// A [`NodeKind::Tab`] inside [`NodeKind::Tabs`]. Optional `children` hold the tab's
    /// panel content, shown when `active` is true.
    pub fn tab(id: impl Into<String>, label: impl Into<String>, active: bool) -> Self {
        Self {
            text: label.into(),
            active,
            ..Self::new(id, NodeKind::Tab)
        }
    }

    /// A [`NodeKind::Table`] container holding [`NodeKind::TableRow`] children.
    pub fn table(id: impl Into<String>, children: Vec<usize>) -> Self {
        Self {
            children,
            ..Self::new(id, NodeKind::Table)
        }
    }

    /// A [`NodeKind::TableRow`] holding cell `children`. Set `face = Face::Heading` for a
    /// header row, `active = true` for a selected row, and [`Self::with_action`] for clicks.
    pub fn table_row(id: impl Into<String>, children: Vec<usize>) -> Self {
        Self {
            children,
            ..Self::new(id, NodeKind::TableRow)
        }
    }

    /// A [`NodeKind::Grid`] container. `columns > 0` fixes equal columns (clamped to
    /// `1..=`[`Self::MAX_GRID_COLUMNS`]); `columns <= 0` uses responsive auto-fit columns.
    pub fn grid(id: impl Into<String>, columns: i64, children: Vec<usize>) -> Self {
        Self {
            value: columns,
            children,
            ..Self::new(id, NodeKind::Grid)
        }
    }

    /// A [`NodeKind::Progress`] bar: determinate when `max > 0`, indeterminate when
    /// `max <= 0`.
    pub fn progress(
        id: impl Into<String>,
        label: impl Into<String>,
        value: i64,
        max: i64,
        tone: Face,
    ) -> Self {
        Self {
            text: label.into(),
            value,
            max,
            face: tone,
            ..Self::new(id, NodeKind::Progress)
        }
    }

    /// A [`NodeKind::Slider`] from `0..=max` (or `[min, step]` in `values`). Attach a change
    /// action with [`Self::with_action`]; interaction dispatches `action` with `int_arg` set
    /// to the new value.
    pub fn slider(
        id: impl Into<String>,
        label: impl Into<String>,
        value: i64,
        max: i64,
        tone: Face,
    ) -> Self {
        Self {
            text: label.into(),
            value,
            max,
            face: tone,
            ..Self::new(id, NodeKind::Slider)
        }
    }

    /// Explicit column count of a [`NodeKind::Grid`] clamped to
    /// `1..=`[`Self::MAX_GRID_COLUMNS`], or `None` when `value <= 0` (auto-fit).
    pub fn grid_columns(&self) -> Option<usize> {
        if self.value <= 0 {
            return None;
        }
        Some(
            usize::try_from(self.value).map_or(Self::MAX_GRID_COLUMNS, |n| {
                n.clamp(1, Self::MAX_GRID_COLUMNS)
            }),
        )
    }

    /// Minimum auto-fit column width in points of a [`NodeKind::Grid`], clamped to
    /// [`Self::MIN_GRID_COL_WIDTH`]..=[`Self::MAX_GRID_COL_WIDTH`], or `default_px` when
    /// `max <= 0`.
    #[allow(clippy::cast_precision_loss)]
    pub fn grid_min_width(&self, default_px: f32) -> f32 {
        if self.max <= 0 {
            return default_px;
        }
        self.max
            .clamp(Self::MIN_GRID_COL_WIDTH, Self::MAX_GRID_COL_WIDTH) as f32
    }

    /// Maximum character budget of a [`NodeKind::TextInput`] when `max > 0`, else `None`.
    pub fn text_input_max_len(&self) -> Option<usize> {
        (self.max > 0)
            .then(|| usize::try_from(self.max).ok())
            .flatten()
    }

    /// Determinate fill of a [`NodeKind::Progress`] in `0.0..=1.0`, or `None` when
    /// indeterminate (`max <= 0`).
    pub fn progress_fraction(&self) -> Option<f32> {
        (self.max > 0).then(|| self.meter_fraction())
    }

    /// `(min, max, step)` bounds of a [`NodeKind::Slider`]: reads optional `[min]` or
    /// `[min, step]` from `values` (defaulting to `min = 0, step = 1`), ensuring `min <= max`
    /// and `step >= 1`. Safe for any plugin-supplied numbers.
    pub fn slider_bounds(&self) -> (i64, i64, i64) {
        let min = self.values.first().copied().unwrap_or(0);
        let max = self.max.max(min);
        let step = self.values.get(1).copied().unwrap_or(1).max(1);
        (min, max, step)
    }

    /// Current value of a [`NodeKind::Slider`] clamped into `min..=max`.
    pub fn slider_value(&self) -> i64 {
        let (min, max, _) = self.slider_bounds();
        self.value.clamp(min, max)
    }

    /// Normalized position of a [`NodeKind::Slider`] in `0.0..=1.0`. Uses `i128` spans so
    /// even `i64::MIN..=i64::MAX` never overflows.
    #[allow(clippy::cast_precision_loss)]
    pub fn slider_fraction(&self) -> f32 {
        let (min, max, _) = self.slider_bounds();
        let span = i128::from(max) - i128::from(min);
        if span <= 0 {
            return 0.0;
        }
        let pos = i128::from(self.slider_value()) - i128::from(min);
        ((pos as f64) / (span as f64)).clamp(0.0, 1.0) as f32
    }

    /// Snap an arbitrary float target (from pointer drag or accessibility `SetValue`) to the
    /// nearest stepped [`NodeKind::Slider`] value in `min..=max`. Non-finite inputs return
    /// [`Self::slider_value`].
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn slider_snap(&self, raw: f64) -> i64 {
        let (min, max, step) = self.slider_bounds();
        if !raw.is_finite() {
            return self.slider_value();
        }
        let min_f = min as f64;
        let max_f = max as f64;
        let clamped = raw.clamp(min_f, max_f);
        let step_f = step as f64;
        let k = ((clamped - min_f) / step_f).round();
        let snapped = (i128::from(min))
            .saturating_add((k as i128).saturating_mul(i128::from(step)))
            .clamp(i128::from(min), i128::from(max));
        snapped as i64
    }

    /// Snap a normalized `fraction` in `0.0..=1.0` to a stepped [`NodeKind::Slider`] value.
    #[allow(clippy::cast_precision_loss)]
    pub fn slider_from_fraction(&self, fraction: f32) -> i64 {
        if !fraction.is_finite() {
            return self.slider_value();
        }
        let (min, max, _) = self.slider_bounds();
        let f = f64::from(fraction.clamp(0.0, 1.0));
        let span = (i128::from(max) - i128::from(min)) as f64;
        self.slider_snap(min as f64 + span * f)
    }

    /// Move a [`NodeKind::Slider`] by `delta_steps` steps, clamped into `min..=max`.
    pub fn slider_step(&self, delta_steps: i32) -> i64 {
        let (min, max, step) = self.slider_bounds();
        let cur = i128::from(self.slider_value());
        let delta = i128::from(delta_steps).saturating_mul(i128::from(step));
        cur.saturating_add(delta)
            .clamp(i128::from(min), i128::from(max)) as i64
    }

    /// Positive relative column weights of a [`NodeKind::Table`] for `col_count` columns,
    /// clamping plugin-supplied weights into `1..=`[`Self::MAX_TABLE_COL_WEIGHT`] and
    /// defaulting missing or non-positive entries to `1.0`.
    #[allow(clippy::cast_precision_loss)]
    pub fn table_column_weights(&self, col_count: usize) -> Vec<f32> {
        let cols = col_count.min(Self::MAX_GRID_COLUMNS);
        (0..cols)
            .map(|i| {
                let w = self.values.get(i).copied().unwrap_or(1);
                if w <= 0 {
                    1.0
                } else {
                    w.min(Self::MAX_TABLE_COL_WEIGHT) as f32
                }
            })
            .collect()
    }

    // --- Split constants & helpers -------------------------------------------------------

    /// Fewest pane children a [`NodeKind::Split`] may hold.
    pub const MIN_SPLIT_PANES: usize = 2;
    /// Most pane children a [`NodeKind::Split`] may hold.
    pub const MAX_SPLIT_PANES: usize = 8;
    /// Largest pane weight a [`NodeKind::Split`] accepts in `values`.
    pub const MAX_SPLIT_WEIGHT: i64 = 10_000;
    /// Bounds and default of a split's minimum pane size in points (`max`).
    pub const MIN_SPLIT_PANE: i64 = 16;
    pub const MAX_SPLIT_PANE: i64 = 480;
    pub const DEFAULT_SPLIT_PANE: f32 = 48.0;
    /// Bounds of a split's explicit height in points (`indent`).
    pub const MIN_SPLIT_HEIGHT: i64 = 80;
    pub const MAX_SPLIT_HEIGHT: i64 = 2000;

    /// A [`NodeKind::Split`] laying `children` out along `axis` with equal weights.
    pub fn split(id: impl Into<String>, axis: SplitAxis, children: Vec<usize>) -> Self {
        Self {
            value: axis.value(),
            children,
            ..Self::new(id, NodeKind::Split)
        }
    }

    /// Axis of a [`NodeKind::Split`]: `value == 1` stacks panes, anything else lays them
    /// side by side. [`UiDocument::validate`] rejects values other than `0` and `1`.
    pub const fn split_axis(&self) -> SplitAxis {
        if self.value == 1 {
            SplitAxis::Column
        } else {
            SplitAxis::Row
        }
    }

    /// Normalized pane fractions (summing to `1.0`) of a [`NodeKind::Split`] with `panes`
    /// children: `values` when it holds one positive weight per pane, equal shares otherwise.
    #[allow(clippy::cast_precision_loss)]
    pub fn split_fractions(&self, panes: usize) -> Vec<f32> {
        if panes == 0 {
            return Vec::new();
        }
        let usable = self.values.len() == panes && self.values.iter().all(|w| *w > 0);
        if !usable {
            return vec![1.0 / panes as f32; panes];
        }
        let clamped: Vec<f32> = self
            .values
            .iter()
            .map(|w| (*w).min(Self::MAX_SPLIT_WEIGHT) as f32)
            .collect();
        let total: f32 = clamped.iter().sum();
        clamped.into_iter().map(|w| w / total).collect()
    }

    /// Smallest pane size in points along a [`NodeKind::Split`]'s axis: `max` clamped to
    /// [`Self::MIN_SPLIT_PANE`]..=[`Self::MAX_SPLIT_PANE`], or
    /// [`Self::DEFAULT_SPLIT_PANE`] when `max <= 0`.
    #[allow(clippy::cast_precision_loss)]
    pub fn split_min_pane(&self) -> f32 {
        if self.max <= 0 {
            Self::DEFAULT_SPLIT_PANE
        } else {
            self.max.clamp(Self::MIN_SPLIT_PANE, Self::MAX_SPLIT_PANE) as f32
        }
    }

    /// Explicit height in points of a [`NodeKind::Split`] (`indent` clamped to
    /// [`Self::MIN_SPLIT_HEIGHT`]..=[`Self::MAX_SPLIT_HEIGHT`]), or `None` when
    /// `indent <= 0` and the host picks the height.
    #[allow(clippy::cast_precision_loss)]
    pub fn split_height(&self) -> Option<f32> {
        (self.indent > 0).then(|| {
            self.indent
                .clamp(Self::MIN_SPLIT_HEIGHT, Self::MAX_SPLIT_HEIGHT) as f32
        })
    }

    /// Encode pane fractions as the per-mille `text_arg` a split resize action carries
    /// (`"300,700"`). Rounding error goes to the last pane so the weights sum to 1000.
    pub fn split_weights_text(fractions: &[f32]) -> String {
        let mut out: Vec<i64> = fractions
            .iter()
            .map(|f| ((f.clamp(0.0, 1.0) * 1000.0).round() as i64).max(1))
            .collect();
        if let Some(last) = out.len().checked_sub(1) {
            let rest: i64 = out[..last].iter().sum();
            out[last] = (1000 - rest).max(1);
        }
        out.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
    }

    // --- Drawing constants & helpers -----------------------------------------------------

    /// Most primitive children a single [`NodeKind::Drawing`] container may hold.
    pub const MAX_DRAWING_PRIMITIVES: usize = 256;
    /// Default viewBox width and height when a [`NodeKind::Drawing`] leaves `value`/`max <= 0`.
    pub const DEFAULT_DRAWING_WIDTH: i64 = 320;
    pub const DEFAULT_DRAWING_HEIGHT: i64 = 180;
    /// Bounds for a [`NodeKind::Drawing`]'s viewBox width and height.
    pub const MIN_DRAWING_VIEWBOX: i64 = 1;
    pub const MAX_DRAWING_VIEWBOX: i64 = 4096;
    /// Bounds for a [`NodeKind::Drawing`]'s explicit display height in logical points.
    pub const MIN_DRAWING_HEIGHT: i64 = 32;
    pub const MAX_DRAWING_HEIGHT: i64 = 1200;
    /// Maximum absolute coordinate magnitude honored on any drawing primitive.
    pub const MAX_DRAW_COORD: i64 = 16_384;
    /// Maximum stroke width in drawing units for any vector primitive.
    pub const MAX_DRAW_STROKE: i64 = 64;
    /// Maximum dash interval in drawing units for any vector primitive.
    pub const MAX_DRAW_DASH: i64 = 32;
    /// Longest SVG 2 path data string (`detail`) accepted on [`NodeKind::DrawPath`].
    pub const MAX_DRAW_PATH_BYTES: usize = 4096;
    /// Most SVG path command letters accepted in one [`NodeKind::DrawPath`].
    pub const MAX_DRAW_PATH_COMMANDS: usize = 256;
    /// Longest label (`text`) accepted on [`NodeKind::DrawText`].
    pub const MAX_DRAW_TEXT_BYTES: usize = 256;

    /// A [`NodeKind::Drawing`] container with viewBox `width × height`, accessible `title`,
    /// and primitive `children`.
    pub fn drawing(
        id: impl Into<String>,
        width: i64,
        height: i64,
        title: impl Into<String>,
        children: Vec<usize>,
    ) -> Self {
        Self {
            children,
            text: title.into(),
            value: width,
            max: height,
            ..Self::new(id, NodeKind::Drawing)
        }
    }

    /// A [`NodeKind::DrawRect`] primitive (`[x, y, w, h]` or `[x, y, w, h, radius]`).
    pub fn draw_rect(
        id: impl Into<String>,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: i64,
        face: Face,
    ) -> Self {
        let values = if radius > 0 {
            vec![x, y, w, h, radius]
        } else {
            vec![x, y, w, h]
        };
        Self {
            face,
            values,
            ..Self::new(id, NodeKind::DrawRect)
        }
    }

    /// A [`NodeKind::DrawCircle`] primitive centered at `(cx, cy)` with radius `r`.
    pub fn draw_circle(id: impl Into<String>, cx: i64, cy: i64, r: i64, face: Face) -> Self {
        Self {
            face,
            values: vec![cx, cy, r],
            ..Self::new(id, NodeKind::DrawCircle)
        }
    }

    /// A [`NodeKind::DrawCircle`] ellipse centered at `(cx, cy)` with radii `(rx, ry)`.
    pub fn draw_ellipse(
        id: impl Into<String>,
        cx: i64,
        cy: i64,
        rx: i64,
        ry: i64,
        face: Face,
    ) -> Self {
        Self {
            face,
            values: vec![cx, cy, rx, ry],
            ..Self::new(id, NodeKind::DrawCircle)
        }
    }

    /// A [`NodeKind::DrawLine`] polyline through `points` (`[x1, y1, x2, y2, ...]`).
    pub fn draw_line(id: impl Into<String>, points: Vec<i64>, face: Face, stroke: i64) -> Self {
        Self {
            face,
            value: stroke,
            values: points,
            ..Self::new(id, NodeKind::DrawLine)
        }
    }

    /// A [`NodeKind::DrawPath`] primitive with SVG 2 path data `d` and accessible `label`.
    pub fn draw_path(
        id: impl Into<String>,
        d: impl Into<String>,
        label: impl Into<String>,
        face: Face,
    ) -> Self {
        Self {
            text: label.into(),
            detail: d.into(),
            face,
            ..Self::new(id, NodeKind::DrawPath)
        }
    }

    /// A [`NodeKind::DrawText`] annotation at `(x, y)` in drawing coordinates.
    pub fn draw_text(
        id: impl Into<String>,
        x: i64,
        y: i64,
        label: impl Into<String>,
        face: Face,
    ) -> Self {
        Self {
            text: label.into(),
            face,
            values: vec![x, y],
            ..Self::new(id, NodeKind::DrawText)
        }
    }

    /// Clamped `(width, height)` viewBox of a [`NodeKind::Drawing`] in drawing units.
    #[allow(clippy::cast_precision_loss)]
    pub fn drawing_view_box(&self) -> (f32, f32) {
        let w = if self.value > 0 {
            self.value
                .clamp(Self::MIN_DRAWING_VIEWBOX, Self::MAX_DRAWING_VIEWBOX)
        } else {
            Self::DEFAULT_DRAWING_WIDTH
        };
        let h = if self.max > 0 {
            self.max
                .clamp(Self::MIN_DRAWING_VIEWBOX, Self::MAX_DRAWING_VIEWBOX)
        } else {
            Self::DEFAULT_DRAWING_HEIGHT
        };
        (w as f32, h as f32)
    }

    /// Rendered canvas height in logical points for a [`NodeKind::Drawing`]. Uses `indent`
    /// when positive (clamped to `32..=1200`), else the viewBox height clamped to `64..=480`.
    #[allow(clippy::cast_precision_loss)]
    pub fn drawing_height(&self) -> f32 {
        if self.indent > 0 {
            self.indent
                .clamp(Self::MIN_DRAWING_HEIGHT, Self::MAX_DRAWING_HEIGHT) as f32
        } else {
            self.drawing_view_box().1.clamp(64.0, 480.0)
        }
    }

    /// Clamp a plugin-supplied drawing coordinate into `[-MAX_DRAW_COORD, MAX_DRAW_COORD]`.
    #[allow(clippy::cast_precision_loss)]
    pub fn clamp_draw_coord(coord: i64) -> f32 {
        coord.clamp(-Self::MAX_DRAW_COORD, Self::MAX_DRAW_COORD) as f32
    }

    /// Effective stroke width of a drawing primitive in viewBox units (`0.0` for no stroke).
    /// An unfilled [`NodeKind::DrawLine`] with `value <= 0` defaults to `2.0`.
    #[allow(clippy::cast_precision_loss)]
    pub fn drawing_stroke_width(&self) -> f32 {
        if self.kind == NodeKind::DrawLine && self.value <= 0 && self.max <= 0 {
            return 2.0;
        }
        self.value.clamp(0, Self::MAX_DRAW_STROKE) as f32
    }

    /// Effective fill opacity in `0.01..=1.0`, or `None` when the primitive is not filled.
    ///
    /// For [`NodeKind::DrawLine`], only `max > 0` fills (closing the polygon). For
    /// [`NodeKind::DrawRect`], [`NodeKind::DrawCircle`], and [`NodeKind::DrawPath`]:
    /// `max > 0` fills at `max%`, `max < 0` disables fill, and `max == 0` fills at 100%
    /// when `value <= 0` (no stroke) or leaves outline-only when `value > 0`.
    pub fn drawing_fill_alpha(&self) -> Option<f32> {
        if self.kind == NodeKind::DrawLine {
            return (self.max > 0).then(|| self.max.clamp(1, 100) as f32 / 100.0);
        }
        if self.max < 0 {
            None
        } else if self.max > 0 {
            Some(self.max.clamp(1, 100) as f32 / 100.0)
        } else if self.value <= 0 {
            Some(1.0)
        } else {
            None
        }
    }

    /// Optional dash length in viewBox units when `indent > 0`, clamped to `1..=32`.
    #[allow(clippy::cast_precision_loss)]
    pub fn drawing_dash(&self) -> Option<f32> {
        (self.indent > 0).then(|| self.indent.clamp(1, Self::MAX_DRAW_DASH) as f32)
    }

    /// Font size in logical points for [`NodeKind::DrawText`] (`8..=48`, default `11.0`).
    #[allow(clippy::cast_precision_loss)]
    pub fn drawing_font_size(&self) -> f32 {
        if self.value <= 0 {
            11.0
        } else {
            self.value.clamp(8, 48) as f32
        }
    }

    /// Font weight for [`NodeKind::DrawText`] (`100..=900`, defaulting to `700` when `active`
    /// else `550`).
    #[allow(clippy::cast_precision_loss)]
    pub fn drawing_font_weight(&self) -> f32 {
        if self.max <= 0 {
            if self.active { 700.0 } else { 550.0 }
        } else {
            self.max.clamp(100, 900) as f32
        }
    }

    /// Check that an SVG 2 path string is bounded and contains only valid SVG path tokens.
    pub fn validate_draw_path(d: &str) -> Result<(), &'static str> {
        let trimmed = d.trim();
        if trimmed.is_empty() {
            return Err("DrawPath requires non-empty SVG path data in `detail`");
        }
        if d.len() > Self::MAX_DRAW_PATH_BYTES {
            return Err("DrawPath `detail` exceeds 4096 bytes");
        }
        let mut first_cmd = None;
        let mut commands = 0_usize;
        for b in trimmed.bytes() {
            match b {
                b'0'..=b'9' | b'.' | b'+' | b'-' | b',' | b' ' | b'\t' | b'\n' | b'\r' => {}
                b'e' | b'E' => {}
                b'M' | b'm' | b'L' | b'l' | b'H' | b'h' | b'V' | b'v' | b'C' | b'c' | b'S'
                | b's' | b'Q' | b'q' | b'T' | b't' | b'A' | b'a' | b'Z' | b'z' => {
                    if first_cmd.is_none() {
                        first_cmd = Some(b);
                    }
                    commands += 1;
                    if commands > Self::MAX_DRAW_PATH_COMMANDS {
                        return Err("DrawPath exceeds 256 SVG path commands");
                    }
                }
                _ => return Err("DrawPath `detail` contains an unsupported character"),
            }
        }
        if !matches!(first_cmd, Some(b'M' | b'm')) {
            return Err("DrawPath `detail` must begin with an `M` or `m` move command");
        }
        Ok(())
    }
}

/// Knowledge-graph node a panel asks the host to draw (`editor.GraphNode`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct GraphNode {
    /// Unique, non-empty id; [`GraphEdge`] endpoints refer to it.
    pub id: String,
    pub label: String,
    /// Color family, such as a primary tag, `"org"`, `"markdown"`, or `"broken"`.
    pub group: String,
    /// Link count used to size the node. Plugin-supplied: clamp before use.
    pub degree: i64,
    /// The note open in the editor.
    pub active: bool,
    /// Target of a link that resolves to no note.
    pub broken: bool,
    /// Open tasks in the note. Plugin-supplied: clamp before use.
    pub todo_open: i64,
}

record_codec!(
    GraphNode,
    type_names::GRAPH_NODE,
    [
        0 => id,
        1 => label,
        2 => group,
        3 => degree,
        4 => active,
        5 => broken,
        6 => todo_open,
    ]
);

impl GraphNode {
    /// A node with Morrow's field defaults.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            ..Self::default()
        }
    }
}

/// Directed link between two [`GraphNode`] ids (`editor.GraphEdge`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    /// The link target does not exist.
    pub broken: bool,
}

record_codec!(GraphEdge, type_names::GRAPH_EDGE, [0 => from, 1 => to, 2 => broken]);

impl GraphEdge {
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            broken: false,
        }
    }
}

/// Structured panel: a forest over a flat node arena, plus an optional knowledge graph
/// (`editor.UiDocument`). Call [`UiDocument::validate`] before rendering one received
/// from a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiDocument {
    pub roots: Vec<usize>,
    pub nodes: Vec<UiNode>,
    /// Knowledge-graph nodes to draw natively; empty for panels without a graph.
    pub graph_nodes: Vec<GraphNode>,
    /// Links between [`Self::graph_nodes`] ids.
    pub graph_edges: Vec<GraphEdge>,
    /// Where the plugin asks to be presented: [`LAYOUT_SIDEBAR`] (the default) or
    /// [`LAYOUT_CANVAS`]. Plugin-supplied: read it through [`Self::panel_layout`].
    #[serde(default = "default_layout")]
    pub layout: String,
}

record_codec!(
    UiDocument,
    type_names::UI_DOCUMENT,
    [0 => roots, 1 => nodes, 2 => graph_nodes, 3 => graph_edges, 4 => layout]
);

/// `UiDocument.layout` of a side panel (the default).
pub const LAYOUT_SIDEBAR: &str = "sidebar";

/// `UiDocument.layout` of a full-canvas showcase view.
pub const LAYOUT_CANVAS: &str = "canvas";

fn default_layout() -> String {
    LAYOUT_SIDEBAR.to_owned()
}

/// Where a panel is presented; see [`UiDocument::panel_layout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PanelLayout {
    /// A side panel next to the editor.
    #[default]
    Sidebar,
    /// The whole editor canvas.
    Canvas,
}

impl Default for UiDocument {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            nodes: Vec::new(),
            graph_nodes: Vec::new(),
            graph_edges: Vec::new(),
            layout: default_layout(),
        }
    }
}

impl UiDocument {
    /// Whether the document carries a knowledge graph to draw.
    pub fn has_graph(&self) -> bool {
        !self.graph_nodes.is_empty()
    }

    /// The requested presentation. Any `layout` other than [`LAYOUT_CANVAS`] is a
    /// sidebar, so a panel written for a newer host still renders.
    pub fn panel_layout(&self) -> PanelLayout {
        if self.layout == LAYOUT_CANVAS {
            PanelLayout::Canvas
        } else {
            PanelLayout::Sidebar
        }
    }
}

/// A one-line input requested by a plugin action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextPrompt {
    pub title: String,
    pub label: String,
    pub submit: String,
}
record_codec!(TextPrompt, "editor.TextPrompt", [0 => title, 1 => label, 2 => submit]);

impl TextPrompt {
    pub fn submission(&self, mut action: Action) -> Action {
        if !self.submit.is_empty() {
            action.name.clone_from(&self.submit);
        }
        action
    }
}

/// A Morrow language provider. The editor owns the Format gesture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Language {
    pub name: String,
    pub extensions: Vec<String>,
    pub formatter: String,
}
record_codec!(Language, "editor.Language", [0 => name, 1 => extensions, 2 => formatter]);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Highlight {
    pub line: usize,
    pub spans: Vec<ProtoSpan>,
}
record_codec!(Highlight, "editor.Highlight", [0 => line, 1 => spans]);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBlock {
    pub id: String,
    pub first: usize,
    pub last: usize,
    pub panel: UiDocument,
}
record_codec!(SourceBlock, "editor.SourceBlock", [0 => id, 1 => first, 2 => last, 3 => panel]);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceView {
    pub buffer_id: i64,
    pub revision: i64,
    pub highlights: Vec<Highlight>,
    pub blocks: Vec<SourceBlock>,
}
record_codec!(SourceView, "editor.SourceView", [0 => buffer_id, 1 => revision, 2 => highlights, 3 => blocks]);

/// A completion candidate from a language plugin (`editor.CompletionItem`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CompletionItem {
    pub label: String,
    /// Replacement text; empty means `label`.
    pub insert: String,
    pub detail: String,
    pub kind: String,
}
record_codec!(CompletionItem, "editor.CompletionItem", [0 => label, 1 => insert, 2 => detail, 3 => kind]);

impl CompletionItem {
    /// The text that replaces the identifier before the caret.
    pub fn insert_text(&self) -> &str {
        if self.insert.is_empty() {
            &self.label
        } else {
            &self.insert
        }
    }
}

/// A plugin diagnostic over one source line (`editor.SourceDiagnostic`). `start` and `end`
/// are line-local UTF-8 bytes; `end == -1` runs to the end of the line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDiagnostic {
    pub line: usize,
    pub message: String,
    pub severity: String,
    pub start: usize,
    pub end: i64,
}
record_codec!(SourceDiagnostic, "editor.SourceDiagnostic", [0 => line, 1 => message, 2 => severity, 3 => start, 4 => end]);

/// Revision-tagged language intelligence from a plugin's `view` (`editor.LanguageTools`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LanguageTools {
    pub buffer_id: i64,
    pub revision: i64,
    pub completions: Vec<CompletionItem>,
    pub diagnostics: Vec<SourceDiagnostic>,
    pub symbols: Vec<SymbolInfo>,
}
record_codec!(LanguageTools, "editor.LanguageTools", [0 => buffer_id, 1 => revision, 2 => completions, 3 => diagnostics, 4 => symbols]);

/// At most this many completion items per view.
pub const MAX_COMPLETIONS: usize = 512;
/// At most this many diagnostics per view.
pub const MAX_SOURCE_DIAGNOSTICS: usize = 1024;
/// At most this many symbols per view.
pub const MAX_SOURCE_SYMBOLS: usize = 4096;

/// Static registrations from the optional, pure `extensions()` export.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Extensions {
    pub commands: BTreeMap<String, String>,
    pub hooks: BTreeMap<String, String>,
    pub mode: String,
    pub mode_keys: BTreeMap<String, String>,
    pub live: bool,
    #[serde(default)]
    pub prompts: BTreeMap<String, TextPrompt>,
    #[serde(default)]
    pub language: Option<Language>,
    /// Signal topics this plugin agrees to receive, mapped to its own actions
    /// (`editor.emit_signal` on the sending side).
    #[serde(default)]
    pub signals: BTreeMap<String, String>,
    /// Action that receives every key the mode layer does not bind (exclusive typing
    /// capture). Empty lets unbound keys through.
    #[serde(default)]
    pub mode_typing: String,
    /// Action dispatched when the user leaves the mode (Escape or toggle).
    #[serde(default)]
    pub mode_exit: String,
    /// Keys that work everywhere, as `"[mode:]keys"`. A value is one of `commands` or a
    /// built-in command.
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
    /// Actions to run before, after or instead of built-in commands.
    #[serde(default)]
    pub advice: Vec<Advice>,
    /// How this plugin restyles the editor while it runs.
    #[serde(default)]
    pub style: StyleSheet,
}
record_codec!(Extensions, "editor.Extensions", [0 => commands, 1 => hooks, 2 => mode, 3 => mode_keys, 4 => live, 5 => prompts, 6 => language, 7 => signals, 8 => mode_typing, 9 => mode_exit, 10 => keys, 11 => advice, 12 => style]);

/// Longest `editor.emit_signal` topic in bytes.
pub const MAX_SIGNAL_TOPIC_BYTES: usize = 64;

/// Most signal topics one plugin may subscribe to through `Extensions.signals`.
pub const MAX_SIGNAL_SUBSCRIPTIONS: usize = 16;

/// Whether `topic` may name a plugin signal: 1 to [`MAX_SIGNAL_TOPIC_BYTES`] bytes of
/// ASCII letters, digits, `.`, `_`, and `-`. The same rule gates emitting
/// (`editor.emit_signal`) and subscribing (`Extensions.signals`).
pub fn is_valid_signal_topic(topic: &str) -> bool {
    !topic.is_empty()
        && topic.len() <= MAX_SIGNAL_TOPIC_BYTES
        && topic
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// One leaf shown on a native editor surface, scoped by the host to its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Surface {
    pub slot: String,
    pub node: UiNode,
    pub line: i64,
}
record_codec!(Surface, "editor.Surface", [0 => slot, 1 => node, 2 => line]);

/// Everything a plugin's `view` export returns (`editor.PluginView`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PluginView {
    pub title: String,
    pub mode_name: String,
    pub lines: Vec<GenLine>,
    pub panel: UiDocument,
    pub keys: BTreeMap<String, Action>,
    #[serde(default)]
    pub surfaces: Vec<Surface>,
    #[serde(default)]
    pub source: Option<SourceView>,
    #[serde(default)]
    pub language_tools: Option<LanguageTools>,
}

record_codec!(
    PluginView,
    type_names::PLUGIN_VIEW,
    [0 => title, 1 => mode_name, 2 => lines, 3 => panel, 4 => keys, 5 => surfaces, 6 => source, 7 => language_tools]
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
    /// Base key bindings: one of [`KEYMAP_PRESETS`] (`"helix"` by default).
    pub keymap: String,
    /// Themes defined inline in `config.mr`; select one by `name` with `theme`.
    pub custom_themes: Vec<ThemeDef>,
    /// Hide tab bars and status chrome.
    pub minimal_chrome: bool,
    /// Centered text column width in logical pixels for zen layouts.
    pub zen_width: u32,
    /// Coding agent program and leading arguments (`["claude", "-p"]`). The host appends
    /// the prompt as one final argument and spawns the program directly, never via a
    /// shell. Empty disables running agents.
    #[serde(default)]
    pub agent_command: Vec<String>,
    /// Show line numbers relative to the cursor line.
    #[serde(default)]
    pub relative_numbers: bool,
    /// Draw a faint vertical guide per indentation level.
    #[serde(default = "default_true")]
    pub indent_guides: bool,
    /// Animate the caret between positions instead of jumping.
    #[serde(default = "default_true")]
    pub caret_glide: bool,
    /// Milliseconds a pending key prefix waits before the which-key popup appears.
    #[serde(default = "default_whichkey_delay_ms")]
    pub whichkey_delay_ms: u32,
    /// Show frame and plugin timings for development.
    #[serde(default)]
    pub dev_stats: bool,
    /// Monospace editor font family: [`FONT_FAMILY_AUTO`] or an installed family such as
    /// `"JetBrainsMono Nerd Font"`.
    #[serde(default = "default_font_family")]
    pub font_family: String,
    /// Proportional interface font family: [`FONT_FAMILY_AUTO`] or an installed family.
    #[serde(default = "default_font_family")]
    pub ui_font_family: String,
    /// Enable the OpenType `calt` and `liga` programming ligatures.
    #[serde(default = "default_true")]
    pub ligatures: bool,
    /// Prefer installed Nerd Fonts and their icon glyphs when available.
    #[serde(default = "default_true")]
    pub nerd_font: bool,
    /// Editor-owned surfaces a plugin's `view` panel stands in for, as surface id (one of
    /// [`REPLACEABLE_SURFACES`]) to plugin name, e.g. `"start": "dashboard"`. Empty (the
    /// default) keeps every built-in surface.
    #[serde(default)]
    pub replacements: BTreeMap<String, String>,
    /// How the chrome is arranged around the panes; see [`EditorLayout`].
    #[serde(default)]
    pub layout: EditorLayout,
    /// The person's own look, on top of the theme.
    #[serde(default)]
    pub style: StyleSheet,
}

/// Where a horizontal chrome bar sits (`editor.BarPosition`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
pub enum BarPosition {
    #[default]
    Top,
    Bottom,
    Hidden,
}

unit_enum!(BarPosition, type_names::BAR_POSITION, [Top, Bottom, Hidden]);

impl BarPosition {
    /// Shown at the top edge.
    pub const fn is_top(self) -> bool {
        matches!(self, Self::Top)
    }

    /// Shown at the bottom edge.
    pub const fn is_bottom(self) -> bool {
        matches!(self, Self::Bottom)
    }

    /// Not shown at all.
    pub const fn is_hidden(self) -> bool {
        matches!(self, Self::Hidden)
    }
}

/// Where the sidebar rail docks (`editor.SidebarSide`): a window edge, or a floating
/// panel over the panes. New variants go last so older configs keep their meaning.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
pub enum SidebarSide {
    #[default]
    Right,
    Left,
    /// A full-width strip between the top chrome and the panes.
    Top,
    /// A full-width strip between the panes and the bottom chrome.
    Bottom,
    /// A movable panel that floats over the panes.
    Floating,
}

unit_enum!(
    SidebarSide,
    type_names::SIDEBAR_SIDE,
    [Right, Left, Top, Bottom, Floating]
);

impl SidebarSide {
    /// Docked to the left or right edge: a column as tall as the panes.
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Right | Self::Left)
    }

    /// Docked to the top or bottom edge: a strip as wide as the window.
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }

    /// Floating over the panes instead of taking space from them.
    pub const fn is_floating(self) -> bool {
        matches!(self, Self::Floating)
    }
}

/// Narrowest and widest sidebar rail in logical pixels (`editor.SidebarWidth`).
pub const MIN_SIDEBAR_WIDTH: u32 = 220;
pub const MAX_SIDEBAR_WIDTH: u32 = 560;
/// The default sidebar rail width in logical pixels.
pub const DEFAULT_SIDEBAR_WIDTH: u32 = 316;
/// Lowest and tallest top or bottom strip, and floating panel, in logical pixels
/// (`editor.SidebarHeight`).
pub const MIN_SIDEBAR_HEIGHT: u32 = 120;
pub const MAX_SIDEBAR_HEIGHT: u32 = 720;
/// The default strip and floating panel height in logical pixels.
pub const DEFAULT_SIDEBAR_HEIGHT: u32 = 260;

/// How the editor arranges its chrome (`editor.EditorLayout`). [`Default`] matches the
/// Morrow field defaults, which reproduce the classic arrangement: toolbar on top, status
/// line at the bottom, tabs above each pane, and the rail on the right.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorLayout {
    /// The command strip (`Top` by default).
    pub toolbar: BarPosition,
    /// The status line (`Bottom` by default). The host still shows a hidden status line
    /// while the `:` or `/` prompt is open.
    pub status: BarPosition,
    /// Each pane's tab strip (`Top` by default).
    pub tabs: BarPosition,
    /// The path and symbol row under the tabs.
    pub breadcrumb: bool,
    /// The edge the sidebar rail docks to.
    pub sidebar: SidebarSide,
    /// Sidebar rail width in logical pixels; read it through
    /// [`Self::clamped_sidebar_width`].
    pub sidebar_width: u32,
    /// The icon view switcher at the top of the rail.
    pub rail_switcher: bool,
    /// A plugin whose `view` panel mounts in the rail at startup; empty for none.
    pub sidebar_panel: String,
    /// Height in logical pixels of a `Top` or `Bottom` strip and of a `Floating` panel;
    /// read it through [`Self::clamped_sidebar_height`]. Left and right rails ignore it.
    pub sidebar_height: u32,
    pub panels: BTreeMap<String, SidebarSide>,
}

record_codec!(
    EditorLayout,
    type_names::EDITOR_LAYOUT,
    [
        0 => toolbar,
        1 => status,
        2 => tabs,
        3 => breadcrumb,
        4 => sidebar,
        5 => sidebar_width,
        6 => rail_switcher,
        7 => sidebar_panel,
        8 => sidebar_height,
        9 => panels,
    ]
);

impl Default for EditorLayout {
    fn default() -> Self {
        Self {
            toolbar: BarPosition::Top,
            status: BarPosition::Bottom,
            tabs: BarPosition::Top,
            breadcrumb: true,
            sidebar: SidebarSide::Right,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            rail_switcher: true,
            sidebar_panel: String::new(),
            sidebar_height: DEFAULT_SIDEBAR_HEIGHT,
            panels: BTreeMap::new(),
        }
    }
}

impl EditorLayout {
    /// Sidebar width in logical pixels, clamped to
    /// [`MIN_SIDEBAR_WIDTH`]`..=`[`MAX_SIDEBAR_WIDTH`].
    pub fn clamped_sidebar_width(&self) -> f32 {
        exact_f32(
            self.sidebar_width
                .clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH),
        )
    }

    /// Strip and floating panel height in logical pixels, clamped to
    /// [`MIN_SIDEBAR_HEIGHT`]`..=`[`MAX_SIDEBAR_HEIGHT`].
    pub fn clamped_sidebar_height(&self) -> f32 {
        exact_f32(
            self.sidebar_height
                .clamp(MIN_SIDEBAR_HEIGHT, MAX_SIDEBAR_HEIGHT),
        )
    }

    /// The rail docks to the left edge.
    pub const fn sidebar_left(&self) -> bool {
        matches!(self.sidebar, SidebarSide::Left)
    }
}

/// Surface ids `EditorConfig.replacements` accepts. Trusted prompts (capability
/// approvals, quit confirmation), the plugin manager, the inspector, and the terminal are
/// never replaceable. Popups are listed in [`crate::POPUP_SURFACES`].
pub const REPLACEABLE_SURFACES: &[&str] = &[
    "start",
    "git",
    "agent",
    "settings",
    "file_picker",
    "project_picker",
    "buffer_picker",
    "global_search",
    "theme_picker",
    "keymap_picker",
    "outline",
    "diagnostics",
    "file_tree",
    "wrapped",
    "git_status",
    "org_mode",
    "vault_graph",
    "agent_studio",
    "terminal_panel",
    "forge_reviews",
    "editing",
    "status_line",
    "toolbar",
    "tabs",
    "breadcrumb",
];

const fn default_true() -> bool {
    true
}

const fn default_whichkey_delay_ms() -> u32 {
    200
}

fn default_font_family() -> String {
    FONT_FAMILY_AUTO.to_owned()
}

/// Keymap presets with an embedded Morrow preset source (`presets/keymap_<name>.mr`).
/// `EditorConfig.keymap` also accepts the [`HOST_KEYMAP_PRESETS`] and the aliases
/// [`canonical_keymap_preset`] resolves.
pub const KEYMAP_PRESETS: &[&str] = &["helix", "neovim", "emacs", "doom", "vscode", "zed"];

/// Keymap presets the host implements natively, without an embedded Morrow preset source
/// yet. Empty now that all six built-in homes ship embedded Morrow presets.
pub const HOST_KEYMAP_PRESETS: &[&str] = &[];

/// Alternative spellings of keymap presets, as `(alias, canonical name)`.
pub const KEYMAP_PRESET_ALIASES: &[(&str, &str)] = &[
    ("vs-code", "vscode"),
    ("vs_code", "vscode"),
    ("code", "vscode"),
    ("vim", "neovim"),
    ("nvim", "neovim"),
];

/// The canonical preset name for `name` (one of [`KEYMAP_PRESETS`] or
/// [`HOST_KEYMAP_PRESETS`]), ignoring ASCII case and surrounding whitespace and resolving
/// [`KEYMAP_PRESET_ALIASES`], or `None` for an unknown preset.
///
/// ```
/// use zeile_protocol::canonical_keymap_preset;
/// assert_eq!(canonical_keymap_preset(" VS-Code "), Some("vscode"));
/// assert_eq!(canonical_keymap_preset("zed"), Some("zed"));
/// assert_eq!(canonical_keymap_preset("sublime"), None);
/// ```
pub fn canonical_keymap_preset(name: &str) -> Option<&'static str> {
    let name = name.trim();
    KEYMAP_PRESETS
        .iter()
        .chain(HOST_KEYMAP_PRESETS)
        .find(|preset| preset.eq_ignore_ascii_case(name))
        .copied()
        .or_else(|| {
            KEYMAP_PRESET_ALIASES
                .iter()
                .find(|(alias, _)| alias.eq_ignore_ascii_case(name))
                .map(|(_, canonical)| *canonical)
        })
}

/// Every canonical keymap preset name `EditorConfig.keymap` accepts: the
/// [`KEYMAP_PRESETS`], then the [`HOST_KEYMAP_PRESETS`].
pub fn accepted_keymap_presets() -> impl Iterator<Item = &'static str> {
    KEYMAP_PRESETS.iter().chain(HOST_KEYMAP_PRESETS).copied()
}

/// `font_family` / `ui_font_family` value that lets the host choose the font.
pub const FONT_FAMILY_AUTO: &str = "auto";

/// Smallest and largest code font size in points; see [`EditorConfig::clamped_font_size`].
pub const MIN_FONT_SIZE: u32 = 10;
pub const MAX_FONT_SIZE: u32 = 28;

/// Smallest and largest code line height as a percentage of the font size; see
/// [`EditorConfig::clamped_line_height`].
pub const MIN_LINE_HEIGHT_PCT: u32 = 115;
pub const MAX_LINE_HEIGHT_PCT: u32 = 200;

impl EditorConfig {
    /// The inline custom theme called `name`, if any (the last one wins on duplicates).
    pub fn custom_theme(&self, name: &str) -> Option<&ThemeDef> {
        self.custom_themes.iter().rev().find(|t| t.name == name)
    }

    /// Code font size in points, clamped to [`MIN_FONT_SIZE`]`..=`[`MAX_FONT_SIZE`].
    pub fn clamped_font_size(&self) -> f32 {
        exact_f32(self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE))
    }

    /// Code line height as a multiple of the font size: `line_height_pct` clamped to
    /// [`MIN_LINE_HEIGHT_PCT`]`..=`[`MAX_LINE_HEIGHT_PCT`], so `1.15..=2.0`.
    pub fn clamped_line_height(&self) -> f32 {
        let pct = self
            .line_height_pct
            .clamp(MIN_LINE_HEIGHT_PCT, MAX_LINE_HEIGHT_PCT);
        exact_f32(pct) / 100.0
    }
}

/// `value` as an `f32`, exact for the small clamped values it is called with.
fn exact_f32(value: u32) -> f32 {
    u16::try_from(value).map_or(f32::from(u16::MAX), f32::from)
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
        8 => keymap,
        9 => custom_themes,
        10 => minimal_chrome,
        11 => zen_width,
        12 => agent_command,
        13 => relative_numbers,
        14 => indent_guides,
        15 => caret_glide,
        16 => whichkey_delay_ms,
        17 => dev_stats,
        18 => font_family,
        19 => ui_font_family,
        20 => ligatures,
        21 => nerd_font,
        22 => replacements,
        23 => layout,
        24 => style,
    ]
);

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            theme: "dark".to_owned(),
            font_size: 14,
            line_height_pct: 145,
            tab_width: 4,
            show_line_numbers: true,
            markdown_live_conceal: true,
            keybindings: BTreeMap::new(),
            plugins: vec![
                "outline".to_owned(),
                "diagnostics".to_owned(),
                "git_status".to_owned(),
                "org_mode".to_owned(),
                "vault_graph".to_owned(),
                "agent_studio".to_owned(),
                "projects".to_owned(),
                "terminal_panel".to_owned(),
                "wrapped".to_owned(),
                "plugin_manager".to_owned(),
                "files".to_owned(),
                "forge_reviews".to_owned(),
                "editing".to_owned(),
                "buffers".to_owned(),
                "zeile_start".to_owned(),
                "zeile_themes".to_owned(),
                "zeile_keymaps".to_owned(),
                "zeile_files".to_owned(),
                "zeile_search".to_owned(),
            ],
            keymap: "helix".to_owned(),
            custom_themes: Vec::new(),
            minimal_chrome: false,
            zen_width: 780,
            agent_command: Vec::new(),
            relative_numbers: false,
            indent_guides: true,
            caret_glide: true,
            whichkey_delay_ms: default_whichkey_delay_ms(),
            dev_stats: false,
            font_family: default_font_family(),
            ui_font_family: default_font_family(),
            ligatures: true,
            nerd_font: true,
            replacements: BTreeMap::new(),
            layout: EditorLayout::default(),
            style: StyleSheet::default(),
        }
    }
}

/// A complete color theme (`editor.ThemeDef`). Every color is a `#RRGGBB` string;
/// [`Default`] matches the Morrow field defaults (with an empty `name`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThemeDef {
    pub name: String,
    pub is_light: bool,
    pub bg: String,
    pub bg_elevated: String,
    pub bg_panel: String,
    pub bg_selection: String,
    pub border: String,
    pub fg: String,
    pub fg_muted: String,
    pub accent: String,
    pub caret: String,
    pub green: String,
    pub yellow: String,
    pub red: String,
    pub blue: String,
    pub purple: String,
    pub cyan: String,
    pub orange: String,
    /// What the theme changes beyond its colours.
    #[serde(default)]
    pub style: StyleSheet,
}

record_codec!(
    ThemeDef,
    type_names::THEME_DEF,
    [
        0 => name,
        1 => is_light,
        2 => bg,
        3 => bg_elevated,
        4 => bg_panel,
        5 => bg_selection,
        6 => border,
        7 => fg,
        8 => fg_muted,
        9 => accent,
        10 => caret,
        11 => green,
        12 => yellow,
        13 => red,
        14 => blue,
        15 => purple,
        16 => cyan,
        17 => orange,
        18 => style,
    ]
);

impl Default for ThemeDef {
    fn default() -> Self {
        Self {
            name: String::new(),
            is_light: false,
            bg: "#11141a".to_owned(),
            bg_elevated: "#181d26".to_owned(),
            bg_panel: "#141820".to_owned(),
            bg_selection: "#273752".to_owned(),
            border: "#262e3d".to_owned(),
            fg: "#e6ebf5".to_owned(),
            fg_muted: "#8591a6".to_owned(),
            accent: "#7aa2f7".to_owned(),
            caret: "#9ece6a".to_owned(),
            green: "#9ece6a".to_owned(),
            yellow: "#e0af68".to_owned(),
            red: "#f7768e".to_owned(),
            blue: "#7aa2f7".to_owned(),
            purple: "#bb9af7".to_owned(),
            cyan: "#7dcfff".to_owned(),
            orange: "#ff9e64".to_owned(),
            style: StyleSheet::default(),
        }
    }
}

impl ThemeDef {
    /// Every color as `(field name, value)`, in declaration order.
    pub fn colors(&self) -> [(&'static str, &str); 16] {
        [
            ("bg", &self.bg),
            ("bg_elevated", &self.bg_elevated),
            ("bg_panel", &self.bg_panel),
            ("bg_selection", &self.bg_selection),
            ("border", &self.border),
            ("fg", &self.fg),
            ("fg_muted", &self.fg_muted),
            ("accent", &self.accent),
            ("caret", &self.caret),
            ("green", &self.green),
            ("yellow", &self.yellow),
            ("red", &self.red),
            ("blue", &self.blue),
            ("purple", &self.purple),
            ("cyan", &self.cyan),
            ("orange", &self.orange),
        ]
    }

    /// Parse a `#RRGGBB` color into `[r, g, b]`.
    pub fn parse_hex(color: &str) -> Option<[u8; 3]> {
        let hex = color.strip_prefix('#')?;
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        Some([byte(0)?, byte(2)?, byte(4)?])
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
record_codec!(SymbolInfo, "editor.SymbolInfo", [0 => name, 1 => kind, 2 => line, 3 => depth]);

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

/// Element of `editor.org_agenda_json()` (`editor.OrgTaskInfo`): one Org-mode heading.
/// Every field is always serialized; empty strings mean "absent".
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OrgTaskInfo {
    /// Workspace-relative path.
    pub path: String,
    /// Zero-based line of the heading.
    pub line: usize,
    /// Number of leading `*`.
    pub level: usize,
    /// TODO keyword (`"TODO"`, `"IN-PROGRESS"`, `"DONE"`, ...) or `""`.
    pub state: String,
    /// `"A"`, `"B"`, `"C"`, or `""`.
    pub priority: String,
    pub title: String,
    pub tags: Vec<String>,
    /// ISO date (`"2026-12-09"`) or `""`.
    pub scheduled: String,
    /// ISO date or `""`.
    pub deadline: String,
}

/// Note of `editor.vault_graph_json()` (`editor.VaultNoteInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultNoteInfo {
    /// Stable unique id, usually the workspace-relative path without extension.
    pub id: String,
    /// Workspace-relative path.
    pub rel_path: String,
    pub title: String,
    /// `"markdown"` or `"org"`.
    pub kind: String,
    pub tags: Vec<String>,
    pub todo_open: usize,
    pub todo_done: usize,
    /// Links pointing at this note.
    pub in_degree: usize,
    /// Links leaving this note.
    pub out_degree: usize,
}

/// Link of `editor.vault_graph_json()` (`editor.VaultLinkInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultLinkInfo {
    /// Id of the note containing the link.
    pub from: String,
    /// Id of the target note, or the unresolved target text when `broken`.
    pub to: String,
    /// Link text as written.
    pub label: String,
    /// Zero-based line of the link in `from`.
    pub line: usize,
    /// Surrounding text, one line.
    pub snippet: String,
    pub broken: bool,
}

/// Result of `editor.vault_graph_json()` (`editor.VaultGraphInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VaultGraphInfo {
    pub nodes: Vec<VaultNoteInfo>,
    pub edges: Vec<VaultLinkInfo>,
}

/// Serialize a payload for a `*_json` extern answer, such as `&[SymbolInfo]` for
/// `editor.symbols_json` or a [`GitDiff`] for `editor.git_diff_json`.
pub fn json_payload<T: Serialize + ?Sized>(value: &T) -> Result<String, serde_json::Error> {
    serde_json::to_string(value)
}

/// Line of terminal output (`editor.TerminalLine`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalLine {
    pub text: String,
}

/// Error location found in terminal output (`editor.TerminalError`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalError {
    /// Path as printed (workspace-relative or absolute).
    pub path: String,
    /// Zero-based line.
    pub line: usize,
    /// Zero-based column.
    pub col: usize,
    /// The output text that matched.
    pub text: String,
}

/// Result of `editor.terminal_snapshot_json()` (`editor.TerminalSnapshot`).
/// [`Default`] is the "no terminal open" answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalSnapshot {
    /// Working directory, `""` when no terminal is open.
    pub cwd: String,
    pub shell: String,
    /// A command is running.
    pub running: bool,
    /// Exit code of the last command; `None` while running or before the first command.
    pub exit_code: Option<i64>,
    /// Most recent output lines, oldest first.
    pub lines: Vec<TerminalLine>,
    pub detected_errors: Vec<TerminalError>,
}

/// Element of `editor.projects_json()` (`editor.ProjectInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectInfo {
    pub name: String,
    /// Absolute path of the checkout.
    pub path: String,
    /// Current git branch, or `""`.
    pub branch: String,
    /// Uncommitted changes.
    pub dirty: bool,
    /// The open project.
    pub active: bool,
    /// Where the project was found: `"repot"`, `"recent"`, ...
    pub source: String,
}

/// Recent edit of an agent task (`editor.AgentEdit`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentEdit {
    pub path: String,
    /// Zero-based line.
    pub line: usize,
    pub added: usize,
    pub removed: usize,
    pub summary: String,
}

/// Coding-agent task (`editor.AgentTask`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentTask {
    pub id: String,
    /// Project display name.
    pub project: String,
    /// Absolute project path.
    pub project_path: String,
    pub title: String,
    /// Agent name, such as `"claude"`.
    pub agent: String,
    /// `"running"`, `"waiting"`, `"done"`, `"failed"`, or `"queued"`.
    pub status: String,
    /// File the agent works in now, `""` when idle.
    pub active_file: String,
    /// Zero-based line in `active_file`.
    pub active_line: usize,
    pub recent_edits: Vec<AgentEdit>,
    /// Recent log lines, oldest first.
    pub log: Vec<String>,
}

/// Result of `editor.agent_activity_json()` (`editor.AgentActivity`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentActivity {
    /// The editor follows the active agent's cursor.
    pub follow_enabled: bool,
    /// Focused task id, or `""`.
    pub active_task_id: String,
    pub tasks: Vec<AgentTask>,
}

/// Terms-of-service-safe lanes an [`AgentProvider`] may use (`editor.AgentProvider.lane`):
/// the vendor's own CLI, an open Agent Client Protocol adapter, the vendor's public API
/// with the user's key, or a model on this machine.
pub const AGENT_PROVIDER_LANES: &[&str] = &["Official CLI", "Open ACP", "Official API", "Local"];

/// `editor.AgentProvider.status` values.
pub const AGENT_PROVIDER_STATUSES: &[&str] = &["ready", "signed_out", "missing", "error"];

/// Most providers a host sends in one `editor.agent_providers_json()` answer.
pub const MAX_AGENT_PROVIDERS: usize = 16;
/// Most threads a host sends in one `editor.agent_threads_json()` answer. Together with
/// the per-thread caps below, this keeps the worst-case payload (long Unicode strings
/// everywhere) decodable by Agent Studio within a fifth of the plugin fuel budget.
pub const MAX_AGENT_THREADS: usize = 50;
/// Most turns a host sends per [`AgentThread`].
pub const MAX_AGENT_TURNS: usize = 6;
/// Most tool calls a host sends per [`AgentTurn`].
pub const MAX_AGENT_TOOL_CALLS: usize = 4;
/// Most pending approvals a host sends per [`AgentThread`].
pub const MAX_AGENT_APPROVALS: usize = 4;

/// Element of `editor.agent_providers_json()` (`editor.AgentProvider`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentProvider {
    /// Stable key, such as `"claude"` or `"codex"`.
    pub id: String,
    pub name: String,
    /// One of [`AGENT_PROVIDER_LANES`].
    pub lane: String,
    /// The provider can start a task now.
    pub available: bool,
    /// One of [`AGENT_PROVIDER_STATUSES`].
    pub status: String,
    pub version: String,
    /// Model ids, `default_model` first when set.
    pub models: Vec<String>,
    pub default_model: String,
    /// One short line: a version, or why the provider is unavailable.
    pub detail: String,
}

impl AgentProvider {
    /// Whether [`Self::lane`] is one of the [`AGENT_PROVIDER_LANES`]. Hosts must not list
    /// providers that fail this check.
    pub fn is_tos_safe_lane(&self) -> bool {
        AGENT_PROVIDER_LANES.contains(&self.lane.as_str())
    }
}

/// Tool call inside an [`AgentTurn`] (`editor.AgentToolCall`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentToolCall {
    pub id: String,
    pub name: String,
    /// `"running"`, `"done"`, `"failed"`, or `"pending"`.
    pub status: String,
    pub summary: String,
    /// Workspace-relative file the call touched, `""` for none.
    pub path: String,
}

/// One turn of an [`AgentThread`] (`editor.AgentTurn`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentTurn {
    pub id: String,
    /// `"user"`, `"assistant"`, `"tool"`, or `"system"`.
    pub role: String,
    /// Short excerpt.
    pub text: String,
    pub tool_calls: Vec<AgentToolCall>,
}

/// A request an agent is blocked on (`editor.AgentApproval`). Answer it with
/// `editor.agent_control("approve" | "reject", task_id, approval.id)`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentApproval {
    pub id: String,
    /// `"command"`, `"edit"`, `"network"`, or `"other"`.
    pub kind: String,
    pub summary: String,
    pub detail: String,
}

/// One agent conversation in a project (`editor.AgentThread`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentThread {
    pub id: String,
    /// Matching [`AgentTask::id`], `""` when there is none.
    pub task_id: String,
    pub title: String,
    pub project: String,
    /// Absolute project path.
    pub project_path: String,
    /// An [`AgentProvider::id`].
    pub provider: String,
    pub model: String,
    /// One of the [`AgentTask::status`] values.
    pub status: String,
    /// Git branch of the agent's worktree, `""` when it works in the project checkout.
    pub branch: String,
    /// Absolute worktree path, `""` when it works in the project checkout.
    pub worktree: String,
    /// Most recent turns, oldest first, at most [`MAX_AGENT_TURNS`].
    pub turns: Vec<AgentTurn>,
    /// At most [`MAX_AGENT_APPROVALS`].
    pub pending_approvals: Vec<AgentApproval>,
}

/// Result of `editor.agent_threads_json()` (`editor.AgentThreads`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentThreads {
    /// Focused thread id, or `""`.
    pub active_thread_id: String,
    /// At most [`MAX_AGENT_THREADS`], most recent first.
    pub threads: Vec<AgentThread>,
}

impl AgentThreads {
    /// Cut the payload to the ABI limits ([`MAX_AGENT_THREADS`], [`MAX_AGENT_TURNS`]
    /// newest turns, [`MAX_AGENT_TOOL_CALLS`], [`MAX_AGENT_APPROVALS`]) so every plugin can
    /// decode it well inside its fuel budget.
    pub fn capped(mut self) -> Self {
        self.threads.truncate(MAX_AGENT_THREADS);
        for thread in &mut self.threads {
            let excess = thread.turns.len().saturating_sub(MAX_AGENT_TURNS);
            thread.turns.drain(..excess);
            for turn in &mut thread.turns {
                turn.tool_calls.truncate(MAX_AGENT_TOOL_CALLS);
            }
            thread.pending_approvals.truncate(MAX_AGENT_APPROVALS);
        }
        self
    }
}

/// Keep only providers on a terms-of-service-safe lane and cut the list to
/// [`MAX_AGENT_PROVIDERS`]: the `editor.agent_providers_json()` payload.
pub fn tos_safe_providers(
    providers: impl IntoIterator<Item = AgentProvider>,
) -> Vec<AgentProvider> {
    providers
        .into_iter()
        .filter(AgentProvider::is_tos_safe_lane)
        .take(MAX_AGENT_PROVIDERS)
        .collect()
}

/// Named amount in [`StatsInfo`] rankings (`editor.StatAmount`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StatAmount {
    pub name: String,
    pub minutes: u64,
}

/// Stats periods `editor.stats_json(period)` accepts.
pub const STATS_PERIODS: &[&str] = &["week", "month", "quarter", "year", "all"];

/// Result of `editor.stats_json(period)` (`editor.StatsInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatsInfo {
    /// One of [`STATS_PERIODS`].
    pub period: String,
    /// Active coding minutes.
    pub minutes: u64,
    /// Lines written.
    pub lines: u64,
    pub saves: u64,
    /// Consecutive days with activity, ending today.
    pub streak_days: u64,
    /// Minutes per day for the last 14 days, oldest first.
    pub daily_minutes: Vec<u64>,
    /// Sorted by minutes, largest first.
    pub languages: Vec<StatAmount>,
    /// Sorted by minutes, largest first.
    pub projects: Vec<StatAmount>,
    /// Busiest hour `0..=23`, or `-1` without data.
    pub peak_hour: i64,
    pub favorite_theme: String,
    pub favorite_keymap: String,
    pub plugin_runs: u64,
}

impl Default for StatsInfo {
    fn default() -> Self {
        Self {
            period: "week".to_owned(),
            minutes: 0,
            lines: 0,
            saves: 0,
            streak_days: 0,
            daily_minutes: Vec::new(),
            languages: Vec::new(),
            projects: Vec::new(),
            peak_hour: -1,
            favorite_theme: String::new(),
            favorite_keymap: String::new(),
            plugin_runs: 0,
        }
    }
}

/// Element of `editor.list_dir(path)` (`editor.DirEntry`): one entry of a workspace
/// directory.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DirEntry {
    pub name: String,
    /// Workspace-relative path, usable with `editor.list_dir` and `editor.open_file`.
    pub path: String,
    pub is_dir: bool,
    /// `"modified"`, `"added"`, `"deleted"`, `"renamed"`, `"untracked"`, or `""` when
    /// unchanged.
    pub git_status: String,
}

/// Most entries a host sends for one `editor.list_dir` call.
pub const MAX_DIR_ENTRIES: usize = 500;

/// Severities `editor.notify` accepts.
pub const TOAST_SEVERITIES: &[&str] = &["info", "success", "warning", "error"];

/// A toast a plugin emitted through `editor.notify`. The plugin host collects these per
/// run and hands them to the app together with the run's writes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct UiToast {
    /// One of [`TOAST_SEVERITIES`].
    pub severity: String,
    /// One short line.
    pub title: String,
    /// Optional longer text, `""` for none.
    pub detail: String,
    /// Editor command offered as the toast's button, in keybinding syntax
    /// (`"plugin.git_status"`), or `""` for none. Run it only when the user presses the
    /// button.
    pub action_cmd: String,
}

/// Element of `editor.plugins_registry_json()` (`editor.PluginRegistryEntry`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginRegistryEntry {
    pub name: String,
    /// `"plugin"`, `"theme"`, or `"keymap"`.
    pub kind: String,
    pub version: String,
    pub description: String,
    pub author: String,
    /// `"builtin"`, a GitHub spec such as `"github:owner/repo"`, or a local path.
    pub source: String,
    /// File of the installed source.
    pub path: String,
    pub builtin: bool,
    pub enabled: bool,
}

// ---------------------------------------------------------------------------------------
// JSON payloads behind `forge_list_json` and `forge_detail_json`, and the work kinds a host
// answers for them. Field names match `editor.mr`; always serialize every field, because
// Morrow rejects a payload that lacks one.
// ---------------------------------------------------------------------------------------

/// `editor.request_work` kind a host answers by re-reading the review list.
pub const FORGE_REFRESH_WORK: &str = "forge.refresh";

/// `editor.request_work` kind a host answers by loading one review; the payload is a
/// [`ForgeDetailRequest`].
pub const FORGE_DETAIL_WORK: &str = "forge.detail";

/// Verdicts `editor.forge_review` accepts.
pub const FORGE_REVIEW_VERDICTS: &[&str] = &["approve", "request_changes", "comment"];

/// Most reviews a host sends in one [`ForgeListInfo`].
pub const MAX_FORGE_REVIEWS: usize = 100;

/// Most checks a host sends in one [`ForgeDetailInfo`].
pub const MAX_FORGE_CHECKS: usize = 50;

/// Most comments a host sends in one [`ForgeDetailInfo`].
pub const MAX_FORGE_COMMENTS: usize = 50;

/// Longest review description or comment a host sends, in bytes.
pub const MAX_FORGE_BODY_BYTES: usize = 4000;

/// Pull or merge request (`editor.ForgeReview`): an element of [`ForgeListInfo::reviews`]
/// and the summary of a [`ForgeDetailInfo`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeReviewInfo {
    pub number: i64,
    pub title: String,
    pub author: String,
    /// `"open"`, `"merged"`, or `"closed"`.
    pub state: String,
    pub draft: bool,
    pub source_branch: String,
    pub target_branch: String,
    /// Added lines.
    pub additions: u64,
    /// Removed lines.
    pub deletions: u64,
    /// `"approved"`, `"changes_requested"`, `"review_required"`, or `""`.
    pub review_decision: String,
    /// `"passing"`, `"failing"`, `"pending"`, or `""` without checks.
    pub ci_status: String,
    /// The signed-in user opened it.
    pub mine: bool,
    /// It waits for the signed-in user's review.
    pub review_requested: bool,
    /// Web page of the review.
    pub url: String,
    /// ISO 8601 timestamp of the last update, or `""`.
    pub updated: String,
}

/// Result of `editor.forge_list_json()` (`editor.ForgeList`). The default is the answer of
/// a host without any forge tool: nothing detected, nothing installed, no reviews.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeListInfo {
    /// `"github"`, `"gitlab"`, `"gitea"`, or `""`.
    pub forge: String,
    /// `"Pull Request"` or `"Merge Request"`.
    pub review_noun: String,
    /// `"gh"`, `"glab"`, `"tea"`, or `""`.
    pub cli_name: String,
    pub cli_available: bool,
    pub authenticated: bool,
    /// One line for people about the current state, or `""`.
    pub detail: String,
    /// At most [`MAX_FORGE_REVIEWS`], most recently updated first.
    pub reviews: Vec<ForgeReviewInfo>,
}

/// CI check of a review (`editor.ForgeCheck`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeCheckInfo {
    pub name: String,
    /// `"passing"`, `"failing"`, `"pending"`, or `"skipped"`.
    pub status: String,
    /// Web page of the check, or `""`.
    pub url: String,
}

/// Comment on a review (`editor.ForgeComment`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeCommentInfo {
    pub author: String,
    /// At most [`MAX_FORGE_BODY_BYTES`].
    pub body: String,
    /// Workspace-relative file of a code comment, or `""` for a general comment.
    pub path: String,
    /// Zero-based line of a code comment.
    pub line: usize,
}

/// Result of `editor.forge_detail_json(number)` (`editor.ForgeDetail`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeDetailInfo {
    pub summary: ForgeReviewInfo,
    /// Markdown description, at most [`MAX_FORGE_BODY_BYTES`].
    pub body: String,
    /// At most [`MAX_FORGE_CHECKS`].
    pub checks: Vec<ForgeCheckInfo>,
    /// Oldest first, at most [`MAX_FORGE_COMMENTS`].
    pub comments: Vec<ForgeCommentInfo>,
    pub file_count: usize,
}

/// Payload of a [`FORGE_DETAIL_WORK`] request (`editor.ForgeDetailRequest`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeDetailRequest {
    pub number: i64,
}
