//! Fixed layout metrics shared by the views and the row cache.

/// Code font size in points.
pub(crate) const CODE_FONT: f32 = 13.5;
/// Height of a Code, raw, or generated row. Fixed so `virtual_row_heights` is exact.
pub(crate) const LINE_H: f32 = 22.0;
/// Approximate advance of one monospace column (pointer mapping, hanging indents).
pub(crate) const CHAR_W: f32 = CODE_FONT * 0.6;
/// Body font size of rich Markdown.
pub(crate) const MD_FONT: f32 = 15.5;
/// Base line height of rich Markdown, used for row estimates.
pub(crate) const MD_LINE_H: f32 = 27.0;
/// Width of the line-number column.
pub(crate) const GUTTER_W: f32 = 52.0;
/// Width of the git change bar plus its margin.
pub(crate) const MARK_W: f32 = 10.0;
/// Width of the fold and diagnostic column after the line numbers.
pub(crate) const FOLD_W: f32 = 12.0;
/// Gap between the line numbers and the text (the fold column included).
pub(crate) const TEXT_GAP: f32 = 14.0;
/// Horizontal padding of rich Markdown rows.
pub(crate) const MD_PAD_X: f32 = 36.0;
/// Width of the sidebar rail (its view-switcher strip included).
pub(crate) const SIDEBAR_W: f32 = 316.0;
/// Height of the top command strip.
pub(crate) const STRIP_H: f32 = 34.0;
/// Height of a pane's tab strip.
pub(crate) const TAB_H: f32 = 32.0;
/// Height of a pane's breadcrumb.
pub(crate) const CRUMB_H: f32 = 22.0;
/// Height of the status line.
pub(crate) const STATUS_H: f32 = 24.0;
/// Width of a pane's overview ruler.
pub(crate) const RULER_W: f32 = 10.0;
/// Hit area of a split divider (it draws as a 1pt hairline).
pub(crate) const DIVIDER_HIT: f32 = 6.0;
/// Rich prose never runs wider than about 72 characters.
pub(crate) const PROSE_MAX_W: f32 = 720.0;
/// Deepest indent guide drawn.
pub(crate) const MAX_GUIDES: u8 = 12;
/// Default height of the terminal drawer, and its drag limits.
pub(crate) const DRAWER_MIN_H: f32 = 120.0;
pub(crate) const DRAWER_MAX_H: f32 = 640.0;
/// The palette shows its preview pane only in windows at least this wide.
pub(crate) const PREVIEW_MIN_WINDOW_W: f32 = 960.0;
/// Width of the theme picker sheet.
pub(crate) const THEME_SHEET_W: f32 = 420.0;
/// Left edge of code text inside a row.
pub(crate) const CODE_TEXT_X: f32 = MARK_W + GUTTER_W + TEXT_GAP;
/// Rows kept visible between the caret and the top or bottom of a pane (scrolloff).
pub(crate) const SCROLLOFF_ROWS: usize = 3;
/// Mermaid diagrams never get narrower than this.
pub(crate) const MERMAID_MIN_W: f32 = 320.0;
/// Mermaid diagrams never get wider than this.
pub(crate) const MERMAID_MAX_W: f32 = 740.0;
/// Left edge of code text in zen mode, where the gutter is hidden.
pub(crate) const ZEN_TEXT_X: f32 = 28.0;
/// Narrowest and widest zen text column.
pub(crate) const ZEN_MIN_W: f32 = 560.0;
pub(crate) const ZEN_MAX_W: f32 = 1100.0;
