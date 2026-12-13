//! An Obsidian-style knowledge graph over the workspace's Markdown and Org
//! notes: wiki and relative links, backlinks, tags, and task counts.
//!
//! [`build_vault_graph_from_docs`] works on in-memory `(rel_path, contents)`
//! pairs (open buffers, demo scenes, tests); [`build_vault_graph`] walks the
//! workspace.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::org::{ORG_OPEN_STATES, org_block_marker, parse_org_heading, rope_lines};
use crate::search::workspace_walker;

/// Most notes [`build_vault_graph`] reads.
pub const MAX_VAULT_NOTES: usize = 2000;

/// Notes larger than this are skipped by [`build_vault_graph`].
pub const MAX_NOTE_BYTES: u64 = 512 * 1024;

/// Longest edge snippet, in characters, before it is cut with `…`.
pub const MAX_SNIPPET_CHARS: usize = 100;

/// One note in the vault.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct VaultNode {
    /// Canonical normalized relative path, e.g. `notes/architecture.md`.
    pub id: String,
    pub rel_path: String,
    /// Front-matter `title:`, the first `# Heading`, `#+TITLE:`, or the file
    /// name stem.
    pub title: String,
    /// `markdown` or `org`.
    pub kind: String,
    /// Lowercased, sorted, deduplicated, without leading `#` or colons.
    pub tags: Vec<String>,
    pub todo_open: usize,
    pub todo_done: usize,
    /// Distinct other notes linking here.
    pub in_degree: usize,
    /// Distinct other notes this note links to.
    pub out_degree: usize,
}

/// One link occurrence.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct VaultEdge {
    /// Source `rel_path`.
    pub from: String,
    /// Resolved target `rel_path`, or the normalized unresolved target when
    /// `broken`.
    pub to: String,
    /// The link's alias or label, else its target text.
    pub label: String,
    /// Zero-based source line.
    pub line: usize,
    /// The trimmed source line, cut to [`MAX_SNIPPET_CHARS`].
    pub snippet: String,
    pub broken: bool,
}

/// A note that links to the note being inspected.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct BacklinkHit {
    pub source_path: String,
    pub source_title: String,
    pub line: usize,
    pub snippet: String,
}

/// Notes sorted by `id` and link edges ordered by source, then line.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct VaultGraph {
    pub nodes: Vec<VaultNode>,
    pub edges: Vec<VaultEdge>,
}

impl VaultGraph {
    /// Compact JSON for the whole graph.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{\"nodes\":[],\"edges\":[]}".to_owned())
    }

    /// The node `target` refers to: an exact relative path, a relative path
    /// without extension, a path suffix, a file name stem, or a title
    /// (all case-insensitive; `#heading`, `^block`, `::search` and `file:`
    /// parts are ignored).
    #[must_use]
    pub fn resolve_link(&self, target: &str) -> Option<&VaultNode> {
        Resolver::new(&self.nodes)
            .resolve(target)
            .map(|i| &self.nodes[i])
    }

    /// Resolved links pointing at `rel_path`, ordered by source then line.
    #[must_use]
    pub fn backlinks_for(&self, rel_path: &str) -> Vec<BacklinkHit> {
        let target = normalize_rel_path(rel_path);
        let titles: HashMap<&str, &str> = self
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.title.as_str()))
            .collect();
        let mut hits: Vec<BacklinkHit> = self
            .edges
            .iter()
            .filter(|e| !e.broken && e.to == target)
            .map(|e| BacklinkHit {
                source_path: e.from.clone(),
                source_title: titles
                    .get(e.from.as_str())
                    .copied()
                    .unwrap_or("")
                    .to_owned(),
                line: e.line,
                snippet: e.snippet.clone(),
            })
            .collect();
        hits.sort_by(|a, b| (&a.source_path, a.line).cmp(&(&b.source_path, b.line)));
        hits
    }

    /// Links leaving `rel_path`, broken ones included.
    #[must_use]
    pub fn outgoing_for(&self, rel_path: &str) -> Vec<&VaultEdge> {
        let source = normalize_rel_path(rel_path);
        self.edges.iter().filter(|e| e.from == source).collect()
    }

    /// Every tag with the number of notes carrying it, most used first, then
    /// by name.
    #[must_use]
    pub fn all_tags(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for node in &self.nodes {
            for tag in &node.tags {
                *counts.entry(tag.as_str()).or_default() += 1;
            }
        }
        let mut out: Vec<(String, usize)> =
            counts.into_iter().map(|(t, c)| (t.to_owned(), c)).collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// The node with this relative path.
    #[must_use]
    pub fn node(&self, rel_path: &str) -> Option<&VaultNode> {
        let id = normalize_rel_path(rel_path);
        self.nodes.iter().find(|n| n.id == id)
    }
}

