//! The window shell around the panes: buffer tabs, the overview ruler, the breadcrumb
//! symbol, the git branch, toasts, the start page, pointer selection, dropped files, and
//! the Wrapped PNG export.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use zeile_core::{
    BufferId, BufferKind, ByteOffset, CommandId, KeyInput, LanguageId, LogicalKey, PaneId, Reach,
    Revision, Severity,
};
use zeile_display::{RulerMark, RulerSources, collect_ruler_marks};
use zeile_plugin_host::binding_command;
use zeile_protocol::{CapabilityKind, SymbolInfo, UiToast, capability_of};
use zeile_ui_rune::{BufferTab, RecentProject, StartPage, ToastButton};

use crate::advice::Original;
use crate::controller::{Controller, plugin_name};
use crate::session::Session;
use crate::studio;

/// Toasts kept at once; older ones give way.
pub(crate) const MAX_TOASTS: usize = 4;
/// Seconds between reads of `.git/HEAD` for the branch chip.
pub(crate) const BRANCH_INTERVAL: f64 = 2.0;
/// Search matches turned into ruler marks per buffer.
const MAX_SEARCH_MARKS: usize = 10_000;
/// Projects listed on the start page.
const MAX_RECENT_PROJECTS: usize = 8;
/// The plugin behind the file tree.
pub(crate) const FILES_PLUGIN: &str = "files";
/// The plugin behind the Wrapped canvas.
pub(crate) const WRAPPED_PLUGIN: &str = "wrapped";
/// Environment of the headless child that renders the Wrapped PNG: the stats database to
/// read, the period to show, and the theme to paint it in.
pub(crate) const WRAPPED_STATS_ENV: &str = "ZEILE_WRAPPED_STATS";
pub(crate) const WRAPPED_PERIOD_ENV: &str = "ZEILE_WRAPPED_PERIOD";
pub(crate) const WRAPPED_THEME_ENV: &str = "ZEILE_WRAPPED_THEME";

/// The toasts on screen, oldest first.
#[derive(Debug, Default)]
pub(crate) struct ToastQueue {
    items: Vec<UiToast>,
    /// What the window does not show about each of them.
    slips: Vec<Slip>,
    last_id: u64,
}

#[derive(Debug)]
struct Slip {
    id: u64,
    fades: Instant,
    about: About,
}

/// The text that was in front when a toast was made, with the epoch of its workspace, as
/// buffer ids start again with the next one.
type About = Option<(u64, BufferId)>;

impl ToastQueue {
    pub(crate) fn items(&self) -> &[UiToast] {
        &self.items
    }

    /// Adds `toast`. The same toast again restarts its timer instead of stacking, and the
    /// oldest toast gives way once [`MAX_TOASTS`] are up.
    pub(crate) fn push(&mut self, mut toast: UiToast, about: About) {
        if !zeile_protocol::TOAST_SEVERITIES.contains(&toast.severity.as_str()) {
            toast.severity = "info".to_owned();
        }
        // Two files may have the same name, and then only the text tells their toasts apart.
        let about = about.filter(|_| !toast.action_cmd.is_empty());
        let mut all = self.items.iter().zip(&self.slips);
        if let Some(i) = all.position(|(t, slip)| *t == toast && slip.about == about) {
            self.remove(i);
        }
        // Errors and toasts with a button stay long enough to read and press.
        let secs = match (toast.severity.as_str(), toast.action_cmd.is_empty()) {
            ("error", _) | (_, false) => 10,
            ("warning", true) => 7,
            _ => 4,
        };
        self.last_id += 1;
        self.slips.push(Slip {
            id: self.last_id,
            fades: Instant::now() + Duration::from_secs(secs),
            about,
        });
        self.items.push(toast);
        while self.items.len() > MAX_TOASTS {
            self.remove(0);
        }
    }

    pub(crate) fn remove(&mut self, index: usize) -> Option<UiToast> {
        if index >= self.items.len() {
            return None;
        }
        self.slips.remove(index);
        Some(self.items.remove(index))
    }

    /// Drops the toasts that `gone` picks.
    pub(crate) fn drop_where(&mut self, gone: impl Fn(&UiToast) -> bool) {
        while let Some(i) = self.items.iter().position(&gone) {
            self.remove(i);
        }
    }

    /// Takes down the toast with this id.
    fn take(&mut self, id: u64) -> Option<(UiToast, About)> {
        let index = self.slips.iter().position(|slip| slip.id == id)?;
        let about = self.slips[index].about;
        Some((self.remove(index)?, about))
    }

