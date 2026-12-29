//! Keys, commands and popups that a plugin or a live module takes over.
//!
//! All three are declared as data: `Extensions.keys`, `Extensions.advice` and the pure
//! `popup` export. The person agrees to them by name, so [`Extensions::declared_reaches`]
//! turns them into the same kind of strings as host calls. The approval file then asks
//! again when a plugin takes one more key or command.

use morrow::HostValue;
use serde::{Deserialize, Serialize};

use crate::abi::{Extensions, UiDocument, type_names};
use crate::capability::{CapabilityKind, ExternCapability};
use crate::codec::{
    DecodeError, HostCodec, expect_payload, expect_record, expect_variant, field, record, variant,
};

/// Most keys one plugin may bind outside its own mode.
pub const MAX_LAYER_KEYS: usize = 128;
/// Longest key sequence of a binding, with its mode.
pub const MAX_LAYER_KEY_BYTES: usize = 48;
/// Most commands one plugin may advise.
pub const MAX_ADVICE: usize = 64;
/// Most rows a popup is given. The host pages longer lists.
pub const MAX_POPUP_ITEMS: usize = 32;
/// The pure export that draws popups.
pub const POPUP_EXPORT: &str = "popup";
/// Name of the action that chooses item `int_arg`.
pub const POPUP_PICK: &str = "pick";
/// Name of the action that closes the popup.
pub const POPUP_DISMISS: &str = "dismiss";

/// Popups a plugin may draw with its pure `popup` export. The host keeps the focus, the
/// filter, the text field and what a choice does. Permission, quit and live prompts are not
/// here: they are always native.
pub const POPUP_SURFACES: &[&str] = &[
    "completion",
    "hover",
    "which_key",
    "command_palette",
    "command_line",
    "prompt",
    "context_menu",
    "toasts",
];

/// Popups where the person types or decides what runs. A live module asks before it draws
/// one of these.
pub const INPUT_POPUPS: &[&str] = &["command_palette", "command_line", "prompt"];

/// When an [`Advice`] action runs.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub enum AdviceKind {
    #[default]
    Before,
    After,
    Instead,
}
unit_enum!(AdviceKind, "editor.AdviceKind", [Before, After, Instead]);

impl AdviceKind {
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::After => "after",
            Self::Instead => "instead",
        }
    }
}

/// Run a plugin action around a built-in command (`editor.Advice`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Advice {
    /// Name of a built-in command, as in `keybindings`.
    pub command: String,
    pub kind: AdviceKind,
    /// An action of the plugin. Its `text_arg` is the command. Its `int_arg` is always 1,
    /// because keys have no repeat counts.
    pub action: String,
}
record_codec!(Advice, "editor.Advice", [0 => command, 1 => kind, 2 => action]);

/// One row of a popup (`editor.PopupItem`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PopupItem {
    pub label: String,
    pub detail: String,
    /// The shortcut, or the key to press in the key hints.
    pub hint: String,
    /// A short lowercase tag such as `"function"` or `"command"`.
    pub kind: String,
    /// Byte offsets of the letters in `label` that match the query.
    pub matches: Vec<usize>,
}
record_codec!(PopupItem, "editor.PopupItem", [0 => label, 1 => detail, 2 => hint, 3 => kind, 4 => matches]);

/// What a popup shows, without anything else about the editor (`editor.PopupData`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PopupData {
    /// One of [`POPUP_SURFACES`].
    pub surface: String,
    pub title: String,
    /// What the person typed.
    pub query: String,
    /// Documentation in Markdown, or the text of a notice.
    pub text: String,
    /// The visible rows, up to [`MAX_POPUP_ITEMS`].
    pub items: Vec<PopupItem>,
    /// Index into `items`, or `-1`.
    pub selected: i64,
    /// Position of the first of `items` in the whole list.
    pub first: usize,
    /// Rows in the whole list.
    pub total: usize,
}
record_codec!(PopupData, type_names::POPUP_DATA, [0 => surface, 1 => title, 2 => query, 3 => text, 4 => items, 5 => selected, 6 => first, 7 => total]);

