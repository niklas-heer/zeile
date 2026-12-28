//! Conversions between service, plugin, and display types.

use std::collections::BTreeMap;
use std::path::Path;

use zeile_core::{ByteOffset, Edit};
use zeile_core::{DocumentText, GeneratedLine, LanguageId, LineIdx, TextFaceSpan, Utf16Pos};
use zeile_display::{DiagSeverity, DisplayFace, GutterMark, InlineDiagnostic};
use zeile_protocol::{
    DiagnosticInfo, DiagnosticSeverity, Face, GenLine, GitFileStatus, GitStatusEntry,
};
use zeile_services::{
    GitStatusItem, GutterChange, LspDiagnosticItem, LspTextEdit, SyntaxTokenKind,
    fuzzy_match_with_indices,
};

/// The display face of a syntax token; `None` for plain text.
#[must_use]
pub const fn token_face(kind: SyntaxTokenKind) -> Option<DisplayFace> {
    Some(match kind {
        SyntaxTokenKind::Plain => return None,
        SyntaxTokenKind::Keyword => DisplayFace::Keyword,
        SyntaxTokenKind::Type => DisplayFace::Type,
        SyntaxTokenKind::Function => DisplayFace::Function,
        SyntaxTokenKind::String => DisplayFace::String,
        SyntaxTokenKind::Comment => DisplayFace::Comment,
        SyntaxTokenKind::Number => DisplayFace::Number,
        SyntaxTokenKind::Macro => DisplayFace::Macro,
        SyntaxTokenKind::Attribute => DisplayFace::Attribute,
        SyntaxTokenKind::Operator => DisplayFace::Operator,
    })
}

/// The Helix-style theme scope for a plugin face; `None` for the default face.
#[must_use]
pub const fn face_scope(face: Face) -> Option<&'static str> {
    Some(match face {
        // Generated buffers are already monospace; `Code` needs no extra styling.
        Face::Default | Face::Code => return None,
        Face::Muted => "ui.text.inactive",
        Face::Accent => "ui.text.focus",
        Face::Success | Face::DiffAdd => "diff.plus",
        Face::Warning => "warning",
        Face::Error => "error",
        Face::Keyword => "keyword",
        Face::Heading => "markup.bold",
        Face::DiffDel => "diff.minus",
    })
}

/// A plugin view line as a generated-buffer line.
#[must_use]
pub fn generated_line(line: &GenLine) -> GeneratedLine {
    GeneratedLine {
        text: line.text.clone(),
        spans: line
            .spans
            .iter()
            .filter_map(|s| {
                face_scope(s.face).map(|scope| TextFaceSpan {
                    start: s.start,
                    end: s.end,
                    face: scope.to_owned(),
                })
            })
            .collect(),
        depth: u16::try_from(line.depth).unwrap_or(u16::MAX),
        section: line.section.clone(),
        action: line.action.as_ref().map(|a| a.name.clone()),
    }
}

#[must_use]
pub const fn gutter_mark(change: GutterChange) -> GutterMark {
    match change {
        GutterChange::Added => GutterMark::Added,
        GutterChange::Modified => GutterMark::Modified,
        GutterChange::Deleted => GutterMark::Deleted,
    }
}

#[must_use]
pub fn diag_severity(severity: &str) -> DiagSeverity {
    match severity {
        "error" => DiagSeverity::Error,
        "warning" => DiagSeverity::Warning,
        "hint" => DiagSeverity::Hint,
        _ => DiagSeverity::Info,
    }
}

fn proto_severity(severity: &str) -> DiagnosticSeverity {
    match severity {
        "error" => DiagnosticSeverity::Error,
        "warning" => DiagnosticSeverity::Warning,
        _ => DiagnosticSeverity::Info,
    }
}

/// The LSP `languageId` of a language.
#[must_use]
pub const fn lsp_language_id(language: LanguageId) -> &'static str {
    match language {
        LanguageId::Rust => "rust",
        LanguageId::Markdown => "markdown",
        LanguageId::Org => "org",
        LanguageId::Morrow => "morrow",
        LanguageId::Json => "json",
        LanguageId::Toml => "toml",
        LanguageId::Python => "python",
        LanguageId::JavaScript => "javascript",
        LanguageId::Bash => "shellscript",
        LanguageId::C => "c",
        LanguageId::Go => "go",
        LanguageId::Sql => "sql",
        LanguageId::Plain => "plaintext",
    }
}

