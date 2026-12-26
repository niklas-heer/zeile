//! The person edits a live module themselves, in an ordinary tab.
//!
//! Saving the tab sends its text the way an agent's change goes: the worker compiles, tests
//! and starts it, and a version that fails changes nothing. The tab always knows which
//! version its text was written against. While it has no unsaved edits it follows the
//! module, and with unsaved edits nothing replaces its text but the person. What waits for
//! their permission is unsaved too: a no would leave the tab as the only place that has it.

use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, Edit as TextEdit, KeyInput, LanguageId,
    LogicalKey, Revision, Severity,
};
use zeile_plugin_host::authoring::{AuthoringMessage, AuthoringReport, MessageKind};
use zeile_plugin_host::{LoadedPlugin, PluginVersion};
use zeile_protocol::live::{
    LiveDiagnostic, LiveError, LiveErrorCode, MAX_LIVE_SOURCE_BYTES, live_plugin_name,
};
use zeile_ui_rune::ConflictBanner;

use super::work::bare;
use crate::controller::Controller;

/// A tab with the source of a live module.
pub(super) struct Tab {
    /// Tells the tab from another one that got its buffer id later.
    key: u64,
    module: String,
    /// Tells the module from a later one with the same name.
    plugin: PluginVersion,
    /// The generation the text was written against, and its source.
    base: u64,
    from: String,
    /// The person wrote that generation, so no other place has their text.
    mine: bool,
    /// The text on its way to the worker.
    saving: Option<Revision>,
    /// The generation that waits for the person's permission, and the text it has.
    waits: Option<(u64, Revision)>,
    /// The latest save failed, and whether a test did. The text is checked as it changes
    /// until one works.
    broken: Option<bool>,
    /// What the status line said about that.
    complaint: Option<String>,
    /// The generation whose arrival under unsaved edits the person has heard about.
    told: u64,
    /// Who made that one, when it was somebody else.
    told_by: Option<String>,
    /// The latest version came from going back, so nobody wrote it.
    undone: bool,
}

/// A version of the person on its way in.
pub(super) struct Edit {
    pub(super) tab: BufferId,
    key: u64,
    revision: Revision,
    pub(super) source: String,
}

fn tab_name(module: &str) -> String {
    format!("{}.mr (live)", bare(module))
}

/// `live_my_todos` in a sentence.
fn spoken(module: &str) -> String {
    bare(module).replace('_', " ")
}

