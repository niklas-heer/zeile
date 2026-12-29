//! Keys a session binds: a layer over everything else, gone when the session ends.
//!
//! A key that did nothing before works at once. One that takes something away waits until the
//! person has seen which key it is and both commands. So does a free key for a command that is
//! sealed, that can lose work, or that somebody else made. A request counts as a whole, so no
//! question is ever about half of what the session meant.
//!
//! The person agrees to a loss, not to an owner of the key. When something beneath changes and
//! a key would take away what nobody agreed to, that key waits like a new one. The same goes
//! for the keys of live modules.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use zeile_core::{
    CommandId, Displaced, KeyAction, KeyInput, KeyLayer, KeyTrie, Keymap, KeymapError,
    KeymapPreset, Mode, Reach, Severity, parse_binding,
};
use zeile_plugin_host::ApprovalRequest;
use zeile_protocol::live::{LiveAnswer, LiveError, LiveErrorCode, live_plugin_name};
use zeile_protocol::overrides::{MAX_LAYER_KEY_BYTES, MAX_LAYER_KEYS};
use zeile_protocol::{CapabilityKind, CapabilitySummary, LOSES_WORK, RUNS_FORMATTER, RUNS_FRONT};
use zeile_ui_rune::{CapabilityAsk, LIVE_KEYS, LiveChangeState, LivePulseTarget};

use super::work::bare;
use super::{Change, prompt};
use crate::controller::{Controller, plugin_name};
use crate::extensions::live_binding;

/// What a session did when it changed keys.
const CHANGED_KEYS: &str = "changed some keys";
const NEEDS_YES: &str = "needs your permission for some keys";
/// Longest command of a binding. The full name of an action has the module in it.
const MAX_COMMAND_BYTES: usize = 160;

/// Keys as a session sends them. `None` gives one back.
type Wishes = BTreeMap<String, Option<String>>;

/// What the timeline knows about changes of keys, besides what it shows, and what the person
/// agreed to lose to live modules.
#[derive(Default)]
pub(super) struct Keys {
    /// Grows with every change to live keys, or to what they may take away.
    rev: u64,
    changes: BTreeMap<u64, KeyChange>,
    modules: BTreeMap<String, ModuleKeys>,
}

/// The person's answers about the keys of one live module.
#[derive(Default)]
struct ModuleKeys {
    agreed: Vec<Displaced>,
    /// Not asked about again.
    denied: Vec<Displaced>,
}

#[derive(Default)]
struct KeyChange {
    /// What the session wants. Once it has it, this is only the past.
    wants: Wishes,
    /// What the session had for these keys, and where it stood among the others.
    before: Wishes,
    bound: u64,
    /// While it waits: what a yes takes away.
    asks: Vec<Displaced>,
    /// What the person agreed to lose with this change, and not before.
    agreed: Vec<Displaced>,
    /// The session had these keys already. They wait because something beneath changed.
    had: bool,
}

/// The name under which the timeline and a question know the keys of `session`, or of a live
/// module.
fn keys_of(session: &str) -> String {
    format!("{LIVE_KEYS}{session}")
}

/// The session or the live module behind such a name.
pub(super) fn session_of(name: &str) -> Option<&str> {
    name.strip_prefix(LIVE_KEYS)
}

/// A binding however it is written. One that makes no sense in this home is only its text.
type Key = Result<(Mode, Vec<KeyInput>), String>;

fn key_of(raw: &str, preset: KeymapPreset) -> Key {
    parse_binding(raw, preset).map_err(|_| raw.to_owned())
}

fn all_keys<'a>(raw: impl IntoIterator<Item = &'a String>, preset: KeymapPreset) -> BTreeSet<Key> {
    raw.into_iter().map(|raw| key_of(raw, preset)).collect()
}

/// Puts `wants` into `keys`, however the same key was written before.
fn fold(keys: &mut BTreeMap<String, String>, wants: &Wishes, preset: KeymapPreset) {
    let new = all_keys(wants.keys(), preset);
    keys.retain(|old, _| !new.contains(&key_of(old, preset)));
    for (key, command) in wants {
        if let Some(command) = command {
            keys.insert(key.clone(), command.clone());
        }
    }
}

/// Agrees to `lost`, and returns what of it is new.
fn agree(agreed: &mut Vec<Displaced>, lost: Vec<Displaced>) -> Vec<Displaced> {
    let mut new = Vec::new();
    for lost in lost {
        if !agreed.contains(&lost) {
            agreed.push(lost.clone());
            new.push(lost);
        }
    }
    new
}

/// Adds the keys a client may take, because the person agreed, to what it `keeps`.
///
/// The window shortens the names in brackets but never the permission, so every key is part
/// of that.
pub(super) fn add_agreed_keys<'a>(
    keeps: &mut Vec<(String, Vec<String>)>,
    agreed: impl Iterator<Item = &'a Displaced>,
) {
    let keys: BTreeSet<_> = agreed.map(|lost| (lost.mode, &lost.key)).collect();
    if keys.is_empty() {
        return;
    }
    let (these, do_, count) = match keys.len() {
        1 => ("this key", "does", "1 key".to_owned()),
        n => ("these keys", "do", format!("{n} keys")),
    };
    let keys: Vec<_> = keys.iter().map(|(m, key)| spoken_key(*m, key)).collect();
    let may = format!("change what {these} {do_}: {}", keys.join(", "));
    // It says more than the names of the modules.
    keeps.retain(|(may, _)| may != prompt::wish(CapabilityKind::BindKeys));
    keeps.push((may, vec![count]));
}

