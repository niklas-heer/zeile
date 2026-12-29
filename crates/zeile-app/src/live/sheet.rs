//! Tokens and rules of live sessions, and what the person restyles in the inspector.
//!
//! Each session has one sheet that its requests patch, and the person has one above all of
//! them. The timeline remembers the sheet before each change. Keep folds every sheet into
//! the one of `config.mr`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use zeile_core::Severity;
use zeile_protocol::live::{LiveError, LiveErrorCode};
use zeile_protocol::{Part, PartState, Prop, StyleRule, StyleSheet, StyleTable, rule_literal};
use zeile_ui_rune::{LiveChangeState, StyleEdit, StyleOwner};

use super::style::Before;
use super::{Change, PERSON, YOU, one_line};
use crate::controller::Controller;
use crate::styles::{sheet_words, target_words};

/// What the person set in the inspector.
#[derive(Default)]
pub(super) struct Personal {
    sheet: StyleSheet,
    /// The same with the value they are trying out.
    pub(super) preview: Option<StyleSheet>,
}

impl Personal {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

/// One thing a sheet can set.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Token(String),
    Rule(String, String, Prop),
}

impl Key {
    /// Says it with `value` in the words of the command line.
    fn words(&self, value: &str) -> String {
        match self {
            Self::Token(name) => format!("${name} {value}"),
            Self::Rule(part, state, prop) if state.is_empty() => {
                format!("{part} {}={value}", prop.id())
            }
            Self::Rule(part, state, prop) => format!("{part}:{state} {}={value}", prop.id()),
        }
    }
}

/// Every value of a sheet, the later one where two rules set the same.
fn values(sheet: &StyleSheet) -> BTreeMap<Key, String> {
    let mut all = BTreeMap::new();
    for (name, value) in &sheet.tokens {
        all.insert(Key::Token(name.clone()), value.clone());
    }
    for rule in &sheet.rules {
        for prop in Prop::ALL {
            if let Some(value) = rule.get(*prop) {
                all.insert(
                    Key::Rule(rule.part.clone(), rule.state.clone(), *prop),
                    value,
                );
            }
        }
    }
    all
}

/// What is not the same in `a` and `b`.
fn changed(a: &StyleSheet, b: &StyleSheet) -> BTreeSet<Key> {
    let (mut a, mut b) = (values(a), values(b));
    a.retain(|key, value| {
        let same = b.get(key) == Some(value);
        if same {
            b.remove(key);
        }
        !same
    });
    a.into_keys().chain(b.into_keys()).collect()
}

fn drop_keys(sheet: &mut StyleSheet, keys: &BTreeSet<Key>) {
    for key in keys {
        match key {
            Key::Token(name) => {
                sheet.tokens.remove(name);
            }
            Key::Rule(part, state, prop) => {
                for rule in &mut sheet.rules {
                    if rule.part == *part && rule.state == *state {
                        // Taking a value away always works.
                        let _ = rule.set(*prop, None);
                    }
                }
            }
        }
    }
    sheet.rules.retain(|rule| !rule.is_empty());
}

fn sets_nothing(rule: &StyleRule) -> bool {
    Prop::ALL.iter().all(|prop| rule.get(*prop).is_none())
}

/// What a patch changed, for the timeline. One thing in full, several by name.
pub(super) fn note(patch: &StyleSheet) -> Vec<String> {
    if patch.tokens.len() + patch.rules.len() == 1 {
        let taken_back = match (patch.tokens.first_key_value(), patch.rules.first()) {
            (Some((name, value)), _) if value.is_empty() => Some(format!("${name}")),
            (_, Some(rule)) if rule.is_empty() => Some(target_words(rule)),
            (_, Some(rule)) if sets_nothing(rule) => {
                Some(format!("{} {}", target_words(rule), rule.clear.join(", ")))
            }
            _ => None,
        };
        return match taken_back {
            Some(what) => vec![format!("{what} as before")],
            None => sheet_words(patch).collect(),
        };
    }
    let tokens = patch.tokens.keys().map(|name| format!("${name}"));
    tokens.chain(patch.rules.iter().map(target_words)).collect()
}

