//! Changing a plugin the person kept from a live session.
//!
//! A change never touches the plugin itself. It makes a live module that *stands in* for
//! it: the module goes on from the plugin's text and state, and the plugin rests while the
//! module runs. Once the module is gone, for whatever reason, the plugin goes on where it
//! was. Keeping the module offers its version to the plugin, and the person decides.
//!
//! This is for plugins whose text is still the one the person kept. When somebody changed
//! the file since, nothing here replaces it.

use std::collections::BTreeSet;
use std::path::PathBuf;

use zeile_protocol::live::{
    LIVE_PREFIX, LiveError, LiveErrorCode, LiveKept, LiveModule, LiveScope, live_plugin_name,
};
use zeile_protocol::{PluginView, StateEnvelope};

use crate::capabilities::source_sha256;
use crate::outline::outline_view;
use crate::prepare::{Basis, LiveTarget, live_asks, live_refusal, reported_state, root_source};
use crate::runner::ExecutionSession;
use crate::supervisor::{
    ApproveError, LoadedPlugin, PendingChange, PluginStatus, PluginSupervisor, PluginVersion,
};

/// The plugin a live module stands in for, told apart from a later one of the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Kept {
    pub(crate) name: String,
    instance: u64,
}

/// The version of a plugin that a module stands in for, or is about to. Another version, or
/// another text in its file, is not replaced.
#[derive(Debug, Clone)]
pub(crate) struct KeptFile {
    pub(crate) plugin: Kept,
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    /// Hash of the text the person kept.
    pub(crate) sha256: String,
}

impl KeptFile {
    pub(crate) fn changed(&self) -> String {
        format!(
            "The person kept `{}`, and its file changed since, so a live change cannot replace \
             it. Change the file itself: {}. Zeile loads it when you save it. To make something \
             new, choose another name.",
            self.plugin.name,
            self.path.display()
        )
    }
}

/// A version of a live module for the plugin it stands in for, as it was when the person
/// chose to keep it.
#[derive(Debug, Clone)]
pub(crate) struct Offer {
    from: String,
    version: PluginVersion,
    state: StateEnvelope,
    view: Option<PluginView>,
    knows: BTreeSet<String>,
}

fn error(code: LiveErrorCode, message: impl Into<String>) -> LiveError {
    LiveError::new(code, message)
}

impl PluginSupervisor {
    /// The kept plugin that live module `name` stands in for, or would stand in for if
    /// there is no such module.
    pub fn kept_behind(&self, name: &str) -> Option<&LoadedPlugin> {
        let live = live_plugin_name(name)?;
        if let Some(module) = self.plugins.get(&live) {
            return self.kept(&module.live()?.over.as_ref()?.plugin);
        }
        let name = live.strip_prefix(LIVE_PREFIX)?;
        let plugin = self.plugins.get(name).filter(|p| p.live().is_none())?;
        self.lockfile().is_kept(name).then_some(plugin)
    }

    fn kept(&self, over: &Kept) -> Option<&LoadedPlugin> {
        let plugin = self.plugins.get(&over.name)?;
        (plugin.basis.instance == over.instance).then_some(plugin)
    }

    /// What a live module needs to stand in for `plugin`, or why none can.
    pub(crate) fn kept_file(&self, plugin: &LoadedPlugin) -> Result<KeptFile, LiveError> {
        let name = &plugin.name;
        let refused = |why: &str| error(LiveErrorCode::Refused, format!("`{name}` {why}"));
        let entry = self.lockfile().get(name).and_then(|e| e.kept.clone());
        let (Some(sha256), Some(path)) = (entry, plugin.source_path.clone()) else {
            return Err(refused("is an installed plugin. Choose another name."));
        };
        let file = KeptFile {
            plugin: Kept {
                name: name.clone(),
                instance: plugin.basis.instance,
            },
            generation: plugin.generation,
            path,
            sha256,
        };
        let text = plugin.module.as_ref().map(root_source);
        if text.is_none_or(|text| source_sha256(text) != file.sha256) {
            return Err(error(LiveErrorCode::Refused, file.changed()));
        }
        if !plugin.has_approved_version() {
            return Err(refused("does not run, so there is nothing to change."));
        }
        Ok(file)
    }

    /// Whether `file` is still what its plugin runs.
    pub(crate) fn still_kept(&self, file: &KeptFile) -> bool {
        self.kept(&file.plugin).is_some_and(|plugin| {
            plugin.generation == file.generation
                && self
                    .kept_file(plugin)
                    .is_ok_and(|now| now.sha256 == file.sha256)
        })
    }

    /// Check that `session` may change `plugin`: it has to know the text it replaces.
    pub(crate) fn check_kept_base(
        &self,
        session: &str,
        plugin: &LoadedPlugin,
        base: Option<u64>,
    ) -> Result<KeptFile, LiveError> {
        let file = self.kept_file(plugin)?;
        let (name, current) = (&plugin.name, plugin.generation);
        if base == Some(current) && plugin.read_by.contains(session) {
            return Ok(file);
        }
        Err(LiveError {
            current: Some(current),
            ..error(
                LiveErrorCode::Stale,
                format!(
                    "The person kept `{name}`. To change it, read its source, apply your change \
                     to that, and send it with \"base\": {current}. To make something new, choose \
                     another name."
                ),
            )
        })
    }