const KEYS: &str = "keys:";
/// Between a key and a command that is not the plugin's own.
const RUNS: &str = " => ";
/// Commands that throw work away without a question, by every name they have. The plugin host
/// checks the list against the commands of Zeile.
pub const LOSING_COMMANDS: [&str; 2] = ["close_buffer_force", "buffer_close_force"];
/// What a permission question adds to the name of one.
pub const LOSES_WORK: &str = ", which throws unsaved changes away";
/// How the command starts that is Enter on the line of whichever plugin's view is in front.
/// What follows is a name without a meaning.
pub const FRONT_COMMAND: &str = "plugin_key_action:";
/// What a question adds to its name, which would say nothing or something wrong.
pub const RUNS_FRONT: &str = ", which does what Enter does in the view of any plugin";
/// The command that formats the text in front, and what a question adds to its name.
pub const FORMAT_COMMAND: &str = "format_buffer";
pub const RUNS_FORMATTER: &str = ", which runs the formatter of any plugin for the language";
const ADVICE: &str = "advice:";
const POPUP: &str = "popup:";

const DECLARED: [(&str, ExternCapability); 3] = [
    (
        KEYS,
        ExternCapability {
            name: "keys",
            kind: CapabilityKind::BindKeys,
            description: "give keys another meaning",
        },
    ),
    (
        ADVICE,
        ExternCapability {
            name: "advice",
            kind: CapabilityKind::AdviseCommands,
            description: "change what built-in commands do",
        },
    ),
    (
        POPUP,
        ExternCapability {
            name: "popup",
            kind: CapabilityKind::ReplaceInputChrome,
            description: "draw where you type commands",
        },
    ),
];

/// The capability behind a declared reach such as `"keys:insert:C-j"`.
pub(crate) fn declared_capability(name: &str) -> Option<&'static ExternCapability> {
    DECLARED
        .iter()
        .find(|(prefix, _)| {
            name.strip_prefix(prefix)
                .is_some_and(|rest| !rest.is_empty())
        })
        .map(|(_, capability)| capability)
}

/// A declared reach in plain words, such as ``use `C-j` in insert mode``. `None` for host
/// calls.
#[must_use]
pub fn describe_declared(name: &str) -> Option<String> {
    if let Some(key) = reach_key(name) {
        let (mode, keys) = split_layer_key(key);
        let mode = mode.map(|mode| format!(" in {mode} mode"));
        let mode = mode.unwrap_or_default();
        return Some(match name.split_once(RUNS) {
            Some((_, command)) => {
                let loses = if LOSING_COMMANDS.contains(&command) {
                    LOSES_WORK
                } else if command.starts_with(FRONT_COMMAND) {
                    RUNS_FRONT
                } else if command == FORMAT_COMMAND {
                    RUNS_FORMATTER
                } else {
                    ""
                };
                format!("run `{command}` with `{keys}`{mode}{loses}")
            }
            None => format!("change what `{keys}` does{mode}"),
        });
    }
    if let Some(advice) = name.strip_prefix(ADVICE) {
        let (kind, command) = advice.split_once(':')?;
        return Some(match kind {
            "instead" => format!("run its own code instead of `{command}`"),
            kind => format!("run its own code {kind} `{command}`"),
        });
    }
    name.strip_prefix(POPUP)
        .map(|surface| format!("draw the {}", surface.replace('_', " ")))
}

/// The reach of a live module that draws `surface`, when that needs a question.
#[must_use]
pub fn popup_reach(surface: &str) -> Option<String> {
    INPUT_POPUPS
        .contains(&surface)
        .then(|| format!("{POPUP}{surface}"))
}

/// The key of a reach that stands for a binding, such as `insert:C-j`.
#[must_use]
pub fn reach_key(name: &str) -> Option<&str> {
    let key = name.strip_prefix(KEYS)?;
    Some(key.split_once(RUNS).map_or(key, |(key, _)| key))
}

/// `"insert:C-j"` as its mode and its keys. Without a known mode the binding counts in
/// normal mode, as in `keybindings`.
#[must_use]
pub fn split_layer_key(key: &str) -> (Option<&str>, &str) {
    match key.split_once(':') {
        Some((mode @ ("normal" | "insert" | "select"), keys)) if !keys.is_empty() => {
            (Some(mode), keys)
        }
        _ => (None, key),
    }
}

impl Extensions {
    /// Keys and commands this plugin takes over, one string each. They join the reachable
    /// host calls in a [`crate::CapabilitySummary`].
    pub fn declared_reaches(&self) -> impl Iterator<Item = String> {
        let keys = self
            .keys
            .iter()
            .map(|(key, value)| self.key_reach(key, value));
        let advice = self
            .advice
            .iter()
            .map(|a| format!("{ADVICE}{}:{}", a.kind.word(), a.command));
        keys.chain(advice)
    }

    /// The reach that stands for binding `key` to `value`: `keys:g x`, or
    /// `keys:g x => delete_line` for a command that is not the plugin's own. The command is
    /// part of it, so the question names it and another one is a new question.
    #[must_use]
    pub fn key_reach(&self, key: &str, value: &str) -> String {
        let command = value.trim();
        if self.commands.contains_key(value) || command == "no_op" {
            format!("{KEYS}{key}")
        } else {
            format!("{KEYS}{key}{RUNS}{command}")
        }
    }

