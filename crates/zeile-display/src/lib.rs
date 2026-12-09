//! Source-to-display projections, conceal ranges, islands, measured height
//! indices, and plain Scene/RowSpec output.
//!
//! This crate is UI-agnostic: it never imports `rune`, and every type it hands
//! out is plain data. Offsets are UTF-8 bytes; row-level offsets are relative
//! to the row's authored text.
//!
//! - [`scene`]: faces, runs, conceal ranges, islands, and [`RowSpec`].
//! - [`mapping`]: exact display-to-source mapping across conceal ranges.
//! - [`heights`]: Fenwick-backed row heights and scroll anchors.
//! - [`markdown`]: live Markdown analysis with conceal, reveal, and islands.
//! - [`diff`]: `similar`-based word diffs and gutter marks.
//! - [`projection`]: the unified, lazy buffer-to-rows projection.
//! - [`themes`]: the built-in palette catalog and WCAG contrast helpers.
#![forbid(unsafe_code)]

pub mod diff;
pub mod heights;
pub mod mapping;
pub mod markdown;
pub mod projection;
mod runs;
pub mod scene;
pub mod themes;

pub use diff::{WordDiffChange, WordDiffKind, gutter_marks, word_diff_changes, word_diff_line};
pub use heights::{HeightIndex, ScrollAnchor};
pub use mapping::LineDisplayMap;
pub use markdown::{
    MarkdownAnalysis, MarkdownBlock, MarkdownBlockKind, MarkdownLine, MarkdownOptions,
    ParsedMarkdown, Touch, analyze_markdown, analyze_parsed_markdown, heading_scale,
    markdown_row_estimates, parse_markdown_document,
};
pub use projection::{BufferDecorations, Projection, ProjectionOptions};
pub use scene::{
    BgKind, ConcealRange, DiagSeverity, DisplayFace, GutterMark, InlineDiagnostic, IslandKind,
    RowCaret, RowKind, RowSelection, RowSpec, StyledRun, UnderlineKind, ceil_char_boundary,
    floor_char_boundary, normalize_conceal,
};
pub use themes::{
    ThemeCatalog, ThemePalette, builtin_theme_by_name, builtin_themes, contrast_ratio,
    parse_hex_rgb, relative_luminance, resolve_theme_alias,
};
