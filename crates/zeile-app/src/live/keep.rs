//! Keeping live changes: a module becomes an ordinary installed plugin.
//!
//! The file, the approval prompt and the config entry are the ones every installed plugin
//! has. The live module keeps running until its copy may run, so nothing disappears while
//! the person reads the prompt.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::sync::Arc;

use zeile_core::Severity;
use zeile_plugin_host::{PluginStatus, PluginVersion};
use zeile_protocol::UiToast;
use zeile_protocol::live::LivePlace;

use super::side_of;
use super::work::bare;
use crate::controller::Controller;
use crate::plugin_storage::Entries;

/// A copy on its way in: what the person kept, as it was at that moment.
pub(super) struct Keeping {
    /// The module it came from, which may have changed or gone since.
    pub(super) live: String,
    source: String,
    version: PluginVersion,
    pub(super) place: LivePlace,
    saved: Arc<Entries>,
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
            if self
                .live
                .keeping
                .values()
                .any(|k| k.live == name && Some(k.version) == version)
            {
                continue;
            }
            if let Err(e) = self.install_live(&name) {
                self.toast("warning", format!("Could not keep {}", bare(&name)), &e);
            }
        }
    }

    /// Writes the running version of `live` next to the person's other plugins and loads
    /// it from there.
    fn install_live(&mut self, live: &str) -> Result<(), String> {
        let running = self.plugins.plugin(live).filter(|p| p.live().is_some());
        let (version, source) = running
            .and_then(|p| {
                let main = p.module.as_ref()?.sources.get_by_name("main")?;
                Some((p.version(), main.text.clone()))
            })
            .ok_or("It is not running.")?;
        let dir = self
            .opts
            .plugin_dir
            .clone()
            .ok_or("This window has no plugins directory.")?;
        let name = self.free_plugin_name(bare(live))?;
        let path = dir.join(format!("{name}.mr"));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let mut file =
            fs::File::create_new(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if let Err(e) = file
            .write_all(source.as_bytes())
            .and_then(|()| file.sync_all())
        {
            let _ = fs::remove_file(&path);
            return Err(e.to_string());
        }
        drop(file);
        let job = match self.plugins.load_job(&name, &path) {
            Ok(job) => job,
            Err(e) => {
                let _ = fs::remove_file(&path);
                return Err(e);
            }
        };
        let keeping = Keeping {
            live: live.to_owned(),
            source,
            version,
            place: self.place_of(live),
            saved: self.live.storage(live),
        };
        self.live.keeping.insert(name.clone(), keeping);
        self.queue_load(&name, job);
        Ok(())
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
        if self.live.keeping.remove(name).is_none() {
            return;
        }
        self.remove_kept_file(name);
        self.plugins.unload(name);
        self.toast("warning", format!("Could not keep {name}"), why);
    }

    /// Removes the file [`Self::install_live`] wrote.
    fn remove_kept_file(&self, name: &str) {
        if let Some(dir) = &self.opts.plugin_dir {
            let _ = fs::remove_file(dir.join(format!("{name}.mr")));
        }
    }

    /// The person answered the prompt for `name`. Finishes keeping it, or forgets the copy.
    pub(crate) fn kept_decided(&mut self, name: &str) {
        if !self.live.keeping.contains_key(name) {
            return;
        }
        if self.plugins.plugin(name).is_some_and(|p| p.is_runnable()) {
            self.finish_keep(name);
        } else {
            self.live.keeping.remove(name);
            self.plugins.unload(name);
            self.remove_kept_file(name);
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
        }) = self.live.keeping.remove(name)
        else {
            return;
        };
        self.plugins.lockfile_mut().mark_kept(name, &source);
        self.save_lockfile();
        let now = self.plugins.plugin(&live);
        let unchanged = now.is_some_and(|p| p.version() == version && !p.has_pending_reload());
        let newer = !unchanged && now.is_some_and(|p| p.version().is_of_same_plugin(version));
        if unchanged {
            saved = self.live.storage(&live);
        }
        let writes = saved
            .iter()
            .map(|(key, value)| zeile_plugin_host::QueuedWrite::StorageSet {
                key: key.clone(),
                value: value.clone(),
            })
            .collect::<Vec<_>>();
        self.commit_plugin_storage(name, writes);
        if unchanged {
            let snapshot = self.view_snapshot(name);
            if self.plugins.hand_over_state(&live, name, &snapshot) {
                self.hand_over_timers(&live, name);
            }
        }

        let mut next = self.config.config().clone();
        next.plugins.push(name.to_owned());
        let mut entry = format!("Add \"{name}\" to plugins");
        if let Some(side) = side_of(&place) {
            next.layout.panels.insert(name.to_owned(), side);
            let _ = write!(entry, " and \"{name}\": {side:?} to layout.panels");
        } else if let LivePlace::Replace(surface) = &place {
            next.replacements.insert(surface.clone(), name.to_owned());
            let _ = write!(entry, " and \"{surface}\": \"{name}\" to replacements");
        }
        let written = !self.config_is_handwritten() && self.commit_config(&next);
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
        if unchanged && self.plugins.remove_live(None, &live).is_ok() {
            self.live.changes.retain(|c| c.module != live);
            self.live_module_gone(&live);
            self.sweep_sessions();
        }
        self.refresh_plugin_now(name);
        self.arrange_live_modules();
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
        self.live.changed();
    }
}