// ----- paths ----------------------------------------------------------------

/// `path` relative to `root`, with `/` separators.
pub(crate) fn relative_slash_path(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Uses `/` separators and resolves `.` and `..`; a leading `/` means the
/// vault root.
#[must_use]
pub fn normalize_rel_path(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

fn parent_dir(rel_path: &str) -> &str {
    rel_path.rfind('/').map_or("", |i| &rel_path[..i])
}

fn strip_extension(path: &str) -> &str {
    let name_start = path.rfind('/').map_or(0, |i| i + 1);
    match path[name_start..].rfind('.') {
        Some(dot) if dot > 0 => &path[..name_start + dot],
        _ => path,
    }
}

fn file_stem(path: &str) -> &str {
    let stem = strip_extension(path);
    stem.rfind('/').map_or(stem, |i| &stem[i + 1..])
}

fn note_kind(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        Some("markdown")
    } else if lower.ends_with(".org") {
        Some("org")
    } else {
        None
    }
}

/// Drops `file:`, anchors (`#…`, `^…`, `::…`), and surrounding space.
const ASSET_EXTENSIONS: &[&str] = &[
    "png",
    "jpg",
    "jpeg",
    "gif",
    "svg",
    "webp",
    "bmp",
    "avif",
    "pdf",
    "mp3",
    "mp4",
    "wav",
    "ogg",
    "webm",
    "mov",
    "canvas",
    "excalidraw",
    "csv",
    "zip",
];

fn extension(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rfind('.').filter(|d| *d > 0).map(|d| &name[d + 1..])
}

/// Whether a wiki link target names a known non-note file such as an image.
/// Other dots stay part of the note name (`[[Zeile v0.3]]`).
fn is_asset(path: &str) -> bool {
    extension(path).is_some_and(|e| ASSET_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

fn clean_target(target: &str) -> &str {
    let mut t = target.trim();
    if let Some(rest) = t.strip_prefix("file:") {
        t = rest;
    }
    if let Some(i) = t.find("::") {
        t = &t[..i];
    }
    if let Some(i) = t.find(['#', '^']) {
        t = &t[..i];
    }
    t.trim()
}

const EXTERNAL_SCHEMES: &[&str] = &[
    "mailto:",
    "http:",
    "https:",
    "ftp:",
    "id:",
    "elisp:",
    "shell:",
    "attachment:",
    "doi:",
    "news:",
    "irc:",
    "tel:",
    "help:",
    "info:",
    "obsidian:",
    "zotero:",
];

fn is_external(target: &str) -> bool {
    let lower = target.trim_start().to_ascii_lowercase();
    lower.contains("://") || EXTERNAL_SCHEMES.iter().any(|s| lower.starts_with(s))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn snippet(line: &str) -> String {
    let t = line.trim();
    if t.chars().count() <= MAX_SNIPPET_CHARS {
        return t.to_owned();
    }
    let mut cut: String = t.chars().take(MAX_SNIPPET_CHARS - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

// ----- resolution -----------------------------------------------------------

struct Resolver<'a> {
    nodes: &'a [VaultNode],
    by_id: HashMap<String, usize>,
    by_stem_path: HashMap<String, usize>,
    by_name: HashMap<String, usize>,
    by_title: HashMap<String, usize>,
}

impl<'a> Resolver<'a> {
    fn new(nodes: &'a [VaultNode]) -> Self {
        let mut r = Self {
            nodes,
            by_id: HashMap::new(),
            by_stem_path: HashMap::new(),
            by_name: HashMap::new(),
            by_title: HashMap::new(),
        };
        // Nodes are sorted by id, so the first (shallowest-sorting) wins.
        for (i, n) in nodes.iter().enumerate() {
            let id = n.id.to_lowercase();
            r.by_stem_path
                .entry(strip_extension(&id).to_owned())
                .or_insert(i);
            r.by_name.entry(file_stem(&id).to_owned()).or_insert(i);
            r.by_title.entry(n.title.to_lowercase()).or_insert(i);
            r.by_id.entry(id).or_insert(i);
        }
        r
    }

    fn exact(&self, rel_path: &str) -> Option<usize> {
        self.by_id.get(&rel_path.to_lowercase()).copied()
    }

    fn resolve(&self, target: &str) -> Option<usize> {
        if is_external(target) {
            return None;
        }
        let cleaned = clean_target(target);
        let path = normalize_rel_path(cleaned).to_lowercase();
        if path.is_empty() {
            return None;
        }
        let stem = strip_extension(&path);
        if let Some(i) = self
            .by_id
            .get(&path)
            .or_else(|| self.by_stem_path.get(&path))
            .or_else(|| self.by_stem_path.get(stem))
        {
            return Some(*i);
        }
        if path.contains('/') {
            let suffix = format!("/{stem}");
            if let Some(i) = self
                .nodes
                .iter()
                .position(|n| strip_extension(&n.id.to_lowercase()).ends_with(&suffix))
            {
                return Some(i);
            }
        } else if let Some(i) = self.by_name.get(&path).or_else(|| self.by_name.get(stem)) {
            return Some(*i);
        }
        self.by_title.get(&cleaned.to_lowercase()).copied()
    }
}

// ----- note parsing ---------------------------------------------------------

#[derive(Debug)]
struct RawLink {
    target: String,
    label: String,
    line: usize,
    snippet: String,
    /// Resolve relative to the source note's directory first.
    relative: bool,
}

#[derive(Debug, Default)]
struct ParsedNote {
    title: Option<String>,
    tags: BTreeSet<String>,
    todo_open: usize,
    todo_done: usize,
    links: Vec<RawLink>,
}

fn wiki_link_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // `[[target]]`, `[[target|alias]]`, `[[target][label]]`.
    RE.get_or_init(|| {
        Regex::new(r"!?\[\[([^\[\]]+)\](?:\[([^\[\]]*)\])?\]").expect("valid wiki link regex")
    })
}

fn md_link_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // `[label](target)`, `[label](<target with spaces>)`, `[label](target "title")`.
    RE.get_or_init(|| {
        Regex::new(r#"(!?)\[([^\[\]]*)\]\(\s*(?:<([^>]*)>|([^)\s]+))(?:\s+"[^"]*")?\s*\)"#)
            .expect("valid markdown link regex")
    })
}

fn url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:[a-zA-Z][a-zA-Z0-9+.-]*://|mailto:)\S+").expect("valid url regex")
    })
}

fn hashtag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:^|[\s(\[,;])#([\p{L}\p{N}_\-/]+)").expect("valid hashtag regex")
    })
}

