//! What keys mean and what surrounds a command: the keymap home and the person's own
//! bindings, then the keys and the advice of plugins and live sessions.
//!
//! Both are put together when something they are made of changed, never on a key press, and
//! swapped in whole. One bad key or command costs its owner the whole layer, so nobody ends
//! up with half of what a plugin meant.
use std::collections::{BTreeMap, BTreeSet};

use zeile_core::{CommandId, Displaced, KeyLayer, Keymap, KeymapError, KeymapPreset, Severity};
use zeile_protocol::{Extensions, key_reach};

use crate::advice::AdviceTable;
use crate::controller::Controller;

/// What the last keymap was made of, besides the config, which says so itself.
#[derive(Default)]
pub(crate) struct Layers {
    seen: Option<Seen>,
    /// Why keys or advice of a plugin or session are not in force, by its name.
    refused: BTreeMap<String, String>,
    /// Live modules with keys that are not in force, because the person has not agreed to
    /// what those take away.
    held: BTreeMap<String, Vec<Displaced>>,
}

/// What came of laying keys on each other, besides the keymap.
#[derive(Default)]
struct Laid {
    refused: BTreeMap<String, String>,
    held: BTreeMap<String, Vec<Displaced>>,
}

/// Which plugins lie in a keymap.
#[derive(Clone, Copy, Default)]
pub(crate) struct Among<'a> {
    /// These count as absent.
    without: &'a [&'a str],
    /// Only what lies beneath this one.
    below: Option<&'a str>,
}

#[derive(PartialEq, Eq)]
struct Seen {
    plugins: Vec<(String, u64)>,
    live: u64,
    suspended: bool,
}

impl Layers {
    pub(crate) fn refusal(&self, owner: &str) -> Option<&str> {
        self.refused.get(owner).map(String::as_str)
    }

    pub(crate) const fn held(&self) -> &BTreeMap<String, Vec<Displaced>> {
        &self.held
    }
}

type Problem = (Severity, String);

/// How the person switches everything off, as the window names it.
pub(super) const WAY_OUT: &str = if cfg!(target_os = "macos") {
    "⌃⌥Esc"
} else {
    "Ctrl+Alt+Escape"
};

/// The person sees Zeile without what plugins and live sessions change.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Suspension {
    /// Live sessions ran before, so they go on afterwards.
    paused_live: bool,
}

/// Whether plugin declarations change keys or commands at all.
fn overrides(spec: &Extensions) -> bool {
    !spec.keys.is_empty() || !spec.advice.is_empty()
}

impl Controller {
    /// `plugin.NAME` in a binding opens that plugin's buffer.
    pub(crate) fn binding_target(value: &str) -> String {
        value.strip_prefix("plugin.").map_or_else(
            || value.to_owned(),
            |name| format!("open_plugin_buffer:{name}"),
        )
    }

    /// The config's keybindings as override entries: `plugin.NAME` becomes
    /// `open_plugin_buffer:NAME`. A hand-written `config.mr` is honored entry by entry.
    /// The embedded default config, and a `config.mr` Zeile rendered from it (the Config
    /// Studio writes the default bindings out with every other field), leave entries equal
    /// to the defaults to the keymap home, so Doom keeps `SPC f f` and Neovim keeps its
    /// own leader tree after a setting is changed.
    fn keybinding_overrides(
        &self,
        keybindings: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let user = self.config.has_user_config() && !self.config_studio.generated;
        keybindings
            .iter()
            .filter(|(k, v)| user || self.default_bindings.get(*k) != Some(*v))
            .map(|(k, v)| (k.clone(), Self::binding_target(v)))
            .collect()
    }

    /// The keymap of home `preset` with the person's own bindings, before any layer, and what
    /// is wrong with those.
    fn own_keymap(&self, preset: KeymapPreset) -> (Keymap, Result<usize, Vec<Problem>>) {
        self.keymap_with(preset, &self.config.config().keybindings)
    }