/// The plugin `command` is about.
const fn plugin_of(command: &mut CommandId) -> Option<&mut String> {
    match command {
        CommandId::PluginCommand { plugin, .. }
        | CommandId::OpenPluginBuffer(plugin)
        | CommandId::OpenPluginPanel(plugin)
        | CommandId::PluginMode(plugin)
        | CommandId::InspectPlugin(plugin) => Some(plugin),
        _ => None,
    }
}

fn spoken(lost: &[Displaced]) -> Vec<String> {
    lost.iter().map(spoken_loss).collect()
}

/// `C-j` in insert mode, as a person reads it.
fn spoken_key(mode: Mode, key: &str) -> String {
    match mode {
        Mode::Normal => format!("`{key}`"),
        mode => format!("`{key}` in {} mode", mode.name().to_lowercase()),
    }
}

pub(super) fn spoken_loss(lost: &Displaced) -> String {
    let key = spoken_key(lost.mode, &lost.key);
    let loses = match &lost.now {
        Some(now) if now.can_lose_work() => LOSES_WORK,
        Some(now) if now.reach() == Reach::Front => RUNS_FRONT,
        Some(now) if now.reach() == Reach::TextBy(None) => RUNS_FORMATTER,
        _ => "",
    };
    let now = lost.now.as_ref().map(CommandId::name);
    if lost.lost == lost.key {
        match now {
            Some(now) if lost.is_new_key() => format!("{key} runs `{now}`{loses}"),
            Some(now) => format!("{key} runs `{now}` instead of `{}`{loses}", lost.was),
            None => format!("{key} does nothing instead of `{}`", lost.was),
        }
    } else {
        let now = now.unwrap_or_else(|| "nothing".into());
        format!(
            "{key} runs `{now}`{loses}, and `{}` no longer runs `{}`",
            lost.lost, lost.was
        )
    }
}

fn invalid(e: &KeymapError) -> LiveError {
    let text = format!("{}: {}. No key was changed.", e.input, e.message);
    LiveError::new(LiveErrorCode::Invalid, text)
}

fn too_many() -> LiveError {
    let text = format!("A session can bind {MAX_LAYER_KEYS} keys. No key was changed.");
    LiveError::new(LiveErrorCode::Limit, text)
}

/// Refuses what no person would write, before anything reads it.
fn check_size(keys: &Wishes) -> Result<(), LiveError> {
    if keys.len() > MAX_LAYER_KEYS {
        return Err(too_many());
    }
    for (key, command) in keys {
        let long = |what, max| {
            let input = key.chars().take(MAX_LAYER_KEY_BYTES).collect();
            let message = format!("{what} has up to {max} bytes");
            Err(invalid(&KeymapError { input, message }))
        };
        if key.len() > MAX_LAYER_KEY_BYTES {
            return long("a key", MAX_LAYER_KEY_BYTES);
        }
        if command
            .as_ref()
            .is_some_and(|c| c.len() > MAX_COMMAND_BYTES)
        {
            return long("a command", MAX_COMMAND_BYTES);
        }
    }
    Ok(())
}

impl Controller {
    /// Changes whenever [`Self::live_key_layers`] does.
    pub(crate) const fn live_keys_rev(&self) -> u64 {
        self.live.keys.rev * 2 + self.live.paused as u64
    }

    /// The keys of every session, the one that bound something last on top.
    pub(crate) fn live_key_layers(&self) -> Vec<(String, BTreeMap<String, String>)> {
        self.key_layers_without(None)
    }

    fn key_layers_without(&self, session: Option<&str>) -> Vec<(String, BTreeMap<String, String>)> {
        if self.live.paused {
            return Vec::new();
        }
        let list = self.live.sessions.list.iter();
        let mut bound: Vec<_> = list
            .filter(|s| !s.keys.is_empty() && Some(&*s.id) != session)
            .collect();
        bound.sort_by_key(|s| s.bound);
        bound
            .into_iter()
            .map(|s| (s.client.clone(), self.with_target(&s.keys)))
            .collect()
    }

    /// `keys` without those for a plugin or an action that is gone. What lies beneath works
    /// again until it comes back.
    fn with_target(&self, keys: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut keys = keys.clone();
        keys.retain(|_, command| !self.target_is_gone(command));
        keys
    }

    /// Whether binding value `command` is about a plugin or an action that does not exist. One
    /// that only waits, such as for a file of its language, does.
    fn target_is_gone(&self, command: &str) -> bool {
        let Some((mut command, _)) = live_binding(command) else {
            return false;
        };
        let Some(name) = plugin_of(&mut command).map(|name| plugin_name(name)) else {
            return false;
        };
        let Some(plugin) = self.plugins.plugin(&name) else {
            return true;
        };
        let spec = plugin.module.as_ref().map(|m| &m.extensions);
        match (&command, spec) {
            (CommandId::PluginCommand { action, .. }, Some(spec)) => {
                !spec.commands.contains_key(action)
            }
            (CommandId::PluginMode(_), Some(spec)) => spec.mode_keys.is_empty(),
            _ => false,
        }
    }

    /// The bindings that `session` would take away if it had exactly `keys`, or why it
    /// cannot have them.
    pub(super) fn lost_to(
        &self,
        session: &str,
        keys: &BTreeMap<String, String>,
    ) -> Result<Vec<Displaced>, KeymapError> {
        let preset = self.ws.keymap().preset();
        let mut keymap = self.keymap_under(&self.key_layers_without(Some(session)), preset);
        let owner = self.live.sessions.client(session);
        let layer = KeyLayer::parse(&owner, keys, preset, live_binding)?;
        keymap.apply_layer(&layer.asking(|command| self.is_foreign(session, command)))
    }