/// The lines of a `config.mr` that add `sheet` to its `style` field, which holds `own` now.
fn sheet_lines(own: &StyleSheet, sheet: &StyleSheet) -> String {
    let mut lines = Vec::new();
    let quoted = |text: &str| serde_json::Value::from(text).to_string();
    let tokens = sheet.tokens.iter();
    let tokens = tokens.map(|(name, value)| format!("{}: {},", quoted(name), quoted(value)));
    let rules = sheet.rules.iter().map(|r| format!("{},", rule_literal(r)));
    let list = |field: &str, items: Vec<String>, lines: &mut Vec<String>| {
        if !items.is_empty() {
            lines.push(format!("    {field}: ["));
            lines.extend(items.iter().map(|item| format!("        {item}")));
            lines.push("    ],".to_owned());
        }
    };
    let whole = own.is_empty();
    lines.push(if whole {
        "style: editor.StyleSheet(".to_owned()
    } else {
        "// In the lists of `style`:".to_owned()
    });
    list("tokens", tokens.collect(), &mut lines);
    list("rules", rules.collect(), &mut lines);
    if whole {
        lines.push("),".to_owned());
    }
    lines.join("\n")
}

impl Controller {
    pub(crate) const fn live_paused(&self) -> bool {
        self.live.paused
    }

    pub(crate) fn live_client_name(&self, session: &str) -> String {
        self.live.sessions.client(session)
    }

    /// The sheets of all sessions, the one that styled last on top, then the person's.
    pub(crate) fn live_sheets(&self) -> impl Iterator<Item = (StyleOwner, &StyleSheet)> {
        let mut sessions: Vec<_> = self.live.sessions.list.iter().collect();
        sessions.sort_by_key(|s| s.styled);
        let own = &self.live.personal;
        sessions
            .into_iter()
            .map(|s| (s.id.as_str(), &s.sheet))
            .chain([(PERSON, own.preview.as_ref().unwrap_or(&own.sheet))])
            .filter(|(_, sheet)| !sheet.is_empty())
            .map(|(id, sheet)| (StyleOwner::Live(id.to_owned()), sheet))
    }

    /// Everything live that restyles, folded into one sheet. A preview is not part of it.
    pub(super) fn live_sheet(&self) -> StyleSheet {
        let mut all = StyleSheet::default();
        if self.live.paused {
            return all;
        }
        for (owner, sheet) in self.live_sheets() {
            if !owner.is_person() {
                all.patch(sheet);
            }
        }
        all.patch(&self.live.personal.sheet);
        all
    }

    /// What the sheet of `session` would be after `patch`, or why that is refused.
    pub(super) fn patched_sheet(
        &self,
        session: &str,
        patch: &StyleSheet,
    ) -> Result<StyleSheet, LiveError> {
        let invalid = |e: zeile_protocol::StyleError| {
            LiveError::new(LiveErrorCode::Invalid, format!("Nothing changed: {e}."))
        };
        // Also what only takes something back, which the patched sheet would not show.
        patch.validate_patch().map_err(invalid)?;
        let own = self.live.sessions.get(session);
        let mut next = own.map(|s| s.sheet.clone()).unwrap_or_default();
        next.patch(patch);
        self.check_style(&StyleOwner::Live(session.to_owned()), &next)
            .map_err(invalid)?;
        Ok(next)
    }

    /// Puts back the sheet of `session` as it was before a change.
    pub(super) fn restore_sheet(&mut self, session: &str, sheet: StyleSheet) {
        if session == PERSON {
            self.live.personal.preview = None;
            self.live.personal.sheet = sheet;
        } else if let Some(own) = self.live.sessions.get_mut(session) {
            own.sheet = sheet;
        }
    }

    /// The person restyles a part or a named colour in the inspector.
    pub(super) fn edit_style(&mut self, edit: StyleEdit) {
        // Also during a pause, or it would be back with everything else after it.
        if edit == StyleEdit::Preview(None) {
            self.live.personal.preview = None;
            self.refresh_styles();
            return;
        }
        if self.live.paused {
            let how = "Live changes are paused. Resume them to restyle something.";
            self.status(Severity::Info, how);
            return;
        }
        let patch = edit.patch();
        let next = edit.apply(&self.live.personal.sheet);
        // The patch too: one that only takes something back leaves no trace in the sheet.
        let known = patch.validate_patch();
        let checked =
            known.and_then(|()| self.check_style(&StyleOwner::Live(PERSON.to_owned()), &next));
        self.live.personal.preview = None;
        match checked {
            Ok(()) if edit.commits() => self.commit_edit(&patch, next),
            Ok(()) => self.live.personal.preview = Some(next),
            Err(e) if edit.commits() => {
                self.status(Severity::Warning, format!("Could not restyle: {e}"));
            }
            // The inspector says what is wrong while it is being typed.
            Err(_) => {}
        }
        self.refresh_styles();
    }