    /// As [`Self::own_keymap`], if the config had these `keybindings`.
    pub(crate) fn keymap_with(
        &self,
        preset: KeymapPreset,
        keybindings: &BTreeMap<String, String>,
    ) -> (Keymap, Result<usize, Vec<Problem>>) {
        let mut km = Keymap::for_preset(preset);
        let mut problems = Vec::new();
        // The plugin group lives in Morrow. Keep the rest of each home intact
        // and apply user overrides last, including explicit no_op bindings.
        if matches!(
            preset,
            KeymapPreset::Helix | KeymapPreset::Neovim | KeymapPreset::Doom
        ) {
            let group = self
                .default_bindings
                .iter()
                .filter(|(k, _)| k.starts_with("space i "))
                .map(|(k, v)| (k.clone(), Self::binding_target(v)))
                .collect();
            if let Err(errors) = km.apply_overrides(&group) {
                let text = format!("Invalid plugin shortcut: {errors:?}");
                problems.push((Severity::Error, text));
            }
        }
        let applied = km.apply_config(&self.keybinding_overrides(keybindings));
        if let Err(errors) = &applied {
            let first = errors.first().map(|e| format!("{e:?}")).unwrap_or_default();
            let text = format!("config: {} keybinding error(s): {first}", errors.len());
            problems.push((Severity::Warning, text));
        }
        let applied = match applied {
            Ok(n) if problems.is_empty() => Ok(n),
            _ => Err(problems),
        };
        (km, applied)
    }

    /// Lays the keys of plugins on `km`. A live module gets only those that take away nothing
    /// or what the person agreed to.
    fn lay_plugins(&self, mut km: Keymap, among: Among<'_>, laid: &mut Laid) -> Keymap {
        let preset = km.preset();
        for name in self.plugin_layer_order() {
            if among.below == Some(name.as_str()) {
                break;
            }
            if among.without.contains(&name.as_str()) {
                continue;
            }
            let Some(spec) = self.extension(&name).filter(|spec| !spec.keys.is_empty()) else {
                continue;
            };
            let owner = self.layer_owner(&name);
            let layer = plugin_layer(&owner, &name, spec, preset);
            let result = layer.and_then(|mut layer| {
                if !self.is_live(&name) {
                    return km.apply_layer(&layer).map(|_| ());
                }
                let beneath = km.clone();
                let mut lost = km.apply_layer(&layer)?;
                lost.retain(|lost| !self.agreed_to(&name, lost));
                if !lost.is_empty() {
                    layer
                        .keys
                        .retain(|k| !lost.iter().any(|l| l.is_about(k.mode, &k.keys, preset)));
                    km = beneath;
                    km.apply_layer(&layer)?;
                    laid.held.insert(name.clone(), lost);
                }
                Ok(())
            });
            if let Err(e) = result {
                let why = format!("Its keys are off. {}: {}.", e.input, e.message);
                laid.refused.insert(name, why);
            }
        }
        km
    }

    /// Lays the keys of live sessions on `km`, in order. All of them are in force already or
    /// about to be.
    pub(crate) fn lay_sessions(
        mut km: Keymap,
        live: &[(String, BTreeMap<String, String>)],
        mut refused: impl FnMut(&str, KeymapError),
    ) -> Keymap {
        let preset = km.preset();
        for (owner, keys) in live {
            // Checked when the session sent it. Something beneath may have changed since.
            let layer = KeyLayer::parse(owner, keys, preset, live_binding);
            if let Err(e) = layer.and_then(|layer| km.apply_layer(&layer)) {
                refused(owner, e);
            }
        }
        km
    }

    /// `own` with the keys of all plugins, and `live` ones on top.
    pub(crate) fn keymap_over(
        &self,
        own: Keymap,
        live: &[(String, BTreeMap<String, String>)],
    ) -> Keymap {
        let km = self.lay_plugins(own, Among::default(), &mut Laid::default());
        Self::lay_sessions(km, live, |_, _| {})
    }

    /// What keys mean with only `live` of the sessions' layers.
    pub(crate) fn keymap_under(
        &self,
        live: &[(String, BTreeMap<String, String>)],
        preset: KeymapPreset,
    ) -> Keymap {
        self.keymap_over(self.own_keymap(preset).0, live)
    }