    /// Whether `command` can run an action that neither `of`, a session or a plugin, nor a
    /// module of the same session made. It has permissions of its own, which `of` may not have.
    pub(crate) fn is_foreign(&self, of: &str, command: &CommandId) -> bool {
        let plugin = match command.reach() {
            Reach::Action(plugin) | Reach::TextBy(Some(plugin)) | Reach::Keys(plugin) => {
                plugin_name(plugin)
            }
            // Nobody knows now whose view or language it will be.
            Reach::Front | Reach::TextBy(None) => return true,
            // A view cannot write, and what it shows waits for the person.
            Reach::Window | Reach::Text | Reach::View(_) => return false,
        };
        let session = |name: &str| {
            let live = self.plugins.plugin(name).and_then(|p| p.live());
            live.map(|live| live.session.as_str())
        };
        // A key for something that is gone does nothing until it comes back.
        plugin != of
            && self.plugins.plugin(&plugin).is_some()
            && session(&plugin).is_none_or(|its| its != session(of).unwrap_or(of))
    }

    /// The command a session means by `value`, written so that it means the same later.
    /// `todos:add` is action `add` of its module, or of a plugin.
    fn live_target(&self, value: &str) -> Result<String, String> {
        let value = value.trim();
        if value == "no_op" {
            return Ok(value.to_owned());
        }
        let missing = |plugin: &str| format!("there is no plugin `{plugin}`");
        let has = |plugin: &str, action: &str| {
            let spec = self.extension(plugin);
            spec.is_some_and(|e| e.commands.contains_key(action))
        };
        let Some((command, _)) = live_binding(value) else {
            let (module, action) = value
                .split_once(':')
                .ok_or_else(|| format!("there is no command `{value}`"))?;
            let names = [live_plugin_name(module), Some(module.to_owned())];
            let found = names.into_iter().flatten().find(|name| has(name, action));
            return found
                .map(|plugin| format!("plugin_command:{plugin}:{action}"))
                .ok_or_else(|| {
                    format!("there is no command `{value}`. A module names its own in `commands`")
                });
        };
        match &command {
            CommandId::PluginCommand { plugin, action } if !has(plugin, action) => {
                return Err(format!("`{plugin}` has no command `{action}`"));
            }
            CommandId::OpenPluginBuffer(plugin)
            | CommandId::OpenPluginPanel(plugin)
            | CommandId::PluginMode(plugin)
            | CommandId::InspectPlugin(plugin)
                if self.plugins.plugin(&plugin_name(plugin)).is_none() =>
            {
                return Err(missing(plugin));
            }
            _ => {}
        }
        Ok(command.name())
    }

    /// Binds `keys` for `session`, or asks the person first.
    pub(super) fn bind_live_keys(
        &mut self,
        session: &str,
        keys: Wishes,
    ) -> Result<LiveAnswer, LiveError> {
        check_size(&keys)?;
        self.settle_layers();
        let preset = self.ws.keymap().preset();
        let mut wants = Wishes::new();
        let mut seen = BTreeSet::new();
        for (key, value) in keys {
            let refuse = |message: String| {
                invalid(&KeymapError {
                    input: key.clone(),
                    message,
                })
            };
            let read = parse_binding(&key, preset).map_err(|e| invalid(&e))?;
            if !seen.insert(Ok(read)) {
                return Err(refuse("it is there twice".into()));
            }
            let value = value.map(|v| self.live_target(&v)).transpose();
            wants.insert(key.clone(), value.map_err(refuse)?);
        }
        let Some(own) = self.live.sessions.get(session) else {
            return Ok(self.live_status(session));
        };
        let waiting = self.waiting_keys(session);
        let had = own.keys.clone();
        if let Some(id) = waiting {
            // One question about everything the session wants now.
            for (key, value) in &self.live.keys.changes[&id].wants {
                if !seen.contains(&key_of(key, preset)) {
                    wants.insert(key.clone(), value.clone());
                }
            }
        }
        // Giving back what it does not have changes nothing.
        let has = all_keys(had.keys(), preset);
        wants.retain(|key, command| command.is_some() || has.contains(&key_of(key, preset)));
        let mut next = had.clone();
        fold(&mut next, &wants, preset);
        if wants.len() > MAX_LAYER_KEYS || next.len() > MAX_LAYER_KEYS {
            return Err(too_many());
        }
        let lost = self.lost_to(session, &next).map_err(|e| invalid(&e))?;
        if let Some(id) = waiting {
            self.drop_key_change(id);
        }
        if next == had {
            self.live.changed();
            return Ok(self.live_status(session));
        }
        let asks = self.unasked(session, lost, &wants);
        let waits = !asks.is_empty();
        let change = KeyChange {
            wants,
            asks,
            ..KeyChange::default()
        };
        self.record_keys(session, change);
        let did = if waits { NEEDS_YES } else { CHANGED_KEYS };
        self.live.sessions.acted(session, did.into());
        Ok(self.live_status(session))
    }

