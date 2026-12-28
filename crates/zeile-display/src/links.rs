//! Link and tag scanners shared by the Markdown and Org projections and by
//! hosts that follow links under the cursor.
//!
//! All offsets are UTF-8 byte offsets relative to the scanned line. The
//! scanners are line-local and allocation-light; they never look at carets.

use zeile_core::{DocumentText, LineIdx};

/// Maximum UTF-8 byte length of the path in a standalone live code embed.
pub const MAX_CODE_EMBED_PATH_BYTES: usize = 1024;

/// Maximum UTF-8 byte length of the symbol name in a standalone live code embed.
pub const MAX_CODE_EMBED_SYMBOL_BYTES: usize = 256;

/// A `[[target]]`, `[[target|alias]]` (Obsidian), or `[[target][label]]`
/// (Org) link on one line.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WikiLinkSpan {
    /// Line-local byte where `[[` starts.
    pub start_byte: usize,
    /// Line-local byte just past the closing `]]`.
    pub end_byte: usize,
    /// The link target, trimmed (`architecture` in `[[architecture|Arch]]`).
    pub target: String,
    /// The alias or Org label, if any (`Arch` in `[[architecture|Arch]]`).
    pub alias: Option<String>,
    /// Line-local range of the visible label: the alias when present,
    /// otherwise the target.
    pub label_start: usize,
    pub label_end: usize,
}

impl WikiLinkSpan {
    /// True when the link uses Org's `[[target][label]]` form.
    #[must_use]
    pub fn is_org_style(&self, line: &str) -> bool {
        line.get(self.start_byte..self.end_byte)
            .is_some_and(|s| s.contains("]["))
    }

    /// The text the link shows when concealed.
    #[must_use]
    pub fn label(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.target)
    }
}

/// An inline `#tag` or `#project/subtag` on one line.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TagSpan {
    /// Line-local byte of the `#`.
    pub start_byte: usize,
    /// Line-local byte just past the tag.
    pub end_byte: usize,
    /// The tag without `#` (`project/subtag`).
    pub tag: String,
}

/// A Markdown `[label](target)` link on one line.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MarkdownLinkSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub label: String,
    pub target: String,
}

/// Every `[[...]]` link on `line`, in order. Handles Obsidian `|alias` and
/// Org `][label` forms. Empty targets and links spanning `[` are skipped.
#[must_use]
pub fn wikilinks_in_line(line: &str) -> Vec<WikiLinkSpan> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = line[from..].find("[[") {
        let start = from + rel;
        let inner_start = start + 2;
        let Some(close_rel) = line[inner_start..].find("]]") else {
            break;
        };
        let inner_end = inner_start + close_rel;
        let inner = &line[inner_start..inner_end];
        let end = inner_end + 2;
        if let Some(span) = parse_wikilink(inner, start, inner_start, end) {
            out.push(span);
            from = end;
        } else {
            from = start + 1;
        }
    }
    out
}

fn parse_wikilink(
    inner: &str,
    start: usize,
    inner_start: usize,
    end: usize,
) -> Option<WikiLinkSpan> {
    // Org: `target][label`.
    let (target_rel, label_rel) = if let Some(sep) = inner.find("][") {
        let label = &inner[sep + 2..];
        if label.contains('[') || label.contains(']') {
            return None;
        }
        ((0, sep), Some((sep + 2, inner.len())))
    } else {
        if inner.contains('[') || inner.contains(']') {
            return None;
        }
        match inner.find('|') {
            Some(bar) => ((0, bar), Some((bar + 1, inner.len()))),
            None => ((0, inner.len()), None),
        }
    };
    let target = inner[target_rel.0..target_rel.1].trim();
    if target.is_empty() || target.contains('[') || target.contains(']') {
        return None;
    }
    let alias = label_rel
        .map(|(a, b)| inner[a..b].trim())
        .filter(|s| !s.is_empty());
    let (label_start, label_end) = match (alias, label_rel) {
        (Some(_), Some((a, b))) => trimmed_range(inner, a, b),
        _ => trimmed_range(inner, target_rel.0, target_rel.1),
    };
    Some(WikiLinkSpan {
        start_byte: start,
        end_byte: end,
        target: target.to_owned(),
        alias: alias.map(str::to_owned),
        label_start: inner_start + label_start,
        label_end: inner_start + label_end,
    })
}