    /// Drops the toasts whose time is up. Returns true when any went.
    pub(crate) fn expire(&mut self, now: Instant) -> bool {
        let before = self.items.len();
        let mut i = 0;
        while i < self.items.len() {
            if self.slips[i].fades <= now {
                self.remove(i);
            } else {
                i += 1;
            }
        }
        self.items.len() != before
    }

    /// When the next toast goes.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.slips.iter().map(|slip| slip.fades).min()
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.slips.clear();
    }
}

/// Lines of one buffer that match the last search, for the ruler.
#[derive(Debug, Clone)]
pub(crate) struct SearchMarks {
    revision: Revision,
    pattern: String,
    lines: Rc<[usize]>,
}

/// A Wrapped PNG being rendered by a headless child process.
#[derive(Debug)]
pub(crate) struct WrappedExport {
    child: Child,
    path: PathBuf,
}

/// How a pointer gesture changes the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PointerSelect {
    /// Double-click: the word under the pointer.
    Word,
    /// Triple-click: the line under the pointer.
    Line,
    /// Drag: extend the selection to the pointer.
    Extend,
}

/// `fn save`, `impl Editor`, or the bare name for headings and unknown kinds.
fn symbol_label(s: &SymbolInfo) -> String {
    let prefix = match s.kind.as_str() {
        "function" | "method" => "fn",
        "struct" | "enum" | "trait" | "impl" | "class" | "module" | "test" | "type" | "const" => {
            s.kind.as_str()
        }
        _ => "",
    };
    if prefix.is_empty() {
        s.name.clone()
    } else {
        format!("{prefix} {}", s.name)
    }
}

/// The branch of the repository containing `root` (`""` outside one).
fn read_git_branch(root: &Path) -> String {
    root.ancestors()
        .find_map(zeile_services::find_git_dir)
        .map(|dir| zeile_services::read_branch(&dir))
        .unwrap_or_default()
}

/// `today`, `yesterday`, `5 days ago`, or the date for anything older than a month.
fn when_label(modified: SystemTime) -> String {
    let secs = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    let then = studio::local_date_at(secs);
    match studio::local_today().to_days() - then.to_days() {
        i64::MIN..=0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        days @ 2..=30 => format!("{days} days ago"),
        _ => format!("{:04}-{:02}-{:02}", then.year, then.month, then.day),
    }
}

/// A command as the button of a toast has it, without its colon, and what that is when a key
/// could run it as well.
fn bare_command(cmd: &str) -> (&str, Option<CommandId>) {
    let cmd = cmd.trim().trim_start_matches(':').trim();
    (cmd, binding_command(cmd))
}

impl Controller {
    // ----- chrome --------------------------------------------------------------------

    /// Re-reads the git branch; true when it changed.
    pub(crate) fn refresh_branch(&mut self) -> bool {
        if self.offline {
            return false;
        }
        let branch = read_git_branch(&self.root);
        if branch == self.branch {
            return false;
        }
        self.branch = branch;
        self.bump();
        true
    }

    /// The outline symbols around the caret of the focused buffer, outermost first:
    /// `impl Editor › fn save`. Empty without symbols or above the first one.
    pub(crate) fn active_symbol(&self) -> String {
        let id = self.ws.active_buffer_id();
        let symbols = self.buffer_symbols(id);
        let line = self.cursor_line(id);
        let Some(at) = symbols.iter().rposition(|s| s.line <= line) else {
            return String::new();
        };
        let mut chain = vec![&symbols[at]];
        let mut depth = symbols[at].depth;
        for s in symbols[..at].iter().rev() {
            if depth == 0 {
                break;
            }
            if s.depth < depth {
                depth = s.depth;
                chain.push(s);
            }
        }
        chain
            .iter()
            .rev()
            .map(|s| symbol_label(s))
            .collect::<Vec<_>>()
            .join(" › ")
    }

    /// An agent task is running right now.
    pub(crate) fn agent_running(&self) -> bool {
        self.agents.any_working()
            || self
                .studio
                .agent
                .tasks
                .iter()
                .any(|t| t.status == "running")
    }

    // ----- tabs and the ruler --------------------------------------------------------

