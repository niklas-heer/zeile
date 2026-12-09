//! Org-mode agenda scanning: TODO headings with priorities, tags, and
//! `SCHEDULED:` / `DEADLINE:` planning dates.
//!
//! [`scan_org_text`] works on in-memory text (open buffers, demo scenes);
//! [`scan_org_agenda`] walks the workspace's `.org` files.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::search::workspace_walker;

/// Most `.org` files [`scan_org_agenda`] reads.
pub const MAX_ORG_FILES: usize = 500;

/// `.org` files larger than this are skipped by [`scan_org_agenda`].
pub const MAX_ORG_FILE_BYTES: u64 = 512 * 1024;

/// States that mark an open task.
pub const ORG_OPEN_STATES: &[&str] = &["TODO", "IN-PROGRESS", "NEXT", "WAITING"];

/// States that mark a finished task. `CANCELED` is read as `CANCELLED`.
pub const ORG_CLOSED_STATES: &[&str] = &["DONE", "CANCELLED"];

/// One agenda entry: an Org heading that has a TODO state or a planning date.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct OrgAgendaItem {
    /// Workspace-relative path with `/` separators.
    pub path: String,
    /// Zero-based line of the heading.
    pub line: usize,
    /// Number of leading `*`.
    pub level: usize,
    /// `TODO`, `IN-PROGRESS`, `WAITING`, `NEXT`, `DONE`, `CANCELLED`, or `""`.
    pub state: String,
    /// `A`, `B`, or `C` from a `[#A]` cookie.
    pub priority: Option<String>,
    pub title: String,
    /// Heading tags without the surrounding colons.
    pub tags: Vec<String>,
    /// `YYYY-MM-DD` from `SCHEDULED: <…>`.
    pub scheduled: Option<String>,
    /// `YYYY-MM-DD` from `DEADLINE: <…>`.
    pub deadline: Option<String>,
}

/// A parsed Org heading line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrgHeading<'a> {
    pub level: usize,
    pub state: &'static str,
    pub priority: Option<char>,
    pub title: &'a str,
    pub tags: Vec<&'a str>,
}

fn todo_state(word: &str) -> Option<&'static str> {
    Some(match word {
        "TODO" => "TODO",
        "IN-PROGRESS" => "IN-PROGRESS",
        "NEXT" => "NEXT",
        "WAITING" => "WAITING",
        "DONE" => "DONE",
        "CANCELLED" | "CANCELED" => "CANCELLED",
        _ => return None,
    })
}

/// Splits a trailing `:tag1:tag2:` group off `text`. Returns the text before
/// it and the tags.
pub(crate) fn split_org_tags(text: &str) -> (&str, Vec<&str>) {
    let trimmed = text.trim_end();
    let Some(ws) = trimmed.rfind([' ', '\t']) else {
        // A heading consisting only of tags.
        return if is_tag_group(trimmed) {
            ("", tag_group(trimmed))
        } else {
            (trimmed, Vec::new())
        };
    };
    let candidate = &trimmed[ws + 1..];
    if is_tag_group(candidate) {
        (trimmed[..ws].trim_end(), tag_group(candidate))
    } else {
        (trimmed, Vec::new())
    }
}

fn is_tag_group(s: &str) -> bool {
    s.len() >= 3
        && s.starts_with(':')
        && s.ends_with(':')
        && s[1..s.len() - 1].split(':').all(|t| {
            !t.is_empty()
                && t.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '%' | '-'))
        })
}

fn tag_group(s: &str) -> Vec<&str> {
    s[1..s.len() - 1].split(':').collect()
}

/// Parses `* TODO [#A] Title :tag:` (stars must start the line).
pub(crate) fn parse_org_heading(line: &str) -> Option<OrgHeading<'_>> {
    let level = line.bytes().take_while(|b| *b == b'*').count();
    if level == 0 {
        return None;
    }
    let rest = &line[level..];
    if !(rest.starts_with(' ') || rest.starts_with('\t')) {
        return None;
    }
    let mut rest = rest.trim_start();
    let mut state = "";
    let first_word = rest.split([' ', '\t']).next().unwrap_or("");
    if let Some(s) = todo_state(first_word) {
        state = s;
        rest = rest[first_word.len()..].trim_start();
    }
    let mut priority = None;
    let pb = rest.as_bytes();
    if pb.len() >= 4
        && pb[0] == b'['
        && pb[1] == b'#'
        && pb[3] == b']'
        && pb[2].is_ascii_alphabetic()
    {
        priority = Some(char::from(pb[2].to_ascii_uppercase()));
        rest = rest[4..].trim_start();
    }
    let (title, tags) = split_org_tags(rest);
    Some(OrgHeading {
        level,
        state,
        priority,
        title: title.trim(),
        tags,
    })
}

