//! Keeping live changes: a module becomes an ordinary installed plugin.
//!
//! The file, the approval prompt and the config entry are the ones every installed plugin
//! has. The live module keeps running until its copy may run, so nothing disappears while
//! the person reads the prompt.
//!
//! A module that stands in for a plugin the person kept before becomes that plugin's next
//! version, as long as nobody changed the file since.

use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Write as _};

use zeile_core::Severity;
use zeile_plugin_host::{ApprovalRequest, PluginStatus, PluginVersion, source_sha256};
use zeile_protocol::UiToast;
use zeile_protocol::live::LivePlace;

use super::saved::Saved;
use super::side_of;
use super::work::bare;
use crate::controller::Controller;

/// The command behind a toast's **Keep the look** button.
const KEEP_LOOK: &str = "live keep look";

/// A copy on its way in: what the person kept, as it was at that moment.
pub(super) struct Keeping {
    /// The module it came from, which may have changed or gone since.
    pub(super) live: String,
    source: String,
    version: PluginVersion,
    pub(super) place: LivePlace,
    saved: Saved,
    /// Every extern what it saved and its state may come from.
    knows: BTreeSet<String>,
    /// It takes the place of the plugin's file instead of making a new one.
    replaces: bool,
}

impl Keeping {
    pub(super) const fn replaces(&self) -> bool {
        self.replaces
    }
}

impl Controller {
    /// Whether the person writes `config.mr` themselves, so that nothing else may.
    pub(super) fn config_is_handwritten(&self) -> bool {
        self.config.path().is_some() && !self.can_update_generated_config()
    }

    /// Says what the person has to write into `config.mr`, with a button that opens it.
    pub(super) fn toast_config_lines(&mut self, title: &str, detail: &str) {
        self.push_toast(UiToast {
            severity: "info".into(),
            title: title.into(),
            detail: detail.into(),
            action_cmd: "edit_config".into(),
        });
    }

    /// Keeps `module`, or every module without a name. An empty name is the look, which
    /// changes the person's config, so it is only kept when they ask for it.
    pub(super) fn keep_live(&mut self, module: Option<&str>) {
        let names: Vec<String> = match module {
            Some("") => return self.keep_live_style(),
            Some(name) if let Some(session) = super::keys::session_of(name) => {
                let session = session.to_owned();
                return self.keep_live_keys(&session);
            }
            Some(name) => vec![name.to_owned()],
            None => self
                .plugins
                .live_modules()
                .into_iter()
                .map(|m| m.name)
                .collect(),
        };
        for name in names {
            let version = self.plugins.plugin(&name).map(|p| p.version());
            let asked = self.live.keeping.iter().any(|(plugin, k)| {
                k.live == name
                    && Some(k.version) == version
                    && (!k.replaces || self.plugins.has_offer(plugin))
            });
            if asked {
                continue;
            }
            if let Err(e) = self.install_live(&name) {
                self.toast("warning", format!("Could not keep {}", bare(&name)), &e);
            }
        }
    }

    /// Offers the running version of `live` to the plugin it stands in for, or loads it as a
    /// plugin of its own. Nothing is written before the person says yes.
    fn install_live(&mut self, live: &str) -> Result<(), String> {
        let running = self.plugins.plugin(live).filter(|p| p.live().is_some());
        let (version, source, knows) = running
            .and_then(|p| {
                let main = p.module.as_ref()?.sources.get_by_name("main")?;
                Some((p.version(), main.text.clone(), p.live()?.knows.clone()))
            })
            .ok_or("It is not running.")?;
        let mut keeping = Keeping {
            live: live.to_owned(),
            source,
            version,
            place: self.place_of(live),
            saved: self.live.saved.get(live).cloned().unwrap_or_default(),
            knows,
            replaces: false,
        };
        let over = self.plugins.kept_behind(live).map(|p| p.name.clone());
        if let Some(over) = &over
            && self.kept_text_is_there(over)
            && let Some(name) = self.plugins.offer_kept(live)
        {
            keeping.replaces = true;
            self.live.keeping.insert(name.clone(), keeping);
            // It may still ask about the version before.
            self.prompt.take_if(|p| p.ui.plugin == name);
            self.studio_changed();
            self.next_prompt();
            return Ok(());
        }
        if self.opts.plugin_dir.is_none() {
            return Err("This window has no plugins directory.".into());
        }
        let name = self.free_plugin_name(bare(live))?;
        let job = self.plugins.load_text_job(&name, keeping.source.clone())?;
        self.live.keeping.insert(name.clone(), keeping);
        self.queue_load(&name, job);
        if let Some(over) = over {
            self.toast(
                "info",
                format!("Keeping it as {name}"),
                &format!("The file of {over} was changed since you kept it, so it stays."),
            );
        }
        Ok(())
    }