    /// The text of the kept plugin that live module `name` would stand in for. `session` may
    /// change it from now on, so only call this to send it the text.
    pub fn read_kept_source(&mut self, session: &str, name: &str) -> Result<String, LiveError> {
        let gone = || error(LiveErrorCode::NotFound, "There is no such plugin.");
        let plugin = self.kept_behind(name).ok_or_else(gone)?;
        self.kept_file(plugin)?;
        let name = plugin.name.clone();
        let plugin = self.plugins.get_mut(&name).ok_or_else(gone)?;
        plugin.read_by.insert(session.to_owned());
        let module = plugin.module.as_ref().ok_or_else(gone)?;
        Ok(root_source(module).to_owned())
    }

    /// Kept plugins a session may change and no live module stands in for, in name order.
    pub fn kept_plugins(&self) -> Vec<LiveKept> {
        let free = |plugin: &&LoadedPlugin| {
            let live = format!("{LIVE_PREFIX}{}", plugin.name);
            plugin.live().is_none()
                && !self.plugins.contains_key(&live)
                && self.kept_file(plugin).is_ok()
        };
        let plugins = self.plugins.values().filter(free);
        plugins
            .map(|p| LiveKept {
                name: p.name.clone(),
                generation: p.generation,
            })
            .collect()
    }

    /// Whether a session with `scope` may see what kept plugin `name` knows. What the plugin
    /// or a version before it read with more permissions than the session has is not for it.
    pub fn covers_kept(&self, name: &str, scope: LiveScope, granted: &BTreeSet<String>) -> bool {
        self.lockfile().get(name).is_some_and(|entry| {
            let knows = entry.knows();
            live_refusal(scope, &knows).is_none()
                && live_asks(scope, granted, &self.live_free_keys, &knows)
                    .externs
                    .is_empty()
        })
    }

    /// The kept plugin whose state and saved data live module `name` may have now. Ask this
    /// before each time a module gets either: meanwhile the plugin may run another text, or
    /// know more than a session with `scope` may see.
    fn opens_to(&self, name: &str, scope: LiveScope) -> Option<&LoadedPlugin> {
        let kept = self.kept_behind(name)?;
        let live = self.plugins.get(name).and_then(LoadedPlugin::live);
        let unchanged = match live.and_then(|live| live.over.as_ref()) {
            Some(over) => self.still_kept(over),
            None => self.kept_file(kept).is_ok(),
        };
        let nothing = BTreeSet::new();
        let granted = live.map_or(&nothing, |live| &live.granted);
        (unchanged && self.covers_kept(&kept.name, scope, granted)).then_some(kept)
    }

    /// The kept plugin whose state and storage the next version of live module `name` goes
    /// on from: there is one until the module runs a version of its own.
    pub fn takes_over(&self, name: &str, scope: LiveScope) -> Option<&LoadedPlugin> {
        let module = self.plugins.get(name);
        let first = module.is_none_or(|p| p.module.is_none());
        self.opens_to(name, scope).filter(|_| first)
    }

    /// The kept plugin whose saved data live module `name` may see again by now. The module
    /// knows what that plugin knows from then on.
    pub fn sees_again(&mut self, name: &str) -> Option<String> {
        let scope = self.plugins.get(name)?.live()?.scope;
        let kept = self.opens_to(name, scope)?.name.clone();
        let knows = self.lockfile().get(&kept)?.knows();
        let live = self.plugins.get_mut(name)?.live_mut()?;
        live.knows.extend(knows.externs);
        Some(kept)
    }

    /// What a change of live module `name` is based on: that module, or the plugin it will
    /// stand in for. The state is the one it goes on from.
    pub(crate) fn live_basis(&self, name: &str, target: &LiveTarget) -> Option<Basis> {
        let over = target
            .over
            .as_ref()
            .and_then(|file| self.kept(&file.plugin));
        let from = self.takes_over(name, target.scope);
        let state_rev = from.map(|p| p.basis.state_rev);
        let plugin = self.plugins.get(name).or(over)?;
        Some(Basis {
            state_rev: state_rev.unwrap_or(plugin.basis.state_rev),
            ..plugin.basis
        })
    }

    /// Let each plugin rest while the live module that stands in for it runs, and wake it
    /// when that is over, or when the plugin got another version meanwhile. Call it after
    /// anything that starts or stops a live module. Returns the names of those that changed,
    /// and whether they rest now.
    pub fn settle_kept(&mut self) -> Vec<(String, bool)> {
        let resting: Vec<KeptFile> = self
            .active_plugins()
            .filter_map(|p| p.live()?.over.clone())
            .collect();
        let mut changed = Vec::new();
        for plugin in self.plugins.values_mut().filter(|p| p.live().is_none()) {
            let rests = resting.iter().any(|over| {
                over.plugin.name == plugin.name
                    && over.plugin.instance == plugin.basis.instance
                    && over.generation == plugin.generation
            });
            if plugin.suspended != rests {
                plugin.suspended = rests;
                changed.push((plugin.name.clone(), rests));
            }
        }
        changed
    }