    fn commit_edit(&mut self, patch: &StyleSheet, next: StyleSheet) {
        let own = &mut self.live.personal.sheet;
        if values(own) == values(&next) {
            return;
        }
        let before = std::mem::replace(own, next);
        let id = self.live.id();
        self.live.record(Change {
            id,
            session: PERSON.to_owned(),
            client: YOU.to_owned(),
            module: String::new(),
            note: one_line(&note(patch).join(", ")),
            generation: 0,
            state: LiveChangeState::Applied,
            yours: true,
            before: Before {
                sheet: Some(before),
                ..Before::default()
            },
        });
    }

    /// The person takes something out of the `style` of `config.mr` in the inspector. It is
    /// written the way Keep writes, so a file they wrote themselves stays as it is.
    pub(super) fn unset_config_style(&mut self, patch: &StyleSheet) {
        if self.live.paused {
            let how = "Live changes are paused. Resume them to change config.mr.";
            self.status(Severity::Info, how);
            return;
        }
        let mut next = self.config.config().clone();
        next.style.patch(patch);
        let (before, after) = (values(&self.config.config().style), values(&next.style));
        let gone: Vec<String> = before
            .iter()
            .filter(|(key, _)| !after.contains_key(key))
            .map(|(key, value)| key.words(value))
            .collect();
        if gone.is_empty() {
            self.status(Severity::Info, "config.mr does not set that");
            return;
        }
        let gone = gone.join(", ");
        if let Err(e) = self.config_style_can_be(&next.style) {
            let why = format!("Something still uses it: {e}. Change that first.");
            self.toast("warning", format!("{gone} stays in config.mr"), &why);
            return;
        }
        if self.config_is_handwritten() {
            let title = "Zeile does not edit a config.mr you wrote yourself";
            self.toast_config_lines(title, &format!("Remove this from its `style`: {gone}"));
            return;
        }
        if !self.commit_config(&next) {
            return;
        }
        // What lies over it in a live session or by the person's hand stays.
        self.note_config_sheet();
        self.refresh_styles();
        self.toast("success", "Removed from config.mr", &gone);
    }

    /// The person's own later choice wins here too: what they changed in the `style` of
    /// `config.mr` is dropped from every live sheet, and an undo does not bring it back.
    pub(super) fn settle_live_sheets(&mut self) {
        let generation = self.config.generation();
        let now = &self.config.config().style;
        let before = match &self.live.config_sheet {
            Some((seen, _)) if *seen == generation => return,
            Some((_, sheet)) if sheet != now => sheet.clone(),
            _ => return self.note_config_sheet(),
        };
        let taken = changed(&before, now);
        self.note_config_sheet();
        let live = &mut self.live;
        for session in &mut live.sessions.list {
            drop_keys(&mut session.sheet, &taken);
        }
        live.personal.preview = None;
        drop_keys(&mut live.personal.sheet, &taken);
        // From the newest back: what a sheet was before a change is what the one before that
        // led to, and a change that no longer changes anything goes.
        let mut after: BTreeMap<String, StyleSheet> = live
            .sessions
            .list
            .iter()
            .map(|s| (s.id.clone(), s.sheet.clone()))
            .chain([(PERSON.to_owned(), live.personal.sheet.clone())])
            .collect();
        for change in live.changes.iter_mut().rev() {
            let Some(before) = &mut change.before.sheet else {
                continue;
            };
            drop_keys(before, &taken);
            let next = after.insert(change.session.clone(), before.clone());
            if next.is_some_and(|next| values(&next) == values(before)) {
                change.before.sheet = None;
            }
        }
        live.changes.retain(|c| !c.is_empty_style());
        self.live.changed();
        self.refresh_styles();
    }