/// The `YYYY-MM-DD` date after `keyword` (e.g. `SCHEDULED:`) on `line`.
pub(crate) fn planning_date(line: &str, keyword: &str) -> Option<String> {
    let at = line.find(keyword)?;
    let after = line[at + keyword.len()..].trim_start();
    let inner = after.strip_prefix(['<', '['])?;
    let date = inner.get(..10)?;
    let b = date.as_bytes();
    let ok = b.iter().enumerate().all(|(i, c)| {
        if i == 4 || i == 7 {
            *c == b'-'
        } else {
            c.is_ascii_digit()
        }
    });
    ok.then(|| date.to_owned())
}

/// Whether `line` opens (`Some(true)`) or closes (`Some(false)`) an Org
/// `#+BEGIN_…` / `#+END_…` block.
pub(crate) fn org_block_marker(line: &str) -> Option<bool> {
    let t = line.trim_start();
    let head = t.get(..8)?;
    if head.eq_ignore_ascii_case("#+begin_") {
        Some(true)
    } else if t.get(..6).is_some_and(|h| h.eq_ignore_ascii_case("#+end_")) {
        Some(false)
    } else {
        None
    }
}

/// Lines of `text` split at exactly the breaks `ropey` (and so `DocumentText`) uses:
/// `\r\n`, `\n`, `\r`, vertical tab, form feed, `NEL`, and the Unicode line and
/// paragraph separators. Line numbers then match the editor's even in files with `^L`
/// page breaks. Like [`str::lines`], a final break does not start an empty last line.
pub(crate) fn rope_lines(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(text).filter(|t| !t.is_empty());
    std::iter::from_fn(move || {
        let t = rest?;
        match t.char_indices().find(|&(_, c)| {
            matches!(
                c,
                '\n' | '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
            )
        }) {
            Some((i, c)) => {
                let len = if t[i..].starts_with("\r\n") {
                    2
                } else {
                    c.len_utf8()
                };
                let next = &t[i + len..];
                rest = Some(next).filter(|n| !n.is_empty());
                Some(&t[..i])
            }
            None => {
                rest = None;
                Some(t)
            }
        }
    })
}

/// Agenda items in one Org document. A heading becomes an item when it has a
/// TODO state or a `SCHEDULED:` / `DEADLINE:` date on the line right below
/// it. Headings inside `#+BEGIN_…` blocks are ignored.
#[must_use]
pub fn scan_org_text(rel_path: &str, text: &str) -> Vec<OrgAgendaItem> {
    let lines: Vec<&str> = rope_lines(text).collect();
    let mut out = Vec::new();
    let mut in_block = false;
    for (i, line) in lines.iter().enumerate() {
        match org_block_marker(line) {
            Some(true) => {
                in_block = true;
                continue;
            }
            Some(false) => {
                in_block = false;
                continue;
            }
            None => {}
        }
        if in_block {
            continue;
        }
        let Some(h) = parse_org_heading(line) else {
            continue;
        };
        let planning = lines
            .get(i + 1)
            .filter(|next| parse_org_heading(next).is_none());
        let scheduled = planning.and_then(|p| planning_date(p, "SCHEDULED:"));
        let deadline = planning.and_then(|p| planning_date(p, "DEADLINE:"));
        if h.state.is_empty() && scheduled.is_none() && deadline.is_none() {
            continue;
        }
        out.push(OrgAgendaItem {
            path: rel_path.to_owned(),
            line: i,
            level: h.level,
            state: h.state.to_owned(),
            priority: h.priority.map(String::from),
            title: h.title.to_owned(),
            tags: h.tags.iter().map(|t| (*t).to_owned()).collect(),
            scheduled,
            deadline,
        });
    }
    out
}

/// Scans the workspace's `.org` files (respecting `.gitignore`, at most
/// [`MAX_ORG_FILES`]) for agenda items, ordered by path then line.
#[must_use]
pub fn scan_org_agenda(root: &Path) -> Vec<OrgAgendaItem> {
    let mut out = Vec::new();
    let mut files = 0;
    for entry in workspace_walker(root).flatten() {
        if files >= MAX_ORG_FILES {
            break;
        }
        let path = entry.path();
        if !entry.file_type().is_some_and(|t| t.is_file())
            || !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("org"))
        {
            continue;
        }
        if entry.metadata().is_ok_and(|m| m.len() > MAX_ORG_FILE_BYTES) {
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        files += 1;
        let rel = crate::vault::relative_slash_path(root, path);
        out.extend(scan_org_text(&rel, &String::from_utf8_lossy(&bytes)));
    }
    out
}

