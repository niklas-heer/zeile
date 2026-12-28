//! Style sheets: how a theme, a config, a plugin or a live session restyles the editor.
//!
//! A [`StyleSheet`] holds named colours ([`StyleSheet::tokens`]) and flat rules. A
//! [`StyleRule`] names one [`Part`] of the editor, optionally one [`PartState`], and only the
//! properties it changes. Several sheets stack as layers. For each property the most
//! specific rule wins (a state beats the resting look, a part beats the part it inherits
//! from), then the later layer, then the later rule.
//!
//! [`StyleTable::resolve`] turns the layers into a flat array once per change, so drawing a
//! frame only indexes it. Nothing here knows the renderer.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use morrow::HostValue;
use serde::{Deserialize, Serialize};

use crate::abi::type_names;
use crate::codec::{DecodeError, HostCodec, expect_record, field, record};

/// Most rules one sheet may hold.
pub const MAX_STYLE_RULES: usize = 256;
/// Most tokens one sheet may name.
pub const MAX_STYLE_TOKENS: usize = 128;
/// Longest chain of tokens that refer to each other.
const MAX_TOKEN_DEPTH: usize = 8;

/// Colours every theme defines. A sheet may give them another value, and rules may refer to
/// them as `"$name"`. The renderer derives the ones after [`THEME_BASE_TOKENS`] from those
/// before it unless a sheet sets them.
pub const THEME_TOKENS: &[&str] = &[
    "bg",
    "surface",
    "surface_alt",
    "border",
    "active_row",
    "selection",
    "selection_secondary",
    "text",
    "muted",
    "dim",
    "accent",
    "caret",
    "caret_secondary",
    "success",
    "warning",
    "error",
    "info",
    "keyword",
    "type",
    "function",
    "string",
    "comment",
    "number",
    "macro",
    "attribute",
    "operator",
    "heading",
    "link",
    "code_fg",
    "code_bg",
    "diff_add_bg",
    "diff_del_bg",
    "diff_mod_bg",
    "search_bg",
    "chrome",
    "raised",
    "float",
    "hairline",
    "hairline_strong",
    "accent_soft",
    "accent_glow",
    "guide",
    "guide_active",
    "bracket_match",
    "ruler_track",
    "agent",
    "text_inactive",
    "on_caret",
];

/// How many of [`THEME_TOKENS`] a theme sets itself. The rest are derived.
pub const THEME_BASE_TOKENS: usize = 34;

/// An sRGB colour with straight alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    /// `0xRRGGBB`, opaque.
    #[must_use]
    pub const fn from_rgb(rgb: u32) -> Self {
        let [_, r, g, b] = rgb.to_be_bytes();
        Self { r, g, b, a: 255 }
    }

    /// `0xRRGGBB` without the alpha.
    #[must_use]
    pub const fn rgb(self) -> u32 {
        u32::from_be_bytes([0, self.r, self.g, self.b])
    }

    /// `#RRGGBB` or `#RRGGBBAA`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        let [r, g, b, a] = if hex.len() == 6 {
            (value << 8 | 0xff).to_be_bytes()
        } else {
            value.to_be_bytes()
        };
        Some(Self { r, g, b, a })
    }

    /// This colour with its alpha scaled to `percent`.
    #[must_use]
    pub fn faded(self, percent: u8) -> Self {
        let a = u16::from(self.a) * u16::from(percent.min(100)) / 100;
        Self {
            a: u8::try_from(a).unwrap_or(u8::MAX),
            ..self
        }
    }
}

impl fmt::Display for Rgba {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)?;
        if self.a == u8::MAX {
            Ok(())
        } else {
            write!(f, "{:02x}", self.a)
        }
    }
}

/// A named look change (`editor.StyleRule`). An empty string or `-1` leaves a property alone.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct StyleRule {
    /// A [`Part`] id such as `"completion.row"`.
    pub part: String,
    /// A [`PartState`] id such as `"selected"`, or `""` for the resting look.
    pub state: String,
    /// `"#RRGGBB"`, `"#RRGGBBAA"`, `"$token"` or `"$token/40"` for 40 % of its opacity.
    pub fg: String,
    pub bg: String,
    pub border: String,
    pub border_width: i64,
    pub radius: i64,
    pub pad_x: i64,
    pub pad_y: i64,
    pub gap: i64,
    pub width: i64,
    pub height: i64,
    /// Text size in points.
    pub size: i64,
    /// 100 to 900.
    pub weight: i64,
    /// `1` on, `0` off.
    pub italic: i64,
    /// `1` on, `0` off.
    pub underline: i64,
    /// Percent.
    pub opacity: i64,
    /// Extra space between letters in tenths of a point.
    pub spacing: i64,
    /// One of [`Shape`].
    pub shape: String,
    /// How long the part takes to move or change, in milliseconds. `0` jumps.
    pub motion_ms: i64,
    /// Only in a patch: [`Prop`] ids that [`StyleSheet::patch`] takes back from the rule it
    /// finds. A sheet that styles something never has any.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clear: Vec<String>,
}

record_codec!(
    StyleRule,
    type_names::STYLE_RULE,
    [
        0 => part,
        1 => state,
        2 => fg,
        3 => bg,
        4 => border,
        5 => border_width,
        6 => radius,
        7 => pad_x,
        8 => pad_y,
        9 => gap,
        10 => width,
        11 => height,
        12 => size,
        13 => weight,
        14 => italic,
        15 => underline,
        16 => opacity,
        17 => spacing,
        18 => shape,
        19 => motion_ms,
    ],
    not in Morrow: [clear]
);

impl Default for StyleRule {
    fn default() -> Self {
        Self {
            part: String::new(),
            state: String::new(),
            fg: String::new(),
            bg: String::new(),
            border: String::new(),
            border_width: -1,
            radius: -1,
            pad_x: -1,
            pad_y: -1,
            gap: -1,
            width: -1,
            height: -1,
            size: -1,
            weight: -1,
            italic: -1,
            underline: -1,
            opacity: -1,
            spacing: -1,
            shape: String::new(),
            motion_ms: -1,
            clear: Vec::new(),
        }
    }
}

/// Named colours and rules (`editor.StyleSheet`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct StyleSheet {
    /// A [`THEME_TOKENS`] name to recolour everything that uses it, or a name of your own.
    pub tokens: BTreeMap<String, String>,
    pub rules: Vec<StyleRule>,
}

record_codec!(StyleSheet, type_names::STYLE_SHEET, [0 => tokens, 1 => rules]);