impl Controller {
    /// Opens the source of live module `name`, or of the one that changed last, and gives
    /// it the keyboard. For a plugin the person kept, and no live change of, that is its
    /// file. Returns whether it did.
    pub(crate) fn edit_live(&mut self, name: Option<&str>) -> bool {
        let found = match name {
            Some(name) => live_plugin_name(name).filter(|name| self.is_live(name)),
            None => {
                let changed = self.live.changes.iter().rev().map(|c| &c.module);
                changed.into_iter().find(|m| self.is_live(m)).cloned()
            }
        };
        let kept = name.filter(|_| found.is_none());
        let kept = kept.and_then(|name| self.plugins.kept_behind(name));
        if let Some(path) = kept.and_then(|p| p.source_path.clone()) {
            let opened = self.open_path(&path);
            if let Err(message) = &opened {
                self.status(Severity::Error, message.clone());
            }
            return opened.is_ok();
        }
        let Some(module) = found else {
            let text = match name {
                Some(name) => format!("There is no live module named {name}"),
                None => "There is no live module to edit yet".into(),
            };
            self.status(Severity::Info, text);
            return false;
        };
        let open = self.live.tabs.iter().find(|(_, tab)| tab.module == module);
        let open = open.map(|(id, _)| *id);
        let head = self.plugins.live_source(&module);
        let head = head.map(|(base, source)| (base, source.to_owned()));
        let version = self.plugins.plugin(&module).map(|p| p.version());
        if open.is_none() && head.is_none() {
            let text = format!("{} stopped, so it has no code to edit", spoken(&module));
            self.status(Severity::Info, text);
            return false;
        }
        if !self.leave_for_workshop() {
            return false;
        }
        if let Some(id) = open {
            self.show_text_buffer(id);
            return true;
        }
        let (Some((base, from)), Some(plugin)) = (head, version) else {
            return false;
        };
        let id = self.open_scratch(&tab_name(&module), &from, LanguageId::Morrow);
        self.drop_empty_scratch();
        if let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) {
            doc.set_host_saves(true);
        }
        let mine = self.head_is_yours(&module);
        let key = self.live.id();
        self.live.tabs.insert(
            id,
            Tab {
                key,
                module,
                plugin,
                base,
                from,
                mine,
                saving: None,
                waits: None,
                broken: None,
                told: base,
                told_by: None,
                complaint: None,
                undone: false,
            },
        );
        self.note_waiting(id);
        self.bump();
        true
    }

    /// Whether the person wrote the newest version of `module`, running or waiting.
    pub(super) fn head_is_yours(&self, module: &str) -> bool {
        let plugin = self.plugins.plugin(module);
        plugin.is_some_and(LoadedPlugin::person_wrote_head)
    }

    /// Modules whose code only the person has written and only this window has, as people
    /// call them. A tab that is open says itself that its text still waits.
    pub(crate) fn unkept_code(&self) -> Vec<String> {
        let edited = |name: &str| self.live.tabs.values().any(|tab| tab.module == name);
        let modules = self.plugins.live_modules().into_iter();
        modules
            .filter_map(|module| self.plugins.plugin(&module.name))
            .filter(|p| p.person_wrote_running() || (p.person_wrote_head() && !edited(&p.name)))
            .map(|p| spoken(&p.name))
            .collect()
    }

    /// The tab `edit` was sent from, unless it closed or became something else.
    fn sent_from(&self, edit: &Edit) -> Option<&Tab> {
        let attached = self.text_doc(edit.tab)?.host_saves();
        let tab = self.live.tabs.get(&edit.tab)?;
        (attached && tab.key == edit.key).then_some(tab)
    }

    /// The generation the text of `edit` was written against.
    pub(super) fn live_edit_base(&self, edit: &Edit) -> Option<u64> {
        self.sent_from(edit).map(|tab| tab.base)
    }

    // ----- following the module --------------------------------------------------------

    /// Brings every tab up to date with its module.
    pub(super) fn follow_live_modules(&mut self) {
        if !self.live.tabs.is_empty() {
            // A version that went back on its own must not take the person's text along.
            self.show_rollbacks();
            self.follow_live_tabs();
        }
    }

    /// The same when the rollbacks were just shown. Runs in every poll, so it only looks
    /// while there is no news.
    pub(super) fn follow_live_tabs(&mut self) {
        let tabs = self.live.tabs.iter();
        let behind: Vec<BufferId> = tabs
            .filter(|(id, tab)| !self.is_up_to_date(**id, tab))
            .map(|(id, _)| *id)
            .collect();
        for id in behind {
            self.follow_live_module(id);
        }
    }

    /// The module of `tab`, while it is the one the tab was opened for.
    fn module_of(&self, tab: &Tab) -> Option<&LoadedPlugin> {
        self.plugins
            .plugin(&tab.module)
            .filter(|p| p.live().is_some() && p.version().is_of_same_plugin(tab.plugin))
    }

    fn is_up_to_date(&self, id: BufferId, tab: &Tab) -> bool {
        let attached = self.text_doc(id).is_some_and(|doc| doc.host_saves());
        let Some(plugin) = self.module_of(tab).filter(|_| attached) else {
            return false;
        };
        // When it is down there is nothing to follow. A fix is written against the version
        // that failed.
        plugin.live_head().is_none_or(|head| {
            let waiting = plugin.has_pending_reload().then_some(head);
            let answered = tab.waits.is_some_and(|(number, _)| Some(number) != waiting);
            !answered && (head == tab.base || head == tab.told)
        })
    }

    fn follow_live_module(&mut self, id: BufferId) {
        let Some(tab) = self.live.tabs.get(&id) else {
            return;
        };
        let Some(doc) = self.text_doc(id).filter(|doc| doc.host_saves()) else {
            // Closed, or saved under a path of the person's own.
            self.drop_live_complaint(id);
            self.live.tabs.remove(&id);
            self.forget_conflict(id);
            return;
        };
        let Some(plugin) = self.module_of(tab) else {
            self.leave_live_tab(id);
            return;
        };
        let Some((head, source)) = self.plugins.live_source(&tab.module) else {
            return;
        };
        let (module, source) = (tab.module.clone(), source.to_owned());
        let running = plugin.generation;
        let revision = doc.revision();
        let same_text = doc.text().len_bytes() == source.len() && doc.text().to_string() == source;
        let mine = plugin.person_wrote_head();
        let waiting = plugin.has_pending_reload().then_some(head);
        let answered = tab.waits.filter(|(number, _)| Some(*number) != waiting);
        if let Some((number, sent)) = answered {
            if let Some(tab) = self.live.tabs.get_mut(&id) {
                tab.waits = None;
            }
            if number == running {
                // The person said yes, and it started.
                self.mark_live_tab(id, sent);
            } else if head < number {
                // They said no or took it back, so their text goes on from what runs.
                self.set_tab_base(id, head, &source, mine);
                if same_text {
                    self.mark_live_tab(id, revision);
                }
                self.forget_conflict(id);
                self.bump();
                return;
            }
        }
        let modified = self.ws.is_buffer_modified(id);
        let Some(tab) = self.live.tabs.get(&id) else {
            return;
        };
        if head == tab.base || head == tab.told {
            return;
        }
        if modified && source != tab.from && !same_text {
            let by = self.last_author(&module).filter(|_| !tab.undone);
            let name = spoken(&module);
            let what = match &by {
                Some(by) => format!("{by} changed {name}"),
                None => format!("{name} changed"),
            };
            if let Some(tab) = self.live.tabs.get_mut(&id) {
                (tab.told, tab.told_by, tab.undone) = (head, by, false);
            }
            let text = format!("{what} while you edit it. Your text stays.");
            self.status(Severity::Info, text);
            return;
        }
        self.set_tab_base(id, head, &source, mine);
        if same_text {
            self.mark_live_tab(id, revision);
        } else if !modified {
            self.replace_tab_text(id, &source);
        }
        self.note_waiting(id);
        self.forget_conflict(id);
        self.bump();
    }

    /// The text of tab `id` goes on from generation `head`.
    fn set_tab_base(&mut self, id: BufferId, head: u64, source: &str, mine: bool) {
        if let Some(tab) = self.live.tabs.get_mut(&id) {
            (tab.base, tab.told, tab.mine, tab.undone) = (head, head, mine, false);
            source.clone_into(&mut tab.from);
        }
    }

    fn mark_live_tab(&mut self, id: BufferId, revision: Revision) {
        if let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) {
            doc.mark_saved(revision);
        }
    }

    /// Counts the text of tab `id`, which is the newest version, as unsaved while it waits
    /// for permission and the person wrote it.
    fn note_waiting(&mut self, id: BufferId) {
        let Some(tab) = self.live.tabs.get_mut(&id) else {
            return;
        };
        let plugin = self.plugins.plugin(&tab.module);
        let waits = plugin.is_some_and(|p| p.has_pending_reload() && p.person_wrote_head());
        if let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id).filter(|_| waits) {
            tab.waits = Some((tab.base, doc.revision()));
            doc.mark_unsaved();
        }
    }

    /// Who made the newest version of `module`, unless it was the person.
    fn last_author(&self, module: &str) -> Option<String> {
        let plugin = self.plugins.plugin(module)?;
        let live = plugin.live().filter(|_| !plugin.person_wrote_head())?;
        Some(self.live.sessions.client(&live.session)).filter(|client| !client.is_empty())
    }

    /// Replaces the lines that differ, so the caret and the view stay where they are.
    fn replace_tab_text(&mut self, id: BufferId, source: &str) {
        let Some(old) = self.text_doc(id).map(|doc| doc.text().to_string()) else {
            return;
        };
        let edits = zeile_display::line_edits(&old, source)
            .into_iter()
            .map(|(at, text)| TextEdit::new(ByteOffset(at.start), ByteOffset(at.end), text))
            .collect();
        let changed = ChangeSet::new(edits)
            .map_err(|e| e.to_string())
            .and_then(|c| self.ws.follow_change(id, c).map_err(|e| e.to_string()));
        if let Err(e) = changed {
            self.status(Severity::Error, format!("Could not update the tab: {e}"));
            return;
        }
        if let Some(lines) = self.text_doc(id).map(|doc| doc.text().line_count()) {
            // The person did not type it.
            self.studio.set_line_baseline(id, lines);
        }
        if let Some(tab) = self.live.tabs.get_mut(&id) {
            tab.broken = None;
        }
        self.drop_live_complaint(id);
        self.sync();
    }

    /// The module of tab `id` is gone. The text stays, and what the person wrote counts as
    /// unsaved, because nothing else has it now.
    fn leave_live_tab(&mut self, id: BufferId) {
        self.drop_live_complaint(id);
        let Some(tab) = self.live.tabs.remove(&id) else {
            return;
        };
        let name = bare(&tab.module);
        let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) else {
            return;
        };
        doc.set_host_saves(false);
        doc.set_display_name(Some(format!("{name}.mr")));
        let theirs = tab.mine || doc.is_modified();
        if theirs {
            doc.mark_unsaved();
            let now = if self.is_kept_alone(name) {
                format!("The {} you kept is back", spoken(&tab.module))
            } else {
                format!("{} is gone", spoken(&tab.module))
            };
            let text = format!("{now}. Your code stays in its tab: save it with :w PATH.");
            self.status(Severity::Info, text);
        }
        self.forget_conflict(id);
        self.bump();
    }

    /// Takes the question which version of a live module is meant away.
    fn forget_conflict(&mut self, id: BufferId) {
        self.conflict
            .take_if(|(of, banner)| *of == id && banner.live.is_some());
    }

    /// A change of `module` was taken back, and its tab goes along.
    pub(super) fn live_undone(&mut self, module: &str) {
        for tab in self.live.tabs.values_mut().filter(|t| t.module == module) {
            (tab.mine, tab.undone) = (false, true);
        }
    }

    /// The version the person wrote failed and does not run. Their text stays as unsaved
    /// edits on what runs now.
    pub(super) fn live_edit_refused(&mut self, module: &str, failed: u64) {
        let head = self.plugins.live_source(module);
        let head = head.map(|(head, source)| (head, source.to_owned()));
        let of = self.live.tabs.iter();
        let refused = of.filter(|(_, t)| t.module == module && t.mine && t.base == failed);
        for id in refused.map(|(id, _)| *id).collect::<Vec<_>>() {
            if let Some((head, source)) = &head {
                self.set_tab_base(id, *head, source, false);
            }
            if let Some(tab) = self.live.tabs.get_mut(&id) {
                tab.waits = None;
            }
            if let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) {
                doc.mark_unsaved();
            }
        }
    }

    /// `module` lives on as the plugin in `path`, and its tab with it. When the text was
    /// written against an earlier version, the file counts as changed since. Returns
    /// whether the tab has unsaved edits.
    pub(super) fn live_tab_kept(&mut self, module: &str, path: &std::path::Path) -> bool {
        self.follow_live_modules();
        let mut unsaved = false;
        let of = self.live.tabs.iter();
        let kept = of.filter(|(_, tab)| tab.module == module);
        for id in kept.map(|(id, _)| *id).collect::<Vec<_>>() {
            let Some((BufferKind::Text(doc), tab)) =
                self.ws.buffer_mut(id).zip(self.live.tabs.get(&id))
            else {
                continue;
            };
            if doc.continue_in_file(path, &tab.from).is_err() {
                continue;
            }
            unsaved |= doc.is_modified();
            let disk = doc.check_disk_conflict();
            self.live.tabs.remove(&id);
            self.forget_conflict(id);
            self.disk_changed(id, path, disk);
        }
        unsaved
    }

    // ----- saving ----------------------------------------------------------------------

    /// `:w!` and `:reload` when the tab of a live module has the keyboard. Returns whether
    /// it was one of them.
    pub(crate) fn live_tab_line(&mut self, line: &str) -> bool {
        let id = self.ws.active_buffer_id();
        let over = match line.trim() {
            "w!" | "write!" => true,
            "reload" => false,
            _ => return false,
        };
        if !self.live.tabs.contains_key(&id) {
            return false;
        }
        self.ws.handle_key(KeyInput::new(LogicalKey::Escape));
        if over {
            self.save_live_tab(id, true);
        } else {
            self.take_live_version(id);
        }
        true
    }

    pub(crate) fn save_live_tabs(&mut self) {
        let modified = |id: &&BufferId| self.ws.is_buffer_modified(**id);
        let ids: Vec<BufferId> = self.live.tabs.keys().filter(modified).copied().collect();
        for id in ids {
            self.save_live_tab(id, false);
        }
    }

    /// Sends the text of tab `id` as the next version of its module. When the module has
    /// changed since, the person is asked which version they want, unless `over` says so.
    pub(crate) fn save_live_tab(&mut self, id: BufferId, over: bool) {
        self.follow_live_modules();
        let Some((tab, doc)) = self.live.tabs.get(&id).zip(self.text_doc(id)) else {
            return;
        };
        let (module, key, revision) = (tab.module.clone(), tab.key, doc.revision());
        let name = spoken(&module);
        if self.live.paused {
            let text = format!("Live changes are paused. Resume them to save {name}.");
            self.status(Severity::Warning, text);
            return;
        }
        if tab.saving == Some(revision) {
            return;
        }
        let asked = tab.waits.is_some_and(|(_, sent)| sent == revision);
        if asked || !doc.is_modified() {
            let waits = self.plugins.pending_approval(&module).is_some();
            let text = if waits {
                // They want it, so an earlier no does not keep the question away.
                self.live.denied_at = None;
                format!("{name} waits for your permission")
            } else {
                format!("{name} runs this version")
            };
            self.status(Severity::Info, text);
            return;
        }
        let bytes = doc.text().len_bytes();
        if bytes > MAX_LIVE_SOURCE_BYTES {
            let (has, may) = (bytes.div_ceil(1024), MAX_LIVE_SOURCE_BYTES / 1024);
            self.status(
                Severity::Warning,
                format!(
                    "{name} was not changed: your code has {has} KiB, and {may} KiB is the most."
                ),
            );
            return;
        }
        let source = doc.text().to_string();
        if let Some((head, running)) = self.plugins.live_source(&module)
            && head != tab.base
        {
            if !over {
                self.ask_which_version(id);
                return;
            }
            let (running, mine) = (running.to_owned(), tab.mine);
            self.set_tab_base(id, head, &running, mine);
        }
        self.forget_conflict(id);
        if let Some(tab) = self.live.tabs.get_mut(&id) {
            tab.saving = Some(revision);
        }
        self.status(Severity::Info, format!("Checking {name}"));
        let edit = Edit {
            tab: id,
            key,
            revision,
            source,
        };
        self.queue_edit(module, edit);
    }

    fn ask_which_version(&mut self, id: BufferId) {
        let Some(tab) = self.live.tabs.get(&id) else {
            return;
        };
        let banner = ConflictBanner {
            path: spoken(&tab.module),
            live: Some(tab.told_by.clone().unwrap_or_default()),
        };
        self.conflict = Some((id, banner));
        self.bump();
    }

    /// The person's answer to [`Self::ask_which_version`].
    pub(crate) fn decide_live_conflict(&mut self, id: BufferId, theirs: bool) {
        // It means nothing to a tab that has become a file since.
        self.follow_live_modules();
        if theirs {
            self.take_live_version(id);
        } else {
            self.save_live_tab(id, true);
        }
    }

    /// Shows what the module runs, or waits to run, in place of the text of the tab.
    fn take_live_version(&mut self, id: BufferId) {
        let Some(module) = self.live.tabs.get(&id).map(|tab| tab.module.clone()) else {
            return;
        };
        let head = self.plugins.live_source(&module);
        let Some((head, source)) = head.map(|(head, source)| (head, source.to_owned())) else {
            return;
        };
        let mine = self.head_is_yours(&module);
        self.replace_tab_text(id, &source);
        self.set_tab_base(id, head, &source, mine);
        self.note_waiting(id);
        self.forget_conflict(id);
        self.clear_live_marks(id);
        self.status(
            Severity::Info,
            format!(
                "This is what {} runs. Undo brings your text back.",
                spoken(&module)
            ),
        );
    }

    /// The version the person sent is in: it runs, or waits for their permission.
    pub(super) fn live_edit_done(&mut self, name: &str, edit: &Edit, waits: bool) {
        if self.sent_from(edit).is_some()
            && let Some((head, source)) = self.plugins.live_source(name)
        {
            let (source, mine) = (source.to_owned(), self.head_is_yours(name));
            self.set_tab_base(edit.tab, head, &source, mine);
            if let Some(tab) = self.live.tabs.get_mut(&edit.tab) {
                tab.waits = waits.then_some((head, edit.revision));
                tab.broken = None;
                tab.saving.take_if(|sent| *sent == edit.revision);
            }
            if !waits {
                self.mark_live_tab(edit.tab, edit.revision);
            }
            self.clear_live_marks(edit.tab);
        }
        let name = spoken(name);
        let text = if waits {
            self.live.denied_at = None;
            format!("{name} waits for your permission")
        } else {
            format!("{name} runs your version. Keep it to have it next time.")
        };
        self.status(Severity::Info, text);
    }

    /// The version the person sent changed nothing. Their text stays unsaved.
    pub(super) fn live_edit_failed(&mut self, name: &str, edit: &Edit, e: &LiveError) {
        self.follow_live_modules();
        if self.sent_from(edit).is_none() {
            // Its module went meanwhile, and the tab has said so.
            return;
        }
        let shown = self.plugin_draft() == Some((edit.tab, edit.revision));
        let Some(tab) = self.live.tabs.get_mut(&edit.tab) else {
            return;
        };
        tab.saving.take_if(|sent| *sent == edit.revision);
        if e.code == LiveErrorCode::Stale && tab.told != tab.base {
            self.ask_which_version(edit.tab);
            return;
        }
        let failed = |d: &&LiveDiagnostic| matches!(&*d.severity, "error" | "test_failed");
        // The host puts the cause before what follows from it.
        let first = e.diagnostics.iter().find(failed);
        if let Some(d) = first {
            tab.broken = Some(d.severity == "test_failed");
        }
        let why = first.map_or_else(
            || e.message.lines().next().unwrap_or_default().to_owned(),
            |d| match (short(&d.message), d.line) {
                (what, 0) => what.to_owned(),
                (what, line) => format!("Line {line}: {what}"),
            },
        );
        let name = spoken(name);
        let complaint = format!("{name} was not changed: {why}");
        if let Some(tab) = self.live.tabs.get_mut(&edit.tab) {
            tab.complaint = Some(complaint.clone());
        }
        self.status(Severity::Error, complaint);
        if shown && first.is_some() {
            self.show_authoring_report(report(e));
        }
    }

    /// Whether the draft at `key` is a tab whose latest save failed, and whether to run its
    /// tests again.
    pub(crate) fn live_recheck(&self, id: BufferId) -> Option<bool> {
        self.live.tabs.get(&id)?.broken
    }

    /// What was wrong with the text of tab `id` no longer is, or no longer matters.
    pub(crate) fn drop_live_complaint(&mut self, id: BufferId) {
        let tab = self.live.tabs.get_mut(&id);
        let Some(complaint) = tab.and_then(|tab| tab.complaint.take()) else {
            return;
        };
        if self.ws.status().is_some_and(|s| s.text == complaint) {
            self.ws.clear_status();
            self.bump();
        }
    }

    /// Takes the marks of a failed save away.
    fn clear_live_marks(&mut self, id: BufferId) {
        if self.authoring.marks(id) {
            self.clear_authoring_result();
        }
    }
}