    /// Whether a live module runs in place of installed plugin `name`.
    pub fn rests(&self, name: &str) -> bool {
        self.plugins
            .get(name)
            .is_some_and(|p| p.live().is_none() && p.suspended)
    }

    /// What a kept plugin shows, for a session that may see it. See
    /// [`PluginSupervisor::live_module`].
    pub fn kept_module(&self, name: &str, scope: LiveScope) -> Result<LiveModule, LiveError> {
        let gone = || error(LiveErrorCode::NotFound, "There is no such plugin.");
        let plugin = self.kept_behind(name).ok_or_else(gone)?;
        self.kept_file(plugin)?;
        let name = &plugin.name;
        if !self.covers_kept(name, scope, &BTreeSet::new()) {
            return Err(error(
                LiveErrorCode::Refused,
                format!(
                    "`{name}` may know more than this session may read, so what it shows is not \
                     for you. You can read its source."
                ),
            ));
        }
        Ok(LiveModule {
            name: name.clone(),
            generation: plugin.generation,
            view: plugin.view.as_ref().map(outline_view).unwrap_or_default(),
            state: reported_state(&plugin.state),
            ..LiveModule::default()
        })
    }

    /// Offer what live module `name` runs to the plugin it stands in for. The offer waits
    /// for the person like any update. Returns the name of the plugin, or `None` when there
    /// is none to take it.
    pub fn offer_kept(&mut self, name: &str) -> Option<String> {
        let live = self.plugins.get(name)?;
        let kept = self.kept_behind(name)?;
        self.kept_file(kept).ok()?;
        let compiled = live.compiled()?;
        let waits = PluginStatus::PendingApproval(compiled.capabilities.clone());
        let offer = Offer {
            from: name.to_owned(),
            version: live.version(),
            state: live.state.clone(),
            view: live.view.clone(),
            knows: live.live()?.knows.clone(),
        };
        let kept = kept.name.clone();
        let plugin = self.plugins.get_mut(&kept)?;
        plugin.pending = Some(PendingChange {
            compiled,
            live: None,
            offer: Some(offer),
        });
        plugin.status = waits;
        plugin.basis.edits += 1;
        Some(kept)
    }

    /// Whether an offer waits for plugin `name`.
    pub fn has_offer(&self, name: &str) -> bool {
        let pending = self.plugins.get(name).and_then(|p| p.pending.as_ref());
        pending.is_some_and(|p| p.offer.is_some())
    }

    /// The person said yes to the offer for plugin `name` as the prompt showed it.
    ///
    /// Runs nothing: the version ran in the live module, and the plugin goes on from the
    /// state it has there now, or had when it was offered if the module has another one by
    /// now. The lockfile knows the new text then, so write the plugin's file first.
    pub fn accept_offer(
        &mut self,
        name: &str,
        expected_hash: &str,
        expected_caps: &BTreeSet<String>,
    ) -> Result<(), ApproveError> {
        self.check_prompt(name, expected_hash, expected_caps)?;
        let not_pending = || ApproveError::NotPending(name.to_owned());
        let plugin = self.plugins.get_mut(name).ok_or_else(not_pending)?;
        let pending = plugin.pending.take_if(|p| p.offer.is_some());
        let (compiled, offer) = pending
            .and_then(|p| Some((p.compiled, p.offer?)))
            .ok_or_else(not_pending)?;
        let runs = self.plugins.get(&offer.from);
        let (state, view) = match runs.filter(|p| p.version() == offer.version) {
            Some(live) => (live.state.clone(), live.view.clone()),
            None => (offer.state, offer.view),
        };
        let (sha256, source) = (compiled.sha256.clone(), compiled.source().to_owned());
        let lockfile = self.lockfile_mut();
        lockfile.approve(name, &sha256, &compiled.capabilities);
        lockfile.mark_kept(name, &source);
        lockfile.mark_learned(name, &offer.knows);
        let plugin = self.plugins.get_mut(name).ok_or_else(not_pending)?;
        plugin.adopt(compiled, ExecutionSession::default(), state, view);
        plugin.generation += 1;
        plugin.view_dirty = true;
        // A module that goes on stands in for the version it became.
        let file = self.plugins.get(name).and_then(|p| self.kept_file(p).ok());
        let from = self.plugins.get_mut(&offer.from);
        if let Some(from) = from.filter(|p| p.version().is_of_same_plugin(offer.version))
            && let (Some(live), Some(file)) = (from.live_mut(), file)
        {
            live.over = Some(file);
        }
        Ok(())
    }

    /// Drop the offer that waits for plugin `name`. Returns whether there was one.
    pub fn withdraw_offer(&mut self, name: &str) -> bool {
        let Some(plugin) = self.plugins.get_mut(name) else {
            return false;
        };
        let had = plugin.pending.take_if(|p| p.offer.is_some()).is_some();
        if had {
            plugin.status = PluginStatus::Active;
            plugin.basis.edits += 1;
        }
        had
    }
}