/// `a..b` in `s` without surrounding whitespace.
fn trimmed_range(s: &str, a: usize, b: usize) -> (usize, usize) {
    let part = &s[a..b];
    let lead = part.len() - part.trim_start().len();
    let trail = part.len() - part.trim_end().len();
    (a + lead, (b - trail).max(a + lead))
}

/// Every inline tag on `line`: a `#` at the start of the line or after
/// whitespace, followed by an ASCII letter, then letters, digits, `_`, `-`,
/// or `/`. `# Heading`, `C#`, and `http://x/#frag` are not tags.
#[must_use]
pub fn tags_in_line(line: &str) -> Vec<TagSpan> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let at_boundary = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if bytes[i] == b'#' && at_boundary && bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic)
        {
            let body = &line[i + 1..];
            let len = body
                .char_indices()
                .find(|&(_, c)| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '/')))
                .map_or(body.len(), |(j, _)| j);
            let tag = body[..len].trim_end_matches('/');
            out.push(TagSpan {
                start_byte: i,
                end_byte: i + 1 + tag.len(),
                tag: tag.to_owned(),
            });
            i += 1 + len.max(1);
        } else {
            i += 1;
        }
    }
    out
}

/// Every Markdown `[label](target)` link on `line`. Images (`![..](..)`)
/// and wikilinks are skipped; a `"title"` after the target is dropped.
#[must_use]
pub fn markdown_links_in_line(line: &str) -> Vec<MarkdownLinkSpan> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let is_open = bytes[i] == b'['
            && bytes.get(i + 1) != Some(&b'[')
            && (i == 0 || !matches!(bytes[i - 1], b'!' | b'[' | b'\\'));
        if !is_open {
            i += 1;
            continue;
        }
        let Some(close) = line[i + 1..].find(']').map(|r| i + 1 + r) else {
            break;
        };
        if bytes.get(close + 1) != Some(&b'(') {
            i += 1;
            continue;
        }
        let Some(paren) = line[close + 2..].find(')').map(|r| close + 2 + r) else {
            break;
        };
        let raw = line[close + 2..paren].trim();
        let raw = raw.split_whitespace().next().unwrap_or("");
        let target = raw.trim_start_matches('<').trim_end_matches('>');
        if !target.is_empty() {
            out.push(MarkdownLinkSpan {
                start_byte: i,
                end_byte: paren + 1,
                label: line[i + 1..close].to_owned(),
                target: target.to_owned(),
            });
        }
        i = paren + 1;
    }
    out
}

fn line_text(doc: &DocumentText, line: usize) -> Option<String> {
    (line < doc.line_count()).then(|| doc.line_text_without_newline(LineIdx(line)).into_owned())
}

/// The target of the `[[wikilink]]` (Obsidian or Org form) covering line-local
/// byte `byte_in_line` of `line`, if any.
#[must_use]
pub fn wikilink_at(doc: &DocumentText, line: usize, byte_in_line: usize) -> Option<String> {
    let text = line_text(doc, line)?;
    wikilinks_in_line(&text)
        .into_iter()
        .find(|l| (l.start_byte..l.end_byte).contains(&byte_in_line))
        .map(|l| l.target)
}