    pub(crate) fn validate_overrides(&self) -> Result<(), String> {
        let action = |id: &str| self.commands.contains_key(id) || crate::validate::action_id(id);
        let name = |text: &str| {
            !text.is_empty() && text.len() <= 96 && !text.chars().any(char::is_control)
        };
        if self.keys.len() > MAX_LAYER_KEYS
            || self.keys.iter().any(|(key, command)| {
                key.len() > MAX_LAYER_KEY_BYTES || !name(split_layer_key(key).1) || !name(command)
            })
        {
            return Err(format!(
                "keys takes up to {MAX_LAYER_KEYS} bindings such as \"insert:C-j\": \"move_down\""
            ));
        }
        if self.advice.len() > MAX_ADVICE
            || self
                .advice
                .iter()
                .any(|a| !name(&a.command) || !action(&a.action))
        {
            return Err(format!(
                "advice takes up to {MAX_ADVICE} entries, each with a command and an action"
            ));
        }
        self.style.validate().map_err(|e| format!("style: {e}"))
    }
}

/// Checks a drawn popup: the usual limits, and only actions the host understands.
pub fn validate_popup(document: &UiDocument, items: usize) -> Result<(), String> {
    document.validate().map_err(|e| e.to_string())?;
    for node in &document.nodes {
        let Some(action) = &node.action else { continue };
        let known = match action.name.as_str() {
            POPUP_PICK => usize::try_from(action.int_arg).is_ok_and(|i| i < items),
            POPUP_DISMISS => true,
            _ => false,
        };
        if !known {
            return Err(format!(
                "a popup may only use `{POPUP_PICK}` with the index of an item, or \
                 `{POPUP_DISMISS}`, not `{}` {}",
                action.name, action.int_arg
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CapabilitySummary, StyleRule};

    fn sample() -> Extensions {
        Extensions {
            keys: [("insert:C-j".to_owned(), "move_down".to_owned())].into(),
            advice: vec![Advice {
                command: "delete_line".to_owned(),
                kind: AdviceKind::Instead,
                action: "gone".to_owned(),
            }],
            ..Extensions::default()
        }
    }

    #[test]
    fn a_plugin_that_takes_one_more_key_asks_again() {
        let mut plugin = sample();
        assert_eq!(plugin.validate(), Ok(()));
        let before = CapabilitySummary::from_reaches(plugin.declared_reaches());
        assert!(before.unknown.is_empty());
        assert!(before.has(CapabilityKind::BindKeys) && before.has(CapabilityKind::AdviseCommands));
        let words = before.describe().join("\n");
        assert!(
            words.contains("run `move_down` with `C-j` in insert mode"),
            "{words}"
        );
        assert!(
            words.contains("run its own code instead of `delete_line`"),
            "{words}"
        );

        plugin.keys.insert("g x".to_owned(), "undo".to_owned());
        let after = CapabilitySummary::from_reaches(plugin.declared_reaches());
        let undo = "keys:g x => undo".to_owned();
        assert_eq!(after.added_since(&before), [undo.clone()].into());
        assert_eq!(before.added_since(&after), [].into());

        // The person agreed to a command, not to a key with any command.
        let close = "close_buffer_force".to_owned();
        plugin.keys.insert("g x".to_owned(), close);
        let other = CapabilitySummary::from_reaches(plugin.declared_reaches());
        assert_eq!(other.added_since(&after).len(), 1);
        let words = other.describe().join("\n");
        let says = "run `close_buffer_force` with `g x`, which throws unsaved changes away";
        assert!(words.contains(says), "{words}");

        // What its own commands do is in the other permissions.
        plugin.commands.insert("mark".into(), "Mark it".into());
        plugin.keys.insert("g x".to_owned(), "mark".to_owned());
        let own: Vec<_> = plugin.declared_reaches().collect();
        assert!(own.contains(&"keys:g x".to_owned()), "{own:?}");
        assert_eq!(reach_key(&undo), Some("g x"));
        assert_eq!(reach_key("keys:insert:C-j"), Some("insert:C-j"));
    }

    #[test]
    fn a_plugin_style_is_checked() {
        let mut plugin = sample();
        plugin.style.rules.push(StyleRule {
            part: "nowhere".to_owned(),
            ..StyleRule::default()
        });
        assert!(plugin.validate().unwrap_err().contains("nowhere"));
    }
}
