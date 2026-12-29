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
//! - [`markdown`]: live Markdown analysis with conceal, reveal, and islands,
//!   including Obsidian `[[wikilinks]]` and `#tags`.
//! - [`org`]: live Org-mode analysis on the same row pipeline, plus outline
//!   fold helpers for Org and Markdown.
//! - [`links`]: wikilink, tag, and link scanners and link-under-cursor lookup.
//! - [`diff`]: `similar`-based word diffs and gutter marks.
//! - [`projection`]: the unified, lazy buffer-to-rows projection, with indent
//!   guides, bracket marks, compact blank rows, and Org badges.
//! - [`ruler`]: bounded overview-ruler marks.
//! - [`themes`]: the built-in palette catalog and WCAG contrast helpers.
#![forbid(unsafe_code)]

mod decorations;
pub mod diff;
pub mod heights;
pub mod links;
pub mod mapping;
pub mod markdown;
pub mod org;
pub mod projection;
pub mod ruler;
mod runs;
pub mod scene;
pub mod themes;

pub use decorations::follow_diagnostics;
pub use diff::{WordDiffChange, WordDiffKind, gutter_marks, word_diff_changes, word_diff_line};
pub use heights::{HeightIndex, ScrollAnchor};
pub use links::{
    MAX_CODE_EMBED_PATH_BYTES, MAX_CODE_EMBED_SYMBOL_BYTES, MarkdownLinkSpan, TagSpan,
    WikiLinkSpan, code_embed_in_line, link_target_at, markdown_links_in_line, tags_in_line,
    wikilink_at, wikilinks_in_line,
};
pub use mapping::LineDisplayMap;
pub use markdown::{
    MarkdownAnalysis, MarkdownBlock, MarkdownBlockKind, MarkdownLine, MarkdownOptions,
    ParsedMarkdown, Touch, analyze_markdown, analyze_parsed_markdown, heading_scale,
    markdown_row_estimates, parse_markdown_document,
};
pub use org::{
    CalendarDate, FoldRange, OrgHeading, OrgTag, OrgTimestamp, OutlineSyntax, ParsedOrg,
    RelativeDay, all_heading_fold_ranges, analyze_org, analyze_parsed_org, heading_fold_ranges,
    org_heading_scale, org_line_badges, org_row_estimates, org_subtree_range, org_tags_in_line,
    org_timestamps_in_line, org_todo_face, outline_heading_levels, parse_org_document,
    subtree_range,
};
pub use projection::{
    BufferDecorations, DEFAULT_INDENT_WIDTH, PluginProjection, Projection, ProjectionOptions,
};
pub use ruler::{RulerMark, RulerMarkKind, RulerSources, collect_ruler_marks};
pub use scene::{
    BadgeKind, BgKind, COMPACT_BLANK_SCALE, ConcealRange, DiagSeverity, DisplayFace, GutterMark,
    InlineDiagnostic, IslandKind, MAX_INDENT_LEVELS, RowBadge, RowCaret, RowKind, RowSelection,
    RowSpec, StyledRun, UnderlineKind, ceil_char_boundary, floor_char_boundary, normalize_conceal,
};
pub use themes::{
    ThemeCatalog, ThemePalette, builtin_theme_by_name, builtin_themes, contrast_ratio,
    parse_hex_rgb, relative_luminance, resolve_theme_alias,
};