    /// Puts a change of keys into the timeline, and into force unless it `asks` something.
    fn record_keys(&mut self, session: &str, mut change: KeyChange) {
        let waits = !change.asks.is_empty();
        let preset = self.ws.keymap().preset();
        let order = self.live.sessions.style_order();
        let id = self.live.id();
        let Some(own) = self.live.sessions.get_mut(session) else {
            return;
        };
        let client = own.client.clone();
        change.bound = own.bound;
        if !waits {
            let had: BTreeMap<Key, &String> =
                own.keys.keys().map(|k| (key_of(k, preset), k)).collect();
            for key in change.wants.keys() {
                let old = had.get(&key_of(key, preset)).copied();
                let command = old.and_then(|old| own.keys.get(old));
                change
                    .before
                    .insert(old.unwrap_or(key).clone(), command.cloned());
            }
            fold(&mut own.keys, &change.wants, preset);
            own.bound = order;
            self.live.keys.rev += 1;
        }
        let note = note(&change.wants);
        self.live.keys.changes.insert(id, change);
        self.live.record(Change {
            id,
            session: session.to_owned(),
            client: client.clone(),
            module: keys_of(session),
            note,
            generation: 0,
            state: if waits {
                LiveChangeState::Waiting
            } else {
                LiveChangeState::Applied
            },
            yours: false,
            before: super::style::Before::default(),
        });
        let listed: BTreeSet<u64> = self.live.changes.iter().map(|c| c.id).collect();
        self.live.keys.changes.retain(|id, _| listed.contains(id));
        if !waits {
            self.live.pulse(LivePulseTarget::Window, client);
            self.settle_layers();
        }
        self.bump();
    }

    /// Keys of sessions that would take away what nobody agreed to, now that `km` lies
    /// beneath them, leave their layer and wait for an answer.
    pub(crate) fn hold_new_losses(&mut self, km: &Keymap) {
        if self.live.paused {
            return;
        }
        let preset = km.preset();
        let mut km = km.clone();
        let mut order: Vec<_> = self.live.sessions.list.iter().collect();
        order.retain(|s| !s.keys.is_empty());
        order.sort_by_key(|s| s.bound);
        let order: Vec<String> = order.into_iter().map(|s| s.id.clone()).collect();
        for session in order {
            let Some(own) = self.live.sessions.get(&session) else {
                continue;
            };
            let lay = |km: &mut Keymap, keys| {
                let layer = KeyLayer::parse(&own.client, keys, preset, live_binding)?;
                km.apply_layer(&layer.asking(|command| self.is_foreign(&session, command)))
            };
            let mut with = km.clone();
            let Ok(mut lost) = lay(&mut with, &own.keys) else {
                // All of its keys are off, and the person learns why.
                continue;
            };
            lost.retain(|lost| !own.allowed.iter().any(|yes| yes.covers(lost)));
            if lost.is_empty() {
                km = with;
                continue;
            }
            let mut keys = own.keys.clone();
            let mut held = Wishes::new();
            keys.retain(|key, command| {
                let stays = !lost.iter().any(|lost| lost.is_of(key, preset));
                if !stays {
                    held.insert(key.clone(), Some(command.clone()));
                }
                stays
            });
            let _ = lay(&mut km, &keys);
            // The window may still have another home than the keymap in the making.
            self.hold_keys(&session, preset, keys, held, lost);
        }
    }

    /// Leaves `session` with `keys`, and lets `held` wait until the person agrees to lose
    /// `asks`.
    fn hold_keys(
        &mut self,
        session: &str,
        preset: KeymapPreset,
        keys: BTreeMap<String, String>,
        mut held: Wishes,
        asks: Vec<Displaced>,
    ) {
        if let Some(own) = self.live.sessions.get_mut(session) {
            own.keys = keys;
        }
        self.live.keys.rev += 1;
        let waiting = self.waiting_keys(session);
        if let Some(change) = waiting.and_then(|id| self.live.keys.changes.get_mut(&id)) {
            // What the session asked for since goes first.
            let wants = all_keys(change.wants.keys(), preset);
            held.retain(|key, _| !wants.contains(&key_of(key, preset)));
            change.wants.append(&mut held);
            return;
        }
        let change = KeyChange {
            wants: held,
            asks,
            had: true,
            ..KeyChange::default()
        };
        self.record_keys(session, change);
        self.live.sessions.acted(session, NEEDS_YES.into());
    }

    /// The change of `session`'s keys that waits for an answer.
    fn waiting_keys(&self, session: &str) -> Option<u64> {
        let changes = self.live.changes.iter();
        let mut keys = changes.filter(|c| session_of(&c.module) == Some(session));
        keys.find(|c| c.state == LiveChangeState::Waiting)
            .map(|c| c.id)
            .filter(|id| self.live.keys.changes.contains_key(id))
    }

    fn drop_key_change(&mut self, id: u64) {
        self.live.keys.changes.remove(&id);
        self.live.changes.retain(|c| c.id != id);
        self.drop_news_of(id);
        self.live.changed();
    }

    /// What of `lost` the keys `wants` take away and the person has not said yes to. Another
    /// key of the session that would take more now waits on its own; see
    /// [`Self::hold_new_losses`].
    fn unasked(&self, session: &str, mut lost: Vec<Displaced>, wants: &Wishes) -> Vec<Displaced> {
        let preset = self.ws.keymap().preset();
        let own = self.live.sessions.get(session);
        let wanted: Vec<_> = wants
            .keys()
            .filter_map(|key| parse_binding(key, preset).ok())
            .map(|(mode, keys)| (mode, preset.format_keys(&keys)))
            .collect();
        lost.retain(|lost| {
            wanted
                .iter()
                .any(|(mode, key)| *mode == lost.mode && *key == lost.key)
                && own.is_some_and(|own| !own.allowed.iter().any(|yes| yes.covers(lost)))
        });
        lost
    }