    /// Whether the file of `plugin` still has the text the person kept.
    fn kept_text_is_there(&self, plugin: &str) -> bool {
        let path = self
            .plugins
            .plugin(plugin)
            .and_then(|p| p.source_path.as_ref());
        let kept = self.plugins.lockfile().get(plugin);
        let text = path.and_then(|path| fs::read_to_string(path).ok());
        text.zip(kept.and_then(|entry| entry.kept.as_ref()))
            .is_some_and(|(text, kept)| source_sha256(&text) == *kept)
    }

    /// The person said yes to the live version of a plugin they kept before. Its file gets
    /// the new text first, so what runs is never something the next start would not load.
    pub(crate) fn replace_kept(&mut self, request: &ApprovalRequest) {
        let name = &request.name;
        let (hash, caps) = (&request.source_hash, &request.added_capabilities);
        if let Err(e) = self.plugins.check_prompt(name, hash, caps) {
            return self.approval_refused(name, e);
        }
        let path = self
            .plugins
            .plugin(name)
            .and_then(|p| p.source_path.clone());
        let keeping = self.live.keeping.get(name);
        let (Some(path), Some(keeping)) = (path, keeping) else {
            return self.keep_failed(name, "It is gone.");
        };
        if !self.kept_text_is_there(name) {
            let why = "Its file was changed meanwhile, so it stays. Keep the change again to \
                       install it under another name.";
            return self.keep_failed(name, why);
        }
        if let Err(e) = zeile_protocol::write_file_atomic(&path, keeping.source.as_bytes()) {
            return self.keep_failed(name, &e.to_string());
        }
        self.remember_mtime(&path);
        if let Err(e) = self.plugins.accept_offer(name, hash, caps) {
            return self.approval_refused(name, e);
        }
        self.finish_keep(name);
    }

    /// The person said no to the live version of plugin `name`. Returns whether that is what
    /// they were asked about.
    pub(crate) fn refuse_kept(&mut self, name: &str) -> bool {
        let had = self.plugins.withdraw_offer(name);
        if had {
            self.live.keeping.remove(name);
            let text = format!("{name} was not replaced. The live version still runs.");
            self.status(Severity::Info, text);
        }
        had
    }

    /// `name`, or the first of `name_2`, `name_3`, ... nobody uses. A name that was used
    /// before would inherit its permissions.
    fn free_plugin_name(&self, name: &str) -> Result<String, String> {
        let dir = self.opts.plugin_dir.clone().unwrap_or_default();
        let taken = |name: &str| {
            matches!(name, "config" | "editor" | "theme" | "inspector")
                || self.plugins.is_reserved_builtin(name)
                || self.plugins.lockfile().get(name).is_some()
                || self.plugins.plugin(name).is_some()
                || dir.join(name).symlink_metadata().is_ok()
                || dir.join(format!("{name}.mr")).symlink_metadata().is_ok()
        };
        std::iter::once(name.to_owned())
            .chain((2..100).map(|n| format!("{name}_{n}")))
            .find(|name| !taken(name))
            .ok_or_else(|| format!("There are already many plugins named {name}."))
    }

    /// The installed copy is loaded: it runs now, or waits in the usual prompt.
    pub(super) fn kept_file_loaded(&mut self, name: &str) {
        self.studio_changed();
        match self.plugins.plugin(name).map(|p| p.status.clone()) {
            Some(PluginStatus::Active) => self.finish_keep(name),
            Some(PluginStatus::PendingApproval(_)) => self.next_prompt(),
            _ => self.keep_failed(name, "It did not load."),
        }
    }

    pub(super) fn keep_failed(&mut self, name: &str, why: &str) {
        let Some(keeping) = self.live.keeping.remove(name) else {
            return;
        };
        if keeping.replaces {
            self.plugins.withdraw_offer(name);
        } else if self.is_staged(name) {
            self.plugins.unload(name);
        }
        self.toast("warning", format!("Could not keep {name}"), why);
    }

