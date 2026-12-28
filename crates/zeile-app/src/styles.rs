//! Where the look of the editor comes from: every style sheet in one stack, weakest first.
//!
//! The active theme, then `config.mr`, then plugins as `config.mr` lists them, then live
//! sessions in the order they styled, and what the person changed in the inspector on top.
//! [`Controller::refresh_styles`] compares the sheets there are with the stack, so nothing
//! has to announce a change, and the number the window redraws for only moves on a real one.

use std::sync::Arc;

use zeile_protocol::{
    Part, Prop, Rgba, StyleError, StyleRule, StyleSheet, StyleTable, THEME_TOKENS, TokenTable,
};
use zeile_ui_rune::{StyleLayer, StyleOwner, StyleStack};

use crate::controller::Controller;

/// The stack as the window draws it.
#[derive(Default)]
pub(crate) struct Styles {
    rev: u64,
    layers: Vec<StyleLayer>,
    /// The version of each layer's sheet, in the same order.
    versions: Vec<Option<(u64, u64)>>,
    /// Mistakes the person has read about and that are still there.
    told: Vec<(StyleOwner, String)>,
}

impl Styles {
    pub(crate) fn stack(&self) -> StyleStack<'_> {
        StyleStack {
            rev: self.rev,
            layers: &self.layers,
        }
    }
}

/// One sheet that counts now.
struct Source<'a> {
    owner: StyleOwner,
    sheet: &'a StyleSheet,
    /// Changes with the sheet, so that an equal one needs no look at its rules. That look
    /// takes longer than a frame may, for a large sheet. Live sheets are small and have none.
    version: Option<(u64, u64)>,
}

/// Colours that a sheet names and nothing defines, with the index of the sheet.
fn unknown_colours(sheets: &[&StyleSheet]) -> Vec<(usize, StyleError)> {
    // Which colour it is does not matter here: every theme has all of these.
    let theme = |name: &str| THEME_TOKENS.contains(&name).then(|| Rgba::from_rgb(0));
    let (tokens, _) = TokenTable::resolve(sheets, &theme);
    let color = |name: &str| tokens.get(name).or_else(|| theme(name));
    let mut found = Vec::new();
    for (i, sheet) in sheets.iter().enumerate() {
        for name in sheet.tokens.keys() {
            let covered = sheets[i + 1..].iter().any(|s| s.tokens.contains_key(name));
            if !covered && tokens.get(name).is_none() {
                found.push((
                    i,
                    StyleError(format!(
                        "token `{name}` is `{}`, which does not exist",
                        sheet.tokens[name]
                    )),
                ));
            }
        }
        let (_, errors) = StyleTable::resolve(&[sheet], &color);
        found.extend(errors.into_iter().map(|e| (i, e)));
    }
    found
}

/// A rule in the words of the command line: `editor.caret:insert shape=bar width=3`.
pub(crate) fn rule_words(rule: &StyleRule) -> String {
    let mut words = target_words(rule);
    for prop in Prop::ALL {
        if let Some(value) = rule.get(*prop) {
            words.push_str(&format!(" {}={value}", prop.id()));
        }
    }
    for name in &rule.clear {
        words.push_str(&format!(" {name}=null"));
    }
    words
}

/// The part a rule is about, with its state: `editor.caret:insert`.
pub(crate) fn target_words(rule: &StyleRule) -> String {
    if rule.state.is_empty() {
        rule.part.clone()
    } else {
        format!("{}:{}", rule.part, rule.state)
    }
}

/// Everything a sheet holds, one line each, as `zeile live style` takes it.
pub(crate) fn sheet_words(sheet: &StyleSheet) -> impl Iterator<Item = String> {
    let tokens = sheet.tokens.iter();
    tokens
        .map(|(name, value)| format!("${name} {value}"))
        .chain(sheet.rules.iter().map(rule_words))
}

/// The value that takes a property back.
pub(crate) const TAKE_BACK: &str = "null";