#[must_use]
pub fn git_entry(item: &GitStatusItem) -> GitStatusEntry {
    let status = match item.status.as_str() {
        "added" => GitFileStatus::Added,
        "deleted" => GitFileStatus::Deleted,
        "renamed" => GitFileStatus::Renamed,
        "untracked" => GitFileStatus::Untracked,
        _ => GitFileStatus::Modified,
    };
    GitStatusEntry {
        path: item.path.clone(),
        staged: item.staged,
        unstaged: item.unstaged,
        status,
    }
}

/// A UTF-16 LSP position as a byte offset, clamped to the document.
#[must_use]
pub fn utf16_offset(text: &DocumentText, line: usize, character: usize) -> zeile_core::ByteOffset {
    let last = text.line_count().saturating_sub(1);
    if line > last {
        return zeile_core::ByteOffset(text.len_bytes());
    }
    text.utf16_to_byte(Utf16Pos {
        line: u32::try_from(line).unwrap_or(u32::MAX),
        character: u32::try_from(character).unwrap_or(u32::MAX),
    })
}

/// An LSP text edit (UTF-16 positions) as a byte edit of `text`.
#[must_use]
pub fn lsp_edit(text: &DocumentText, e: &LspTextEdit) -> Edit {
    let start = utf16_offset(text, e.start_line as usize, e.start_char as usize);
    let end = utf16_offset(text, e.end_line as usize, e.end_char as usize);
    Edit::new(start, ByteOffset(end.0.max(start.0)), e.new_text.clone())
}

/// The Morrow server knows nothing of the `editor` module, which only Zeile has, unless a
/// `morrow.toml` tells it. Without it, it takes most of a plugin for an error.
#[must_use]
pub fn lacks_editor_module(items: &[LspDiagnosticItem]) -> bool {
    items
        .iter()
        .any(|item| item.message.contains("imported module `editor` not found"))
}

/// Inline diagnostics keyed by line, with line-local byte ranges.
#[must_use]
pub fn inline_diagnostics(
    items: &[LspDiagnosticItem],
    text: &DocumentText,
) -> BTreeMap<usize, Vec<InlineDiagnostic>> {
    let mut out: BTreeMap<usize, Vec<InlineDiagnostic>> = BTreeMap::new();
    for item in items {
        let start = utf16_offset(text, item.line, item.col);
        let (line, start_col) = text.line_col_bytes(start);
        let line_start = text.line_start_byte(line).0;
        let line_end = text.line_end_byte(line).0;
        let end = if item.end_line == item.line {
            utf16_offset(text, item.end_line, item.end_col)
                .0
                .min(line_end)
        } else {
            line_end
        };
        let end_col = end.saturating_sub(line_start).max(start_col);
        out.entry(line.0).or_default().push(InlineDiagnostic {
            start: start_col,
            end: end_col,
            severity: diag_severity(&item.severity),
            message: item.message.clone(),
        });
    }
    out
}

/// A diagnostic for plugins: workspace-relative path, byte column.
#[must_use]
pub fn diagnostic_info(
    item: &LspDiagnosticItem,
    root: &Path,
    text: Option<&DocumentText>,
) -> DiagnosticInfo {
    let col = text.map_or(item.col, |t| {
        let at = utf16_offset(t, item.line, item.col);
        at.0.saturating_sub(
            t.line_start_byte(LineIdx(item.line.min(t.line_count().saturating_sub(1))))
                .0,
        )
    });
    DiagnosticInfo {
        path: relative(root, Path::new(&item.path)),
        line: item.line,
        col,
        severity: proto_severity(&item.severity),
        message: item.message.clone(),
        source: item.source.clone(),
    }
}