    /// Writes the file of the kept copy `name`, which runs by now. A file that is there
    /// already belongs to somebody else.
    fn write_kept_file(&mut self, name: &str, source: &str) -> Result<(), String> {
        let dir = self.opts.plugin_dir.clone();
        let dir = dir.ok_or("This window has no plugins directory.")?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("{name}.mr"));
        let mut file = match fs::File::create_new(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                return Err(
                    "There is a file with that name by now. Keep it again to install it \
                            under another name."
                        .into(),
                );
            }
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let written = file.write_all(source.as_bytes());
        if let Err(e) = written.and_then(|()| file.sync_all()) {
            drop(file);
            // Half of the text is no use, unless it is not ours any more.
            if fs::read(&path).is_ok_and(|text| source.as_bytes().starts_with(&text)) {
                let _ = fs::remove_file(&path);
            }
            return Err(e.to_string());
        }
        self.plugins.set_source_path(name, &path);
        self.remember_mtime(&path);
        Ok(())
    }

    /// Forgets that `name` was to be kept once something else took the place of what the
    /// person was asked about, such as another version of its file.
    pub(super) fn drop_lost_keep(&mut self, name: &str) {
        let Some(keeping) = self.live.keeping.get(name) else {
            return;
        };
        let lost = if keeping.replaces {
            !self.plugins.has_offer(name)
        } else {
            !self.is_staged(name)
        };
        if !lost {
            return;
        }
        self.live.keeping.remove(name);
        self.prompt.take_if(|p| p.ui.plugin == name);
        let why = "Its file was changed meanwhile, so it stays. The live version was not kept. \
                   Keep it again to install it under another name.";
        self.toast("warning", format!("Could not keep {name}"), why);
        self.next_prompt();
    }

    /// Whether plugin `name` is a copy that has no file yet.
    fn is_staged(&self, name: &str) -> bool {
        let plugin = self.plugins.plugin(name);
        plugin.is_some_and(|p| p.live().is_none() && !p.builtin && p.source_path.is_none())
    }

    /// The person answered the usual prompt for `name`. Finishes keeping a new copy, or
    /// forgets it. A plugin that has a file is never touched here.
    pub(crate) fn kept_decided(&mut self, name: &str) {
        let keeping = self.live.keeping.get(name);
        if keeping.is_none_or(|keeping| keeping.replaces) {
            return;
        }
        if !self.is_staged(name) {
            self.live.keeping.remove(name);
        } else if self.plugins.plugin(name).is_some_and(|p| p.is_runnable()) {
            self.finish_keep(name);
        } else {
            self.live.keeping.remove(name);
            self.plugins.unload(name);
        }
    }

    /// Writes what the live version changed itself, or all it has for a new plugin, to the
    /// stores of installed `name`, each in the project it was changed in. A value that is not
    /// what the live version knew stays.
    /// `goes_on` is the live module, when that has a newer version by now.
    fn keep_saved(&mut self, name: &str, saved: &Saved, goes_on: Option<&str>) {
        let (mut stay, mut failed) = (0, false);
        for (root, store) in saved.projects().filter(|(_, s)| !s.is_unchanged()) {
            let disk = self.installed_store(root, name);
            let applied = disk.ok_or_else(String::new).and_then(|disk| {
                let kept = store.keep(&*disk.load()?);
                if !kept.writes.is_empty() {
                    disk.commit(&kept.writes)?;
                }
                Ok(kept)
            });
            let Ok(kept) = applied else {
                failed = true;
                continue;
            };
            stay += kept.stay;
            if let Some(saved) = goes_on.and_then(|live| self.live.saved.get_mut(live)) {
                saved.applied(root, &kept);
            }
        }
        self.storage_saved(name);
        if stay > 0 {
            self.toast(
                "warning",
                format!("Some data of {name} stays as it was"),
                &format!(
                    "The installed {name} saved something else meanwhile. What the live version \
                     saved there was dropped."
                ),
            );
        }
        if failed {
            self.toast(
                "warning",
                format!("The data of {name} could not be saved"),
                "Zeile cannot use its store, so what the live version saved was dropped.",
            );
        }
    }

    /// The installed copy may run. It takes the live module's place, what it had saved, and
    /// its state and timers as they are now, and the module goes. When the module is no
    /// longer what the person kept, the copy starts from `init` with what was saved then.
    fn finish_keep(&mut self, name: &str) {
        let Some(Keeping {
            live,
            source,
            version,
            place,
            mut saved,
            knows,
            replaces,
        }) = self.live.keeping.remove(name)
        else {
            return;
        };
        if !replaces && let Err(e) = self.write_kept_file(name, &source) {
            self.plugins.unload(name);
            self.plugins.lockfile_mut().revoke(name);
            self.save_lockfile();
            self.toast("warning", format!("Could not keep {name}"), &e);
            return;
        }
        let closed = self.is_closed(&live);
        let lockfile = self.plugins.lockfile_mut();
        lockfile.mark_kept(name, &source);
        lockfile.mark_learned(name, &knows);
        self.save_lockfile();
        let now = self.plugins.plugin(&live);
        let unchanged = now.is_some_and(|p| p.version() == version && !p.has_pending_reload());
        let newer = !unchanged && now.is_some_and(|p| p.version().is_of_same_plugin(version));
        if unchanged {
            saved = self.live.saved.get(&live).cloned().unwrap_or_default();
        }
        if !replaces {
            saved = saved.for_new_plugin();
        }
        self.keep_saved(name, &saved, (replaces && newer).then_some(&*live));
        if replaces {
            // The ones it had when it came to rest belong to the state it had then.
            self.extensions.earlier_timers.remove(name);
        }
        if unchanged {
            let snapshot = self.view_snapshot(name);
            if replaces || self.plugins.hand_over_state(&live, name, &snapshot) {
                self.hand_over_timers(&live, name);
            }
        }

        let now = self.config.config();
        let mut next = now.clone();
        next.layout.panels.remove(name);
        next.replacements.retain(|_, by| by != name);
        let mut adds = Vec::new();
        if !next.plugins.iter().any(|plugin| plugin == name) {
            next.plugins.push(name.to_owned());
            adds.push(format!("\"{name}\" to plugins"));
        }
        if let Some(side) = side_of(&place) {
            next.layout.panels.insert(name.to_owned(), side);
            adds.push(format!("\"{name}\": {side:?} to layout.panels"));
        } else if let LivePlace::Replace(surface) = &place {
            next.replacements.insert(surface.clone(), name.to_owned());
            adds.push(format!("\"{surface}\": \"{name}\" to replacements"));
        }
        let entry = if adds.is_empty() {
            format!("Take \"{name}\" out of layout.panels and replacements")
        } else {
            format!("Add {}", adds.join(" and "))
        };
        let same = next == *now;
        let written = same || (!self.config_is_handwritten() && self.commit_config(&next));
        if !written {
            // The file is theirs to edit, so the copy takes its place in this window only.
            self.use_config(&next);
            self.toast_config_lines(
                &format!("Installed {name}"),
                &format!("{entry} in config.mr to load it at startup."),
            );
        }
        if unchanged
            && let Some(dir) = self.opts.plugin_dir.clone()
            && self.live_tab_kept(&live, &dir.join(format!("{name}.mr")))
        {
            self.toast(
                "info",
                format!("Kept {name}"),
                "This is the version that ran. The edits in its tab are not saved yet.",
            );
        }
        if closed {
            self.closed_panels.insert(name.to_owned());
        }
        if unchanged && self.plugins.remove_live(None, &live).is_ok() {
            self.live.changes.retain(|c| c.module != live);
            self.live_keys_follow(&live, name);
            self.live_module_gone(&live);
            self.sweep_sessions();
        }
        self.arrange_live_modules();
        self.refresh_plugin_now(name);
        if written {
            self.status(Severity::Info, format!("Kept {name}. It loads at startup."));
        }
        if newer {
            self.toast(
                "info",
                format!("Kept {name}"),
                "The live module has a newer change, so it stays.",
            );
        }
        if self.live.keeping.is_empty()
            && let Some(look) = self.changed_look()
        {
            self.push_toast(UiToast {
                severity: "info".into(),
                title: "The new look is not kept yet".into(),
                detail: format!("You kept {name}, but not the {look}."),
                action_cmd: KEEP_LOOK.into(),
            });
        }
        self.live.changed();
    }
}