    /// Whether the person agreed that live module `name` takes this away. What its own
    /// commands do is up to its code, so another one of them is no new question.
    pub(crate) fn agreed_to(&self, name: &str, lost: &Displaced) -> bool {
        let own = |command: &Option<CommandId>| match command {
            Some(CommandId::PluginCommand { plugin, .. }) => plugin == name,
            _ => false,
        };
        let keys = self.live.keys.modules.get(name);
        keys.is_some_and(|keys| {
            keys.agreed.iter().any(|yes| {
                yes.covers(lost)
                    || (yes.mode, &yes.key, &yes.lost, &yes.was)
                        == (lost.mode, &lost.key, &lost.lost, &lost.was)
                        && own(&yes.now)
                        && own(&lost.now)
            })
        })
    }

    /// The person saw `lost` and said yes to live module `name`.
    pub(crate) fn agree_to_module(&mut self, name: &str, lost: Vec<Displaced>) {
        if lost.is_empty() {
            return;
        }
        let keys = self.live.keys.modules.entry(name.to_owned()).or_default();
        keys.denied.retain(|no| !lost.contains(no));
        agree(&mut keys.agreed, lost);
        self.live.keys.rev += 1;
    }

    /// What the person agreed to lose to the keys of live module `name`.
    pub(super) fn agreed_keys(&self, name: &str) -> &[Displaced] {
        let keys = self.live.keys.modules.get(name);
        keys.map_or(&[], |keys| &keys.agreed)
    }

    /// Live module `name` is gone, or belongs to another agent.
    pub(super) fn forget_module_keys(&mut self, name: &str) {
        if self.live.keys.modules.remove(name).is_some() {
            self.live.keys.rev += 1;
        }
    }

    /// Keys of live module `name` that wait for an answer, and what they would take away.
    pub(super) fn held_module_keys(&self, name: &str) -> Vec<Displaced> {
        let held = self.extensions.layers.held().get(name);
        let held = held.map(Vec::as_slice).unwrap_or_default();
        let denied = self.live.keys.modules.get(name).map(|keys| &keys.denied);
        let is_new = |lost: &Displaced| denied.is_none_or(|denied| !denied.contains(lost));
        // A key with something new to lose is asked about as a whole.
        let same_key = |a: &Displaced, b: &Displaced| (a.mode, &a.key) == (b.mode, &b.key);
        let asks = |lost: &&Displaced| held.iter().any(|h| same_key(h, lost) && is_new(h));
        held.iter().filter(asks).cloned().collect()
    }

    /// Every question about keys, one for each session and one for each live module.
    pub(crate) fn key_requests(&self) -> Vec<ApprovalRequest> {
        let sessions = self.live.sessions.list.iter().map(|s| &s.id);
        let modules = self.extensions.layers.held().keys();
        sessions
            .chain(modules)
            .filter_map(|of| self.key_request(of))
            .collect()
    }

    /// The question about the keys of session or live module `of`.
    pub(super) fn key_request(&self, of: &str) -> Option<ApprovalRequest> {
        let (id, asks) = match self.waiting_keys(of) {
            Some(id) => (id, spoken(&self.live.keys.changes.get(&id)?.asks)),
            None => {
                let generation = self.plugins.plugin(of).map_or(0, |p| p.generation);
                (generation, spoken(&self.held_module_keys(of)))
            }
        };
        (!asks.is_empty()).then(|| ApprovalRequest {
            name: keys_of(of),
            builtin: false,
            // The answer is about these words and no others.
            source_hash: asks.join("\n"),
            generation: id,
            added_capabilities: BTreeSet::new(),
            added: CapabilitySummary::default(),
            capabilities: CapabilitySummary::default(),
            expanded: false,
            shared_modules: Vec::new(),
        })
    }

    /// The keymap beneath the sessions changed, so a question about keys may be about
    /// something else now, or about nothing.
    pub(crate) fn review_key_questions(&mut self) {
        if self.live.paused {
            return;
        }
        let sessions = self.live.sessions.list.iter();
        let ids: Vec<String> = sessions.map(|s| s.id.clone()).collect();
        for session in ids {
            let Some(id) = self.waiting_keys(&session) else {
                continue;
            };
            let Ok(lost) = self.lost_to(&session, &self.keys_after(&session, id)) else {
                // A yes finds that out.
                continue;
            };
            let Some(change) = self.live.keys.changes.get(&id) else {
                continue;
            };
            let asks = self.unasked(&session, lost, &change.wants);
            if asks.is_empty() {
                self.put_waiting_keys(&session, id, Vec::new());
            } else if let Some(change) = self.live.keys.changes.get_mut(&id) {
                change.asks = asks;
            }
        }
    }

    /// Nothing holds change `id` back any more, now that the person `agreed` to what it takes.
    fn put_waiting_keys(&mut self, session: &str, id: u64, agreed: Vec<Displaced>) {
        let Some(change) = self.live.keys.changes.get_mut(&id).map(std::mem::take) else {
            return;
        };
        self.drop_key_change(id);
        if change.had && agreed.is_empty() {
            // It only has its keys back.
            let preset = self.ws.keymap().preset();
            let order = self.live.sessions.style_order();
            if let Some(own) = self.live.sessions.get_mut(session) {
                fold(&mut own.keys, &change.wants, preset);
                own.bound = order;
                own.activity.clear();
            }
            self.live.keys.rev += 1;
            self.settle_layers();
            return;
        }
        let change = KeyChange {
            wants: change.wants,
            agreed,
            ..KeyChange::default()
        };
        self.record_keys(session, change);
        self.live.sessions.acted(session, CHANGED_KEYS.into());
    }