/// `path` relative to `root` with `/` separators, or unchanged when outside it.
#[must_use]
pub fn relative(root: &Path, path: &Path) -> String {
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let rel = canon
        .strip_prefix(&canon_root)
        .or_else(|_| path.strip_prefix(root))
        .map_or_else(|_| path.to_path_buf(), Path::to_path_buf);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Byte ranges of `s` covering the chars at `char_indices`, merged where adjacent.
#[must_use]
pub fn char_indices_to_byte_ranges(s: &str, char_indices: &[usize]) -> Vec<(usize, usize)> {
    let mut wanted: Vec<usize> = char_indices.to_vec();
    wanted.sort_unstable();
    wanted.dedup();
    let mut next = wanted.iter().peekable();
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (ci, (b, c)) in s.char_indices().enumerate() {
        if next.peek().is_none() {
            break;
        }
        if next.peek() == Some(&&ci) {
            next.next();
            let end = b + c.len_utf8();
            match out.last_mut() {
                Some(r) if r.1 == b => r.1 = end,
                _ => out.push((b, end)),
            }
        }
    }
    out
}

/// Palette matching with the same `nucleo` scorer (and quality floor) as the file picker.
/// Returns the score and the matched byte ranges of `candidate`.
#[must_use]
pub fn palette_match(query: &str, candidate: &str) -> Option<(i64, Vec<(usize, usize)>)> {
    if query.trim().is_empty() {
        return Some((0, Vec::new()));
    }
    let (score, indices) = fuzzy_match_with_indices(query, candidate)?;
    Some((
        i64::from(score),
        char_indices_to_byte_ranges(candidate, &indices),
    ))
}

/// Case-insensitive subsequence match. Returns a score (higher is better) and the matched
/// byte ranges of `candidate`, merged where adjacent.
#[must_use]
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<(i64, Vec<(usize, usize)>)> {
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut score: i64 = 0;
    let mut chars = candidate.char_indices().peekable();
    let mut last_end: Option<usize> = None;
    for q in query.chars().flat_map(char::to_lowercase) {
        let mut found = None;
        for (i, c) in chars.by_ref() {
            if c.to_lowercase().eq(std::iter::once(q)) {
                found = Some((i, i + c.len_utf8()));
                break;
            }
        }
        let (s, e) = found?;
        score += 10;
        if last_end == Some(s) {
            score += 15;
        }
        if s == 0 || candidate[..s].ends_with(['/', '_', '-', ' ', '.']) {
            score += 20;
        }
        match ranges.last_mut() {
            Some(r) if r.1 == s => r.1 = e,
            _ => ranges.push((s, e)),
        }
        last_end = Some(e);
    }
    score -= i64::try_from(candidate.len()).unwrap_or(i64::MAX) / 4;
    Some((score, ranges))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeile_protocol::{Action, ProtoSpan};

    #[test]
    fn fuzzy_prefers_word_starts_and_merges_ranges() {
        let (_, ranges) = fuzzy_match("fp", "file_picker").unwrap();
        assert_eq!(ranges, vec![(0, 1), (5, 6)]);
        let (_, ranges) = fuzzy_match("pick", "file_picker").unwrap();
        assert_eq!(ranges, vec![(5, 9)]);
        assert!(fuzzy_match("zz", "file_picker").is_none());
        let a = fuzzy_match("main", "src/main.rs").unwrap().0;
        let b = fuzzy_match("main", "src/domain/manifest.rs").map_or(i64::MIN, |m| m.0);
        assert!(a > b);
    }

    #[test]
    fn char_indices_become_utf8_byte_ranges() {
        assert_eq!(
            char_indices_to_byte_ranges("split_vertical", &[0, 1, 2, 6]),
            vec![(0, 3), (6, 7)]
        );
        // Multi-byte chars: `é` is two bytes.
        assert_eq!(char_indices_to_byte_ranges("éab", &[0, 1]), vec![(0, 3)]);
        let (_, ranges) = palette_match("splv", "split_vertical").unwrap();
        assert!(!ranges.is_empty());
        assert!(
            ranges
                .iter()
                .all(|&(s, e)| s < e && e <= "split_vertical".len())
        );
        assert!(palette_match("", "anything").is_some());
    }

    #[test]
    fn plugin_lines_become_generated_lines() {
        let line = GenLine {
            text: "  modified  src/lib.rs".into(),
            spans: vec![
                ProtoSpan {
                    start: 2,
                    end: 10,
                    face: Face::Warning,
                },
                ProtoSpan {
                    start: 0,
                    end: 1,
                    face: Face::Default,
                },
            ],
            depth: 1,
            section: "unstaged".into(),
            action: Some(Action::new("visit")),
        };
        let g = generated_line(&line);
        assert_eq!(g.spans.len(), 1);
        assert_eq!(g.spans[0].face, "warning");
        assert_eq!(g.action.as_deref(), Some("visit"));
        assert_eq!(g.depth, 1);
    }

    #[test]
    fn utf16_diagnostics_map_to_line_bytes() {
        let text = DocumentText::from("let é = 1;\nlet x = é;\n");
        let items = vec![LspDiagnosticItem {
            path: "/x.rs".into(),
            line: 1,
            col: 8,
            end_line: 1,
            end_col: 9,
            severity: "warning".into(),
            message: "unused".into(),
            source: "rustc".into(),
        }];
        let by_line = inline_diagnostics(&items, &text);
        let d = &by_line[&1][0];
        assert_eq!((d.start, d.end), (8, 10));
        assert_eq!(d.severity, DiagSeverity::Warning);
    }
}