/// The target of the link under line-local byte `col_byte` of `line`:
/// Markdown `[[target]]`, `[[target|alias]]`, `[label](target)`, or Org
/// `[[target]]`, `[[target][label]]`. Targets are returned as written; the
/// host resolves files, headings, and URLs.
#[must_use]
pub fn link_target_at(doc: &DocumentText, line: usize, col_byte: usize) -> Option<String> {
    let text = line_text(doc, line)?;
    if let Some(l) = wikilinks_in_line(&text)
        .into_iter()
        .find(|l| (l.start_byte..l.end_byte).contains(&col_byte))
    {
        return Some(l.target);
    }
    markdown_links_in_line(&text)
        .into_iter()
        .find(|l| (l.start_byte..l.end_byte).contains(&col_byte))
        .map(|l| l.target)
}

/// Recognizes a standalone live code embed line of the form
/// `![[path/to/file.rs#symbol]]` (with optional surrounding spaces or tabs
/// and an optional single trailing `\n` or `\r\n`), returning borrowed
/// `(path, symbol)` slices.
///
/// Requires a supported code extension and a line range or
/// an identifier or `Type::method` (including Rust raw identifiers), and
/// bounded path/symbol byte lengths ([`MAX_CODE_EMBED_PATH_BYTES`],
/// [`MAX_CODE_EMBED_SYMBOL_BYTES`]). Rejects aliases (`|...`), inline prose,
/// and control characters, and performs no path or traversal normalization.
#[must_use]
pub fn code_embed_in_line(line: &str) -> Option<(&str, &str)> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.contains(['\n', '\r']) {
        return None;
    }
    let trimmed = line.trim_matches([' ', '\t']);
    // Fast-fail before scanning huge lines: `![[` (3) + `#` (1) + `]]` (2).
    if trimmed.len() > MAX_CODE_EMBED_PATH_BYTES + MAX_CODE_EMBED_SYMBOL_BYTES + 6 {
        return None;
    }
    let inner = trimmed.strip_prefix("![[")?.strip_suffix("]]")?;
    let (path, symbol) = inner.split_once('#')?;
    if !is_valid_code_embed_path(path) || !is_valid_code_embed_symbol(path, symbol) {
        return None;
    }
    Some((path, symbol))
}

fn is_valid_code_embed_path(path: &str) -> bool {
    if path.is_empty() || path.len() > MAX_CODE_EMBED_PATH_BYTES {
        return false;
    }
    if path != path.trim() {
        return false;
    }
    !path
        .chars()
        .any(|c| c.is_control() || matches!(c, '[' | ']' | '|'))
}