    /// The tabs above `pane`: every open text buffer in the order it was opened, with the
    /// pane's own buffer active. A pane showing a plugin buffer has only that tab.
    pub(crate) fn pane_tabs(&self, pane: PaneId) -> Vec<BufferTab> {
        let Some(shown) = self.ws.pane(pane).map(|p| p.buffer_id) else {
            return Vec::new();
        };
        let tab = |id: BufferId, b: &BufferKind| BufferTab {
            buffer: id,
            title: b.title(),
            path: self.tab_path(b),
            dirty: self.ws.is_buffer_modified(id),
            active: id == shown,
        };
        match self.ws.buffer(shown) {
            Some(BufferKind::Text(_)) => {
                let mut tabs: Vec<BufferTab> = self
                    .ws
                    .buffers()
                    .filter(|(_, b)| matches!(b, BufferKind::Text(_)))
                    .map(|(id, b)| tab(id, b))
                    .collect();
                tabs.sort_by_key(|t| t.buffer.0);
                tabs
            }
            Some(other) => vec![tab(shown, other)],
            None => Vec::new(),
        }
    }

    /// The path that picks a tab's file icon: workspace-relative for files, a language
    /// hint for pathless buffers whose name has no extension, empty for plugin buffers.
    /// Runs every frame, so it never touches the disk.
    fn tab_path(&self, buffer: &BufferKind) -> String {
        let Some(doc) = buffer.as_text_document() else {
            return String::new();
        };
        if let Some(path) = doc.path() {
            return path
                .strip_prefix(&self.root)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned();
        }
        if Path::new(&doc.title()).extension().is_some() {
            return String::new();
        }
        match doc.language() {
            LanguageId::Rust => "scratch.rs",
            LanguageId::Markdown => "scratch.md",
            LanguageId::Org => "scratch.org",
            LanguageId::Toml => "scratch.toml",
            LanguageId::Json => "scratch.json",
            LanguageId::Sql => "scratch.sql",
            _ => "",
        }
        .to_owned()
    }

    /// Lines of `buffer` matching the last search (a literal, as `n` finds it), cached per
    /// buffer revision and pattern.
    fn search_mark_lines(&self, buffer: BufferId) -> Rc<[usize]> {
        let none = || Rc::from(Vec::new());
        let Some(pattern) = self.ws.last_search().filter(|p| !p.is_empty()) else {
            return none();
        };
        let Some(kind) = self.ws.buffer(buffer) else {
            return none();
        };
        let Some(text) = kind.text() else {
            return none();
        };
        let revision = kind.revision();
        if let Some(hit) = self.search_marks.borrow().get(&buffer)
            && hit.revision == revision
            && hit.pattern == pattern
        {
            return Rc::clone(&hit.lines);
        }
        let hay = text.to_string();
        let mut lines: Vec<usize> = hay
            .match_indices(pattern)
            .take(MAX_SEARCH_MARKS)
            .map(|(at, _)| text.byte_to_line(ByteOffset(at)).0)
            .collect();
        lines.dedup();
        let lines: Rc<[usize]> = Rc::from(lines);
        self.search_marks.borrow_mut().insert(
            buffer,
            SearchMarks {
                revision,
                pattern: pattern.to_owned(),
                lines: Rc::clone(&lines),
            },
        );
        lines
    }

    /// Forgets the cached search marks of a closed buffer.
    pub(crate) fn forget_search_marks(&mut self, buffer: BufferId) {
        self.search_marks.borrow_mut().remove(&buffer);
    }

    /// Marks for the overview ruler beside `pane`: diagnostics, git hunks, search hits,
    /// lines the followed agent just edited, and the primary caret.
    pub(crate) fn pane_ruler_marks(&self, pane: PaneId, buckets: usize) -> Vec<RulerMark> {
        let Some(p) = self.ws.pane(pane) else {
            return Vec::new();
        };
        let Some(text) = self.ws.buffer(p.buffer_id).and_then(BufferKind::text) else {
            return Vec::new();
        };
        let caret = text.byte_to_line(p.selections.primary().cursor(text)).0;
        let banner = &self.studio.banner;
        let follows = banner.active
            && banner
                .buffer
                .map_or(pane == self.ws.active_pane_id(), |b| b == p.buffer_id);
        let agent: &[usize] = if follows {
            &banner.highlighted_lines
        } else {
            &[]
        };
        let search = self.search_mark_lines(p.buffer_id);
        collect_ruler_marks(
            &RulerSources {
                decorations: self.decorations.get(&p.buffer_id),
                search_lines: &search,
                agent_edit_lines: agent,
                caret_lines: &[caret],
            },
            text.line_count(),
            buckets,
        )
    }

