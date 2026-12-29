//! Notes, Org, and focus: the vault graph and Org agenda (disk scans overlaid with open,
//! possibly unsaved buffers), link following, outline folds, the Knowledge Graph pane, and
//! zen / minimal chrome.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use zeile_core::{
    BufferId, BufferKind, CommandId, LanguageId, LineIdx, PaneId, PanelBuffer, ProjectionKind,
    Severity,
};
use zeile_display::{OutlineSyntax, all_heading_fold_ranges, outline_heading_levels};
use zeile_protocol::{
    Action, OrgTaskInfo, UiDocument, VaultGraphInfo, VaultLinkInfo, VaultNoteInfo, json_payload,
};
use zeile_services::{
    OrgAgendaItem, VaultEdge, VaultGraph, build_vault_graph_from_docs, normalize_rel_path,
    scan_org_text,
};

use crate::controller::Controller;

/// The plugin that draws the knowledge graph and backlinks.
pub(crate) const VAULT_PLUGIN: &str = "vault_graph";
/// The plugin that edits Org headings and renders the agenda.
pub(crate) const ORG_PLUGIN: &str = "org_mode";
/// Title of the Knowledge Graph pane.
const GRAPH_TITLE: &str = "Knowledge Graph";

/// The vault graph and agenda plugins see: disk scans with open note buffers laid over them,
/// plus their JSON payloads.
#[derive(Debug, Default)]
pub(crate) struct Knowledge {
    key: u64,
    pub(crate) graph: VaultGraph,
    pub(crate) graph_json: String,
    pub(crate) agenda_json: String,
}

/// Global fold visibility of a pane, cycled by `S-tab`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum FoldCycle {
    #[default]
    ShowAll,
    Overview,
    Contents,
}

impl FoldCycle {
    const fn next(self) -> Self {
        match self {
            Self::ShowAll => Self::Overview,
            Self::Overview => Self::Contents,
            Self::Contents => Self::ShowAll,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::ShowAll => "Show all",
            Self::Overview => "Overview",
            Self::Contents => "Contents",
        }
    }
}

/// A note buffer as the vault sees it.
struct NoteDoc {
    rel: String,
    text: String,
    org: bool,
}

/// `item` as the agenda JSON the `org_mode` plugin decodes: every field present.
fn task_info(item: &OrgAgendaItem) -> OrgTaskInfo {
    OrgTaskInfo {
        path: item.path.clone(),
        line: item.line,
        level: item.level,
        state: item.state.clone(),
        priority: item.priority.clone().unwrap_or_default(),
        title: item.title.clone(),
        tags: item.tags.clone(),
        scheduled: item.scheduled.clone().unwrap_or_default(),
        deadline: item.deadline.clone().unwrap_or_default(),
    }
}

/// `graph` as the JSON the `vault_graph` plugin decodes.
pub(crate) fn graph_info(graph: &VaultGraph) -> VaultGraphInfo {
    VaultGraphInfo {
        nodes: graph
            .nodes
            .iter()
            .map(|n| VaultNoteInfo {
                id: n.id.clone(),
                rel_path: n.rel_path.clone(),
                title: n.title.clone(),
                kind: n.kind.clone(),
                tags: n.tags.clone(),
                todo_open: n.todo_open,
                todo_done: n.todo_done,
                in_degree: n.in_degree,
                out_degree: n.out_degree,
            })
            .collect(),
        edges: graph
            .edges
            .iter()
            .map(|e| VaultLinkInfo {
                from: e.from.clone(),
                to: e.to.clone(),
                label: e.label.clone(),
                line: e.line,
                snippet: e.snippet.clone(),
                broken: e.broken,
            })
            .collect(),
    }
}

/// A stand-in document for a disk note that is not open, carrying the title links resolve by.
fn stub_text(title: &str, org: bool) -> String {
    if org {
        format!("#+TITLE: {title}\n")
    } else {
        format!("# {title}\n")
    }
}

/// Recomputes distinct in- and out-degrees from resolved edges.
fn recount_degrees(graph: &mut VaultGraph) {
    let mut out: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut inc: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for e in graph.edges.iter().filter(|e| !e.broken && e.from != e.to) {
        out.entry(&e.from).or_default().insert(&e.to);
        inc.entry(&e.to).or_default().insert(&e.from);
    }
    let out: BTreeMap<String, usize> = out
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.len()))
        .collect();
    let inc: BTreeMap<String, usize> = inc
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.len()))
        .collect();
    for n in &mut graph.nodes {
        n.out_degree = out.get(&n.id).copied().unwrap_or(0);
        n.in_degree = inc.get(&n.id).copied().unwrap_or(0);
    }
}