macro_rules! ids {
    ($(#[$meta:meta])* $name:ident { $($(#[doc = $doc:literal])+ $variant:ident = $id:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum $name { $($(#[doc = $doc])+ $variant,)+ }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The name a rule uses.
            #[must_use]
            pub const fn id(self) -> &'static str {
                match self { $(Self::$variant => $id,)+ }
            }

            /// What it is, in one line.
            #[must_use]
            pub const fn doc(self) -> &'static str {
                match self { $(Self::$variant => concat!($($doc,)+).trim_ascii(),)+ }
            }

            #[must_use]
            pub fn from_id(id: &str) -> Option<Self> {
                match id { $($id => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

ids! {
    /// Something the editor draws that a rule can restyle.
    Part {
        /// The text area of a window.
        Editor = "editor",
        /// Code text: letter spacing and the space beside it.
        Text = "editor.text",
        /// The line with the caret.
        CurrentLine = "editor.current_line",
        /// Selected text.
        Selection = "editor.selection",
        /// A search result in the text.
        SearchMatch = "editor.search_match",
        /// A matching pair of brackets.
        Bracket = "editor.bracket",
        /// The caret. Its states are the modes.
        Caret = "editor.caret",
        /// Line numbers. `selected` is the number of the current line.
        Gutter = "editor.gutter",
        /// Lines that mark indentation. `selected` is the block with the caret.
        IndentGuide = "editor.indent_guide",
        /// The strip beside the text that shows problems and changes.
        Ruler = "editor.ruler",
        /// Text of a rendered note.
        Prose = "editor.prose",
        /// A window in a split layout.
        Pane = "pane",
        /// The line between two windows.
        Divider = "pane.divider",
        /// The bar at the top of the window.
        Toolbar = "toolbar",
        /// The row of tabs.
        Tabs = "tabs",
        /// One tab.
        Tab = "tabs.tab",
        /// The path above the text.
        Breadcrumb = "breadcrumb",
        /// The status line.
        Status = "status",
        /// The mode name in the status line. Its states are the modes.
        StatusMode = "status.mode",
        /// One item in the status line.
        StatusItem = "status.item",
        /// The rail with docked panels.
        Sidebar = "sidebar",
        /// A panel of a tool or a plugin.
        Panel = "panel",
        /// The title of a panel.
        PanelTitle = "panel.title",
        /// One row of a list in a panel.
        PanelRow = "panel.row",
        /// A button.
        Button = "button",
        /// A text field.
        Input = "input",
        /// A small label with a number or a state.
        Badge = "badge",
        /// A drawn key.
        Key = "key",
        /// The terminal.
        Terminal = "terminal",
        /// Every floating card. The parts below start from it.
        Popup = "popup",
        /// One row in a floating list.
        PopupRow = "popup.row",
        /// Letters that match what you typed.
        PopupMatch = "popup.match",
        /// Quiet text beside a row.
        PopupDetail = "popup.detail",
        /// The completion list.
        Completion = "completion",
        /// One suggestion.
        CompletionRow = "completion.row",
        /// The card with documentation.
        Hover = "hover",
        /// The card with the next possible keys.
        WhichKey = "which_key",
        /// One possible key.
        WhichKeyRow = "which_key.row",
        /// The command palette and the pickers.
        Palette = "palette",
        /// One row in the palette or a picker.
        PaletteRow = "palette.row",
        /// Where you type in the palette or a picker.
        PaletteInput = "palette.input",
        /// The `:` line.
        CommandLine = "command_line",
        /// A question for a text.
        Prompt = "prompt",
        /// A menu at the pointer.
        ContextMenu = "context_menu",
        /// One entry of a menu.
        ContextMenuRow = "context_menu.row",
        /// A short notice.
        Toast = "toast",
        /// Keywords.
        SyntaxKeyword = "syntax.keyword",
        /// Types.
        SyntaxType = "syntax.type",
        /// Functions.
        SyntaxFunction = "syntax.function",
        /// Strings.
        SyntaxString = "syntax.string",
        /// Comments.
        SyntaxComment = "syntax.comment",
        /// Numbers.
        SyntaxNumber = "syntax.number",
        /// Macros.
        SyntaxMacro = "syntax.macro",
        /// Attributes.
        SyntaxAttribute = "syntax.attribute",
        /// Operators.
        SyntaxOperator = "syntax.operator",
        /// Headings of level 1.
        Heading1 = "markup.heading1",
        /// Headings of level 2.
        Heading2 = "markup.heading2",
        /// Headings of level 3.
        Heading3 = "markup.heading3",
        /// Headings of level 4 and deeper.
        Heading4 = "markup.heading4",
        /// Bold text.
        Bold = "markup.bold",
        /// Italic text.
        Italic = "markup.italic",
        /// Code inside a sentence.
        InlineCode = "markup.code",
        /// Quotes.
        Quote = "markup.quote",
        /// Links.
        Link = "markup.link",
        /// Tags.
        Tag = "markup.tag",
        /// Markup characters such as `**`.
        MarkupDim = "markup.marker",
        /// Added lines and their mark.
        DiffAdded = "diff.added",
        /// Removed lines and their mark.
        DiffRemoved = "diff.removed",
        /// Changed lines and their mark.
        DiffChanged = "diff.changed",
        /// Errors in the text.
        Error = "diagnostic.error",
        /// Warnings in the text.
        Warning = "diagnostic.warning",
        /// Notes in the text.
        Info = "diagnostic.info",
        /// Hints in the text.
        Hint = "diagnostic.hint",
    }
}

ids! {
    /// When a rule applies.
    PartState {
        /// The pointer is over it.
        Hover = "hover",
        /// It is pressed.
        Pressed = "pressed",
        /// It is the chosen one.
        Selected = "selected",
        /// It has the keyboard.
        Focused = "focused",
        /// Another window has the keyboard.
        Inactive = "inactive",
        /// Normal mode.
        Normal = "normal",
        /// Insert mode.
        Insert = "insert",
        /// Select mode.
        Select = "select",
    }
}

ids! {
    /// How the caret looks.
    Shape {
        /// A filled cell.
        Block = "block",
        /// A line before the letter.
        Bar = "bar",
        /// A line under the letter.
        Underline = "underline",
        /// An outlined cell.
        Hollow = "hollow",
    }
}

ids! {
    /// One thing a rule can change.
    Prop {
        /// Text and icon colour.
        Fg = "fg",
        /// Background colour. The colour of the caret.
        Bg = "bg",
        /// Border colour.
        Border = "border",
        /// Border width in points, up to 8.
        BorderWidth = "border_width",
        /// Corner radius in points, up to 32.
        Radius = "radius",
        /// Space left and right in points, up to 64.
        PadX = "pad_x",
        /// Space above and below in points, up to 64.
        PadY = "pad_y",
        /// Space between things inside in points, up to 64.
        Gap = "gap",
        /// Width in points, up to 1200.
        Width = "width",
        /// Height in points, up to 1200.
        Height = "height",
        /// Text size in points, 8 to 48.
        Size = "size",
        /// Text weight, 100 to 900.
        Weight = "weight",
        /// `1` for italic, `0` for upright.
        Italic = "italic",
        /// `1` for a line under the text, `0` for none.
        Underline = "underline",
        /// Opacity in percent, 30 to 100.
        Opacity = "opacity",
        /// Extra space between letters in tenths of a point, up to 40.
        Spacing = "spacing",
        /// Shape of the caret.
        Shape = "shape",
        /// Milliseconds a change takes, up to 600.
        MotionMs = "motion_ms",
    }
}

impl Prop {
    /// The accepted range of a number, or `None` for colours and the shape.
    #[must_use]
    pub const fn range(self) -> Option<(i64, i64)> {
        match self {
            Self::Fg | Self::Bg | Self::Border | Self::Shape => None,
            Self::BorderWidth => Some((0, 8)),
            Self::Radius => Some((0, 32)),
            Self::PadX | Self::PadY | Self::Gap => Some((0, 64)),
            Self::Width | Self::Height => Some((1, 1200)),
            Self::Size => Some((8, 48)),
            Self::Weight => Some((100, 900)),
            Self::Italic | Self::Underline => Some((0, 1)),
            Self::Opacity => Some((30, 100)),
            Self::Spacing => Some((0, 40)),
            Self::MotionMs => Some((0, 600)),
        }
    }
}

const FACE: &[Prop] = &[
    Prop::Fg,
    Prop::Bg,
    Prop::Weight,
    Prop::Italic,
    Prop::Underline,
];
const FILL: &[Prop] = &[Prop::Bg, Prop::Border, Prop::BorderWidth, Prop::Radius];
const LABEL: &[Prop] = &[
    Prop::Fg,
    Prop::Bg,
    Prop::Border,
    Prop::BorderWidth,
    Prop::Radius,
    Prop::PadX,
    Prop::Size,
    Prop::Weight,
    Prop::Italic,
];
const BAR: &[Prop] = &[
    Prop::Fg,
    Prop::Bg,
    Prop::Border,
    Prop::BorderWidth,
    Prop::PadX,
    Prop::Gap,
    Prop::Height,
    Prop::Size,
    Prop::Weight,
];
const CARD: &[Prop] = &[
    Prop::Fg,
    Prop::Bg,
    Prop::Border,
    Prop::BorderWidth,
    Prop::Radius,
    Prop::PadX,
    Prop::PadY,
    Prop::Gap,
    Prop::Width,
    Prop::Size,
    Prop::Opacity,
    Prop::MotionMs,
];
const ROW: &[Prop] = &[
    Prop::Fg,
    Prop::Bg,
    Prop::Border,
    Prop::BorderWidth,
    Prop::Radius,
    Prop::PadX,
    Prop::Gap,
    Prop::Height,
    Prop::Size,
    Prop::Weight,
    Prop::Italic,
];
/// A row whose list has columns.
const COLUMN: &[Prop] = &[
    Prop::Fg,
    Prop::Bg,
    Prop::Border,
    Prop::BorderWidth,
    Prop::Radius,
    Prop::PadX,
    Prop::Gap,
    Prop::Width,
    Prop::Height,
    Prop::Size,
    Prop::Weight,
    Prop::Italic,
];
const CONTROL: &[PartState] = &[PartState::Hover, PartState::Pressed, PartState::Selected];
const MODES: &[PartState] = &[
    PartState::Normal,
    PartState::Insert,
    PartState::Select,
    PartState::Inactive,
];

impl Part {
    /// The part whose look this one starts from.
    #[must_use]
    pub const fn parent(self) -> Option<Self> {
        match self {
            Self::Completion
            | Self::Hover
            | Self::WhichKey
            | Self::Palette
            | Self::Prompt
            | Self::ContextMenu
            | Self::Toast => Some(Self::Popup),
            Self::CompletionRow | Self::WhichKeyRow | Self::PaletteRow | Self::ContextMenuRow => {
                Some(Self::PopupRow)
            }
            Self::PaletteInput => Some(Self::Input),
            _ => None,
        }
    }

    /// What a rule for this part may change. Everything else is refused, so a rule never
    /// does nothing.
    #[must_use]
    pub const fn props(self) -> &'static [Prop] {
        match self {
            Self::Editor => &[Prop::Fg, Prop::Bg],
            Self::Text => &[Prop::PadX, Prop::Spacing],
            Self::CurrentLine | Self::Selection | Self::Bracket => FILL,
            Self::SearchMatch => &[
                Prop::Fg,
                Prop::Bg,
                Prop::Border,
                Prop::BorderWidth,
                Prop::Radius,
            ],
            Self::Caret => &[
                Prop::Fg,
                Prop::Bg,
                Prop::Radius,
                Prop::Width,
                Prop::Opacity,
                Prop::Shape,
                Prop::MotionMs,
            ],
            Self::Gutter => &[
                Prop::Fg,
                Prop::Bg,
                Prop::Border,
                Prop::BorderWidth,
                Prop::Width,
                Prop::PadX,
                Prop::Size,
                Prop::Weight,
            ],
            Self::IndentGuide => &[Prop::Bg, Prop::Width],
            Self::Ruler => &[Prop::Bg, Prop::Width],
            Self::Prose => &[Prop::Fg, Prop::Width, Prop::PadX, Prop::Size],
            Self::Pane => &[
                Prop::Bg,
                Prop::Border,
                Prop::BorderWidth,
                Prop::Radius,
                Prop::Gap,
            ],
            Self::Divider => &[Prop::Bg, Prop::Width],
            Self::Toolbar | Self::Tabs | Self::Breadcrumb | Self::Status | Self::CommandLine => BAR,
            Self::Sidebar => &[
                Prop::Fg,
                Prop::Bg,
                Prop::Border,
                Prop::BorderWidth,
                Prop::PadX,
                Prop::Gap,
            ],
            Self::StatusMode | Self::StatusItem | Self::PanelTitle | Self::Badge | Self::Key => {
                LABEL
            }
            Self::Terminal => &[Prop::Fg, Prop::Bg, Prop::PadX, Prop::PadY],
            Self::Panel
            | Self::Popup
            | Self::Completion
            | Self::Hover
            | Self::WhichKey
            | Self::Palette
            | Self::Prompt
            | Self::ContextMenu
            | Self::Toast => CARD,
            Self::Tab
            | Self::PanelRow
            | Self::Button
            | Self::Input
            | Self::PopupRow
            | Self::CompletionRow
            | Self::PaletteRow
            | Self::PaletteInput
            | Self::ContextMenuRow => ROW,
            Self::WhichKeyRow => COLUMN,
            Self::PopupMatch
            | Self::PopupDetail
            | Self::SyntaxKeyword
            | Self::SyntaxType
            | Self::SyntaxFunction
            | Self::SyntaxString
            | Self::SyntaxComment
            | Self::SyntaxNumber
            | Self::SyntaxMacro
            | Self::SyntaxAttribute
            | Self::SyntaxOperator
            | Self::Heading1
            | Self::Heading2
            | Self::Heading3
            | Self::Heading4
            | Self::Bold
            | Self::Italic
            | Self::InlineCode
            | Self::Quote
            | Self::Link
            | Self::Tag
            | Self::MarkupDim
            | Self::DiffAdded
            | Self::DiffRemoved
            | Self::DiffChanged
            | Self::Error
            | Self::Warning
            | Self::Info
            | Self::Hint => FACE,
        }
    }

    /// The states a rule for this part may name.
    #[must_use]
    pub const fn states(self) -> &'static [PartState] {
        match self {
            Self::Caret | Self::StatusMode => MODES,
            Self::Gutter | Self::IndentGuide => &[PartState::Selected, PartState::Inactive],
            Self::Editor | Self::Selection | Self::CurrentLine | Self::Pane => {
                &[PartState::Focused, PartState::Inactive]
            }
            Self::Divider => &[PartState::Hover, PartState::Pressed],
            Self::Tab => &[
                PartState::Hover,
                PartState::Pressed,
                PartState::Selected,
                PartState::Inactive,
            ],
            Self::StatusItem
            | Self::PanelRow
            | Self::Button
            | Self::PopupRow
            | Self::CompletionRow
            | Self::WhichKeyRow
            | Self::PaletteRow
            | Self::ContextMenuRow => CONTROL,
            Self::Input | Self::PaletteInput => &[PartState::Hover, PartState::Focused],
            Self::SearchMatch | Self::PopupMatch | Self::PopupDetail => &[PartState::Selected],
            _ => &[],
        }
    }
}

/// Every part with its states and properties, then the properties, tokens and colours, as
/// plain text for people and agents. `query` narrows it to parts whose id contains it.
#[must_use]
pub fn style_reference(query: &str) -> String {
    use fmt::Write as _;
    let mut out = String::new();
    for part in Part::ALL.iter().filter(|p| p.id().contains(query)) {
        let _ = write!(out, "{}: {}", part.id(), part.doc());
        if let Some(parent) = part.parent() {
            let _ = write!(out, " Starts from {}.", parent.id());
        }
        let _ = write!(out, "\n  changes: {}", list(part.props(), Prop::id));
        if !part.states().is_empty() {
            let _ = write!(out, "\n  states: {}", list(part.states(), PartState::id));
        }
        out.push('\n');
    }
    if out.is_empty() {
        return out;
    }
    out.push_str("\nProperties:\n");
    for prop in Prop::ALL {
        let _ = writeln!(out, "{}: {}", prop.id(), prop.doc());
    }
    let _ = write!(
        out,
        "\nCaret shapes: {}\nTheme colours, as tokens or \"$name\": {}\n",
        list(Shape::ALL, Shape::id),
        THEME_TOKENS.join(", ")
    );
    out
}

/// Why a sheet was refused. The text names the rule and the fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleError(pub String);

impl fmt::Display for StyleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StyleError {}

/// A colour as a rule writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorRef<'a> {
    Value(Rgba),
    Token { name: &'a str, percent: u8 },
}

fn token_name(name: &str) -> bool {
    name.len() <= 48
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn check_token_name(name: &str) -> Result<(), StyleError> {
    if token_name(name) {
        return Ok(());
    }
    Err(StyleError(format!(
        "`{name}` is no token name; use lowercase letters, digits and `_`"
    )))
}

fn color_ref(text: &str) -> Option<ColorRef<'_>> {
    let Some(token) = text.strip_prefix('$') else {
        return Rgba::parse(text).map(ColorRef::Value);
    };
    let (name, percent) = match token.split_once('/') {
        Some((name, percent)) => (name, percent.parse().ok().filter(|p| *p <= 100)?),
        None => (token, 100),
    };
    token_name(name).then_some(ColorRef::Token { name, percent })
}

/// Up to three of `names` that `asked` may have meant, the closest first.
pub fn closest_names<'a>(asked: &str, names: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let asked = asked.to_lowercase();
    let count = asked.chars().count();
    // Shorter ones are in too many names, and a long one is no typing mistake.
    if !(3..=64).contains(&count) {
        return Vec::new();
    }
    let mut near: Vec<(usize, &str)> = names
        .into_iter()
        .map(|name| (distance(&asked, name), name))
        .filter(|(far, name)| {
            name.contains(&asked) || asked.contains(name) || *far <= (count / 3).min(4)
        })
        .collect();
    near.sort_by_key(|(far, _)| *far);
    near.into_iter().take(3).map(|(_, name)| name).collect()
}

/// How many letters to add, drop or replace to turn `a` into `b`.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut before = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let replaced = before + usize::from(x != *y);
            before = row[j + 1];
            row[j + 1] = replaced.min(before + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// That no part is called `asked`, with the names that come closest.
#[must_use]
pub fn no_such_part(asked: &str) -> String {
    let close = closest_names(asked, Part::ALL.iter().map(|part| part.id()));
    if close.is_empty() {
        return format!("there is no part `{asked}`; `zeile live api style` lists all of them");
    }
    format!(
        "there is no part `{asked}`; close names are `{}` (`zeile live api style` lists all)",
        close.join("`, `")
    )
}

fn list<T: Copy>(items: &[T], id: impl Fn(T) -> &'static str) -> String {
    items.iter().map(|i| id(*i)).collect::<Vec<_>>().join(", ")
}

impl StyleRule {
    /// The colour, number or name a rule sets for `prop`, as text. `None` leaves it alone.
    #[must_use]
    pub fn get(&self, prop: Prop) -> Option<String> {
        match prop {
            Prop::Fg | Prop::Bg | Prop::Border | Prop::Shape => {
                let text = self.text(prop);
                (!text.is_empty()).then(|| text.to_owned())
            }
            _ => self.number(prop).map(|n| n.to_string()),
        }
    }

    fn text(&self, prop: Prop) -> &str {
        match prop {
            Prop::Fg => &self.fg,
            Prop::Bg => &self.bg,
            Prop::Border => &self.border,
            Prop::Shape => &self.shape,
            _ => "",
        }
    }

    const fn number(&self, prop: Prop) -> Option<i64> {
        let value = match prop {
            Prop::Fg | Prop::Bg | Prop::Border | Prop::Shape => -1,
            Prop::BorderWidth => self.border_width,
            Prop::Radius => self.radius,
            Prop::PadX => self.pad_x,
            Prop::PadY => self.pad_y,
            Prop::Gap => self.gap,
            Prop::Width => self.width,
            Prop::Height => self.height,
            Prop::Size => self.size,
            Prop::Weight => self.weight,
            Prop::Italic => self.italic,
            Prop::Underline => self.underline,
            Prop::Opacity => self.opacity,
            Prop::Spacing => self.spacing,
            Prop::MotionMs => self.motion_ms,
        };
        if value == -1 { None } else { Some(value) }
    }

    /// Set `prop` from text as [`Self::get`] returns it. `None` leaves the property alone
    /// again. Fails when the text is no number for a property that wants one.
    pub fn set(&mut self, prop: Prop, value: Option<&str>) -> Result<(), StyleError> {
        self.clear.retain(|name| name != prop.id());
        let number = || match value {
            None => Ok(-1),
            Some(text) => text.trim().parse::<i64>().map_err(|_| {
                StyleError(format!(
                    "`{}` wants a whole number, not `{text}`",
                    prop.id()
                ))
            }),
        };
        let text = || value.unwrap_or_default().trim().to_owned();
        match prop {
            Prop::Fg => self.fg = text(),
            Prop::Bg => self.bg = text(),
            Prop::Border => self.border = text(),
            Prop::Shape => self.shape = text(),
            Prop::BorderWidth => self.border_width = number()?,
            Prop::Radius => self.radius = number()?,
            Prop::PadX => self.pad_x = number()?,
            Prop::PadY => self.pad_y = number()?,
            Prop::Gap => self.gap = number()?,
            Prop::Width => self.width = number()?,
            Prop::Height => self.height = number()?,
            Prop::Size => self.size = number()?,
            Prop::Weight => self.weight = number()?,
            Prop::Italic => self.italic = number()?,
            Prop::Underline => self.underline = number()?,
            Prop::Opacity => self.opacity = number()?,
            Prop::Spacing => self.spacing = number()?,
            Prop::MotionMs => self.motion_ms = number()?,
        }
        Ok(())
    }

    /// Make this rule of a patch take `prop` back.
    pub fn take_back(&mut self, prop: Prop) {
        // Taking a value away always works.
        let _ = self.set(prop, None);
        self.clear.push(prop.id().to_owned());
    }

    /// Whether the rule only names a part and a state. In a patch that takes back everything
    /// set there.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.clear.is_empty() && Prop::ALL.iter().all(|p| self.get(*p).is_none())
    }

    fn target(&self) -> Result<(Part, Option<PartState>), StyleError> {
        let part = Part::from_id(&self.part).ok_or_else(|| StyleError(no_such_part(&self.part)))?;
        if self.state.is_empty() {
            return Ok((part, None));
        }
        match PartState::from_id(&self.state).filter(|s| part.states().contains(s)) {
            Some(state) => Ok((part, Some(state))),
            None if part.states().is_empty() => Err(StyleError(format!(
                "`{}` has no states, so leave out `{}`",
                self.part, self.state
            ))),
            None => Err(StyleError(format!(
                "`{}` has no state `{}`; choose one of: {}",
                self.part,
                self.state,
                list(part.states(), PartState::id)
            ))),
        }
    }

    /// Check the names and ranges of one rule.
    pub fn validate(&self) -> Result<(), StyleError> {
        let (part, _) = self.target()?;
        let missing = |name: &&String| {
            let prop = Prop::from_id(name);
            !prop.is_some_and(|prop| part.props().contains(&prop))
        };
        if let Some(name) = self.clear.iter().find(missing) {
            return Err(StyleError(format!(
                "`{}`: there is no `{name}` to take back; choose from: {}",
                self.part,
                list(part.props(), Prop::id)
            )));
        }
        for prop in Prop::ALL {
            let (text, number) = (self.text(*prop), self.number(*prop));
            if text.is_empty() && number.is_none() {
                continue;
            }
            let refuse = |why: String| Err(StyleError(format!("`{}`: {why}", self.part)));
            if !part.props().contains(prop) {
                return refuse(format!(
                    "`{}` does nothing here; choose from: {}",
                    prop.id(),
                    list(part.props(), Prop::id)
                ));
            }
            match (prop.range(), number) {
                (Some((min, max)), Some(n)) if !(min..=max).contains(&n) => {
                    return refuse(format!("`{}` is {n}; use {min} to {max}", prop.id()));
                }
                (None, _) if *prop == Prop::Shape => {
                    if Shape::from_id(text).is_none() {
                        return refuse(format!(
                            "there is no shape `{text}`; choose one of: {}",
                            list(Shape::ALL, Shape::id)
                        ));
                    }
                }
                (None, _) if color_ref(text).is_none() => {
                    return refuse(format!(
                        "`{}` is `{text}`; write #RRGGBB, #RRGGBBAA, $token or $token/40",
                        prop.id()
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Take over every property `other` sets.
    pub fn absorb(&mut self, other: &Self) {
        for prop in Prop::ALL {
            if let Some(value) = other.get(*prop) {
                // The value came from a rule, so it always fits.
                let _ = self.set(*prop, Some(&value));
            }
        }
    }
}

impl StyleSheet {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty() && self.rules.is_empty()
    }

    /// Check every name, colour, number and token of this sheet. A token may refer to one
    /// that another layer defines, so an unknown name only fails in [`StyleTable::resolve`].
    pub fn validate(&self) -> Result<(), StyleError> {
        if self.rules.len() > MAX_STYLE_RULES || self.tokens.len() > MAX_STYLE_TOKENS {
            return Err(StyleError(format!(
                "a style holds up to {MAX_STYLE_RULES} rules and {MAX_STYLE_TOKENS} tokens"
            )));
        }
        for (name, value) in &self.tokens {
            self.check_token(name, value)?;
        }
        self.rules.iter().try_for_each(StyleRule::validate)
    }

    /// As [`Self::validate`], for a sheet meant for [`Self::patch`]. What it takes back counts
    /// too: a name that cannot exist is a mistake there as well.
    pub fn validate_patch(&self) -> Result<(), StyleError> {
        for (name, value) in &self.tokens {
            if value.is_empty() {
                check_token_name(name)?;
            } else {
                self.check_token(name, value)?;
            }
        }
        self.rules.iter().try_for_each(StyleRule::validate)
    }

    fn check_token(&self, name: &str, value: &str) -> Result<(), StyleError> {
        check_token_name(name)?;
        if color_ref(value).is_none() {
            return Err(StyleError(format!(
                "token `{name}` is `{value}`; write #RRGGBB, #RRGGBBAA, $token or $token/40"
            )));
        }
        self.follow(name)
    }

    /// Fails when `name` leads back to itself.
    fn follow(&self, name: &str) -> Result<(), StyleError> {
        let mut at = name;
        for _ in 0..MAX_TOKEN_DEPTH {
            match self.tokens.get(at).and_then(|v| color_ref(v)) {
                // A theme colour in terms of itself means the value of the theme.
                Some(ColorRef::Token { name: next, .. }) if next != at => at = next,
                Some(ColorRef::Token { .. }) if !THEME_TOKENS.contains(&at) => break,
                _ => return Ok(()),
            }
        }
        Err(StyleError(format!("token `{name}` leads back to itself")))
    }

    /// Fold `patch` in: tokens and rules replace those with the same name, part and state
    /// property by property. An empty token value and a rule without properties remove what
    /// they name, and [`StyleRule::clear`] removes single properties before the rule sets its
    /// own.
    pub fn patch(&mut self, patch: &Self) {
        for (name, value) in &patch.tokens {
            if value.is_empty() {
                self.tokens.remove(name);
            } else {
                self.tokens.insert(name.clone(), value.clone());
            }
        }
        for rule in &patch.rules {
            let same = |r: &StyleRule| r.part == rule.part && r.state == rule.state;
            if rule.is_empty() {
                self.rules.retain(|r| !same(r));
                continue;
            }
            let taken_back = rule.clear.iter().filter_map(|name| Prop::from_id(name));
            for prop in taken_back {
                for held in self.rules.iter_mut().filter(|r| same(r)) {
                    // Taking a value away always works.
                    let _ = held.set(prop, None);
                }
            }
            if let Some(held) = self.rules.iter_mut().rev().find(|r| same(r)) {
                held.absorb(rule);
            } else {
                self.rules.push(StyleRule {
                    clear: Vec::new(),
                    ..rule.clone()
                });
            }
            if !rule.clear.is_empty() {
                self.rules.retain(|r| !same(r) || !r.is_empty());
            }
        }
    }
}

/// The finished look of one part in one state. `None` keeps the built-in look.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PartStyle {
    pub fg: Option<Rgba>,
    pub bg: Option<Rgba>,
    pub border: Option<Rgba>,
    pub border_width: Option<u16>,
    pub radius: Option<u16>,
    pub pad_x: Option<u16>,
    pub pad_y: Option<u16>,
    pub gap: Option<u16>,
    pub width: Option<u16>,
    pub height: Option<u16>,
    pub size: Option<u16>,
    pub weight: Option<u16>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub opacity: Option<u8>,
    pub spacing: Option<u16>,
    pub shape: Option<Shape>,
    pub motion_ms: Option<u16>,
}

impl PartStyle {
    /// Nothing changed.
    pub const PLAIN: Self = Self {
        fg: None,
        bg: None,
        border: None,
        border_width: None,
        radius: None,
        pad_x: None,
        pad_y: None,
        gap: None,
        width: None,
        height: None,
        size: None,
        weight: None,
        italic: None,
        underline: None,
        opacity: None,
        spacing: None,
        shape: None,
        motion_ms: None,
    };

    fn apply(&mut self, rule: &StyleRule, color: &dyn Fn(&str) -> Option<Rgba>) {
        for prop in Prop::ALL {
            let text = self::StyleRule::text(rule, *prop);
            let number = rule.number(*prop).and_then(|n| u16::try_from(n).ok());
            if text.is_empty() && number.is_none() {
                continue;
            }
            match prop {
                Prop::Fg => self.fg = color(text).or(self.fg),
                Prop::Bg => self.bg = color(text).or(self.bg),
                Prop::Border => self.border = color(text).or(self.border),
                Prop::Shape => self.shape = Shape::from_id(text).or(self.shape),
                Prop::BorderWidth => self.border_width = number,
                Prop::Radius => self.radius = number,
                Prop::PadX => self.pad_x = number,
                Prop::PadY => self.pad_y = number,
                Prop::Gap => self.gap = number,
                Prop::Width => self.width = number,
                Prop::Height => self.height = number,
                Prop::Size => self.size = number,
                Prop::Weight => self.weight = number,
                Prop::Italic => self.italic = number.map(|n| n != 0),
                Prop::Underline => self.underline = number.map(|n| n != 0),
                Prop::Opacity => self.opacity = number.and_then(|n| u8::try_from(n).ok()),
                Prop::Spacing => self.spacing = number,
                Prop::MotionMs => self.motion_ms = number,
            }
        }
    }
}

const STATES: usize = PartState::ALL.len() + 1;

const fn slot(part: Part, state: Option<PartState>) -> usize {
    let state = match state {
        None => 0,
        Some(state) => state as usize + 1,
    };
    part as usize * STATES + state
}

/// Colours the tokens of `layers` end up with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenTable(BTreeMap<String, Rgba>);

impl TokenTable {
    /// `theme` answers the active theme's own colour for a [`THEME_TOKENS`] name. Returns
    /// the tokens that could not be resolved as errors, and leaves them out.
    pub fn resolve(
        layers: &[&StyleSheet],
        theme: &dyn Fn(&str) -> Option<Rgba>,
    ) -> (Self, Vec<StyleError>) {
        let value = |name: &str| layers.iter().rev().find_map(|l| l.tokens.get(name));
        let look = |name: &str| -> Option<Rgba> {
            let (mut at, mut fade) = (name, 100_u8);
            for _ in 0..=MAX_TOKEN_DEPTH {
                let fallback = || theme(at).map(|c| c.faded(fade));
                match value(at).map(|text| color_ref(text)) {
                    None => return fallback(),
                    Some(None) => return None,
                    Some(Some(ColorRef::Value(color))) => return Some(color.faded(fade)),
                    Some(Some(ColorRef::Token { name, percent })) => {
                        let both = u16::from(fade) * u16::from(percent) / 100;
                        fade = u8::try_from(both).unwrap_or(100);
                        if name == at {
                            return theme(at).map(|c| c.faded(fade));
                        }
                        at = name;
                    }
                }
            }
            None
        };
        let names: BTreeSet<&String> = layers.iter().flat_map(|l| l.tokens.keys()).collect();
        let (mut table, mut errors) = (Self::default(), Vec::new());
        for name in names {
            match look(name) {
                Some(color) => {
                    table.0.insert(name.clone(), color);
                }
                None => errors.push(StyleError(format!(
                    "token `{name}` refers to a colour that does not exist"
                ))),
            }
        }
        (table, errors)
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<Rgba> {
        self.0.get(name).copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Rgba)> {
        self.0.iter().map(|(name, color)| (name.as_str(), *color))
    }
}

/// Every part in every state, finished. Looking one up is an array index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleTable {
    styles: Vec<PartStyle>,
    touched: Vec<bool>,
}

impl Default for StyleTable {
    fn default() -> Self {
        Self {
            styles: vec![PartStyle::PLAIN; Part::ALL.len() * STATES],
            touched: vec![false; Part::ALL.len()],
        }
    }
}

/// Where a finished value came from, for the inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleSource {
    pub prop: Prop,
    /// As the rule wrote it.
    pub value: String,
    /// Index into the layers.
    pub layer: usize,
    /// Index into that layer's rules.
    pub rule: usize,
    /// The part and state the winning rule names. They differ from what was asked for when
    /// the value is inherited.
    pub part: Part,
    pub state: Option<PartState>,
}

/// The rules that reach `part` in `state`, from weakest to strongest.
fn cascade(
    part: Part,
    state: Option<PartState>,
) -> impl Iterator<Item = (Part, Option<PartState>)> {
    let parent = part.parent();
    [
        parent.map(|p| (p, None)),
        Some((part, None)),
        state.and(parent).map(|p| (p, state)),
        state.map(|_| (part, state)),
    ]
    .into_iter()
    .flatten()
}

impl StyleTable {
    /// Take every rule off `part`.
    pub fn clear(&mut self, part: Part) {
        let first = slot(part, None);
        self.styles[first..first + STATES].fill(PartStyle::PLAIN);
        self.touched[part as usize] = false;
    }

    /// Stack `layers`, weakest first. `color` answers a token by name, normally from
    /// [`TokenTable`] and then the theme. A rule with an unknown token keeps its other
    /// properties and is reported.
    pub fn resolve(
        layers: &[&StyleSheet],
        color: &dyn Fn(&str) -> Option<Rgba>,
    ) -> (Self, Vec<StyleError>) {
        let mut table = Self::default();
        let mut errors = Vec::new();
        let mut rules: BTreeMap<usize, Vec<&StyleRule>> = BTreeMap::new();
        let paint = |text: &str| match color_ref(text)? {
            ColorRef::Value(color) => Some(color),
            ColorRef::Token { name, percent } => color(name).map(|c| c.faded(percent)),
        };
        for rule in layers.iter().flat_map(|l| &l.rules) {
            match rule.target() {
                Ok((part, state)) => rules.entry(slot(part, state)).or_default().push(rule),
                Err(error) => errors.push(error),
            }
            for prop in [Prop::Fg, Prop::Bg, Prop::Border] {
                let text = rule.text(prop);
                if !text.is_empty() && paint(text).is_none() {
                    errors.push(StyleError(format!(
                        "`{}`: `{}` is `{text}`, which does not exist",
                        rule.part,
                        prop.id()
                    )));
                }
            }
        }
        if rules.is_empty() {
            return (table, errors);
        }
        for part in Part::ALL {
            let states = part.states();
            for state in std::iter::once(None).chain(states.iter().copied().map(Some)) {
                let style = &mut table.styles[slot(*part, state)];
                for (part, state) in cascade(*part, state) {
                    for rule in rules.get(&slot(part, state)).into_iter().flatten() {
                        style.apply(rule, &paint);
                    }
                }
                table.touched[*part as usize] |= *style != PartStyle::PLAIN;
            }
            // Mirror the resting look into unsupported state slots so `get` is a single index.
            let resting = table.styles[slot(*part, None)];
            if resting != PartStyle::PLAIN {
                for state in PartState::ALL {
                    if !states.contains(state) {
                        table.styles[slot(*part, Some(*state))] = resting;
                    }
                }
            }
        }
        (table, errors)
    }

    /// The look of `part` in `state`. A state the part does not have answers its resting look.
    #[inline]
    #[must_use]
    pub fn get(&self, part: Part, state: Option<PartState>) -> &PartStyle {
        &self.styles[slot(part, state)]
    }

    /// Change every look a rule reaches. A renderer uses it to keep sizes inside its window.
    pub fn adjust(&mut self, mut change: impl FnMut(Part, &mut PartStyle)) {
        for part in Part::ALL.iter().filter(|p| self.touched[**p as usize]) {
            let first = slot(*part, None);
            for style in &mut self.styles[first..first + STATES] {
                change(*part, style);
            }
        }
    }

    /// Whether any rule reaches `part` in any state.
    #[inline]
    #[must_use]
    pub fn touches(&self, part: Part) -> bool {
        self.touched[part as usize]
    }

    /// The winning rule for every property of `part` in `state`. Walks the rules, so it is
    /// for the inspector and never for drawing.
    #[must_use]
    pub fn explain(
        layers: &[&StyleSheet],
        part: Part,
        state: Option<PartState>,
    ) -> Vec<StyleSource> {
        let mut found: BTreeMap<Prop, StyleSource> = BTreeMap::new();
        for (part, state) in cascade(part, state) {
            for (layer, sheet) in layers.iter().enumerate() {
                for (index, rule) in sheet.rules.iter().enumerate() {
                    if rule.target() != Ok((part, state)) {
                        continue;
                    }
                    for prop in Prop::ALL {
                        if let Some(value) = rule.get(*prop) {
                            let source = StyleSource {
                                prop: *prop,
                                value,
                                layer,
                                rule: index,
                                part,
                                state,
                            };
                            found.insert(*prop, source);
                        }
                    }
                }
            }
        }
        found.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(part: &str, state: &str) -> StyleRule {
        StyleRule {
            part: part.to_owned(),
            state: state.to_owned(),
            ..StyleRule::default()
        }
    }

    fn theme(name: &str) -> Option<Rgba> {
        (name == "accent").then(|| Rgba::from_rgb(0x00ff_0000))
    }

    #[test]
    fn a_state_beats_the_resting_look_of_a_later_layer() {
        let selected = StyleSheet {
            rules: vec![StyleRule {
                bg: "$accent/50".into(),
                ..rule("popup.row", "selected")
            }],
            ..StyleSheet::default()
        };
        let resting = StyleSheet {
            rules: vec![StyleRule {
                bg: "#000000".into(),
                radius: 9,
                ..rule("completion.row", "")
            }],
            ..StyleSheet::default()
        };
        let layers = [&selected, &resting];
        let (table, errors) = StyleTable::resolve(&layers, &theme);
        assert_eq!(errors, []);
        let row = table.get(Part::CompletionRow, Some(PartState::Selected));
        assert_eq!(row.bg.map(|c| c.to_string()).as_deref(), Some("#ff00007f"));
        assert_eq!(row.radius, Some(9));
        assert_eq!(
            table.get(Part::CompletionRow, None).bg,
            Some(Rgba::from_rgb(0))
        );
        // A state the part does not declare still answers its resting look.
        assert_eq!(
            table.get(Part::CompletionRow, Some(PartState::Insert)),
            table.get(Part::CompletionRow, None)
        );
        assert!(table.touches(Part::PaletteRow) && !table.touches(Part::Status));

        let sources = StyleTable::explain(&layers, Part::CompletionRow, Some(PartState::Selected));
        let bg = sources.iter().find(|s| s.prop == Prop::Bg).unwrap();
        assert_eq!((bg.layer, bg.part), (0, Part::PopupRow));
    }

    #[test]
    fn a_later_layer_wins_and_tokens_follow_each_other() {
        let layer = |tokens: &[(&str, &str)], fg: &str| StyleSheet {
            tokens: tokens
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            rules: vec![StyleRule {
                fg: fg.to_owned(),
                ..rule("syntax.keyword", "")
            }],
        };
        let below = layer(&[("brand", "$accent"), ("accent", "$accent/50")], "#111111");
        let above = layer(&[("mine", "$brand/50")], "$mine");
        assert_eq!((below.validate(), above.validate()), (Ok(()), Ok(())));
        let layers = [&below, &above];
        let (tokens, errors) = TokenTable::resolve(&layers, &theme);
        assert_eq!(errors, []);
        assert_eq!(tokens.get("mine").map(|c| c.a), Some(63));
        let (table, errors) =
            StyleTable::resolve(&layers, &|name| tokens.get(name).or_else(|| theme(name)));
        assert_eq!(errors, []);
        assert_eq!(table.get(Part::SyntaxKeyword, None).fg, tokens.get("mine"));
    }

    #[test]
    fn mistakes_are_named() {
        let bad = [
            (rule("nowhere", ""), "there is no part `nowhere`"),
            (rule("editor.caret", "hover"), "choose one of: normal"),
            (rule("syntax.type", "hover"), "has no states"),
            (
                StyleRule {
                    radius: 3,
                    ..rule("syntax.type", "")
                },
                "`radius` does nothing here",
            ),
            (
                StyleRule {
                    opacity: 0,
                    ..rule("editor.caret", "")
                },
                "use 30 to 100",
            ),
            (
                StyleRule {
                    width: -2,
                    ..rule("editor.caret", "")
                },
                "use 1 to 1200",
            ),
            (
                StyleRule {
                    fg: "red".into(),
                    ..rule("syntax.type", "")
                },
                "write #RRGGBB",
            ),
            (
                StyleRule {
                    shape: "star".into(),
                    ..rule("editor.caret", "")
                },
                "no shape `star`",
            ),
        ];
        for (rule, text) in bad {
            let error = rule.validate().unwrap_err().to_string();
            assert!(error.contains(text), "{error}");
        }
        let circle = StyleSheet {
            tokens: [("a", "$b"), ("b", "$a")]
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .into(),
            ..StyleSheet::default()
        };
        assert!(circle.validate().is_err());
        let (_, errors) = TokenTable::resolve(&[&circle], &theme);
        assert_eq!(errors.len(), 2);
    }

    #[test]
    fn a_patch_changes_single_properties_and_takes_rules_away() {
        let mut sheet = StyleSheet::default();
        let patch = |rule: StyleRule| StyleSheet {
            rules: vec![rule],
            ..StyleSheet::default()
        };
        sheet.patch(&patch(StyleRule {
            width: 2,
            ..rule("editor.caret", "insert")
        }));
        sheet.patch(&patch(StyleRule {
            shape: "bar".into(),
            ..rule("editor.caret", "insert")
        }));
        assert_eq!((sheet.rules.len(), sheet.rules[0].width), (1, 2));
        assert_eq!(sheet.rules[0].shape, "bar");
        sheet.patch(&patch(rule("editor.caret", "insert")));
        assert!(sheet.is_empty());
    }

    #[test]
    fn a_patch_takes_single_properties_back() {
        let status = |set: &[(Prop, &str)], back: &[Prop]| {
            let mut rule = rule("status", "");
            for (prop, value) in set {
                rule.set(*prop, Some(value)).unwrap();
            }
            for prop in back {
                rule.take_back(*prop);
            }
            assert_eq!(rule.validate(), Ok(()));
            StyleSheet {
                rules: vec![rule],
                ..StyleSheet::default()
            }
        };
        let set = |set| status(set, &[]);
        let mut sheet = set(&[(Prop::Height, "30"), (Prop::Gap, "4")]);
        // As a config may have it: a second rule for the same part.
        sheet
            .rules
            .push(set(&[(Prop::Height, "32")]).rules.remove(0));
        sheet.patch(&status(&[(Prop::Bg, "#112233")], &[Prop::Height]));
        let mut left = set(&[(Prop::Gap, "4")]);
        left.rules
            .push(set(&[(Prop::Bg, "#112233")]).rules.remove(0));
        let mut kept = StyleSheet::default();
        for part in [&left, &sheet] {
            kept.patch(part);
        }
        assert_eq!(
            kept.rules,
            set(&[(Prop::Gap, "4"), (Prop::Bg, "#112233")]).rules
        );

        // The last one takes the rule along, and one that is not there changes nothing.
        sheet.patch(&status(&[], &[Prop::Gap, Prop::Bg]));
        assert!(sheet.is_empty(), "{sheet:?}");
        sheet.patch(&status(&[], &[Prop::Gap]));
        assert!(sheet.is_empty(), "{sheet:?}");
        sheet.patch(&status(&[(Prop::Gap, "5")], &[Prop::Height]));
        assert_eq!(sheet, set(&[(Prop::Gap, "5")]), "no trace of what went");
        // Whatever was said last about a property counts.
        let mut rule = rule("status", "");
        rule.take_back(Prop::Gap);
        rule.set(Prop::Gap, Some("6")).unwrap();
        assert!(rule.clear.is_empty());
    }

    #[test]
    fn what_a_patch_takes_back_is_checked_and_travels() {
        let mut patch = StyleSheet {
            rules: vec![rule("syntax.type", "")],
            ..StyleSheet::default()
        };
        patch.rules[0].take_back(Prop::Fg);
        let line = serde_json::to_string(&patch).unwrap();
        assert!(line.contains(r#""clear":["fg"]"#), "{line}");
        assert_eq!(serde_json::from_str::<StyleSheet>(&line).unwrap(), patch);
        let plain = serde_json::to_string(&rule("status", "")).unwrap();
        assert!(!plain.contains("clear"), "{plain}");

        patch.tokens.insert("brand".into(), String::new());
        assert_eq!(patch.validate_patch(), Ok(()));
        for name in ["height", "colour"] {
            patch.rules[0].clear = vec![name.to_owned()];
            let error = patch.validate_patch().unwrap_err().to_string();
            assert!(error.contains(name) && error.contains("fg, bg"), "{error}");
        }
        for value in ["", "#ff8800"] {
            let tokens = [("bad-name".to_owned(), value.to_owned())].into();
            let patch = StyleSheet {
                tokens,
                ..StyleSheet::default()
            };
            let error = patch.validate_patch().unwrap_err().to_string();
            assert!(error.contains("`bad-name` is no token name"), "{error}");
        }
    }

    #[test]
    fn a_wrong_part_names_the_closest() {
        for (asked, closest) in [
            ("statusbar", "status"),
            ("caret", "editor.caret"),
            ("editor.carret", "editor.caret"),
            ("completion.item", "completion"),
            ("Tooolbar", "toolbar"),
        ] {
            let error = rule(asked, "").validate().unwrap_err().to_string();
            assert!(error.contains(&format!("`{closest}`")), "{error}");
        }
        for asked in ["", "x", "nonexistent"] {
            let error = rule(asked, "").validate().unwrap_err().to_string();
            assert!(error.contains("`zeile live api style` lists all of them"));
            assert!(!error.contains("close names"), "{error}");
        }
    }

    #[test]
    fn every_name_is_unique_and_described() {
        let ids: BTreeSet<_> = Part::ALL.iter().map(|p| p.id()).collect();
        assert_eq!(ids.len(), Part::ALL.len());
        for part in Part::ALL {
            assert!(!part.doc().is_empty() && !part.props().is_empty());
            if let Some(parent) = part.parent() {
                assert_eq!(parent.parent(), None, "one step of inheritance");
            }
        }
        assert_eq!(THEME_TOKENS[THEME_BASE_TOKENS], "chrome");
        assert!(THEME_TOKENS.iter().all(|t| token_name(t)));
    }
}