    // ----- toasts --------------------------------------------------------------------

    /// A toast about the text in front. A view of a plugin has no text, and what is done there
    /// works on the one before it.
    pub(crate) fn push_toast(&mut self, toast: UiToast) {
        let front = self.ws.active_buffer_id();
        let text = self.source.filter(|_| self.text_doc(front).is_none());
        self.push_toast_about(toast, text.unwrap_or(front));
    }

    pub(crate) fn push_toast_about(&mut self, toast: UiToast, buffer: BufferId) {
        self.toasts
            .push(toast, Some((self.workspace_epoch, buffer)));
        self.bump();
    }

    /// The button of toast `index`, for the window.
    pub(crate) fn button_of_toast(&self, index: usize) -> ToastButton {
        let Some(slip) = self.toasts.slips.get(index) else {
            return ToastButton::default();
        };
        ToastButton {
            id: slip.id,
            about: self
                .still_open(slip.about)
                .map_or_else(String::new, |id| self.buffer_name(id)),
        }
    }

    fn still_open(&self, about: About) -> Option<BufferId> {
        let (epoch, id) = about?;
        (epoch == self.workspace_epoch && self.ws.buffer(id).is_some()).then_some(id)
    }

    /// The title of buffer `id`, or its path when another one has the same title.
    fn buffer_name(&self, id: BufferId) -> String {
        let Some(buffer) = self.ws.buffer(id) else {
            return String::new();
        };
        let title = buffer.title();
        let twin = self
            .ws
            .buffers()
            .any(|(o, b)| o != id && b.title() == title);
        let path = buffer.as_text_document().and_then(|d| d.path());
        match path.filter(|_| twin) {
            Some(path) => {
                let path = path.strip_prefix(&self.root).unwrap_or(path);
                path.display().to_string()
            }
            None => title,
        }
    }

    /// A toast without a button. `severity` is `info`, `success`, `warning`, or `error`.
    pub(crate) fn toast(&mut self, severity: &str, title: impl Into<String>, detail: &str) {
        self.push_toast(UiToast {
            severity: severity.to_owned(),
            title: title.into(),
            detail: detail.to_owned(),
            action_cmd: String::new(),
        });
    }

    /// An error as a toast: `plugin outline: budget exceeded` reads "Plugin outline" over
    /// "budget exceeded".
    pub(crate) fn error_toast(&mut self, text: &str) {
        let (title, detail) = text.split_once(": ").unwrap_or((text, ""));
        let mut rest = title.chars();
        let title: String = rest
            .next()
            .map(|first| first.to_uppercase().chain(rest).collect())
            .unwrap_or_default();
        self.toast("error", title, detail);
    }

    pub(crate) fn dismiss_toast(&mut self, index: usize) {
        if self.toasts.remove(index).is_some() {
            self.bump();
        }
    }

    /// Fades toasts whose time is up. Scenes keep theirs, so a snapshot never loses one.
    pub(crate) fn expire_toasts(&mut self) {
        if !self.offline && self.toasts.expire(Instant::now()) {
            self.bump();
        }
    }

    /// The button of toast `id`: takes the toast down and runs its command. One that can work
    /// on a text goes back to the text the toast was about, whatever is in front by now.
    pub(crate) fn toast_action(&mut self, id: u64) {
        let Some((toast, about)) = self.toasts.take(id) else {
            return;
        };
        let cmd = &toast.action_cmd;
        if self.works_on_text(cmd) {
            let Some(buffer) = self.still_open(about) else {
                self.toast(
                    "info",
                    "Nothing changed",
                    "The file this was about is not open any more.",
                );
                return;
            };
            if bare_command(cmd).1 == Some(CommandId::CloseBufferForce) {
                self.drop_buffer(buffer);
                return;
            }
            self.go_to_text(buffer);
        }
        if !self.run_command_text(cmd) {
            self.toast("warning", "Unknown command", cmd.trim());
        }
        self.bump();
    }