/// The vault graph of `disk` with `open` notes laid over it: open notes replace their disk
/// versions (so unsaved edits count), and links from open notes resolve against every note.
fn overlay_graph(disk: &VaultGraph, open: &[NoteDoc]) -> VaultGraph {
    if open.is_empty() {
        return disk.clone();
    }
    let open_ids: HashSet<String> = open.iter().map(|d| normalize_rel_path(&d.rel)).collect();
    let mut docs: Vec<(String, String)> = open
        .iter()
        .map(|d| (d.rel.clone(), d.text.clone()))
        .collect();
    let stubs: Vec<_> = disk
        .nodes
        .iter()
        .filter(|n| !open_ids.contains(&n.id))
        .collect();
    for n in &stubs {
        docs.push((n.rel_path.clone(), stub_text(&n.title, n.kind == "org")));
    }
    let mut graph = build_vault_graph_from_docs(&docs);
    let stub_ids: HashSet<&str> = stubs.iter().map(|n| n.id.as_str()).collect();
    for node in &mut graph.nodes {
        if let Some(d) = stubs.iter().find(|s| s.id == node.id) {
            node.clone_from(d);
        }
    }
    graph.edges.retain(|e| !stub_ids.contains(e.from.as_str()));
    let known: HashSet<String> = graph.nodes.iter().map(|n| n.id.clone()).collect();
    graph.edges.extend(
        disk.edges
            .iter()
            .filter(|e| stub_ids.contains(e.from.as_str()))
            .map(|e| VaultEdge {
                broken: e.broken && !known.contains(&e.to),
                ..e.clone()
            }),
    );
    graph
        .edges
        .sort_by(|a, b| (&a.from, a.line).cmp(&(&b.from, b.line)));
    recount_degrees(&mut graph);
    graph
}

/// Disk agenda items with open Org buffers rescanned in place of their files.
fn overlay_agenda(disk: &[OrgAgendaItem], open: &[NoteDoc]) -> Vec<OrgAgendaItem> {
    let open_org: HashSet<String> = open
        .iter()
        .filter(|d| d.org)
        .map(|d| normalize_rel_path(&d.rel))
        .collect();
    let mut items: Vec<OrgAgendaItem> = disk
        .iter()
        .filter(|i| !open_org.contains(&normalize_rel_path(&i.path)))
        .cloned()
        .collect();
    for d in open.iter().filter(|d| d.org) {
        items.extend(scan_org_text(&normalize_rel_path(&d.rel), &d.text));
    }
    items.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
    items
}

/// A followed link split into its path and the heading it points into.
#[derive(Debug, PartialEq, Eq)]
struct LinkTarget {
    path: String,
    heading: Option<String>,
}

/// Splits `raw` into a percent-decoded path and its `#Heading` (or Org `::*Heading`)
/// fragment, dropping a `file:` prefix.
fn parse_link_target(raw: &str) -> LinkTarget {
    let t = raw.trim();
    let t = t.strip_prefix("file:").unwrap_or(t);
    let (path, heading) = match t.split_once("::") {
        Some((p, h)) => (p, Some(h.trim_start_matches('*'))),
        None => match t.split_once('#') {
            Some((p, h)) => (p, Some(h)),
            None => (t, None),
        },
    };
    LinkTarget {
        path: percent_decode(path.trim()),
        heading: heading
            .map(|h| percent_decode(h.trim()))
            .filter(|h| !h.is_empty()),
    }
}

/// Decodes `%XX` escapes, keeping malformed ones as written.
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