    fn keys_after(&self, session: &str, id: u64) -> BTreeMap<String, String> {
        let own = self.live.sessions.get(session);
        let mut next = own.map(|s| s.keys.clone()).unwrap_or_default();
        if let Some(change) = self.live.keys.changes.get(&id) {
            fold(&mut next, &change.wants, self.ws.keymap().preset());
        }
        next
    }

    /// How to ask about the keys `request` is for.
    pub(super) fn ask_about_keys(
        &self,
        request: &ApprovalRequest,
    ) -> Option<(CapabilityAsk, Vec<String>)> {
        let of = session_of(&request.name)?;
        let session = self.session_that_asks(&request.name)?;
        let mut client = self.live.sessions.client(session);
        if client.is_empty() {
            client = "An agent".into();
        }
        let lines: Vec<String> = request.source_hash.lines().map(str::to_owned).collect();
        let (what, about) = match lines.len() {
            1 => ("what a key does", "Then:".to_owned()),
            n => (
                "what some keys do",
                format!("It is about all {n} of these:"),
            ),
        };
        let live = self.plugins.plugin(of).and_then(|p| p.live());
        let (title, until) = match live {
            Some(live) => {
                let thing = prompt::thing(of, &live.place);
                let title = format!("{client} wants its {thing} to change {what}");
                (title, "you remove it")
            }
            None => (
                format!("{client} wants to change {what}"),
                "you undo it or end the session",
            ),
        };
        let ask = CapabilityAsk {
            title,
            can_wait: true,
            detail: format!("Your yes holds until {until}. {about}"),
            yes: "Allow".into(),
            ..CapabilityAsk::default()
        };
        Some((ask, lines))
    }

    /// The person's answer to a question about keys.
    pub(crate) fn decide_live_keys(&mut self, request: &ApprovalRequest, yes: bool) {
        self.prompt = None;
        let Some(session) = session_of(&request.name).map(str::to_owned) else {
            return;
        };
        self.settle_layers();
        let now = self.key_request(&session);
        if now.as_ref() != Some(request) {
            // Something else asks by now, or the same keys would take away more. The next
            // question says so.
            return;
        }
        if self.is_live(&session) {
            return self.decide_module_keys(&session, yes);
        }
        let id = request.generation;
        let lost = self.lost_to(&session, &self.keys_after(&session, id));
        let asks = self.live.keys.changes.get(&id).map(|c| c.asks.clone());
        let mut failed = false;
        let text = if yes && let Err(e) = lost {
            failed = true;
            self.drop_key_change(id);
            let text = format!("Its keys cannot work. {}: {}.", e.input, e.message);
            self.status(Severity::Error, text.clone());
            text
        } else if yes {
            // Only what the question said.
            let asks = asks.unwrap_or_default();
            let own = self.live.sessions.get_mut(&session);
            let agreed = own.map(|own| agree(&mut own.allowed, asks));
            self.put_waiting_keys(&session, id, agreed.unwrap_or_default());
            self.status(Severity::Info, "The keys work now");
            "Its keys work now.".into()
        } else {
            self.live.denied_at = Some(Instant::now());
            self.drop_key_change(id);
            if let Some(own) = self.live.sessions.get_mut(&session) {
                own.activity.clear();
            }
            self.status(Severity::Info, "The keys stay as they were");
            "You did not allow its keys, so they stay as they were.".into()
        };
        self.permission_answered(prompt::Answered {
            session,
            text,
            failed,
        });
        self.live.changed();
    }

    /// The person's answer about keys that live module `name` has no use of yet.
    fn decide_module_keys(&mut self, name: &str, yes: bool) {
        let held = self.held_module_keys(name);
        let live = self.plugins.plugin(name).and_then(|p| p.live());
        let session = live.map(|live| live.session.clone()).unwrap_or_default();
        let thing = live.map_or_else(String::new, |live| prompt::thing(name, &live.place));
        let text = if yes {
            self.agree_to_module(name, held);
            self.settle_layers();
            self.status(Severity::Info, "The keys work now");
            format!("The keys of the {thing} work now.")
        } else {
            self.live.denied_at = Some(Instant::now());
            let keys = self.live.keys.modules.entry(name.to_owned()).or_default();
            agree(&mut keys.denied, held);
            self.status(Severity::Info, "The keys stay as they were");
            format!("You did not allow some keys of the {thing}, so they stay as they were.")
        };
        self.permission_answered(prompt::Answered {
            session,
            text,
            failed: false,
        });
        self.live.changed();
    }

    /// Takes back change `id` of `session`'s keys, which left the timeline already.
    pub(super) fn undo_live_keys(&mut self, session: &str, id: u64, was: &LiveChangeState) {
        let Some(change) = self.live.keys.changes.remove(&id) else {
            return;
        };
        let preset = self.ws.keymap().preset();
        if *was == LiveChangeState::Applied
            && let Some(own) = self.live.sessions.get_mut(session)
        {
            fold(&mut own.keys, &change.before, preset);
            own.bound = change.bound;
            own.allowed.retain(|lost| !change.agreed.contains(lost));
            self.live.keys.rev += 1;
            self.settle_layers();
        }
        self.review_live_prompt();
    }

    /// Another agent goes on with `session`. It gets none of the keys, and no yes about them.
    pub(super) fn drop_live_keys(&mut self, session: &str) {
        if let Some(own) = self.live.sessions.get_mut(session) {
            own.keys.clear();
            own.allowed.clear();
        }
        let name = keys_of(session);
        let gone = self.live.changes.iter().filter(|c| c.module == name);
        for id in gone.map(|c| c.id).collect::<Vec<_>>() {
            self.drop_key_change(id);
        }
        for module in self.plugins.live_modules() {
            if module.session == session {
                self.forget_module_keys(&module.name);
            }
        }
        self.live_keys_ended();
    }