    /// Whether `cmd`, as [`Self::run_command_text`] reads it, can work on the text in front.
    /// One that opens a view or changes the window does not.
    fn works_on_text(&self, cmd: &str) -> bool {
        let (line, command) = bare_command(cmd);
        if let Some(command) = command {
            return match command.reach() {
                Reach::Text | Reach::TextBy(_) | Reach::Keys(_) | Reach::Front => true,
                Reach::Window | Reach::View(_) => false,
                Reach::Action(plugin) => self.action_works_on_text(plugin),
            };
        }
        let (name, arg) = line.split_once(' ').unwrap_or((line, ""));
        match name {
            "rename" | "plugin-mode" => true,
            "run" => arg
                .split_once(':')
                .is_some_and(|(plugin, _)| self.action_works_on_text(plugin.trim())),
            _ => false,
        }
    }

    /// Whether the actions of `plugin` can read or change the text in front, or move in it.
    fn action_works_on_text(&self, plugin: &str) -> bool {
        let Some(plugin) = self.plugins.plugin(&plugin_name(plugin)) else {
            return false;
        };
        let reaches = plugin.module.as_ref().and_then(|m| m.reaches("update"));
        let Some(reaches) = reaches else {
            return true;
        };
        reaches.iter().any(|name| {
            matches!(
                name.as_str(),
                "editor.symbols_json"
                    | "editor.jump_to"
                    | "editor.set_selections"
                    | "editor.switch_projection"
                    | "editor.call_original"
            ) || capability_of(name).is_none_or(|c| {
                matches!(
                    c.kind,
                    CapabilityKind::ReadBuffer | CapabilityKind::EditBuffer
                )
            })
        })
    }

    /// Brings `buffer` to the front, also from under whatever covers the panes.
    fn go_to_text(&mut self, buffer: BufferId) {
        self.close_canvases();
        self.close_agent_studio();
        self.close_start_page();
        if buffer != self.ws.active_buffer_id() || self.source != Some(buffer) {
            self.show_text_buffer(buffer);
        }
    }

    /// Closes `buffer` with whatever is in it.
    fn drop_buffer(&mut self, buffer: BufferId) {
        self.ws.close_buffer(buffer);
        self.focus_text_pane();
        self.bump();
    }

    /// Runs a command written like a keybinding target: `plugin.git_status`, a command
    /// name such as `open_wrapped`, or a `:` line such as `theme tokyo-night`. Returns
    /// false when nothing understands it.
    pub(crate) fn run_command_text(&mut self, cmd: &str) -> bool {
        let cmd = cmd.trim().trim_start_matches(':').trim();
        if cmd.is_empty() {
            return false;
        }
        let parsed = match cmd.strip_prefix("plugin.") {
            Some(name) if !name.is_empty() => Some(CommandId::OpenPluginBuffer(plugin_name(name))),
            _ => CommandId::from_name(cmd),
        };
        match parsed {
            Some(command) => {
                self.run_command(command);
                true
            }
            None => self.app_command(cmd),
        }
    }

    /// Runs `command` as a key would, including the commands only the host handles.
    pub(crate) fn run_command(&mut self, command: CommandId) {
        self.perform(&command.clone(), Original::Command(command));
    }

    // ----- the start page ------------------------------------------------------------

    /// The start page as it should look now: recent projects, the keymap home, the theme.
    fn start_page_model(&self) -> StartPage {
        StartPage {
            recent: self.recent_projects(),
            keymap: self.ws.keymap().preset().id().to_owned(),
            theme: self.theme_id.clone(),
            no_folder: !self.opts.project,
            ..Default::default()
        }
    }

    pub(crate) fn show_start_design(
        &mut self,
        view: &zeile_protocol::PluginView,
        sandbox: bool,
    ) -> bool {
        if !StartPage::accepts(&view.panel) {
            return false;
        }
        let mut page = if sandbox {
            StartPage {
                sandbox: true,
                keymap: "helix".into(),
                theme: "zeile-dark".into(),
                ..Default::default()
            }
        } else {
            self.start_page_model()
        };
        let catalog = if sandbox {
            crate::appearance::sample_themes()
        } else {
            &self.themes
        };
        for section in view
            .panel
            .roots
            .iter()
            .filter_map(|&i| view.panel.nodes.get(i))
            .filter(|section| section.id == "themes")
        {
            for &i in &section.children {
                let Some(action) = &view.panel.nodes[i].action else {
                    return false;
                };
                let Some(p) = catalog.all().iter().find(|p| p.id == action.text_arg) else {
                    return false;
                };
                page.palettes.insert(
                    p.id.clone(),
                    zeile_ui_rune::ThemePalette::from_display_palette(p),
                );
            }
        }
        page.design = Some(view.panel.clone());
        self.show_start_page(page);
        true
    }

