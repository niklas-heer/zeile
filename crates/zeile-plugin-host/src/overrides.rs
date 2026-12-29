//! The keys and commands a plugin takes over, read in one way for everyone: the running
//! editor puts them in force with these functions, and [`crate::authoring`] tells the author
//! with the same ones what the editor would refuse.

use std::collections::BTreeMap;

use zeile_core::{CommandId, KeyLayer, Keymap, KeymapError, KeymapPreset, Mode, parse_binding};
use zeile_protocol::{Advice, Extensions};

/// `plugin.NAME` in a binding opens that plugin's buffer.
#[must_use]
pub fn binding_target(value: &str) -> String {
    value.strip_prefix("plugin.").map_or_else(
        || value.to_owned(),
        |name| format!("open_plugin_buffer:{name}"),
    )
}

/// The command a binding of `config.mr`, a plugin or a live session means by `value`.
#[must_use]
pub fn binding_command(value: &str) -> Option<CommandId> {
    CommandId::from_name(&binding_target(value))
}

/// The keys that `spec` of plugin `name` binds, in the notation of `preset`. A value that is
/// one of the plugin's own commands means that action, and anything else a command as in
/// `config.mr`. One bad key costs the plugin the whole layer. `owner` is what the person
/// reads.
pub fn plugin_layer(
    owner: &str,
    name: &str,
    spec: &Extensions,
    preset: KeymapPreset,
) -> Result<KeyLayer, KeymapError> {
    layer(owner, name, spec, &spec.keys, preset)
}

fn layer<'a>(
    owner: &str,
    name: &str,
    spec: &Extensions,
    keys: impl IntoIterator<Item = (&'a String, &'a String)>,
    preset: KeymapPreset,
) -> Result<KeyLayer, KeymapError> {
    KeyLayer::parse(owner, keys, preset, |value| {
        let own = spec.commands.get(value).map(|label| {
            let command = CommandId::PluginCommand {
                plugin: name.to_owned(),
                action: value.to_owned(),
            };
            (command, Some(label.clone()))
        });
        own.or_else(|| binding_command(value).map(|command| (command, None)))
    })
}

/// The built-in command `advice` goes around, or a sentence on why nothing can go around it.
pub fn advised_command(advice: &Advice) -> Result<CommandId, String> {
    let name = &advice.command;
    let command = CommandId::from_name(name).ok_or_else(|| {
        format!("There is no command `{name}`. `zeile live api bind WORD` finds the names.")
    })?;
    // Commands with an argument belong to a plugin or stand for typed text.
    if name.contains(':') || command.name().contains(':') {
        return Err(format!(
            "`{name}` cannot have advice, because it is no command of Zeile alone. Name one \
             without `:`, such as `delete_line`."
        ));
    }
    if command.is_sealed() {
        return Err(format!(
            "`{name}` is sealed: it always works as it is. Choose another command."
        ));
    }
    Ok(command)
}

/// What the editor would say about the keys of a plugin.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyReview {
    /// The editor refuses all keys because of these.
    pub(crate) refused: Vec<String>,
    /// It does so only in some keymaps. Each text starts with their names.
    pub(crate) elsewhere: Vec<String>,
}

/// Lays the keys of `spec` on `over`, the keymap of the person who asks, and on every home.
/// Without `over` nobody in particular asks, and only what no home takes is refused.
pub(crate) fn review_keys(spec: &Extensions, over: Option<&Keymap>) -> KeyReview {
    if spec.keys.is_empty() {
        return KeyReview::default();
    }
    let here = over.map(|km| refusals(spec, km)).unwrap_or_default();
    let mut elsewhere: BTreeMap<&str, Vec<(KeymapPreset, String)>> = BTreeMap::new();
    for home in KeymapPreset::ALL {
        if over.is_some_and(|km| km.preset() == home) {
            continue;
        }
        for (key, why) in refusals(spec, &Keymap::for_preset(home)) {
            elsewhere.entry(key).or_default().push((home, why));
        }
    }
    let mut review = KeyReview::default();
    for (key, mut found) in elsewhere {
        if here.contains_key(key) {
            continue;
        }
        // Where nobody gets into Normal mode, a key for it proves nothing.
        let counts = |home: &KeymapPreset| {
            let mode = parse_binding(key, *home).map(|(mode, _)| mode);
            !(home.is_modeless() && mode == Ok(Mode::Normal))
        };
        let refuses = |home: KeymapPreset| found.iter().any(|(other, _)| *other == home);
        if over.is_none() && KeymapPreset::ALL.into_iter().filter(counts).all(refuses) {
            review.refused.push(found.swap_remove(0).1);
            continue;
        }
        while let Some((_, why)) = found.first().cloned() {
            let same = found.iter().filter(|(_, other)| *other == why);
            let names: Vec<&str> = same.map(|(home, _)| home.label()).collect();
            let text = format!("{}. The reason is {why}", names.join(", "));
            review.elsewhere.push(text);
            found.retain(|(_, other)| *other != why);
        }
    }
    review.refused.extend(here.into_values());
    review
}