    /// Everything the keys of `spec` take away once plugin `name` has them: what lies beneath
    /// the plugin, and what works now. `without` are plugins that go when it comes.
    pub(crate) fn lost_to_plugin(
        &self,
        name: &str,
        spec: &Extensions,
        without: &[&str],
    ) -> Result<Vec<Displaced>, KeymapError> {
        if spec.keys.is_empty() {
            return Ok(Vec::new());
        }
        let preset = self.ws.keymap().preset();
        // The same words as when it is put in force, or the answer would be about others.
        let layer = plugin_layer(&self.layer_owner(name), name, spec, preset)?;
        let own = self.own_keymap(preset).0;
        let absent: Vec<&str> = without.iter().copied().chain([name]).collect();
        let below = Among {
            without,
            below: Some(name),
        };
        let all = Among {
            without: &absent,
            below: None,
        };
        let nothing = &mut Laid::default();
        let mut lost = self
            .lay_plugins(own.clone(), below, nothing)
            .apply_layer(&layer)?;
        let km = self.lay_plugins(own, all, nothing);
        let mut km = Self::lay_sessions(km, &self.live_key_layers(), |_, _| {});
        for more in km.apply_layer(&layer)? {
            if !lost.contains(&more) {
                lost.push(more);
            }
        }
        Ok(lost)
    }

    /// Keys of `spec` that do nothing without live module `name`, which may have them without
    /// a question. As reaches, the way a declaration of the module counts.
    pub(crate) fn free_keys(&self, name: &str, spec: &Extensions) -> BTreeSet<String> {
        let Ok(lost) = self.lost_to_plugin(name, spec, &[]) else {
            return BTreeSet::new();
        };
        let preset = self.ws.keymap().preset();
        let free = spec
            .keys
            .keys()
            .filter(|key| !lost.iter().any(|lost| lost.is_of(key, preset)));
        free.map(|key| key_reach(key)).collect()
    }

    /// Switches to keymap home `preset` with the user's overrides on top, and the layers of
    /// plugins and live sessions on top of those.
    pub(crate) fn set_keymap_preset(&mut self, preset: KeymapPreset) {
        self.build_layers(preset, true);
    }

    /// Follows plugins and live sessions that came, went or changed since the keymap was
    /// put together. Costs a look at each plugin when nothing did.
    pub(crate) fn settle_layers(&mut self) {
        let suspended = self.suspended();
        let same = self.extensions.layers.seen.as_ref().is_some_and(|seen| {
            seen.suspended == suspended
                && seen.live == self.live_keys_rev()
                && (suspended
                    || self
                        .layered_plugins()
                        .eq(seen.plugins.iter().map(|(name, at)| (name.as_str(), *at))))
        });
        if !same {
            self.build_layers(self.ws.keymap().preset(), false);
        }
    }

    /// Running plugins that change keys or commands, by name, with their generation. A live
    /// key can run a command of any plugin, so all of them count while there is one.
    fn layered_plugins(&self) -> impl Iterator<Item = (&str, u64)> {
        let any = self.has_live_keys();
        self.plugins
            .active_plugins()
            .filter(move |p| {
                let spec = p.module.as_ref().map(|m| &m.extensions);
                spec.is_some_and(|spec| any || overrides(spec))
            })
            .filter(|p| self.extension(&p.name).is_some())
            .map(|p| (p.name.as_str(), p.generation))
    }

    /// Plugins in the order their layers lie on each other: the built-in ones, those of
    /// `config.mr` as listed there, the others, and live modules as they took their place.
    pub(crate) fn plugin_layer_order(&self) -> Vec<String> {
        let listed = &self.config.config().plugins;
        let placed = self.live_placed();
        let last = usize::MAX;
        let mut names: Vec<_> = self
            .plugins
            .active_plugins()
            .map(|p| {
                let at = |list: &[String]| list.iter().position(|n| *n == p.name).unwrap_or(last);
                let rank = if p.live().is_some() {
                    (2, at(placed))
                } else if p.builtin {
                    (0, 0)
                } else {
                    (1, at(listed))
                };
                (rank, p.name.clone())
            })
            .collect();
        names.sort();
        names.into_iter().map(|(_, name)| name).collect()
    }