    pub(crate) fn open_start_page(&mut self) {
        if self.open_replacement(crate::replacements::Surface::StartPage) {
            return;
        }
        if let Some(view) = self.builtin_design(crate::replacements::Surface::StartPage)
            && self.show_start_design(&view, false)
        {
            return;
        }
        let page = self.start_page_model();
        self.show_start_page(page);
    }

    /// Puts `page` in place of the panes.
    pub(crate) fn show_start_page(&mut self, page: StartPage) {
        self.close_overlay();
        self.ws.keymap_mut().reset_pending();
        self.start_anchor = self.edit_anchor();
        self.start = Some(page);
        self.bump();
    }

    pub(crate) fn close_start_page(&mut self) {
        if self.start.take().is_some() {
            self.bump();
        }
    }

    pub(crate) fn toggle_start_page(&mut self) {
        if self.start.is_none() && self.close_replacement(crate::replacements::Surface::StartPage) {
            return;
        }
        if self.start.is_some() {
            self.close_start_page();
        } else {
            self.open_start_page();
        }
    }

    /// The focused buffer and its revision.
    fn edit_anchor(&self) -> Option<(BufferId, u64)> {
        let id = self.ws.active_buffer_id();
        self.ws.buffer(id).map(|b| (id, b.revision().0))
    }

    /// `esc` leaves the start page, unless it is finishing something else first (a chord,
    /// Insert mode, the `:` line).
    pub(crate) fn start_page_key(&mut self, key: KeyInput) -> bool {
        if self.replacement_escape(key) {
            return true;
        }
        let plain = !(key.ctrl || key.alt || key.shift || key.super_key);
        if self.start.is_none()
            || key.key != LogicalKey::Escape
            || !plain
            || self.ws.keymap().is_pending()
            || self.ws.mode() != self.ws.resting_mode()
        {
            return false;
        }
        self.close_start_page();
        true
    }

    /// Keeps an open start page honest after input: it follows the active keymap home and
    /// theme (both can change under it), and it closes once the buffer behind it was
    /// edited or swapped, so nobody types into text they cannot see.
    pub(crate) fn sync_start_page(&mut self) {
        if self.start.is_none() {
            return;
        }
        if self.start_anchor != self.edit_anchor() {
            self.close_start_page();
            return;
        }
        let keymap = self.ws.keymap().preset().id();
        let Some(page) = self.start.as_mut() else {
            return;
        };
        if page.sandbox || (page.keymap == keymap && page.theme == self.theme_id) {
            return;
        }
        page.keymap = keymap.to_owned();
        page.theme.clone_from(&self.theme_id);
        self.bump();
    }

    /// Shows or hides the Wrapped canvas. It takes the place of the panes, so it also
    /// leaves the start page.
    pub(crate) fn toggle_wrapped(&mut self) {
        self.start = None;
        self.toggle_sidebar_plugin(WRAPPED_PLUGIN);
    }

