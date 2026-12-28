//! Keys a session binds: a layer over everything else, gone when the session ends.
//!
//! A key that did nothing before works at once. One that takes something away waits until the
//! person has seen which key it is and both commands. A request counts as a whole, so no
//! question is ever about half of what the session meant.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use zeile_core::{CommandId, Displaced, KeyInput, KeyLayer, KeymapPreset, Mode, parse_binding};
use zeile_core::{KeymapError, Severity};
use zeile_plugin_host::ApprovalRequest;
use zeile_protocol::CapabilitySummary;
use zeile_protocol::live::{LiveAnswer, LiveError, LiveErrorCode, live_plugin_name};
use zeile_protocol::overrides::MAX_LAYER_KEYS;
use zeile_ui_rune::{CapabilityAsk, LIVE_KEYS, LiveChangeState, LivePulseTarget};

use super::work::bare;
use super::{Change, prompt};
use crate::controller::{Controller, plugin_name};
use crate::extensions::live_binding;

/// What a session did when it changed keys.
const CHANGED_KEYS: &str = "changed some keys";
/// Lines of a question. Whatever is left is counted.
const MAX_LINES: usize = 12;

/// Keys as a session sends them. `None` gives one back.
type Wishes = BTreeMap<String, Option<String>>;

/// What the timeline knows about changes of keys, besides what it shows.
#[derive(Default)]
pub(super) struct Keys {
    /// Grows with every change to a session's keys.
    rev: u64,
    changes: BTreeMap<u64, KeyChange>,
}

struct KeyChange {
    /// What the session wants. Once it has it, this is only the past.
    wants: Wishes,
    /// What the session had for these keys, and where it stood among the others.
    before: Wishes,
    bound: u64,
    /// While it waits: what a yes takes away, a line each.
    asks: Vec<String>,
}

/// The name under which the timeline and a question know the keys of `session`.
fn keys_of(session: &str) -> String {
    format!("{LIVE_KEYS}{session}")
}

/// The session behind such a name.
pub(super) fn session_of(name: &str) -> Option<&str> {
    name.strip_prefix(LIVE_KEYS)
}

fn same_key(a: &str, b: &str, preset: KeymapPreset) -> bool {
    let read = |raw| -> Option<(Mode, Vec<KeyInput>)> { parse_binding(raw, preset).ok() };
    a == b || read(a).is_some_and(|key| Some(key) == read(b))
}

/// Puts `wants` into `keys`, however the same key was written before.
fn fold(keys: &mut BTreeMap<String, String>, wants: &Wishes, preset: KeymapPreset) {
    for (key, command) in wants {
        keys.retain(|old, _| !same_key(old, key, preset));
        if let Some(command) = command {
            keys.insert(key.clone(), command.clone());
        }
    }
}

/// `C-j` in insert mode, as a person reads it.
fn spoken_key(mode: Mode, key: &str) -> String {
    match mode {
        Mode::Normal => format!("`{key}`"),
        mode => format!("`{key}` in {} mode", mode.name().to_lowercase()),
    }
}

fn spoken_loss(lost: &Displaced) -> String {
    let key = spoken_key(lost.mode, &lost.key);
    let now = lost.now.as_ref().map(CommandId::name);
    if lost.lost == lost.key {
        match now {
            Some(now) => format!("{key} runs `{now}` instead of `{}`", lost.was),
            None => format!("{key} does nothing instead of `{}`", lost.was),
        }
    } else {
        let now = now.unwrap_or_else(|| "nothing".into());
        format!(
            "{key} runs `{now}`, and `{}` no longer runs `{}`",
            lost.lost, lost.was
        )
    }
}