/// Whether a link names an absolute path: `/…`, `\…`, `~…`, or a Windows drive.
fn is_absolute_target(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with(['/', '\\', '~'])
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// `path` joined onto the workspace directory `base`, with `.` and `..` resolved; `None`
/// when `..` climbs above the workspace root.
fn join_rel(base: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split(['/', '\\']).chain(path.split(['/', '\\'])) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// The text of a Markdown or Org heading line, without markers, TODO state, priority,
/// or tags.
fn heading_title(line: &str) -> String {
    let t = line.trim();
    let t = if t.starts_with('#') {
        t.trim_start_matches('#')
            .trim()
            .trim_end_matches('#')
            .trim()
    } else {
        let t = t.trim_start_matches('*').trim();
        let t = match t.split_once(' ') {
            Some((word, rest))
                if word.len() > 1 && word.chars().all(|c| c.is_ascii_uppercase() || c == '-') =>
            {
                rest.trim()
            }
            _ => t,
        };
        let t = match t.strip_prefix("[#") {
            Some(rest) if rest.get(1..2) == Some("]") => rest[2..].trim(),
            _ => t,
        };
        match t.rfind(" :") {
            Some(i) if t.ends_with(':') => t[..i].trim(),
            _ => t,
        }
    };
    t.to_owned()
}

/// A GitHub-style anchor: lowercase, spaces and dashes as `-`, other punctuation dropped.
fn slug(s: &str) -> String {
    s.trim()
        .chars()
        .filter_map(|c| match c {
            c if c.is_alphanumeric() || c == '_' => Some(c.to_lowercase().next().unwrap_or(c)),
            ' ' | '-' => Some('-'),
            _ => None,
        })
        .collect()
}

/// Where a link or a path leads.
pub(crate) enum Target {
    Open(BufferId),
    File(PathBuf),
    /// Nothing is there yet. A note of this name can be written.
    New(String),
}

impl Controller {
    // ----- note paths ----------------------------------------------------------------

    /// The workspace-relative path a text buffer is known by: its path, or the display name
    /// of a pathless (scratch) buffer.
    pub(crate) fn note_path(&self, id: BufferId) -> Option<String> {
        let doc = self.text_doc(id)?;
        Some(match doc.path() {
            Some(p) => self.rel_path(p),
            // Scratch examples must never shadow real files or vault entries.
            None if self.live_notes.is_tour_buffer(id) => return None,
            None => doc.title(),
        })
    }

    /// Open Markdown and Org buffers, unsaved edits included.
    fn note_docs(&self) -> Vec<NoteDoc> {
        let mut out: Vec<NoteDoc> = self
            .ws
            .buffers()
            .filter_map(|(id, b)| {
                let doc = b.as_text_document()?;
                let org = doc.language() == LanguageId::Org;
                if !org && doc.language() != LanguageId::Markdown {
                    return None;
                }
                Some(NoteDoc {
                    rel: self.note_path(id)?,
                    text: doc.text().to_string(),
                    org,
                })
            })
            .collect();
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        out.dedup_by(|a, b| normalize_rel_path(&a.rel) == normalize_rel_path(&b.rel));
        out
    }

    /// A cheap fingerprint of every input of [`Self::knowledge`].
    pub(crate) fn knowledge_key(&self) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        self.knowledge_rev.hash(&mut h);
        for (id, b) in self.ws.buffers() {
            if let Some(doc) = b.as_text_document()
                && doc.language().is_rich_prose()
            {
                (id.0, doc.revision().0, doc.path()).hash(&mut h);
            }
        }
        h.finish()
    }

    /// The vault graph and agenda with open buffers overlaid, rebuilt only when an input
    /// changed.
    pub(crate) fn knowledge(&self) -> Rc<Knowledge> {
        let key = self.knowledge_key();
        if let Some(k) = self.knowledge_cache.borrow().as_ref()
            && k.key == key
        {
            return Rc::clone(k);
        }
        let open = self.note_docs();
        let graph = overlay_graph(&self.vault_disk, &open);
        let agenda = overlay_agenda(&self.agenda_disk, &open);
        let graph_json = json_payload(&graph_info(&graph))
            .unwrap_or_else(|_| zeile_plugin_host::EMPTY_VAULT_GRAPH_JSON.to_owned());
        let tasks: Vec<OrgTaskInfo> = agenda.iter().map(task_info).collect();
        let agenda_json = json_payload(&tasks).unwrap_or_else(|_| "[]".to_owned());
        let k = Rc::new(Knowledge {
            key,
            graph,
            graph_json,
            agenda_json,
        });
        *self.knowledge_cache.borrow_mut() = Some(Rc::clone(&k));
        k
    }

    /// Asks the services for a fresh disk scan of notes and Org files.
    pub(crate) fn request_knowledge(&mut self) {
        if self.offline {
            return;
        }
        self.vault_request = Some(self.hub.request_vault_graph());
        self.agenda_request = Some(self.hub.request_org_agenda());
    }

    /// A disk scan arrived.
    pub(crate) fn on_vault_graph(&mut self, request: zeile_services::RequestId, graph: VaultGraph) {
        if self.vault_request.is_some_and(|r| r > request) {
            return;
        }
        self.vault_disk = graph;
        self.knowledge_rev += 1;
        self.inputs_rev += 1;
        self.refresh_plugin(VAULT_PLUGIN);
    }

    pub(crate) fn on_org_agenda(
        &mut self,
        request: zeile_services::RequestId,
        items: Vec<OrgAgendaItem>,
    ) {
        if self.agenda_request.is_some_and(|r| r > request) {
            return;
        }
        self.agenda_disk = items;
        self.knowledge_rev += 1;
        self.inputs_rev += 1;
        self.refresh_plugin(ORG_PLUGIN);
    }

    /// A note file changed on disk.
    pub(crate) fn is_note_path(path: &Path) -> bool {
        path.extension().is_some_and(|e| {
            let e = e.to_string_lossy().to_ascii_lowercase();
            matches!(e.as_str(), "md" | "markdown" | "org")
        })
    }

    // ----- opening notes -------------------------------------------------------------

    /// The open text buffer known by `target` (a relative path or a scratch name).
    pub(crate) fn buffer_for_note(&self, target: &str) -> Option<BufferId> {
        let want = normalize_rel_path(target);
        if want.is_empty() {
            return None;
        }
        self.ws.buffers().find_map(|(id, b)| {
            b.as_text_document()?;
            let rel = normalize_rel_path(&self.note_path(id)?);
            (rel == want).then_some(id)
        })
    }

    /// Shows an open buffer in the text pane.
    pub(crate) fn show_text_buffer(&mut self, id: BufferId) {
        if let Some(pane) = self.pane_showing(id) {
            self.ws.focus_pane(pane);
        } else {
            self.focus_text_pane();
            self.ws.show_buffer(id);
        }
        self.source = Some(id);
        self.bump();
    }

    /// What `target` names: an open buffer, a file, or (with `notes`) a vault note it
    /// resolves to. With `create`, a target that resolves to nothing is a new note.
    pub(crate) fn find_target(
        &self,
        target: &str,
        notes: bool,
        create: bool,
    ) -> Result<Target, String> {
        let target = target.trim();
        let target = target.strip_prefix("file:").unwrap_or(target);
        if target.is_empty() {
            return Err(String::new());
        }
        if let Some(id) = self.buffer_for_note(target) {
            return Ok(Target::Open(id));
        }
        let direct = self.resolve(target);
        if direct.is_file() {
            return Ok(Target::File(direct));
        }
        if !notes {
            return Err(format!("File not found: {target}"));
        }
        let resolved = self
            .knowledge()
            .graph
            .resolve_link(target)
            .map(|n| n.rel_path.clone());
        if let Some(rel) = resolved {
            if let Some(id) = self.buffer_for_note(&rel) {
                return Ok(Target::Open(id));
            }
            let path = self.resolve(&rel);
            if path.is_file() {
                return Ok(Target::File(path));
            }
        }
        // Before the vault scan arrives, a bare note name still finds its file.
        let name = target.split(['#', '|']).next().unwrap_or(target).trim();
        if Path::new(name).extension().is_none() {
            for ext in ["md", "org"] {
                let path = self.resolve(&format!("{name}.{ext}"));
                if path.is_file() {
                    return Ok(Target::File(path));
                }
            }
        }
        if !create {
            return Err(format!("Unresolved link: [[{target}]]"));
        }
        Ok(Target::New(name.to_owned()))
    }

    /// Opens what [`Self::find_target`] finds, a new note without saving it. Returns false
    /// (with a status message) when nothing opened.
    pub(crate) fn open_target(&mut self, target: &str, notes: bool, create: bool) -> bool {
        let name = match self.find_target(target, notes, create) {
            Ok(Target::Open(id)) => {
                self.show_text_buffer(id);
                return true;
            }
            Ok(Target::File(path)) => return self.open_disk_note(&path),
            Ok(Target::New(name)) => name,
            Err(why) => {
                if !why.is_empty() {
                    self.status(Severity::Warning, why);
                }
                return false;
            }
        };
        let name = name.as_str();
        let rel = if Path::new(name).extension().is_some() {
            name.to_owned()
        } else {
            format!("{name}.md")
        };
        let title = Path::new(name)
            .file_stem()
            .map_or_else(|| name.to_owned(), |s| s.to_string_lossy().into_owned());
        let language = LanguageId::from_path(Path::new(&rel));
        let body = if language == LanguageId::Org {
            format!("#+TITLE: {title}\n\n")
        } else {
            format!("# {title}\n\n")
        };
        let path = self.resolve(&rel);
        self.open_text(&path, &body, language);
        self.status(Severity::Info, format!("New note {rel} (unsaved)"));
        true
    }

    /// Opens a file on disk, reporting a failure in the status line.
    fn open_disk_note(&mut self, path: &Path) -> bool {
        match self.open_path(path) {
            Ok(_) => true,
            Err(e) => {
                self.status(Severity::Error, e);
                false
            }
        }
    }

    /// The workspace directory (relative, `/`-separated) of the active note, or `""` for a
    /// scratch buffer or a file outside the workspace.
    fn active_note_dir(&self) -> String {
        let Some(path) = self
            .text_doc(self.ws.active_buffer_id())
            .and_then(|d| d.path())
        else {
            return String::new();
        };
        let canon_root = std::fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let parent = path.parent().unwrap_or(path);
        let canon = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        let rel = canon
            .strip_prefix(&canon_root)
            .or_else(|_| parent.strip_prefix(&self.root));
        rel.map_or_else(
            |_| String::new(),
            |r| {
                r.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/")
            },
        )
    }

    /// `rel` (a lexically normalized workspace path) on disk, when it stays inside the
    /// canonical workspace root: the deepest existing ancestor is canonicalized, so a
    /// symlink anywhere on the way that leaves the workspace is refused.
    pub(crate) fn confined_path(&self, rel: &str) -> Option<PathBuf> {
        let canon_root = std::fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let path = self.root.join(rel);
        let mut existing: &Path = &path;
        let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
        let canon = loop {
            match std::fs::canonicalize(existing) {
                Ok(c) => break c,
                // A dangling symlink: where it would write is unknown, so refuse it.
                Err(_) if std::fs::symlink_metadata(existing).is_ok() => return None,
                Err(_) => {
                    rest.push(existing.file_name()?);
                    existing = existing.parent()?;
                }
            }
        };
        let full = rest.iter().rev().fold(canon, |acc, part| acc.join(part));
        full.starts_with(&canon_root).then_some(path)
    }

    /// Opens a link target `path` (already split from its fragment and decoded) followed
    /// from a note in workspace directory `base`: source-relative first, then the
    /// workspace root, then the vault's title and stem resolution. Every disk candidate
    /// must stay inside the workspace.
    fn open_link(&mut self, path: &str, base: &str) -> bool {
        let refuse = |c: &mut Self| {
            c.status(
                Severity::Warning,
                format!("Link leaves the workspace: {path}"),
            );
            false
        };
        if is_absolute_target(path) {
            return refuse(self);
        }
        let explicit = path.starts_with("./") || path.starts_with("../");
        let mut candidates = Vec::new();
        match join_rel(base, path) {
            Some(rel) => candidates.push(rel),
            None => return refuse(self),
        }
        if !explicit
            && !base.is_empty()
            && let Some(rel) = join_rel("", path)
        {
            candidates.push(rel);
        }
        let bare = Path::new(path).extension().is_none();
        let mut tries = Vec::new();
        for rel in candidates {
            if rel.is_empty() {
                continue;
            }
            if bare {
                tries.push(format!("{rel}.md"));
                tries.push(format!("{rel}.org"));
            }
            tries.push(rel);
        }
        for rel in &tries {
            if let Some(id) = self.buffer_for_note(rel) {
                self.show_text_buffer(id);
                return true;
            }
            match self.confined_path(rel) {
                None => return refuse(self),
                Some(p) if p.is_file() => return self.open_disk_note(&p),
                Some(_) => {}
            }
        }
        let resolved = self
            .knowledge()
            .graph
            .resolve_link(path)
            .map(|n| n.rel_path.clone());
        if let Some(rel) = resolved.and_then(|r| join_rel("", &r)) {
            if let Some(id) = self.buffer_for_note(&rel) {
                self.show_text_buffer(id);
                return true;
            }
            match self.confined_path(&rel) {
                None => return refuse(self),
                Some(p) if p.is_file() => return self.open_disk_note(&p),
                Some(_) => {}
            }
        }
        self.status(Severity::Warning, format!("Unresolved link: [[{path}]]"));
        false
    }

    /// Moves the caret to the heading named `heading` (by text or anchor slug) in the
    /// active buffer.
    fn jump_to_heading(&mut self, heading: &str) -> bool {
        let Some(text) = self.ws.active_text().cloned() else {
            return false;
        };
        let levels = outline_heading_levels(&text, OutlineSyntax::detect(&text));
        let want = slug(heading);
        let found = levels.iter().enumerate().find_map(|(line, level)| {
            (*level)?;
            let title = heading_title(&text.line_text_without_newline(LineIdx(line)));
            (title.eq_ignore_ascii_case(heading.trim()) || slug(&title) == want).then_some(line)
        });
        match found {
            Some(line) => {
                self.goto(line, 0);
                true
            }
            None => {
                self.status(Severity::Warning, format!("Heading not found: {heading}"));
                false
            }
        }
    }

    /// `g f`: follows the wikilink, Org link, or Markdown link under the cursor, relative
    /// to the note it is in and never outside the workspace. A `#Heading` (or Org
    /// `::*Heading`) fragment moves the caret to that heading.
    pub(crate) fn follow_link(&mut self) {
        let Some(text) = self.ws.active_text().cloned() else {
            self.status(Severity::Info, "No link under the cursor");
            return;
        };
        let pane = self.ws.active_pane();
        let at = pane.selections.primary().cursor(&text);
        let line = text.byte_to_line(at).0;
        let col = at.0 - text.line_start_byte(LineIdx(line)).0;
        if self
            .ws
            .active_document()
            .is_some_and(|doc| doc.language() == LanguageId::Markdown)
            && zeile_display::code_embed_in_line(&text.line_text_without_newline(LineIdx(line)))
                .is_some()
        {
            let parsed = zeile_display::parse_markdown_document(&text);
            if parsed.blocks().iter().any(|b| {
                b.start_line == line
                    && matches!(b.kind, zeile_display::MarkdownBlockKind::CodeEmbed { .. })
            }) {
                self.open_embed(pane.id, line);
            } else {
                self.status(Severity::Info, "No live link under the cursor");
            }
            return;
        }
        let Some(target) = zeile_display::link_target_at(&text, line, col) else {
            self.status(Severity::Info, "No link under the cursor");
            return;
        };
        let lower = target.trim_start().to_ascii_lowercase();
        if lower.contains("://") || lower.starts_with("mailto:") {
            self.status(Severity::Info, format!("External link: {target}"));
            return;
        }
        let link = parse_link_target(&target);
        if link.path.is_empty() {
            if let Some(h) = &link.heading {
                self.jump_to_heading(h);
                self.note_focus();
            }
            return;
        }
        let base = self.active_note_dir();
        if self.open_link(&link.path, &base) {
            if let Some(h) = &link.heading {
                self.jump_to_heading(h);
            }
            self.note_focus();
        }
    }

    // ----- folds ---------------------------------------------------------------------

    /// `tab`: folds or unfolds the heading subtree around the cursor.
    pub(crate) fn toggle_fold_at_cursor(&mut self) {
        let Some(text) = self.ws.active_text().cloned() else {
            return;
        };
        let at = self.ws.active_pane().selections.primary().cursor(&text);
        let line = text.byte_to_line(at).0;
        let Some((start, end)) = zeile_display::org_subtree_range(&text, line) else {
            self.status(Severity::Info, "No heading to fold here");
            return;
        };
        let pane = self.ws.active_pane_mut();
        if let Some(i) = pane.folds.iter().position(|&(s, _)| s == start) {
            pane.folds.remove(i);
        } else if end > start {
            pane.folds.retain(|&(s, e)| e < start || s > end);
            pane.folds.push((start, end));
            pane.folds.sort_unstable();
            // The caret stays on the visible heading.
            let head = text.line_start_byte(LineIdx(start));
            if at.0 > text.line_end_byte(LineIdx(start)).0 {
                self.ws.set_selections(zeile_core::SelectionSet::from_range(
                    zeile_core::SelectionRange::point(head).min_width_1(&text),
                ));
            }
        } else {
            self.status(Severity::Info, "Heading has nothing to fold");
            return;
        }
        self.bump();
    }

    /// `S-tab`: cycles the active pane through Overview, Contents, and Show all.
    pub(crate) fn cycle_global_folds(&mut self) {
        let Some(text) = self.ws.active_text().cloned() else {
            return;
        };
        let pane_id: PaneId = self.ws.active_pane_id();
        let next = self
            .fold_cycle
            .get(&pane_id)
            .copied()
            .unwrap_or_default()
            .next();
        let cap = match next {
            FoldCycle::ShowAll => None,
            FoldCycle::Overview => Some(1),
            FoldCycle::Contents => {
                let deepest = outline_heading_levels(&text, OutlineSyntax::detect(&text))
                    .into_iter()
                    .flatten()
                    .max()
                    .unwrap_or(1);
                Some(deepest.max(1))
            }
        };
        let folds: Vec<(usize, usize)> = all_heading_fold_ranges(&text, cap)
            .into_iter()
            .map(zeile_display::FoldRange::as_pair)
            .collect();
        // Keep the caret on a visible line: the heading of the fold that hides it.
        let at = self.ws.active_pane().selections.primary().cursor(&text);
        let line = text.byte_to_line(at).0;
        let hidden_by = folds.iter().find(|&&(s, e)| line > s && line <= e).copied();
        self.ws.active_pane_mut().folds = folds;
        if let Some((s, _)) = hidden_by {
            let head = text.line_start_byte(LineIdx(s));
            self.ws.set_selections(zeile_core::SelectionSet::from_range(
                zeile_core::SelectionRange::point(head).min_width_1(&text),
            ));
        }
        self.fold_cycle.insert(pane_id, next);
        self.status(Severity::Info, format!("Folds: {}", next.label()));
    }

    // ----- Org -----------------------------------------------------------------------

    /// Runs an `org_mode` editing action on the cursor line, or on the agenda task under the
    /// cursor when the agenda buffer is focused.
    pub(crate) fn org_edit(&mut self, name: &str) {
        let mut action = Action::new(name);
        if let Some(BufferKind::Generated(g)) = self.ws.active_buffer()
            && g.plugin_id() == ORG_PLUGIN
        {
            let line = self.cursor_line(self.ws.active_buffer_id());
            if let Some(task) = self
                .plugins
                .view(ORG_PLUGIN)
                .and_then(|v| v.lines.get(line))
                .and_then(|l| l.action.clone())
                .filter(|a| a.name == "org:jump")
            {
                action.text_arg = task.text_arg;
                action.int_arg = task.int_arg;
            }
        } else {
            self.note_focus();
        }
        self.plugin_action(ORG_PLUGIN, action);
        self.inputs_rev += 1;
        self.refresh_plugin(ORG_PLUGIN);
    }

    /// Opens the Org agenda buffer and shows its panel in the sidebar.
    pub(crate) fn open_org_agenda(&mut self) {
        if self.show_replacement_for_plugin(ORG_PLUGIN) {
            return;
        }
        self.open_default_plugin_buffer(ORG_PLUGIN);
        if self.sidebar_plugin.as_deref() != Some(ORG_PLUGIN) {
            self.show_sidebar(ORG_PLUGIN);
        }
    }

    // ----- knowledge graph pane ------------------------------------------------------

    /// The Knowledge Graph panel buffer, when it exists.
    pub(crate) fn graph_buffer(&self) -> Option<BufferId> {
        self.graph_buffer.filter(|id| {
            matches!(self.ws.buffer(*id), Some(BufferKind::Panel(p)) if p.plugin_id == VAULT_PLUGIN)
        })
    }

    /// The pane showing the Knowledge Graph, if any.
    pub(crate) fn graph_pane(&self) -> Option<PaneId> {
        let id = self.graph_buffer()?;
        self.ws.panes().find(|p| p.buffer_id == id).map(|p| p.id)
    }

    /// Toggles the Knowledge Graph pane beside the active note, with the backlinks sidebar.
    pub(crate) fn toggle_vault_graph(&mut self) {
        if self.replace_sidebar_plugin(VAULT_PLUGIN) {
            return;
        }
        self.leave_zen_for_panel();
        if let Some(pane) = self.graph_pane() {
            if self.ws.layout().panes().len() > 1 {
                self.ws.focus_pane(pane);
                self.ws.execute_command(CommandId::ClosePane);
            } else if let Some(src) = self.source {
                self.ws.show_buffer(src);
            }
            self.focus_text_pane();
            self.bump();
            return;
        }
        if self.plugins.plugin(VAULT_PLUGIN).is_none() {
            self.status(Severity::Error, format!("no plugin named `{VAULT_PLUGIN}`"));
            return;
        }
        self.focus_text_pane();
        self.note_focus();
        let text_pane = self.ws.active_pane_id();
        let id = match self.graph_buffer() {
            Some(id) => id,
            None => self.ws.add_buffer(BufferKind::Panel(PanelBuffer {
                plugin_id: VAULT_PLUGIN.to_owned(),
                title: GRAPH_TITLE.to_owned(),
                json_view: String::new(),
            })),
        };
        self.graph_buffer = Some(id);
        self.ws.execute_command(CommandId::SplitVertical);
        self.ws.show_buffer(id);
        self.ws.focus_pane(text_pane);
        self.show_sidebar(VAULT_PLUGIN);
        self.bump();
    }

    /// The latest vault panel, as the graph pane draws it.
    pub(crate) fn note_vault_view(&mut self, panel: &UiDocument) {
        self.graph_doc = panel.clone();
    }

    // ----- zen and minimal chrome ----------------------------------------------------

    /// Toggles zen mode, hiding the sidebar on the way in and restoring it on the way out.
    pub(crate) fn toggle_zen(&mut self) {
        if self.zen_mode {
            self.zen_mode = false;
            if let Some(Some(plugin)) = self.sidebar_before_zen.take() {
                self.show_sidebar(&plugin);
            }
            self.status(Severity::Info, "Zen mode off");
        } else {
            self.sidebar_before_zen = Some(self.sidebar_plugin.clone());
            self.sidebar.clear();
            self.sidebar_plugin = None;
            self.focus_text_pane();
            self.zen_mode = true;
            // The corner hint says how to leave; a status pill would sit on the quiet page.
            self.ws.clear_status();
        }
        self.bump();
    }

    /// The keys that toggle zen mode in the active keymap, e.g. `space z` or `C-c z`.
    pub(crate) fn zen_hint(&self) -> String {
        let km = self.ws.keymap();
        km.binding_for(self.ws.mode(), CommandId::ToggleZenMode)
            .or_else(|| km.binding_for(self.ws.resting_mode(), CommandId::ToggleZenMode))
            .unwrap_or_default()
    }

    /// Leaves zen mode so a pane or sidebar panel about to open is visible. The sidebar from
    /// before zen is not restored: the opening panel replaces it.
    pub(crate) fn leave_zen_for_panel(&mut self) {
        if self.zen_mode {
            self.zen_mode = false;
            self.sidebar_before_zen = None;
            self.bump();
        }
    }

    pub(crate) fn toggle_compact(&mut self) {
        self.compact_chrome = !self.compact_chrome;
        self.status(
            Severity::Info,
            if self.compact_chrome {
                "Compact chrome on"
            } else {
                "Compact chrome off"
            },
        );
    }

    pub(crate) fn toggle_minimal(&mut self) {
        self.minimal_mode = !self.minimal_mode;
        let msg = if self.minimal_mode {
            "Minimal chrome on"
        } else {
            "Minimal chrome off"
        };
        self.status(Severity::Info, msg);
    }

    /// The rich projection for a text buffer's language, or Code.
    pub(crate) fn rich_projection(&self, buffer: BufferId) -> ProjectionKind {
        self.text_doc(buffer).map_or(ProjectionKind::Code, |d| {
            ProjectionKind::default_for(d.language())
        })
    }

    /// Moves the caret to the first occurrence of `needle` in the active buffer.
    #[cfg(test)]
    pub(crate) fn caret_at(&mut self, needle: &str) {
        let Some(text) = self.ws.active_text().cloned() else {
            return;
        };
        if let Some(at) = text.to_string().find(needle) {
            self.ws.set_selections(zeile_core::SelectionSet::from_range(
                zeile_core::SelectionRange::point(zeile_core::ByteOffset(at)).min_width_1(&text),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(rel: &str, text: &str) -> NoteDoc {
        NoteDoc {
            rel: rel.to_owned(),
            text: text.to_owned(),
            org: rel.ends_with(".org"),
        }
    }

    #[test]
    fn open_buffers_overlay_the_disk_graph() {
        let disk = build_vault_graph_from_docs(&[
            ("a.md".into(), "# Alpha\nsee [[b]]\n".into()),
            ("b.md".into(), "# Beta\n".into()),
            ("c.md".into(), "# Gamma\nback to [[Alpha]]\n".into()),
        ]);
        // `b.md` is open with an unsaved link to `c` and a new note `d.md`.
        let open = [
            doc("b.md", "# Beta\n[[Gamma]] and [[d]]\n"),
            doc("d.md", "# Delta\n"),
        ];
        let g = overlay_graph(&disk, &open);
        assert_eq!(g.nodes.len(), 4);
        let links: Vec<(&str, &str, bool)> = g
            .edges
            .iter()
            .map(|e| (e.from.as_str(), e.to.as_str(), e.broken))
            .collect();
        assert!(links.contains(&("a.md", "b.md", false)), "{links:?}");
        assert!(links.contains(&("b.md", "c.md", false)), "{links:?}");
        assert!(links.contains(&("b.md", "d.md", false)), "{links:?}");
        assert!(links.contains(&("c.md", "a.md", false)), "{links:?}");
        let b = g.nodes.iter().find(|n| n.id == "b.md").unwrap();
        assert_eq!((b.in_degree, b.out_degree), (1, 2));
        assert_eq!(g.backlinks_for("d.md").len(), 1);
        assert_eq!(overlay_graph(&disk, &[]), disk);
    }

    #[test]
    fn open_org_buffers_replace_their_disk_agenda() {
        let disk = scan_org_text("plan.org", "* TODO Old\n* DONE Kept\n");
        let other = scan_org_text("other.org", "* TODO Elsewhere\n");
        let all: Vec<_> = disk.iter().chain(&other).cloned().collect();
        let items = overlay_agenda(&all, &[doc("plan.org", "* IN-PROGRESS New\n")]);
        let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["Elsewhere", "New"]);
        let json = json_payload(&items.iter().map(task_info).collect::<Vec<_>>()).unwrap();
        assert!(
            json.contains(r#""priority":"""#),
            "absent fields are empty strings"
        );
        assert!(json.contains(r#""deadline":"""#));
    }

    #[test]
    fn link_targets_split_fragments_and_decode() {
        let t = parse_link_target("my%20note.md#Deep%20Dive");
        assert_eq!(t.path, "my note.md");
        assert_eq!(t.heading.as_deref(), Some("Deep Dive"));
        let t = parse_link_target("file:plan.org::*Ship it");
        assert_eq!(
            (t.path.as_str(), t.heading.as_deref()),
            ("plan.org", Some("Ship it"))
        );
        let t = parse_link_target("#local");
        assert_eq!((t.path.as_str(), t.heading.as_deref()), ("", Some("local")));
        assert_eq!(parse_link_target("b#").heading, None);
    }

    #[test]
    fn relative_joins_stay_inside_the_workspace() {
        assert_eq!(join_rel("notes", "./b.md").as_deref(), Some("notes/b.md"));
        assert_eq!(
            join_rel("notes", "../index.md").as_deref(),
            Some("index.md")
        );
        assert_eq!(join_rel("notes", "../../etc/passwd"), None);
        assert_eq!(join_rel("", "a\\b.md").as_deref(), Some("a/b.md"));
        for abs in ["/etc/passwd", "\\server\\x", "C:\\x", "c:/x", "~/x"] {
            assert!(is_absolute_target(abs), "{abs}");
        }
        assert!(!is_absolute_target("notes/a.md"));
    }

    #[test]
    fn heading_titles_drop_markers_states_and_tags() {
        assert_eq!(heading_title("## Deep Dive ##"), "Deep Dive");
        assert_eq!(heading_title("** TODO [#A] Ship it :core:ui:"), "Ship it");
        assert_eq!(heading_title("* Plain"), "Plain");
        assert_eq!(slug("Deep Dive!"), "deep-dive");
    }

    #[test]
    fn fold_cycle_goes_overview_contents_all() {
        let c = FoldCycle::default();
        assert_eq!(c.next(), FoldCycle::Overview);
        assert_eq!(c.next().next(), FoldCycle::Contents);
        assert_eq!(c.next().next().next(), FoldCycle::ShowAll);
    }
}