    /// Keys of a session that ended are gone.
    pub(super) fn live_keys_ended(&mut self) {
        let changes = &self.live.changes;
        self.live
            .keys
            .changes
            .retain(|id, _| changes.iter().any(|c| c.id == *id));
        self.live.keys.rev += 1;
        self.settle_layers();
        self.review_live_prompt();
    }

    pub(super) fn keys_waiting_for(&self, session: &str) -> BTreeMap<String, String> {
        let id = self.waiting_keys(session);
        let change = id.and_then(|id| self.live.keys.changes.get(&id));
        let wants = change.into_iter().flat_map(|c| &c.wants);
        wants
            .filter_map(|(key, command)| Some((key.clone(), command.clone()?)))
            .collect()
    }

    /// Whether any session has keys that are not in `config.mr`.
    pub(crate) fn has_live_keys(&self) -> bool {
        self.live.sessions.list.iter().any(|s| !s.keys.is_empty())
    }

    /// Writes the keys of `session`, or of all of them, into the person's `keybindings`,
    /// because the person said so. Only keys that work now and go on the same from there are
    /// written, and the person learns which ones are not. A config they wrote themselves
    /// stays as it is, and they learn what to add.
    pub(super) fn keep_live_keys(&mut self, session: &str) {
        if self.live.paused {
            self.status(Severity::Info, "Resume live changes to keep the keys");
            return;
        }
        self.settle_layers();
        let preset = self.ws.keymap().preset();
        let mut keys = Wishes::new();
        let mut work = BTreeSet::new();
        let mut off = BTreeSet::new();
        // A live module is gone at the next start, and what a key does with it.
        let mut not_yet = BTreeSet::new();
        for (id, own) in self.keys_in_order() {
            for (key, command) in own {
                if !session.is_empty() && id != session {
                    continue;
                }
                if self.target_is_gone(&command) || !self.is_in_force(&key, &command) {
                    off.insert(key);
                } else if let Some(module) = self.live_plugin_of(&command) {
                    not_yet.insert(module);
                } else if work.insert(key_of(&key, preset)) {
                    keys.insert(key, Some(command));
                }
            }
        }
        // The same key of two sessions is left out only when neither works.
        off.retain(|key| !work.contains(&key_of(key, preset)));
        let under = self.leave_unkeepable(&mut keys);
        let left = left_out(&off, &under, &not_yet);
        if keys.is_empty() {
            let why = if left.is_empty() {
                "No session bound a key".to_owned()
            } else {
                left
            };
            self.status(Severity::Info, why);
            return;
        }
        if self.config_is_handwritten() {
            let mut lines: Vec<String> = keys
                .iter()
                .map(|(key, command)| format!("{key:?}: {:?},", command.as_deref().unwrap_or("")))
                .collect();
            lines.extend((!left.is_empty()).then_some(left));
            let title = "Add this to keybindings in config.mr to keep the keys";
            self.toast_config_lines(title, &lines.join("\n"));
            return;
        }
        let mut next = self.config.config().clone();
        fold(&mut next.keybindings, &keys, preset);
        if !self.commit_config(&next) {
            return;
        }
        self.keys_kept(&all_keys(keys.keys(), preset));
        self.sweep_sessions();
        self.live.changed();
        let mut detail = "They are in your config.mr now.".to_owned();
        if !left.is_empty() {
            detail = format!("{detail} {left}");
        }
        self.toast("success", "Kept the keys", &detail);
    }

    /// Whether `key` runs `command` now, as its session means it.
    fn is_in_force(&self, key: &str, command: &str) -> bool {
        let km = self.ws.keymap();
        let Ok((mode, keys)) = parse_binding(key, km.preset()) else {
            return false;
        };
        match (km.lookup(mode, &keys), live_binding(command)) {
            (Some(KeyTrie::Leaf(KeyAction::Command(now))), Some((command, _))) => *now == command,
            (None, _) => command == "no_op",
            _ => false,
        }
    }

    /// Takes the keys out of `keys` that `config.mr` may not have, or that would not do the
    /// same from there, and returns them.
    fn leave_unkeepable(&self, keys: &mut Wishes) -> BTreeSet<String> {
        if keys.is_empty() || self.can_keep(keys) {
            return BTreeSet::new();
        }
        let mut left = BTreeSet::new();
        for (key, command) in std::mem::take(keys) {
            keys.insert(key.clone(), command);
            if !self.can_keep(keys) {
                keys.remove(&key);
                left.insert(key);
            }
        }
        left
    }

    /// Whether every key means the same with `keys` in the config and no longer live, and
    /// none of them takes a protected one.
    fn can_keep(&self, keys: &Wishes) -> bool {
        let preset = self.ws.keymap().preset();
        let kept = all_keys(keys.keys(), preset);
        let without = |all: &BTreeMap<String, String>| {
            let mut rest = all.clone();
            rest.retain(|key, _| !kept.contains(&key_of(key, preset)));
            rest
        };
        let config = &self.config.config().keybindings;
        let bindings: BTreeMap<String, String> = keys
            .iter()
            .filter_map(|(key, command)| Some((key.clone(), command.clone()?)))
            .collect();
        let mut home = self.keymap_with(preset, &without(config)).0;
        let layer = KeyLayer::parse("", &bindings, preset, live_binding);
        if layer.and_then(|layer| home.apply_layer(&layer)).is_err() {
            return false;
        }
        let mut next = config.clone();
        fold(&mut next, keys, preset);
        let live: Vec<_> = self
            .live_key_layers()
            .iter()
            .map(|(owner, keys)| (owner.clone(), without(keys)))
            .collect();
        let after = self.keymap_over(self.keymap_with(preset, &next).0, &live);
        let now = self.ws.keymap();
        [Mode::Normal, Mode::Insert, Mode::Select]
            .into_iter()
            .all(|mode| now.bindings(mode) == after.bindings(mode))
    }