fn invalid(e: &KeymapError) -> LiveError {
    let text = format!("{}: {}. No key was changed.", e.input, e.message);
    LiveError::new(LiveErrorCode::Invalid, text)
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
            .map(|s| (s.client.clone(), s.keys.clone()))
            .collect()
    }

    /// The bindings that `session` would take away if it had exactly `keys`, or why it
    /// cannot have them.
    fn lost_to(
        &self,
        session: &str,
        keys: &BTreeMap<String, String>,
    ) -> Result<Vec<Displaced>, KeymapError> {
        let preset = self.ws.keymap().preset();
        let mut keymap = self.keymap_under(&self.key_layers_without(Some(session)), preset);
        let owner = self.live.sessions.client(session);
        keymap.apply_layer(&KeyLayer::parse(&owner, keys, preset, live_binding)?)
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
        self.settle_layers();
        let preset = self.ws.keymap().preset();
        let mut wants = Wishes::new();
        for (key, value) in keys {
            let refuse = |message: String| {
                invalid(&KeymapError {
                    input: key.clone(),
                    message,
                })
            };
            parse_binding(&key, preset).map_err(|e| invalid(&e))?;
            if wants.keys().any(|other| same_key(other, &key, preset)) {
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
        let mut next = had.clone();
        if let Some(id) = waiting {
            // One question about everything the session wants now.
            let mut all = self.live.keys.changes[&id].wants.clone();
            for (key, value) in std::mem::take(&mut wants) {
                all.retain(|old, _| !same_key(old, &key, preset));
                all.insert(key, value);
            }
            wants = all;
        }
        fold(&mut next, &wants, preset);
        if next.len() > MAX_LAYER_KEYS {
            let text = format!("A session can bind {MAX_LAYER_KEYS} keys. No key was changed.");
            return Err(LiveError::new(LiveErrorCode::Limit, text));
        }
        let lost = self.lost_to(session, &next).map_err(|e| invalid(&e))?;
        if let Some(id) = waiting {
            self.drop_key_change(id);
        }
        if next == had {
            self.live.changed();
            return Ok(self.live_status(session));
        }
        let asks: Vec<String> = self
            .unasked(session, &lost)
            .iter()
            .map(spoken_loss)
            .collect();
        let waits = !asks.is_empty();
        self.record_keys(session, wants, asks);
        let did = if waits {
            "needs your permission for some keys"
        } else {
            CHANGED_KEYS
        };
        self.live.sessions.acted(session, did.into());
        Ok(self.live_status(session))
    }

    /// Puts a change of keys into the timeline, and into force unless it `asks` something.
    fn record_keys(&mut self, session: &str, wants: Wishes, asks: Vec<String>) {
        let waits = !asks.is_empty();
        let preset = self.ws.keymap().preset();
        let order = self.live.sessions.style_order();
        let id = self.live.id();
        let Some(own) = self.live.sessions.get_mut(session) else {
            return;
        };
        let client = own.client.clone();
        let mut change = KeyChange {
            before: Wishes::new(),
            bound: own.bound,
            asks,
            wants,
        };
        if !waits {
            for key in change.wants.keys() {
                let old = own.keys.iter().find(|(k, _)| same_key(k, key, preset));
                if let Some((old, command)) = old {
                    change.before.insert(old.clone(), Some(command.clone()));
                } else {
                    change.before.insert(key.clone(), None);
                }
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

    /// What of `lost` the person has not said yes to. A key the session has already was
    /// answered when it got it.
    fn unasked(&self, session: &str, lost: &[Displaced]) -> Vec<Displaced> {
        let Some(own) = self.live.sessions.get(session) else {
            return Vec::new();
        };
        let preset = self.ws.keymap().preset();
        let has = |lost: &Displaced| {
            own.keys.iter().any(|(key, value)| {
                parse_binding(key, preset).is_ok_and(|(mode, keys)| {
                    mode == lost.mode && preset.format_keys(&keys) == lost.key
                }) && live_binding(value).map(|(c, _)| c) == lost.now
            })
        };
        lost.iter()
            .filter(|l| !own.allowed.contains(*l) && !has(l))
            .cloned()
            .collect()
    }

    /// Every question about keys, one for each session.
    pub(crate) fn key_requests(&self) -> Vec<ApprovalRequest> {
        let sessions = self.live.sessions.list.iter();
        sessions.filter_map(|s| self.key_request(&s.id)).collect()
    }

    pub(super) fn key_request(&self, session: &str) -> Option<ApprovalRequest> {
        let id = self.waiting_keys(session)?;
        Some(ApprovalRequest {
            name: keys_of(session),
            builtin: false,
            // The answer is about these words and no others.
            source_hash: self.live.keys.changes.get(&id)?.asks.join("\n"),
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
            let asks: Vec<String> = self
                .unasked(&session, &lost)
                .iter()
                .map(spoken_loss)
                .collect();
            if asks.is_empty() {
                self.put_waiting_keys(&session, id);
            } else if let Some(change) = self.live.keys.changes.get_mut(&id) {
                change.asks = asks;
            }
        }
    }

    /// Nothing holds change `id` back any more.
    fn put_waiting_keys(&mut self, session: &str, id: u64) {
        let wants = self.live.keys.changes.get(&id).map(|c| c.wants.clone());
        self.drop_key_change(id);
        self.record_keys(session, wants.unwrap_or_default(), Vec::new());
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
        let session = session_of(&request.name)?;
        let mut client = self.live.sessions.client(session);
        if client.is_empty() {
            client = "An agent".into();
        }
        let mut lines: Vec<String> = request.source_hash.lines().map(str::to_owned).collect();
        let what = if lines.len() == 1 {
            "a key does"
        } else {
            "some keys do"
        };
        let left = lines.len().saturating_sub(MAX_LINES);
        if left > 0 {
            lines.truncate(MAX_LINES);
            lines.push(format!("And {left} more"));
        }
        let ask = CapabilityAsk {
            title: format!("{client} wants to change what {what}"),
            can_wait: true,
            detail: "Your yes holds until you undo it or end the session. Then:".into(),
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
        let id = request.generation;
        let lost = self.lost_to(&session, &self.keys_after(&session, id));
        let mut failed = false;
        let text = if yes && let Err(e) = lost {
            failed = true;
            self.drop_key_change(id);
            let text = format!("Its keys cannot work. {}: {}.", e.input, e.message);
            self.status(Severity::Error, text.clone());
            text
        } else if yes {
            if let Some(own) = self.live.sessions.get_mut(&session) {
                own.allowed.extend(lost.unwrap_or_default());
            }
            self.put_waiting_keys(&session, id);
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
            self.live.keys.rev += 1;
            self.settle_layers();
        }
        self.review_live_prompt();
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
    pub(super) fn has_live_keys(&self) -> bool {
        self.live.sessions.list.iter().any(|s| !s.keys.is_empty())
    }

    /// Writes the keys of `session`, or of all of them, into the person's `keybindings`,
    /// because the person said so. A config they wrote themselves stays as it is, and they
    /// learn what to add.
    pub(super) fn keep_live_keys(&mut self, session: &str) {
        let preset = self.ws.keymap().preset();
        let mut keys: BTreeMap<String, String> = BTreeMap::new();
        for (id, own) in self.keys_in_order() {
            if session.is_empty() || id == session {
                let wants = own.into_iter().map(|(k, c)| (k, Some(c))).collect();
                fold(&mut keys, &wants, preset);
            }
        }
        // A live module is gone at the next start, and what a key does with it.
        let live = |command: &String| self.live_plugin_of(command);
        let not_yet: BTreeSet<String> = keys.values().filter_map(live).collect();
        keys.retain(|_, command| self.live_plugin_of(command).is_none());
        if self.live.paused || keys.is_empty() {
            let why = if self.live.paused {
                "Resume live changes to keep the keys"
            } else if not_yet.is_empty() {
                "No session bound a key"
            } else {
                "Keep the module first. Its keys belong to it"
            };
            self.status(Severity::Info, why);
            return;
        }
        if self.config_is_handwritten() {
            let lines: Vec<String> = keys
                .iter()
                .map(|(key, command)| format!("{key:?}: {command:?},"))
                .collect();
            let title = "Add this to keybindings in config.mr to keep the keys";
            self.toast_config_lines(title, &lines.join("\n"));
            return;
        }
        let mut next = self.config.config().clone();
        let wants: Wishes = keys
            .iter()
            .map(|(k, c)| (k.clone(), Some(c.clone())))
            .collect();
        fold(&mut next.keybindings, &wants, preset);
        if !self.commit_config(&next) {
            return;
        }
        for own in &mut self.live.sessions.list {
            own.keys
                .retain(|key, command| keys.get(key) != Some(command));
        }
        let kept = |wants: &Wishes| {
            wants
                .iter()
                .all(|(key, command)| command.is_none() || command.as_ref() == keys.get(key))
        };
        let gone: Vec<u64> = self
            .live
            .keys
            .changes
            .iter()
            .filter(|(id, change)| {
                let applied = |c: &Change| c.id == **id && c.state == LiveChangeState::Applied;
                self.live.changes.iter().any(applied) && kept(&change.wants)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            self.drop_key_change(id);
        }
        self.live.keys.rev += 1;
        self.settle_layers();
        self.sweep_sessions();
        self.live.changed();
        let detail = if not_yet.is_empty() {
            "They are in your config.mr now.".to_owned()
        } else {
            let names: Vec<&str> = not_yet.iter().map(|name| bare(name)).collect();
            format!(
                "They are in your config.mr now, except the ones of {}. Keep that first.",
                names.join(", ")
            )
        };
        self.toast("success", "Kept the keys", &detail);
    }

    fn keys_in_order(&self) -> Vec<(String, BTreeMap<String, String>)> {
        let mut sessions: Vec<_> = self.live.sessions.list.iter().collect();
        sessions.sort_by_key(|s| s.bound);
        let keys = sessions.into_iter().map(|s| (s.id.clone(), s.keys.clone()));
        keys.collect()
    }

    /// The live module that binding value `command` is about.
    fn live_plugin_of(&self, command: &str) -> Option<String> {
        let plugin = match CommandId::from_name(command)? {
            CommandId::PluginCommand { plugin, .. }
            | CommandId::OpenPluginBuffer(plugin)
            | CommandId::OpenPluginPanel(plugin)
            | CommandId::PluginMode(plugin)
            | CommandId::InspectPlugin(plugin) => plugin,
            _ => return None,
        };
        self.is_live(&plugin).then_some(plugin)
    }

    /// Live module `live` was kept as plugin `name`, and keys that were about it still are.
    pub(super) fn live_keys_follow(&mut self, live: &str, name: &str) {
        let follow = |command: &mut String| {
            if let Some((what, rest)) = command.split_once(':') {
                let (plugin, action) = rest.split_once(':').unwrap_or((rest, ""));
                if plugin == live {
                    let action = if action.is_empty() {
                        String::new()
                    } else {
                        format!(":{action}")
                    };
                    *command = format!("{what}:{name}{action}");
                }
            }
        };
        for own in &mut self.live.sessions.list {
            own.keys.values_mut().for_each(follow);
        }
        for change in self.live.keys.changes.values_mut() {
            let all = change.wants.values_mut().chain(change.before.values_mut());
            all.flatten().for_each(follow);
        }
        self.live.keys.rev += 1;
    }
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