    /// Projects opened before, newest first: every workspace with a saved session (other
    /// than this one), then roots switched away from in this run.
    pub(crate) fn recent_projects(&self) -> Vec<RecentProject> {
        let mut found: Vec<(PathBuf, Option<SystemTime>)> = Vec::new();
        let sessions = self
            .opts
            .session_path
            .as_deref()
            .and_then(Path::parent)
            .and_then(|dir| std::fs::read_dir(dir).ok());
        // Started from the Dock, Zeile keeps a session for the home folder that nobody opened.
        let home = std::env::var_os("HOME").and_then(|h| std::fs::canonicalize(h).ok());
        for entry in sessions.into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("session-") || !name.ends_with(".json") {
                continue;
            }
            let Some(session) = Session::load(&path) else {
                continue;
            };
            if home.as_ref() == Some(&session.root) {
                continue;
            }
            let modified = entry.metadata().and_then(|m| m.modified()).ok();
            found.push((session.root, modified));
        }
        // Newest first; roots only known from this run follow in the order they were left.
        found.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
        found.extend(self.studio.recent_roots.iter().map(|r| (r.clone(), None)));
        let mut out: Vec<RecentProject> = Vec::new();
        for (root, modified) in found {
            if out.len() >= MAX_RECENT_PROJECTS {
                break;
            }
            let path = root.display().to_string();
            if root == self.root || !root.is_dir() || out.iter().any(|p| p.path == path) {
                continue;
            }
            out.push(RecentProject {
                name: root
                    .file_name()
                    .map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned()),
                path,
                when: modified.map(when_label).unwrap_or_default(),
            });
        }
        out
    }

    /// A start page keymap card: switches the home when `name` is one.
    pub(crate) fn select_keymap(&mut self, name: &str) {
        match zeile_core::KeymapPreset::parse(name) {
            Some(preset) => self.switch_keymap(preset),
            None => self.toast("warning", "Unknown keymap", name),
        }
    }

    /// A start page theme chip: applies the theme and remembers the choice.
    pub(crate) fn select_theme(&mut self, name: &str) {
        self.close_overlay();
        if self.set_theme(name) {
            self.chosen_theme = Some(self.theme_id.clone());
            let shown = self.theme_name();
            self.status(Severity::Info, format!("Theme: {shown}"));
        } else {
            self.toast("warning", "Unknown theme", name);
        }
    }

    /// A start page project row: switches the workspace, or says why it could not.
    pub(crate) fn open_recent_project(&mut self, path: &str) {
        match self.switch_project(path) {
            Ok(()) => self.close_start_page(),
            Err(e) => self.toast("error", "Could not open project", &e),
        }
    }

    /// A new, unsaved Markdown note in the active text pane.
    pub(crate) fn new_note(&mut self) {
        let taken = |name: &str| {
            self.ws
                .buffers()
                .any(|(_, b)| matches!(b, BufferKind::Text(_)) && b.title() == name)
        };
        let name = std::iter::once("untitled.md".to_owned())
            .chain((2..).map(|n| format!("untitled-{n}.md")))
            .find(|n| !taken(n))
            .unwrap_or_else(|| "untitled.md".to_owned());
        let id = self.open_scratch(&name, "", LanguageId::Markdown);
        let projection = self.rich_projection(id);
        self.ws.active_pane_mut().projection = projection;
        self.status(Severity::Info, format!("New note {name} (unsaved)"));
    }

    // ----- pointer -------------------------------------------------------------------

    /// A double-click, triple-click, or drag at `offset` of the buffer in `pane`.
    pub(crate) fn pointer_select(&mut self, pane: PaneId, offset: ByteOffset, how: PointerSelect) {
        self.focus_pane_by_hand(pane);
        let Some(text) = self.ws.active_text() else {
            return;
        };
        let offset = ByteOffset(offset.0.min(text.len_bytes()));
        let line = text.byte_to_line(offset).0;
        match how {
            PointerSelect::Word => self.ws.select_word_at_offset(offset),
            PointerSelect::Line => self.ws.select_line_at(line),
            PointerSelect::Extend => self.ws.extend_selection_to_offset(offset),
        };
        self.bump();
    }

    /// Shows `buffer` in `pane` (a tab click).
    pub(crate) fn switch_buffer(&mut self, pane: PaneId, buffer: BufferId) {
        if self.focus_pane_by_hand(pane) && self.ws.show_buffer(buffer) {
            self.bump();
        }
    }

    /// Closes `buffer` (a tab's close button). Unsaved changes are never dropped silently:
    /// the buffer comes to the front and a toast offers to discard them.
    pub(crate) fn close_buffer(&mut self, buffer: BufferId) {
        if self.ws.buffer(buffer).is_none() {
            return;
        }
        if self.ws.is_buffer_modified(buffer) {
            self.show_text_buffer(buffer);
            let toast = UiToast {
                severity: "warning".to_owned(),
                title: format!("{} has unsaved changes", self.buffer_name(buffer)),
                detail: "Save it first, or close it and lose them.".to_owned(),
                action_cmd: "close_buffer_force".to_owned(),
            };
            self.push_toast_about(toast, buffer);
            return;
        }
        self.drop_buffer(buffer);
    }

    /// Files and folders the system hands over: from the Finder, `open -a`, or a dialog. A
    /// folder becomes the workspace; opening a file never looks through its folder.
    pub(crate) fn open_from_system(&mut self, paths: &[PathBuf]) {
        self.close_agent_studio();
        self.close_git_workbench();
        self.close_settings();
        self.close_overlay();
        if let Some(dir) = paths.iter().find(|p| p.is_dir()) {
            self.open_recent_project(&dir.display().to_string());
        }
        self.open_dropped(paths);
    }

    /// Files dropped on the window open as buffers; one dropped folder becomes the
    /// workspace.
    pub(crate) fn drop_files(&mut self, paths: &[PathBuf]) {
        if self.agents.open {
            self.agent_command(zeile_ui_rune::AgentStudioCmd::AttachFiles(paths.to_vec()));
            return;
        }
        if let [dir] = paths
            && dir.is_dir()
        {
            self.open_recent_project(&dir.display().to_string());
            return;
        }
        self.open_dropped(paths);
    }

    fn open_dropped(&mut self, paths: &[PathBuf]) {
        let mut opened = 0;
        let mut failed = Vec::new();
        for path in paths.iter().filter(|p| !p.is_dir()) {
            match self.open_user_path(path) {
                Ok(Some(_)) => opened += 1,
                Ok(None) => {}
                Err(e) => failed.push(e),
            }
        }
        if opened > 0 {
            self.drop_empty_scratch();
        }
        if let Some(first) = failed.first() {
            let title = if failed.len() == 1 {
                "Could not open file".to_owned()
            } else {
                format!("Could not open {} files", failed.len())
            };
            self.toast("error", title, first);
        }
    }

    // ----- Wrapped export ------------------------------------------------------------

    /// Where the Wrapped PNG goes: the data directory interactively
    /// (`~/.local/share/zeile/zeile-wrapped.png` on Linux), a temp file otherwise.
    pub(crate) fn wrapped_png_path(&self) -> PathBuf {
        let data = self
            .opts
            .stats_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        match data {
            Some(dir) => dir.join("zeile-wrapped.png"),
            None => std::env::temp_dir().join(format!("zeile-wrapped-{}.png", std::process::id())),
        }
    }

    /// The period the Wrapped plugin shows.
    fn wrapped_period(&self) -> String {
        #[derive(serde::Deserialize)]
        struct State {
            period: String,
        }
        self.plugins
            .plugin(WRAPPED_PLUGIN)
            .and_then(|p| serde_json::from_str::<State>(&p.state.json).ok())
            .map_or_else(|| "year".to_owned(), |s| s.period)
    }

    /// Renders Wrapped to a PNG without blocking: a headless child of this binary draws
    /// the `wrapped` scene from the live stats, and [`Self::poll_wrapped_export`] reports
    /// the result as a toast. Where no renderer is available (a headless render, a build
    /// without one) it says so instead.
    pub(crate) fn export_wrapped_png(&mut self) {
        if self.wrapped_export.is_some() {
            self.toast("info", "Wrapped export is already running", "");
            return;
        }
        let renderer = self.export_renderer.clone();
        let Some((program, args)) = renderer.split_first().filter(|_| !self.offline) else {
            self.toast(
                "warning",
                "PNG export is not available here",
                "Open Zeile in a window to export Wrapped.",
            );
            return;
        };
        let path = self.wrapped_png_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // A stale image must not pass for a fresh export.
        let _ = std::fs::remove_file(&path);
        let mut command = Command::new(program);
        command
            .args(args)
            .arg("--snap")
            .arg(&path)
            .args(["--scene", WRAPPED_PLUGIN])
            .env(WRAPPED_PERIOD_ENV, self.wrapped_period())
            .env(WRAPPED_THEME_ENV, &self.theme_id)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match &self.opts.stats_path {
            Some(stats) => command.env(WRAPPED_STATS_ENV, stats),
            None => command.env_remove(WRAPPED_STATS_ENV),
        };
        match command.spawn() {
            Ok(child) => {
                self.wrapped_export = Some(WrappedExport { child, path });
                self.status(Severity::Info, "Exporting Wrapped…");
            }
            Err(e) => self.toast("error", "Could not export Wrapped", &e.to_string()),
        }
    }

    /// Reports a finished Wrapped export. Never waits for the child.
    pub(crate) fn poll_wrapped_export(&mut self) {
        let Some(export) = self.wrapped_export.as_mut() else {
            return;
        };
        let outcome = match export.child.try_wait() {
            Ok(None) => return,
            Ok(Some(status)) if status.success() && export.path.is_file() => Ok(()),
            Ok(Some(status)) => Err(format!("the renderer stopped with {status}")),
            Err(e) => Err(e.to_string()),
        };
        let path = self
            .wrapped_export
            .take()
            .map(|e| e.path)
            .unwrap_or_default();
        match outcome {
            Ok(()) => self.toast("success", "Wrapped exported", &path.display().to_string()),
            Err(e) => self.toast("error", "Could not export Wrapped", &e),
        }
    }
}