fn is_valid_code_embed_symbol(path: &str, symbol: &str) -> bool {
    let Some(lang) = zeile_core::document::code_embed_language(std::path::Path::new(path)) else {
        return false;
    };
    if symbol.is_empty() || symbol.len() > MAX_CODE_EMBED_SYMBOL_BYTES {
        return false;
    }
    if symbol.strip_prefix('L').is_some_and(|s| {
        s.starts_with(|c: char| c.is_ascii_digit())
            && s.bytes()
                .all(|c| c.is_ascii_digit() || c == b'-' || c == b'L')
    }) {
        return zeile_core::document::code_line_range(symbol).is_some();
    }
    zeile_core::document::code_symbol_parts(lang, symbol).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wikilink_forms() {
        let links = wikilinks_in_line("see [[arch|System Architecture]] and [[notes]]");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].target, "arch");
        assert_eq!(links[0].alias.as_deref(), Some("System Architecture"));
        let line = "see [[arch|System Architecture]] and [[notes]]";
        assert_eq!(
            &line[links[0].label_start..links[0].label_end],
            "System Architecture"
        );
        assert_eq!(links[1].target, "notes");
        assert_eq!(links[1].alias, None);
        assert_eq!(&line[links[1].label_start..links[1].label_end], "notes");

        let org = "[[https://x.org][Org site]] [[file:a.org]]";
        let links = wikilinks_in_line(org);
        assert_eq!(links[0].target, "https://x.org");
        assert_eq!(links[0].label(), "Org site");
        assert!(links[0].is_org_style(org));
        assert_eq!(links[1].target, "file:a.org");
        assert!(wikilinks_in_line("[[]] [[ ]] [[a").is_empty());
        assert_eq!(wikilinks_in_line("[[[x]]").len(), 1);
    }

    #[test]
    fn tag_rules() {
        let tags: Vec<String> = tags_in_line("#start mid #project/sub-x, C# url/#frag #1 # h")
            .into_iter()
            .map(|t| t.tag)
            .collect();
        assert_eq!(tags, vec!["start", "project/sub-x"]);
        let t = &tags_in_line("a #b")[0];
        assert_eq!((t.start_byte, t.end_byte), (2, 4));
        assert!(
            tags_in_line("#über").is_empty(),
            "tags start with an ASCII letter"
        );
        assert_eq!(tags_in_line("#bücher")[0].tag, "bücher");
    }

    #[test]
    fn link_target_lookup() {
        let doc = DocumentText::from("x [[a|b]] [l](http://y \"t\") ![i](z.png)\n[[t][Label]]");
        assert_eq!(link_target_at(&doc, 0, 3), Some("a".into()));
        assert_eq!(link_target_at(&doc, 0, 12), Some("http://y".into()));
        assert_eq!(link_target_at(&doc, 0, 0), None);
        assert_eq!(link_target_at(&doc, 0, 32), None);
        assert_eq!(link_target_at(&doc, 1, 6), Some("t".into()));
        assert_eq!(wikilink_at(&doc, 1, 0), Some("t".into()));
        assert_eq!(wikilink_at(&doc, 0, 12), None);
        assert_eq!(link_target_at(&doc, 9, 0), None);
    }

    #[test]
    fn supported_code_paths_and_one_based_ranges() {
        for ext in [
            "rs", "py", "js", "go", "c", "h", "bash", "sh", "mr", "json", "toml", "sql",
        ] {
            let path = format!("src/source.{ext}");
            for fragment in ["L1", "L2-L15"] {
                let line = format!("![[{path}#{fragment}]]");
                assert_eq!(code_embed_in_line(&line), Some((path.as_str(), fragment)));
            }
        }
        for target in [
            "client.py#Client.retry",
            "view.js#View.#update",
            "index.jsx#$init",
            "app.go#(*Handler).Serve",
            "tool.sh#build-all",
            "plugin.mr#init",
        ] {
            assert!(
                code_embed_in_line(&format!("![[{target}]]")).is_some(),
                "{target}"
            );
        }
        for bad in [
            "L0",
            "L02",
            "L6-L3",
            "L1-L0",
            "L2-3",
            "L1-L",
            "L18446744073709551616",
        ] {
            assert!(
                code_embed_in_line(&format!("![[a.py#{bad}]]")).is_none(),
                "{bad}"
            );
        }
    }

    #[test]
    fn code_embed_valid_and_borrowed() {
        let line = "  \t![[src/lib.rs#function]]  \r\n";
        let (path, symbol) = code_embed_in_line(line).expect("valid embed");
        assert_eq!((path, symbol), ("src/lib.rs", "function"));
        // Verify both slices borrow directly from `line`.
        let base = line.as_ptr() as usize;
        let end = base + line.len();
        assert!((base..end).contains(&(path.as_ptr() as usize)));
        assert!((base..end).contains(&(symbol.as_ptr() as usize)));

        assert_eq!(
            code_embed_in_line("![[src/lib.rs#Client::new]]"),
            Some(("src/lib.rs", "Client::new"))
        );
        // Raw identifiers, underscores, UTF-8, and unnormalized paths.
        assert_eq!(
            code_embed_in_line("![[src/lib.rs#r#match]]"),
            Some(("src/lib.rs", "r#match"))
        );
        assert_eq!(
            code_embed_in_line("![[src/lib.rs#_helper_]]"),
            Some(("src/lib.rs", "_helper_"))
        );
        assert_eq!(
            code_embed_in_line("![[src/über/naïve_🦀.rs#berechne_größe]]"),
            Some(("src/über/naïve_🦀.rs", "berechne_größe"))
        );
        assert_eq!(
            code_embed_in_line("![[../outside/lib.rs#foo]]"),
            Some(("../outside/lib.rs", "foo"))
        );
        assert_eq!(
            code_embed_in_line("![[./src/../src/lib.rs#foo]]"),
            Some(("./src/../src/lib.rs", "foo"))
        );
        assert_eq!(
            code_embed_in_line("![[/abs/path/lib.rs#foo]]"),
            Some(("/abs/path/lib.rs", "foo"))
        );
        assert_eq!(
            code_embed_in_line("![[src/lib.rs#foo]]\n"),
            Some(("src/lib.rs", "foo"))
        );

        // Exact size bounds.
        let max_path = format!("{}.rs", "a".repeat(MAX_CODE_EMBED_PATH_BYTES - 3));
        let max_sym = "b".repeat(MAX_CODE_EMBED_SYMBOL_BYTES);
        let at_limit = format!("![[{max_path}#{max_sym}]]");
        assert_eq!(
            code_embed_in_line(&at_limit),
            Some((max_path.as_str(), max_sym.as_str()))
        );
        let over_path = format!("![[{}.rs#ok]]", "a".repeat(MAX_CODE_EMBED_PATH_BYTES - 2));
        assert_eq!(code_embed_in_line(&over_path), None);
        let over_sym = format!("![[a.rs#{}]]", "b".repeat(MAX_CODE_EMBED_SYMBOL_BYTES + 1));
        assert_eq!(code_embed_in_line(&over_sym), None);
    }

    #[test]
    fn code_embed_rejects_inline_aliases_bad_ext_and_bad_symbols() {
        for bad in [
            "",
            "   ",
            "[[src/lib.rs#foo]]",
            "See ![[src/lib.rs#foo]]",
            "![[src/lib.rs#foo]].",
            "![[a.rs#f]] ![[b.rs#g]]",
            "- ![[src/lib.rs#foo]]",
            "> ![[src/lib.rs#foo]]",
            "`![[src/lib.rs#foo]]`",
            "![[src/lib.RS#foo]]",
            "![[src/lib.Rs#foo]]",
            "![[src/lib.rs.bak#foo]]",
            "![[notes.md#heading]]",
            "![[.rs#foo]]",
            "![[src/.rs#foo]]",
            "![[src/lib.rs]]",
            "![[src/lib.rs#]]",
            "![[#foo]]",
            "![[#]]",
            "![[src/lib.rs#foo|Alias]]",
            "![[src/lib.rs|Alias#foo]]",
            "![[[src/lib.rs#foo]]",
            "![[src/lib.rs#foo]]]",
            "![[src/lib.rs#_]]",
            "![[src/lib.rs#r#]]",
            "![[src/lib.rs#r#_]]",
            "![[src/lib.rs#9lives]]",
            "![[src/lib.rs#foo::bar::baz]]",
            "![[src/lib.rs#::new]]",
            "![[src/lib.rs#T::]]",
            "![[src/lib.rs#foo#bar]]",
            "![[src/lib.rs#foo()]]",
            "![[src/lib.rs#foo bar]]",
            "![[ src/lib.rs#foo]]",
            "![[src/lib.rs #foo]]",
            "![[src/lib.rs# foo]]",
            "![[src/lib.rs#foo ]]",
            "![[src/lib.rs#foo]]\nbar",
            "\n![[src/lib.rs#foo]]",
            "![[src/lib\0.rs#foo]]",
            "![[src/lib.rs#foo\0]]",
        ] {
            assert_eq!(code_embed_in_line(bad), None, "{bad:?}");
        }
    }
}