    /// `kept` are the person's own now. No session has them any more, and undo leaves them
    /// alone.
    fn keys_kept(&mut self, kept: &BTreeSet<Key>) {
        let preset = self.ws.keymap().preset();
        let others = |key: &String| !kept.contains(&key_of(key, preset));
        for own in &mut self.live.sessions.list {
            own.keys.retain(|key, _| others(key));
            own.allowed.retain(|lost| others(&lost.raw()));
        }
        let mut gone = Vec::new();
        for (id, change) in &mut self.live.keys.changes {
            let applied = |c: &Change| c.id == *id && c.state == LiveChangeState::Applied;
            if !self.live.changes.iter().any(applied) {
                continue;
            }
            let all = change.wants.len();
            change.wants.retain(|key, _| others(key));
            change.before.retain(|key, _| others(key));
            if change.wants.len() < all && change.wants.values().all(Option::is_none) {
                gone.push(*id);
            }
        }
        for id in gone {
            self.drop_key_change(id);
        }
        self.live.keys.rev += 1;
        self.settle_layers();
    }

    fn keys_in_order(&self) -> Vec<(String, BTreeMap<String, String>)> {
        let mut sessions: Vec<_> = self.live.sessions.list.iter().collect();
        sessions.sort_by_key(|s| s.bound);
        let keys = sessions.into_iter().map(|s| (s.id.clone(), s.keys.clone()));
        keys.collect()
    }

    /// The live module that binding value `command` is about.
    fn live_plugin_of(&self, command: &str) -> Option<String> {
        let mut command = CommandId::from_name(command)?;
        let plugin = plugin_of(&mut command)?;
        self.is_live(plugin).then(|| plugin.clone())
    }

    /// Live module `live` was kept as plugin `name`, and keys that were about it still are.
    pub(super) fn live_keys_follow(&mut self, live: &str, name: &str) {
        let rename = |command: &mut CommandId| {
            let plugin = plugin_of(command).filter(|plugin| *plugin == live);
            plugin.map(|plugin| name.clone_into(plugin)).is_some()
        };
        let follow = |written: &mut String| {
            if let Some(mut command) = CommandId::from_name(written)
                && rename(&mut command)
            {
                *written = command.name();
            }
        };
        let preset = self.ws.keymap().preset();
        let follow_loss = |lost: &mut Displaced| {
            follow(&mut lost.was);
            lost.now.as_mut().map(rename);
        };
        for own in &mut self.live.sessions.list {
            own.allowed.iter_mut().for_each(follow_loss);
            for (key, command) in &mut own.keys {
                let was = command.clone();
                follow(command);
                // The person's yes to the plugin keeps the keys its session had for it.
                if *command != was
                    && let Ok((mode, keys)) = parse_binding(key, preset)
                {
                    let key = preset.format_keys(&keys);
                    own.allowed.push(Displaced {
                        mode,
                        lost: key.clone(),
                        key,
                        was: String::new(),
                        now: CommandId::from_name(command),
                    });
                }
            }
        }
        for change in self.live.keys.changes.values_mut() {
            let all = change.wants.values_mut().chain(change.before.values_mut());
            all.flatten().for_each(follow);
            let lost = change.asks.iter_mut().chain(&mut change.agreed);
            lost.for_each(follow_loss);
        }
        for keys in self.live.keys.modules.values_mut() {
            let lost = keys.agreed.iter_mut().chain(&mut keys.denied);
            lost.for_each(follow_loss);
        }
        self.live.keys.rev += 1;
    }
}

/// Which keys Keep did not write, and why.
fn left_out(
    off: &BTreeSet<String>,
    under: &BTreeSet<String>,
    not_yet: &BTreeSet<String>,
) -> String {
    let named = |keys: &BTreeSet<String>| {
        let keys: Vec<String> = keys.iter().map(|key| format!("`{key}`")).collect();
        keys.join(", ")
    };
    let mut left = Vec::new();
    if !off.is_empty() {
        left.push(format!("Left out, not in force now: {}.", named(off)));
    }
    if !under.is_empty() {
        let keys = named(under);
        left.push(format!("Left out, not the same from config.mr: {keys}."));
    }
    if !not_yet.is_empty() {
        let names: Vec<&str> = not_yet.iter().map(|name| bare(name)).collect();
        let names = names.join(", ");
        left.push(format!("Left out, keys of {names}. Keep that first."));
    }
    left.join(" ")
}

/// A change of keys in one line.
fn note(wants: &Wishes) -> String {
    let mut all = wants.iter();
    match (all.next(), all.next()) {
        (Some((key, Some(command))), None) => super::one_line(&format!("{key} runs {command}")),
        (Some((key, None)), None) => format!("{key} as before"),
        _ => {
            let keys: Vec<&str> = wants.keys().map(String::as_str).collect();
            super::one_line(&format!("Keys {}", keys.join(", ")))
        }
    }
}
