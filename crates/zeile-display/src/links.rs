//! Link and tag scanners shared by the Markdown and Org projections and by
//! hosts that follow links under the cursor.
//!
//! All offsets are UTF-8 byte offsets relative to the scanned line. The
//! scanners are line-local and allocation-light; they never look at carets.

use zeile_core::{DocumentText, LineIdx};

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
}