fn checkbox_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(?:[-*+]|\d+[.)])\s+\[([ xX\-])\]").expect("valid checkbox regex")
    })
}

/// Replaces `range` with spaces so byte offsets stay put.
fn blank(s: &mut String, range: std::ops::Range<usize>) {
    let len = range.len();
    s.replace_range(range, &" ".repeat(len));
}

/// Blanks `` `inline code` `` spans.
fn blank_inline_code(s: &mut String) {
    let mut start = None;
    let ticks: Vec<usize> = s.match_indices('`').map(|(i, _)| i).collect();
    for i in ticks {
        match start.take() {
            None => start = Some(i),
            Some(open) => blank(s, open..i + 1),
        }
    }
}

fn add_tag(tags: &mut BTreeSet<String>, raw: &str) {
    let t = raw
        .trim()
        .trim_start_matches('#')
        .trim_matches(':')
        .trim_matches('/');
    if !t.is_empty() && !t.chars().all(|c| c.is_ascii_digit() || c == '/') {
        tags.insert(t.to_lowercase());
    }
}

fn is_markdown_heading(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let level = trimmed.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &trimmed[level..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    Some((level, rest.trim().trim_end_matches('#').trim_end()))
}

fn count_checkbox(line: &str, note: &mut ParsedNote) {
    if let Some(c) = checkbox_re().captures(line) {
        if matches!(&c[1], "x" | "X") {
            note.todo_done += 1;
        } else {
            note.todo_open += 1;
        }
    }
}

/// Extracts wiki and relative links from `line`, blanking them in `work`.
fn extract_links(line: &str, work: &mut String, line_idx: usize, out: &mut Vec<RawLink>) {
    let mut found: Vec<(usize, RawLink)> = Vec::new();
    let mut spans = Vec::new();
    for c in wiki_link_re().captures_iter(work) {
        let whole = c.get(0).expect("match");
        spans.push(whole.range());
        let inner = &c[1];
        let (target, alias) = match c.get(2) {
            Some(label) => (inner, Some(label.as_str())),
            None => match inner.split_once('|') {
                Some((t, a)) => (t.trim_end_matches('\\'), Some(a)),
                None => (inner, None),
            },
        };
        let target = target.trim();
        if target.is_empty()
            || is_external(target)
            || target.starts_with(['*', '#', '^'])
            || clean_target(target).is_empty()
            || (whole.as_str().starts_with('!')
                && zeile_core::document::code_embed_language(Path::new(clean_target(target)))
                    .is_some()
                && target.contains('#'))
            || is_asset(clean_target(target))
        {
            continue;
        }
        let relative =
            target.starts_with("file:") || target.starts_with("./") || target.starts_with("../");
        let label = alias.map_or(target, str::trim);
        found.push((
            whole.start(),
            RawLink {
                target: target.to_owned(),
                label: if label.is_empty() { target } else { label }.to_owned(),
                line: line_idx,
                snippet: snippet(line),
                relative,
            },
        ));
    }
    for r in spans {
        blank(work, r);
    }
    let mut spans = Vec::new();
    for c in md_link_re().captures_iter(work) {
        let whole = c.get(0).expect("match");
        spans.push(whole.range());
        if !c[1].is_empty() {
            continue; // image
        }
        let raw = c
            .get(3)
            .or_else(|| c.get(4))
            .map_or("", |m| m.as_str())
            .trim();
        if raw.is_empty() || raw.starts_with('#') || is_external(raw) {
            continue;
        }
        let target = percent_decode(raw);
        let path = clean_target(&target);
        if extension(path).is_some() && note_kind(path).is_none() {
            continue; // an asset or source file, not a note
        }
        let label = c[2].trim();
        found.push((
            whole.start(),
            RawLink {
                label: if label.is_empty() { path } else { label }.to_owned(),
                target,
                line: line_idx,
                snippet: snippet(line),
                relative: true,
            },
        ));
    }
    for r in spans {
        blank(work, r);
    }
    found.sort_by_key(|(at, _)| *at);
    out.extend(found.into_iter().map(|(_, l)| l));
}

fn parse_front_matter(lines: &[&str], note: &mut ParsedNote) -> usize {
    if lines.first().map(|l| l.trim()) != Some("---") {
        return 0;
    }
    let Some(end) = lines
        .iter()
        .skip(1)
        .position(|l| matches!(l.trim(), "---" | "..."))
    else {
        return 0;
    };
    let body = &lines[1..=end];
    let mut in_tags = false;
    for line in body {
        let trimmed = line.trim();
        if in_tags {
            if let Some(item) = trimmed.strip_prefix("- ") {
                add_tag(&mut note.tags, item.trim_matches(['"', '\'']));
                continue;
            }
            if trimmed.is_empty() {
                continue;
            }
            in_tags = false;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "title" if !value.is_empty() => {
                note.title = Some(value.trim_matches(['"', '\'']).to_owned());
            }
            "tags" | "tag" => {
                if value.is_empty() {
                    in_tags = true;
                } else {
                    let list = value.trim_start_matches('[').trim_end_matches(']');
                    for t in list.split([',', ' ']) {
                        add_tag(&mut note.tags, t.trim().trim_matches(['"', '\'']));
                    }
                }
            }
            _ => {}
        }
    }
    end + 2
}

fn parse_markdown(text: &str) -> ParsedNote {
    let mut note = ParsedNote::default();
    let lines: Vec<&str> = rope_lines(text).collect();
    let start = parse_front_matter(&lines, &mut note);
    let mut fence: Option<&'static str> = None;
    for (idx, line) in lines.iter().enumerate().skip(start) {
        let trimmed = line.trim_start();
        let marker = if trimmed.starts_with("```") {
            Some("```")
        } else if trimmed.starts_with("~~~") {
            Some("~~~")
        } else {
            None
        };
        if let Some(m) = marker {
            match fence {
                Some(open) if open == m => fence = None,
                Some(_) => {}
                None => fence = Some(m),
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let heading = is_markdown_heading(line);
        if let Some((1, title)) = heading
            && note.title.is_none()
            && !title.is_empty()
        {
            note.title = Some(title.to_owned());
        }
        count_checkbox(line, &mut note);
        if let Some(word) = trimmed.split([' ', ':']).next()
            && trimmed.len() > word.len()
            && (ORG_OPEN_STATES.contains(&word) || word == "DONE")
        {
            if word == "DONE" {
                note.todo_done += 1;
            } else {
                note.todo_open += 1;
            }
        }
        let mut work = (*line).to_owned();
        blank_inline_code(&mut work);
        extract_links(line, &mut work, idx, &mut note.links);
        if heading.is_some() {
            continue;
        }
        let urls: Vec<_> = url_re().find_iter(&work).map(|m| m.range()).collect();
        for r in urls {
            blank(&mut work, r);
        }
        for c in hashtag_re().captures_iter(&work) {
            add_tag(&mut note.tags, &c[1]);
        }
    }
    note
}

fn org_keyword<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let t = line.trim_start();
    let head = t.get(..key.len())?;
    head.eq_ignore_ascii_case(key)
        .then(|| t[key.len()..].trim())
}

fn parse_org(text: &str) -> ParsedNote {
    let mut note = ParsedNote::default();
    let mut in_block = false;
    for (idx, line) in rope_lines(text).enumerate() {
        match org_block_marker(line) {
            Some(open) => {
                in_block = open;
                continue;
            }
            None if in_block => continue,
            None => {}
        }
        if let Some(title) = org_keyword(line, "#+TITLE:") {
            if note.title.is_none() && !title.is_empty() {
                note.title = Some(title.to_owned());
            }
            continue;
        }
        if let Some(value) = org_keyword(line, "#+FILETAGS:") {
            for t in value.split([':', ' ', '\t']) {
                add_tag(&mut note.tags, t);
            }
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed == "#" || trimmed.starts_with("# ") || trimmed.starts_with("#+") {
            continue; // comment or other keyword
        }
        if let Some(h) = parse_org_heading(line) {
            if ORG_OPEN_STATES.contains(&h.state) {
                note.todo_open += 1;
            } else if h.state == "DONE" {
                note.todo_done += 1;
            }
            for t in &h.tags {
                add_tag(&mut note.tags, t);
            }
        } else {
            count_checkbox(line, &mut note);
        }
        let mut work = (*line).to_owned();
        extract_links(line, &mut work, idx, &mut note.links);
    }
    note
}

// ----- builders -------------------------------------------------------------

/// Builds the graph from `(rel_path, contents)` pairs. Paths are normalized;
/// non-`.md`/`.org` paths and later duplicates are ignored.
#[must_use]
pub fn build_vault_graph_from_docs(docs: &[(String, String)]) -> VaultGraph {
    let mut parsed: BTreeMap<String, (&'static str, ParsedNote)> = BTreeMap::new();
    for (rel_path, contents) in docs {
        let id = normalize_rel_path(rel_path);
        let Some(kind) = note_kind(&id) else {
            continue;
        };
        if id.is_empty() || parsed.contains_key(&id) {
            continue;
        }
        let note = if kind == "org" {
            parse_org(contents)
        } else {
            parse_markdown(contents)
        };
        parsed.insert(id, (kind, note));
    }
    let mut nodes: Vec<VaultNode> = parsed
        .iter()
        .map(|(id, (kind, note))| VaultNode {
            id: id.clone(),
            rel_path: id.clone(),
            title: note
                .title
                .clone()
                .unwrap_or_else(|| file_stem(id).to_owned()),
            kind: (*kind).to_owned(),
            tags: note.tags.iter().cloned().collect(),
            todo_open: note.todo_open,
            todo_done: note.todo_done,
            in_degree: 0,
            out_degree: 0,
        })
        .collect();

    let mut edges = Vec::new();
    let mut seen: HashSet<(String, String, usize)> = HashSet::new();
    let mut pairs: HashSet<(usize, usize)> = HashSet::new();
    {
        let resolver = Resolver::new(&nodes);
        for (from_idx, (id, (_, note))) in parsed.iter().enumerate() {
            for link in &note.links {
                let cleaned = clean_target(&link.target);
                let joined = if link.relative {
                    let rel = cleaned
                        .strip_prefix('/')
                        .map_or_else(|| format!("{}/{cleaned}", parent_dir(id)), str::to_owned);
                    Some(normalize_rel_path(&rel))
                } else {
                    None
                };
                let resolved = joined
                    .as_deref()
                    .and_then(|j| {
                        resolver.exact(j).or_else(|| {
                            note_kind(j)
                                .is_none()
                                .then(|| {
                                    resolver
                                        .exact(&format!("{j}.md"))
                                        .or_else(|| resolver.exact(&format!("{j}.org")))
                                })
                                .flatten()
                        })
                    })
                    .or_else(|| resolver.resolve(&link.target));
                let (to, broken) = match resolved {
                    Some(to_idx) => {
                        if to_idx != from_idx {
                            pairs.insert((from_idx, to_idx));
                        }
                        (nodes[to_idx].id.clone(), false)
                    }
                    None => (joined.unwrap_or_else(|| normalize_rel_path(cleaned)), true),
                };
                if !seen.insert((id.clone(), to.clone(), link.line)) {
                    continue;
                }
                edges.push(VaultEdge {
                    from: id.clone(),
                    to,
                    label: link.label.clone(),
                    line: link.line,
                    snippet: link.snippet.clone(),
                    broken,
                });
            }
        }
    }
    for (from, to) in pairs {
        nodes[from].out_degree += 1;
        nodes[to].in_degree += 1;
    }
    VaultGraph { nodes, edges }
}

/// Walks the workspace's `.md` and `.org` notes (respecting `.gitignore`,
/// skipping `target`, `node_modules`, and `.git`; at most
/// [`MAX_VAULT_NOTES`] notes of at most [`MAX_NOTE_BYTES`] each) and builds
/// the graph.
#[must_use]
pub fn build_vault_graph(root: &Path) -> VaultGraph {
    let mut docs = Vec::new();
    for entry in workspace_walker(root).flatten() {
        if docs.len() >= MAX_VAULT_NOTES {
            break;
        }
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel = relative_slash_path(root, entry.path());
        if note_kind(&rel).is_none() || entry.metadata().is_ok_and(|m| m.len() > MAX_NOTE_BYTES) {
            continue;
        }
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        docs.push((rel, String::from_utf8_lossy(&bytes).into_owned()));
    }
    build_vault_graph_from_docs(&docs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn backlink_lines_count_form_feeds_as_breaks() {
        let g = build_vault_graph_from_docs(&[
            ("a.md".into(), "# A\n\u{000C}\nsee [[b]]\n".into()),
            ("b.md".into(), "# B\n".into()),
            (
                "c.org".into(),
                "#+TITLE: C\n\u{000C}\n[[file:b.md]]\n".into(),
            ),
        ]);
        let lines: Vec<(String, usize)> = g
            .backlinks_for("b.md")
            .into_iter()
            .map(|h| (h.source_path, h.line))
            .collect();
        assert_eq!(lines, [("a.md".to_owned(), 3), ("c.org".to_owned(), 3)]);
    }

    fn docs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(p, c)| ((*p).to_owned(), (*c).to_owned()))
            .collect()
    }

    #[test]
    fn code_embeds_are_not_broken_note_links() {
        let graph = build_vault_graph_from_docs(&docs(&[
            (
                "plan.md",
                "![[src/lib.rs#retry]]\n![[client.py#retry]]\n![[cfg.toml#L2-L3]]\n[[design]]\n[[missing]]",
            ),
            ("design.md", "# Design"),
        ]));
        assert_eq!(graph.edges.len(), 2);
        assert_eq!(graph.backlinks_for("design.md").len(), 1);
    }

    fn demo() -> VaultGraph {
        build_vault_graph_from_docs(&docs(&[
            (
                "index.md",
                "---\ntags: [hub, Start]\n---\n# Welcome\nSee [[Architecture]] and [[notes/ideas|my ideas]].\n\
                 Also [the plan](plan.org) and [web](https://example.com/x.md) and ![img](pic.png).\n\
                 Missing: [[Nowhere]] #todo/later #123 http://x.y/#frag\n\
                 ```\n[[Architecture]] #codetag\n```\n- [ ] open task\n- [x] done task\n",
            ),
            (
                "notes/architecture.md",
                "# Architecture\nBack to [home](../index.md). Uses `[[not a link]]` and #design.\n\
                 ## Heading #nottag\nTODO: write more\n",
            ),
            (
                "notes/ideas.md",
                "Ideas without heading, link [[architecture#Layers]].\n",
            ),
            (
                "plan.org",
                "#+TITLE: The Plan\n#+FILETAGS: :planning:work:\n* TODO [#A] Build graph :graph:\n\
                 ** DONE Parse links\n** CANCELLED drop\n- [ ] checkbox\n\
                 See [[file:notes/architecture.md][architecture]] and [[Welcome]] and [[https://x.org][web]].\n\
                 #+BEGIN_SRC rust\n[[ideas]]\n#+END_SRC\n# [[ideas]] commented\n[[*Build graph]]\n",
            ),
            ("README.txt", "[[index]]"),
        ]))
    }

    #[test]
    fn nodes_titles_tags_and_tasks() {
        let g = demo();
        let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "index.md",
                "notes/architecture.md",
                "notes/ideas.md",
                "plan.org"
            ]
        );
        let index = g.node("index.md").unwrap();
        assert_eq!(index.title, "Welcome");
        assert_eq!(index.kind, "markdown");
        assert_eq!(index.tags, vec!["hub", "start", "todo/later"]);
        assert_eq!((index.todo_open, index.todo_done), (1, 1));
        let arch = g.node("notes/architecture.md").unwrap();
        assert_eq!(arch.tags, vec!["design"]);
        assert_eq!((arch.todo_open, arch.todo_done), (1, 0));
        assert_eq!(g.node("notes/ideas.md").unwrap().title, "ideas");
        let plan = g.node("plan.org").unwrap();
        assert_eq!(plan.title, "The Plan");
        assert_eq!(plan.kind, "org");
        assert_eq!(plan.tags, vec!["graph", "planning", "work"]);
        assert_eq!((plan.todo_open, plan.todo_done), (2, 1));
    }

    #[test]
    fn edges_and_degrees() {
        let g = demo();
        let out: Vec<(&str, bool, &str)> = g
            .outgoing_for("index.md")
            .iter()
            .map(|e| (e.to.as_str(), e.broken, e.label.as_str()))
            .collect();
        assert_eq!(
            out,
            vec![
                ("notes/architecture.md", false, "Architecture"),
                ("notes/ideas.md", false, "my ideas"),
                ("plan.org", false, "the plan"),
                ("Nowhere", true, "Nowhere"),
            ]
        );
        let plan_out: Vec<&str> = g
            .outgoing_for("plan.org")
            .iter()
            .map(|e| e.to.as_str())
            .collect();
        assert_eq!(plan_out, vec!["notes/architecture.md", "index.md"]);
        let arch = g.node("notes/architecture.md").unwrap();
        assert_eq!((arch.in_degree, arch.out_degree), (3, 1));
        let index = g.node("index.md").unwrap();
        assert_eq!((index.in_degree, index.out_degree), (2, 3));
        let ideas_edge = &g.outgoing_for("notes/ideas.md")[0];
        assert_eq!(ideas_edge.line, 0);
        assert_eq!(ideas_edge.to, "notes/architecture.md");
        assert!(ideas_edge.snippet.starts_with("Ideas without heading"));
    }

    #[test]
    fn backlinks_resolution_and_tags() {
        let g = demo();
        let back = g.backlinks_for("notes/architecture.md");
        let sources: Vec<(&str, &str, usize)> = back
            .iter()
            .map(|b| (b.source_path.as_str(), b.source_title.as_str(), b.line))
            .collect();
        assert_eq!(
            sources,
            vec![
                ("index.md", "Welcome", 4),
                ("notes/ideas.md", "ideas", 0),
                ("plan.org", "The Plan", 6),
            ]
        );
        assert_eq!(
            g.resolve_link("notes/ideas.md").unwrap().id,
            "notes/ideas.md"
        );
        assert_eq!(g.resolve_link("notes/ideas").unwrap().id, "notes/ideas.md");
        assert_eq!(g.resolve_link("IDEAS").unwrap().id, "notes/ideas.md");
        assert_eq!(g.resolve_link("the plan").unwrap().id, "plan.org");
        assert_eq!(
            g.resolve_link("file:plan.org::*Build").unwrap().id,
            "plan.org"
        );
        assert!(g.resolve_link("https://example.com").is_none());
        assert!(g.resolve_link("nothing").is_none());
        let tags = g.all_tags();
        assert_eq!(tags[0].1, 1);
        assert!(tags.iter().any(|(t, _)| t == "design"));
        assert!(
            !tags
                .iter()
                .any(|(t, _)| t == "codetag" || t == "123" || t == "nottag")
        );
    }

    #[test]
    fn json_round_trip_and_snippet_truncation() {
        let long = format!("[[target]] {}", "word ".repeat(60));
        let g = build_vault_graph_from_docs(&docs(&[("a.md", &long), ("target.md", "")]));
        let e = &g.edges[0];
        assert!(e.snippet.ends_with('…'));
        assert!(e.snippet.chars().count() <= MAX_SNIPPET_CHARS);
        let back: VaultGraph = serde_json::from_str(&g.to_json()).unwrap();
        assert_eq!(back, g);
    }

    #[test]
    fn walks_workspace() {
        let dir = TempDir::new("vault");
        dir.write(".gitignore", "private/\n");
        dir.write("a.md", "# A\n[[b]]\n");
        dir.write("sub/b.org", "#+TITLE: Bee\n[[file:../a.md][a]]\n");
        dir.write("private/c.md", "[[a]]\n");
        dir.write("node_modules/d.md", "[[a]]\n");
        dir.write("src/main.rs", "// [[a]]\n");
        let g = build_vault_graph(dir.path());
        let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, vec!["a.md", "sub/b.org"]);
        assert_eq!(g.edges.len(), 2);
        assert!(g.edges.iter().all(|e| !e.broken));
        assert_eq!(g.node("a.md").unwrap().in_degree, 1);
    }
}