    fn build_layers(&mut self, preset: KeymapPreset, tell: bool) {
        let suspended = self.suspended();
        let (mut km, own) = self.own_keymap(preset);
        match own {
            Ok(n) => self.keymap_overrides = n,
            Err(problems) if tell => {
                for (severity, text) in problems {
                    self.ws.set_status(severity, text);
                }
            }
            Err(_) => {}
        }
        let mut advice = AdviceTable::default();
        let mut laid = Laid::default();
        if !suspended {
            km = self.lay_plugins(km, Among::default(), &mut laid);
            self.hold_new_losses(&km);
            km = Self::lay_sessions(km, &self.live_key_layers(), |owner, e| {
                let why = format!("Its live keys are off. {}: {}.", e.input, e.message);
                laid.refused.insert(owner.to_owned(), why);
            });
            for name in self.plugin_layer_order() {
                let Some(spec) = self.extension(&name).filter(|e| !e.advice.is_empty()) else {
                    continue;
                };
                if let Err(e) = advice.add(&name, &spec.advice) {
                    let why = laid.refused.entry(name).or_default();
                    if !why.is_empty() {
                        why.push(' ');
                    }
                    why.push_str(&format!("Its advice is off. {e}"));
                }
            }
        }
        for (name, why) in &laid.refused {
            if self.extensions.layers.refused.get(name) != Some(why) {
                self.status(Severity::Warning, format!("{name}: {why}"));
                self.toast("warning", format!("{name} is not fully on"), why);
            }
        }
        let seen = Seen {
            plugins: self
                .layered_plugins()
                .map(|(name, at)| (name.to_owned(), at))
                .collect(),
            live: self.live_keys_rev(),
            suspended,
        };
        self.extensions.layers = Layers {
            seen: Some(seen),
            refused: laid.refused,
            held: laid.held,
        };
        self.extensions.advice.replace(advice);
        self.ws.set_keymap(km);
        if !suspended {
            self.review_key_questions();
        }
        self.bump();
    }

    // ----- the way out ------------------------------------------------------------------

    /// Whether the person switched off what plugins and live sessions change: their styles,
    /// keys, advice and popups. `config.mr` stays in force.
    pub(crate) const fn suspended(&self) -> bool {
        self.suspension.is_some()
    }

    /// `Ctrl+Alt+Escape`: off with everything others changed, and back again.
    pub(crate) fn toggle_suspension(&mut self) {
        if let Some(suspension) = self.suspension {
            self.end_suspension(suspension.paused_live);
            return;
        }
        let paused_live = self.live_runs();
        self.suspension = Some(Suspension { paused_live });
        // Whatever is open may be drawn or filled by one of them.
        self.close_overlay();
        self.drop_plugin_typing();
        if paused_live {
            self.pause_live();
        }
        self.settle_layers();
        self.settle_suspension(
            "Only your own setup is on",
            &format!(
                "Styles, keys, modes, commands and popups of plugins and live sessions are off. \
                 {WAY_OUT} brings them back."
            ),
        );
    }

    /// Everything others changed counts again. Live sessions only go on when they did before,
    /// or when the person asked for them.
    pub(crate) fn end_suspension(&mut self, live: bool) {
        self.suspension = None;
        if live {
            self.resume_live();
        }
        self.settle_layers();
        self.settle_suspension(
            "Changes of plugins are back",
            &format!("{WAY_OUT} switches them off again."),
        );
    }

    fn settle_suspension(&mut self, title: &str, detail: &str) {
        self.toast("info", title, detail);
        self.status(Severity::Info, format!("{title}. {detail}"));
        self.publish_surfaces();
        self.bump();
    }

    /// What lists of keys call the owner of a plugin's binding.
    fn layer_owner(&self, name: &str) -> String {
        if self.is_live(name) {
            crate::live::work::bare(name).to_owned()
        } else {
            name.to_owned()
        }
    }
}

/// The command a live session or `config.mr` means by `value`.
pub(crate) fn live_binding(value: &str) -> Option<(CommandId, Option<String>)> {
    CommandId::from_name(&Controller::binding_target(value)).map(|command| (command, None))
}

/// The keys `spec` binds. A value that is one of the plugin's own commands means that action,
/// and anything else a command as in `config.mr`.
fn plugin_layer(
    owner: &str,
    name: &str,
    spec: &Extensions,
    preset: KeymapPreset,
) -> Result<KeyLayer, KeymapError> {
    KeyLayer::parse(owner, &spec.keys, preset, |value| {
        let own = spec.commands.get(value).map(|label| {
            let command = CommandId::PluginCommand {
                plugin: name.to_owned(),
                action: value.to_owned(),
            };
            (command, Some(label.clone()))
        });
        own.or_else(|| live_binding(value))
    })
}

#[cfg(test)]
mod tests;