    /// Remembers the `style` of `config.mr` as Zeile just wrote it.
    pub(super) fn note_config_sheet(&mut self) {
        let config = &self.config;
        self.live.config_sheet = Some((config.generation(), config.config().style.clone()));
    }

    /// The lines to add to a `config.mr` the person writes themselves.
    pub(super) fn live_sheet_lines(&self, sheet: &StyleSheet) -> Option<String> {
        (!sheet.is_empty()).then(|| sheet_lines(&self.config.config().style, sheet))
    }

    /// Plugins that still cover something of `sheet` now that it is in `config.mr`: they lie
    /// over it.
    pub(super) fn plugins_over(&self, sheet: &StyleSheet) -> BTreeSet<String> {
        let layers = zeile_ui_rune::EditorHost::style(self).layers;
        let sheets: Vec<&StyleSheet> = layers.iter().map(|l| &*l.sheet).collect();
        let mut over = BTreeSet::new();
        for rule in &sheet.rules {
            let Some(part) = Part::from_id(&rule.part) else {
                continue;
            };
            for source in StyleTable::explain(&sheets, part, PartState::from_id(&rule.state)) {
                if rule.get(source.prop).is_some()
                    && let StyleOwner::Plugin(name) = &layers[source.layer].owner
                {
                    over.insert(name.clone());
                }
            }
        }
        let tokens = layers.iter().filter_map(|l| match &l.owner {
            StyleOwner::Plugin(name) => {
                let covers = sheet.tokens.keys().any(|t| l.sheet.tokens.contains_key(t));
                covers.then(|| name.clone())
            }
            _ => None,
        });
        over.extend(tokens);
        over
    }

    /// The style of `session` for its client to read.
    pub(super) fn sheet_outline(&self, session: Option<&String>) -> String {
        let own = session.and_then(|id| self.live.sessions.get(id));
        let mut text = String::new();
        if let Some(own) = own.filter(|s| !s.style.is_empty() || !s.sheet.is_empty()) {
            text.push_str("\nYour style, as `style` takes it:");
            for (id, value) in &own.style {
                let _ = write!(text, "\n  {id} {value}");
            }
            for line in sheet_words(&own.sheet) {
                let _ = write!(text, "\n  {line}");
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::styles::rule_from;

    fn sheet(rules: &[(&str, &[(&str, &str)])]) -> StyleSheet {
        StyleSheet {
            rules: rules
                .iter()
                .map(|(part, props)| {
                    rule_from(part, "", props.iter().map(|(k, v)| (*k, (*v).to_owned()))).unwrap()
                })
                .collect(),
            ..StyleSheet::default()
        }
    }

    #[test]
    fn only_what_changed_is_dropped() {
        let before = sheet(&[("status", &[("height", "30"), ("gap", "4")])]);
        let after = sheet(&[("status", &[("height", "32"), ("gap", "4")])]);
        let mut live = sheet(&[
            ("status", &[("height", "40"), ("gap", "9")]),
            ("toolbar", &[("height", "40")]),
        ]);
        drop_keys(&mut live, &changed(&before, &after));
        let left = sheet(&[
            ("status", &[("gap", "9")]),
            ("toolbar", &[("height", "40")]),
        ]);
        assert_eq!(live, left);
        assert!(changed(&after, &after).is_empty());
    }

    #[test]
    fn the_timeline_says_what_changed() {
        let one = sheet(&[("status", &[("height", "30")])]);
        assert_eq!(note(&one), ["status height=30"]);
        assert_eq!(note(&sheet(&[("status", &[])])), ["status as before"]);
        let back = sheet(&[("status", &[("height", "null"), ("gap", "null")])]);
        assert_eq!(note(&back), ["status height, gap as before"]);
        let both = sheet(&[("status", &[("height", "null"), ("gap", "4")])]);
        assert_eq!(note(&both), ["status gap=4 height=null"]);
        let mut token = StyleSheet::default();
        token.tokens.insert("accent".into(), String::new());
        assert_eq!(note(&token), ["$accent as before"]);
        token.tokens.insert("accent".into(), "#ff8800".into());
        assert_eq!(note(&token), ["$accent #ff8800"]);
        token.rules = one.rules;
        assert_eq!(note(&token), ["$accent", "status"]);
    }
}