/// The problem alone. Its code and the hint stand at the line it is about.
fn short(message: &str) -> &str {
    let line = message.lines().next().unwrap_or_default();
    let what = line.split("; hint: ").next().unwrap_or(line);
    match what.split_once(": ") {
        Some((code, rest)) if code.starts_with('E') && code[1..].parse::<u32>().is_ok() => rest,
        _ => what,
    }
}

/// What the worker said about the text, as the check of a plugin draft reports it.
fn report(e: &LiveError) -> AuthoringReport {
    let zero_based = |n: u32| usize::try_from(n).ok()?.checked_sub(1);
    let messages: Vec<_> = e
        .diagnostics
        .iter()
        .map(|d| AuthoringMessage {
            kind: match &*d.severity {
                "error" => MessageKind::Error,
                "test_failed" => MessageKind::TestFailed,
                "test_passed" => MessageKind::TestPassed,
                _ => MessageKind::Warning,
            },
            error: matches!(&*d.severity, "error" | "test_failed"),
            line: zero_based(d.line),
            column: zero_based(d.column),
            text: d.message.clone(),
        })
        .collect();
    let count = |kind| messages.iter().filter(|m| m.kind == kind).count();
    AuthoringReport {
        ok: false,
        summary: e.message.clone(),
        tests_passed: count(MessageKind::TestPassed),
        tests_failed: count(MessageKind::TestFailed),
        messages,
        ..AuthoringReport::default()
    }
}