/// Why `km` does not take the keys of `spec`, for each key that is wrong. What two keys do to
/// each other is under the empty key.
fn refusals<'a>(spec: &'a Extensions, km: &Keymap) -> BTreeMap<&'a str, String> {
    let try_keys = |keys: &mut dyn Iterator<Item = (&'a String, &'a String)>| {
        let layer = layer("", "", spec, keys, km.preset())?;
        km.clone().apply_layer(&layer).map(|_| ())
    };
    let Err(all) = try_keys(&mut spec.keys.iter()) else {
        return BTreeMap::new();
    };
    let mut found = BTreeMap::new();
    for (key, value) in &spec.keys {
        let Err(e) = try_keys(&mut std::iter::once((key, value))) else {
            continue;
        };
        let known = spec.commands.contains_key(value) || binding_command(value).is_some();
        let fix = if parse_binding(key, km.preset()).is_err() {
            "Write keys as in `keybindings`, such as \"insert:C-j\" or \"g x\"."
        } else if known || value.trim() == "no_op" {
            "Choose another key."
        } else {
            "Use one of the plugin's own `commands`, or a name that `zeile live api bind WORD` \
             finds."
        };
        found.insert(key.as_str(), format!("`{key}`: {}. {fix}", e.message));
    }
    if found.is_empty() {
        let why = format!("`{}`: {}. Choose another key.", all.input, all.message);
        found.insert("", why);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeile_protocol::AdviceKind;

    fn spec(keys: &[(&str, &str)]) -> Extensions {
        Extensions {
            commands: [("stamp".to_owned(), "Insert the date".to_owned())].into(),
            keys: keys
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            ..Extensions::default()
        }
    }

    /// The permission question warns by this list, and it has to know every name.
    #[test]
    fn the_question_knows_every_command_that_loses_work() {
        for command in CommandId::all() {
            let listed = zeile_protocol::LOSING_COMMANDS.contains(&&*command.name());
            assert_eq!(listed, command.can_lose_work(), "{}", command.name());
        }
        for (alias, _) in CommandId::aliases() {
            let listed = zeile_protocol::LOSING_COMMANDS.contains(alias);
            let command = CommandId::from_name(alias).unwrap();
            assert_eq!(listed, command.can_lose_work(), "{alias}");
        }
    }

    #[test]
    fn good_keys_pass_in_every_home() {
        let good = spec(&[("insert:A-d", "stamp"), ("g x", "next_diagnostic")]);
        assert_eq!(review_keys(&good, None), KeyReview::default());
        for home in KeymapPreset::ALL {
            let km = Keymap::for_preset(home);
            assert_eq!(review_keys(&good, Some(&km)).refused, [""; 0], "{home}");
        }
    }

    #[test]
    fn a_key_is_refused_exactly_when_the_keymap_refuses_the_layer() {
        for (key, value) in [
            ("esc", "stamp"),
            ("insert:esc", "stamp"),
            ("u", "stamp"),
            ("insert:C-s", "stamp"),
            ("insert:j", "stamp"),
            ("C-nonsense", "stamp"),
            ("g x", "nonsense"),
            ("g x", "undo"),
            ("C-x C-s", "stamp"),
        ] {
            let spec = spec(&[(key, value)]);
            for home in KeymapPreset::ALL {
                let mut km = Keymap::for_preset(home);
                let review = review_keys(&spec, Some(&km));
                let layer = plugin_layer("p", "p", &spec, home);
                let runs = layer.and_then(|layer| km.apply_layer(&layer));
                assert_eq!(runs.is_err(), !review.refused.is_empty(), "{key} {home}");
            }
        }
    }

    #[test]
    fn a_refusal_says_what_to_do() {
        for (keys, why, fix) in [
            (&[("esc", "stamp")][..], "Escape", "Choose another key"),
            (&[("u", "stamp")], "runs `undo`", "Choose another key"),
            (&[("insert:j", "stamp")], "types text", "Choose another key"),
            (&[("C-nonsense", "stamp")], "unknown key", "insert:C-j"),
            (&[("g x", "nonsense")], "no command `nonsense`", "commands"),
            (
                &[("g x", "stamp"), ("g x y", "stamp")],
                "hides",
                "Choose another key",
            ),
        ] {
            let review = review_keys(&spec(keys), None);
            let [text] = &review.refused[..] else {
                panic!("{keys:?}: {review:?}");
            };
            assert!(text.contains(why) && text.contains(fix), "{text}");
        }
    }

    #[test]
    fn a_key_that_only_some_homes_refuse_names_them() {
        // It saves in VS Code and Zed, and is free in Helix.
        let save = spec(&[("insert:C-s", "stamp")]);
        let review = review_keys(&save, Some(&Keymap::for_preset(KeymapPreset::Helix)));
        assert_eq!(review.refused, [""; 0]);
        let told = review.elsewhere.join("\n");
        assert!(told.contains(KeymapPreset::VsCode.label()), "{told}");
        let review = review_keys(&save, Some(&Keymap::for_preset(KeymapPreset::VsCode)));
        assert_eq!(review.refused.len(), 1, "{review:?}");
    }

    #[test]
    fn advice_goes_around_plain_commands_only() {
        let advised = |command: &str| {
            advised_command(&Advice {
                command: command.to_owned(),
                kind: AdviceKind::Before,
                action: "stamp".to_owned(),
            })
        };
        assert_eq!(advised("move_down"), Ok(CommandId::MoveDown));
        for (command, hint) in [
            ("open_plugin_buffer:files", "without `:`"),
            ("insert_text:a", "without `:`"),
            ("nonsense", "api bind"),
            ("undo", "sealed"),
        ] {
            let why = advised(command).unwrap_err();
            assert!(why.contains(command) && why.contains(hint), "{why}");
        }
    }
}