/// Builds a rule from the names a client wrote. Without properties it takes back what the
/// client set for that part and state, and [`TAKE_BACK`] as a value does so for one property.
pub(crate) fn rule_from<'a>(
    part: &str,
    state: &str,
    props: impl IntoIterator<Item = (&'a str, String)>,
) -> Result<StyleRule, String> {
    let mut rule = StyleRule {
        part: part.to_owned(),
        state: state.to_owned(),
        ..StyleRule::default()
    };
    rule.validate().map_err(|e| e.to_string())?;
    for (name, value) in props {
        let prop = Prop::from_id(name).ok_or_else(|| {
            let known = Part::from_id(part).map_or(Prop::ALL, Part::props);
            let known: Vec<_> = known.iter().map(|p| p.id()).collect();
            format!(
                "there is no property `{name}`; `{part}` has: {}",
                known.join(", ")
            )
        })?;
        if value.trim().is_empty() {
            return Err(format!("`{name}` needs a value"));
        }
        if value.trim() == TAKE_BACK {
            rule.take_back(prop);
        } else {
            rule.set(prop, Some(&value)).map_err(|e| e.to_string())?;
        }
    }
    rule.validate().map_err(|e| e.to_string())?;
    Ok(rule)
}

impl Controller {
    /// Every sheet that counts now, weakest first.
    fn style_sources(&self) -> Vec<Source<'_>> {
        let mut found = Vec::new();
        if let Some((made, sheet)) = self.custom_themes.style(&self.theme_id) {
            found.push(Source {
                owner: StyleOwner::Theme(self.theme_id.clone()),
                sheet,
                version: Some((made, 0)),
            });
        }
        found.push(Source {
            owner: StyleOwner::Config,
            sheet: &self.config.config().style,
            version: Some((self.config.generation(), 0)),
        });
        // The way out takes back everything but the person's own files. A pause of live
        // sessions alone leaves what installed plugins look like.
        if !self.suspended() {
            let live = !self.live_paused();
            let mut running: Vec<_> = self
                .plugins
                .active_plugins()
                .filter(|p| live || p.live().is_none())
                .filter_map(|p| Some((p, &p.module.as_ref()?.extensions.style)))
                .filter(|(_, sheet)| !sheet.is_empty())
                .collect();
            if running.len() > 1 {
                // As their keys lie on each other. A reload changes nothing about it.
                let order = self.plugin_layer_order();
                running.sort_by_key(|(p, _)| order.iter().position(|name| *name == p.name));
            }
            found.extend(running.into_iter().map(|(p, sheet)| Source {
                owner: StyleOwner::Plugin(p.name.clone()),
                sheet,
                version: Some((p.version().loaded(), p.version().generation())),
            }));
            let sheets = live.then(|| self.live_sheets()).into_iter().flatten();
            found.extend(sheets.map(|(owner, sheet)| Source {
                owner,
                sheet,
                version: None,
            }));
        }
        found.retain(|source| !source.sheet.is_empty());
        found
    }

    /// Rebuilds the stack if a sheet came, went or changed. Runs before every frame.
    pub(crate) fn refresh_styles(&mut self) {
        let now = self.style_sources();
        let held = &self.styles;
        let versions: Vec<_> = now.iter().map(|source| source.version).collect();
        let is_held = |i: usize, source: &Source| {
            let layer = &held.layers[i];
            source.owner == layer.owner
                && ((source.version.is_some() && source.version == held.versions[i])
                    || *source.sheet == *layer.sheet)
        };
        let same = now.len() == held.layers.len()
            && now.iter().enumerate().all(|(i, source)| is_held(i, source));
        if same {
            // Saving the config makes a new version of the same look.
            self.styles.versions = versions;
            return;
        }
        let layers: Vec<StyleLayer> = now
            .into_iter()
            .map(|Source { owner, sheet, .. }| {
                let mut known = held.layers.iter();
                let known = known.find(|l| l.owner == owner && *l.sheet == *sheet);
                let sheet = known.map_or_else(|| Arc::new(sheet.clone()), |l| l.sheet.clone());
                StyleLayer { owner, sheet }
            })
            .collect();
        self.styles.layers = layers;
        self.styles.versions = versions;
        self.styles.rev += 1;
        self.tell_unknown_colours();
        self.bump();
    }

    /// Says once whose sheet names a colour that does not exist. The rest of the sheet works.
    fn tell_unknown_colours(&mut self) {
        let layers = &self.styles.layers;
        let sheets: Vec<&StyleSheet> = layers.iter().map(|l| &*l.sheet).collect();
        let wrong: Vec<(StyleOwner, String)> = unknown_colours(&sheets)
            .into_iter()
            .map(|(i, e)| (layers[i].owner.clone(), e.to_string()))
            .collect();
        let told = std::mem::replace(&mut self.styles.told, wrong.clone());
        let mut news: Vec<(StyleOwner, String)> = Vec::new();
        for (owner, why) in wrong {
            if told.contains(&(owner.clone(), why.clone())) {
                continue;
            }
            // One notice for each owner, however many colours it is about.
            match news.iter_mut().find(|(o, _)| *o == owner) {
                Some((_, all)) => {
                    all.push('\n');
                    all.push_str(&why);
                }
                None => news.push((owner, why)),
            }
        }
        for (owner, why) in news {
            let whose = self.style_owner_name(&owner);
            self.toast(
                "warning",
                format!("{whose} uses a colour that does not exist"),
                &why,
            );
        }
    }

    pub(crate) fn style_owner_name(&self, owner: &StyleOwner) -> String {
        match owner {
            StyleOwner::Theme(name) => format!("The theme {name}"),
            StyleOwner::Config => "config.mr".to_owned(),
            StyleOwner::Plugin(name) => format!("The plugin {name}"),
            owner if owner.is_person() => "Your own style".to_owned(),
            StyleOwner::Live(id) => self.live_client_name(id),
        }
    }

    /// Whether `sheet` can take the place of the `style` in `config.mr`: no layer may lose a
    /// colour it uses, and the file may not come to need one of a plugin or a live session,
    /// which can go.
    pub(crate) fn config_style_can_be(&self, sheet: &StyleSheet) -> Result<(), StyleError> {
        let sources = self.style_sources();
        let lasting =
            |s: &&Source<'_>| matches!(s.owner, StyleOwner::Theme(_) | StyleOwner::Config);
        let own: Vec<&Source<'_>> = sources.iter().filter(lasting).collect();
        Self::loses_no_colour(&own, sheet)?;
        Self::loses_no_colour(&sources.iter().collect::<Vec<_>>(), sheet)
    }

    /// Whether `sources` still find every colour with `sheet` as the one of `config.mr`.
    fn loses_no_colour(sources: &[&Source<'_>], sheet: &StyleSheet) -> Result<(), StyleError> {
        let now: Vec<&StyleSheet> = sources.iter().map(|s| s.sheet).collect();
        let known: Vec<String> = unknown_colours(&now)
            .iter()
            .map(|(_, e)| e.to_string())
            .collect();
        let next = sources.iter().map(|s| match s.owner {
            StyleOwner::Config => sheet,
            _ => s.sheet,
        });
        let lost = unknown_colours(&next.collect::<Vec<_>>());
        match lost
            .into_iter()
            .find(|(_, e)| !known.contains(&e.to_string()))
        {
            Some((_, e)) => Err(e),
            None => Ok(()),
        }
    }

    /// Checks `sheet` as the layer of `owner`, which may be new and then lies on top.
    pub(crate) fn check_style(
        &self,
        owner: &StyleOwner,
        sheet: &StyleSheet,
    ) -> Result<(), StyleError> {
        sheet.validate()?;
        let sources = self.style_sources();
        let mut sheets: Vec<&StyleSheet> = sources.iter().map(|s| s.sheet).collect();
        let at = sources.iter().position(|s| s.owner == *owner);
        let at = at.unwrap_or_else(|| {
            sheets.push(sheet);
            sheets.len() - 1
        });
        sheets[at] = sheet;
        match unknown_colours(&sheets).into_iter().find(|(i, _)| *i == at) {
            Some((_, e)) => Err(e),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::ControllerOptions;
    use zeile_ui_rune::EditorHost as _;

    fn sheet(words: &[(&str, &str, &str)], tokens: &[(&str, &str)]) -> StyleSheet {
        StyleSheet {
            tokens: tokens
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            rules: words
                .iter()
                .map(|(part, prop, value)| {
                    rule_from(part, "", [(*prop, (*value).to_owned())]).unwrap()
                })
                .collect(),
        }
    }

    /// A plugin that restyles `part` and does nothing else.
    fn plugin(rule: &str) -> String {
        format!(
            r#"import editor
pub pure fn extensions() -> editor.Extensions {{
    editor.Extensions(style: editor.StyleSheet(rules: [{rule}]))
}}
pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {{ editor.PluginView(title: "Look") }}
"#
        )
    }

    fn owners(c: &Controller) -> Vec<StyleOwner> {
        c.style().layers.iter().map(|l| l.owner.clone()).collect()
    }

    #[test]
    fn layers_follow_theme_config_and_plugins_and_go_with_them() {
        let dir = crate::test_dir("style-stack");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        c.poll(0.0);
        assert_eq!((c.style().rev, c.style().layers.len()), (0, 0));

        let mut cfg = c.config.config().clone();
        cfg.style = sheet(&[("status", "height", "30")], &[]);
        // The later one has a name that sorts first: the order in the config counts.
        cfg.plugins = vec!["zz_first".into(), "aa_second".into()];
        cfg.theme = "mine".into();
        cfg.custom_themes = vec![zeile_protocol::ThemeDef {
            name: "mine".into(),
            style: sheet(&[("status", "height", "24")], &[]),
            ..Default::default()
        }];
        assert!(c.use_config(&cfg));
        for (name, height) in [("aa_second", 32), ("zz_first", 31)] {
            let rule = format!("editor.StyleRule(part: \"status\", height: {height})");
            c.plugins.load_from_source(name, &plugin(&rule)).unwrap();
            c.plugins.approve_plugin(name).unwrap();
        }
        c.poll(0.0);
        assert_eq!(
            owners(&c),
            [
                StyleOwner::Theme("mine".into()),
                StyleOwner::Config,
                StyleOwner::Plugin("zz_first".into()),
                StyleOwner::Plugin("aa_second".into()),
            ]
        );

        let rev = c.style().rev;
        for _ in 0..3 {
            c.bump();
            c.poll(0.0);
        }
        assert!(c.use_config(&cfg));
        c.poll(0.0);
        assert_eq!(c.style().rev, rev, "nothing about the look changed");

        c.plugins.unload("zz_first");
        c.poll(0.0);
        assert_eq!(c.style().rev, rev + 1);
        assert!(!owners(&c).contains(&StyleOwner::Plugin("zz_first".into())));

        // Another theme takes its style along, and a reload brings a new one.
        assert!(c.set_theme(crate::themes::FALLBACK_LIGHT));
        cfg.style.rules[0].height = 40;
        c.poll(0.0);
        assert_eq!(owners(&c)[0], StyleOwner::Config);
        assert!(c.use_config(&cfg));
        c.poll(0.0);
        let held = c
            .style()
            .layers
            .iter()
            .find(|l| l.owner == StyleOwner::Config);
        assert_eq!(held.unwrap().sheet.rules[0].height, 40);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unknown_colour_is_told_once_with_its_owner_and_the_rest_works() {
        let dir = crate::test_dir("style-unknown");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        let mut cfg = c.config.config().clone();
        cfg.style = sheet(
            &[("status", "bg", "$brand"), ("status", "height", "30")],
            &[("mine", "$nowhere/40")],
        );
        assert!(c.use_config(&cfg));
        for _ in 0..3 {
            c.poll(0.0);
        }
        let told: Vec<_> = c
            .toasts()
            .iter()
            .filter(|t| t.title.contains("colour"))
            .collect();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].title.starts_with("config.mr"), "{told:?}");
        assert!(told[0].detail.contains("$brand") && told[0].detail.contains("$nowhere/40"));
        assert_eq!(c.style().layers.len(), 1);

        // Another layer may define it.
        let theme = sheet(&[], &[("brand", "#ff8800"), ("nowhere", "$accent")]);
        assert_eq!(unknown_colours(&[&theme, &cfg.style]), []);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn words_become_rules_and_mistakes_name_what_there_is() {
        let props = [("shape", "bar".to_owned()), ("width", "3".to_owned())];
        let rule = rule_from("editor.caret", "insert", props).unwrap();
        assert_eq!(rule_words(&rule), "editor.caret:insert width=3 shape=bar");
        let props = [("width", "null".to_owned()), ("shape", "bar".to_owned())];
        let rule = rule_from("editor.caret", "", props).unwrap();
        assert_eq!(rule_words(&rule), "editor.caret shape=bar width=null");
        for (part, state, prop, value, hint) in [
            ("nowhere", "", "bg", "#000000", "no part `nowhere`"),
            ("editor.caret", "hover", "bg", "#000000", "choose one of"),
            ("editor.caret", "", "colour", "#000000", "has: fg, bg"),
            ("editor.caret", "", "width", "wide", "whole number"),
            ("editor.caret", "", "width", "", "needs a value"),
        ] {
            let e = rule_from(part, state, [(prop, value.to_owned())]).unwrap_err();
            assert!(e.contains(hint), "{e}");
        }
    }
}
