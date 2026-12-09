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
/// Gap between the line numbers and the text.
pub(crate) const TEXT_GAP: f32 = 14.0;
/// Horizontal padding of rich Markdown rows.
pub(crate) const MD_PAD_X: f32 = 36.0;
/// Width of the plugin sidebar.
pub(crate) const SIDEBAR_W: f32 = 300.0;