/// Serializes agenda items as a JSON array.
#[must_use]
pub fn org_agenda_to_json(items: &[OrgAgendaItem]) -> String {
    serde_json::to_string(items).unwrap_or_else(|_| "[]".to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn rope_lines_split_like_the_editor() {
        let text = "a\r\nb\u{000C}c\rd\u{2028}e\n\nf\n";
        let lines: Vec<&str> = super::rope_lines(text).collect();
        assert_eq!(lines, ["a", "b", "c", "d", "e", "", "f"]);
        assert_eq!(super::rope_lines("").count(), 0);
        assert_eq!(super::rope_lines("x").collect::<Vec<_>>(), ["x"]);
    }

    #[test]
    fn agenda_lines_count_form_feeds_as_breaks() {
        let text = "* TODO One\n\u{000C}\n* TODO Two\n";
        let items = super::scan_org_text("p.org", text);
        let lines: Vec<usize> = items.iter().map(|i| i.line).collect();
        // `^L` ends line 1 and starts line 2, as in the editor.
        assert_eq!(lines, [0, 3]);
    }

    use super::*;
    use crate::test_support::TempDir;

    const SAMPLE: &str = "\
#+TITLE: Plan
* TODO [#A] Ship v0.3 :release:zeile:
  SCHEDULED: <2026-12-10 Thu> DEADLINE: <2026-12-12 Sat>
** DONE Write tests
   CLOSED: [2026-12-08 Tue 10:00]
** Notes
* Meeting
  SCHEDULED: <2026-12-11 Fri 14:00>
* NEXT [#b] Review
#+BEGIN_SRC org
* TODO not a heading
#+END_SRC
* CANCELED Old idea :archive:
";

    #[test]
    fn heading_parsing() {
        let h = parse_org_heading("** WAITING [#C] Reply to Bob  :mail:work:").unwrap();
        assert_eq!(h.level, 2);
        assert_eq!(h.state, "WAITING");
        assert_eq!(h.priority, Some('C'));
        assert_eq!(h.title, "Reply to Bob");
        assert_eq!(h.tags, vec!["mail", "work"]);
        assert!(parse_org_heading("*bold* text").is_none());
        assert!(parse_org_heading(" * indented").is_none());
        let plain = parse_org_heading("* TODOs are fun").unwrap();
        assert_eq!(plain.state, "");
        assert_eq!(plain.title, "TODOs are fun");
        let time = parse_org_heading("* Call at 10:30").unwrap();
        assert!(time.tags.is_empty());
    }

    #[test]
    fn scans_items_and_planning() {
        let items = scan_org_text("plan.org", SAMPLE);
        let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(
            titles,
            vec!["Ship v0.3", "Write tests", "Meeting", "Review", "Old idea"]
        );
        let ship = &items[0];
        assert_eq!(ship.line, 1);
        assert_eq!(ship.level, 1);
        assert_eq!(ship.state, "TODO");
        assert_eq!(ship.priority.as_deref(), Some("A"));
        assert_eq!(ship.tags, vec!["release", "zeile"]);
        assert_eq!(ship.scheduled.as_deref(), Some("2026-12-10"));
        assert_eq!(ship.deadline.as_deref(), Some("2026-12-12"));
        assert_eq!(items[1].state, "DONE");
        assert_eq!(items[1].scheduled, None);
        assert_eq!(items[2].state, "");
        assert_eq!(items[2].scheduled.as_deref(), Some("2026-12-11"));
        assert_eq!(items[3].priority.as_deref(), Some("B"));
        assert_eq!(items[4].state, "CANCELLED");
        assert_eq!(items[4].line, 12);
    }

    #[test]
    fn json_round_trip() {
        let items = scan_org_text("plan.org", SAMPLE);
        let json = org_agenda_to_json(&items);
        let back: Vec<OrgAgendaItem> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, items);
    }

    #[test]
    fn scans_workspace_respecting_gitignore() {
        let dir = TempDir::new("org-agenda");
        dir.write(".gitignore", "ignored/\n");
        dir.write("a.org", "* TODO one\n");
        dir.write("notes/b.org", "* NEXT two\n");
        dir.write("ignored/c.org", "* TODO hidden\n");
        dir.write("target/d.org", "* TODO build\n");
        dir.write("readme.md", "* TODO not org\n");
        let items = scan_org_agenda(dir.path());
        let paths: Vec<&str> = items.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(paths, vec!["a.org", "notes/b.org"]);
    }
}
