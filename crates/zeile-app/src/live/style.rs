//! Appearance a session changes: a layer over the person's config that is never written.
//!
//! Only what the window looks like is on offer. Anything that names a program, a plugin or
//! a key stays out, because a changed command or shortcut would act for the session long
//! after a glance at the window.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use zeile_core::Severity;
use zeile_protocol::live::{LiveError, LiveErrorCode};
use zeile_protocol::{
    BarPosition, EditorConfig, EditorLayout, SETTINGS_CATALOG, SettingControl, SettingValue,
    SidebarSide, StyleSheet, closest_names, setting_descriptor,
};
use zeile_ui_rune::{LiveChangeState, LivePulseTarget};

use super::Change;
use crate::controller::Controller;
use crate::settings::refined_bounds;

/// The settings of the catalog a session may change. A new setting stays out until someone
/// decides that it is only about looks.
const SETTINGS: [&str; 14] = [
    "theme",
    "minimal_chrome",
    "zen_width",
    "caret_glide",
    "font_family",
    "ui_font_family",
    "font_size",
    "line_height_pct",
    "ligatures",
    "nerd_font",
    "line_numbers",
    "relative_numbers",
    "indent_guides",
    "markdown_live_conceal",
];

/// What a layout setting accepts.
#[derive(Clone, Copy)]
enum LayoutValue {
    Bar(fn(&mut EditorLayout) -> &mut BarPosition),
    Side(fn(&mut EditorLayout) -> &mut SidebarSide),
    Switch(fn(&mut EditorLayout) -> &mut bool),
    Size(fn(&mut EditorLayout) -> &mut u32, u32, u32),
}

/// The parts of `EditorConfig.layout` a session may change, with what they do.
const LAYOUT: [(&str, &str, LayoutValue); 8] = [
    (
        "layout.toolbar",
        "Where the command strip sits.",
        LayoutValue::Bar(|l| &mut l.toolbar),
    ),
    (
        "layout.status",
        "Where the status line sits.",
        LayoutValue::Bar(|l| &mut l.status),
    ),
    (
        "layout.tabs",
        "Where each pane's tabs sit.",
        LayoutValue::Bar(|l| &mut l.tabs),
    ),
    (
        "layout.breadcrumb",
        "The path and symbol row under the tabs.",
        LayoutValue::Switch(|l| &mut l.breadcrumb),
    ),
    (
        "layout.sidebar",
        "The edge the sidebar docks to.",
        LayoutValue::Side(|l| &mut l.sidebar),
    ),
    (
        "layout.sidebar_width",
        "Sidebar width.",
        LayoutValue::Size(|l| &mut l.sidebar_width, 220, 560),
    ),
    (
        "layout.sidebar_height",
        "Height of a sidebar at the top or bottom, and of a floating one.",
        LayoutValue::Size(|l| &mut l.sidebar_height, 120, 720),
    ),
    (
        "layout.rail_switcher",
        "The icons that switch views at the top of the sidebar.",
        LayoutValue::Switch(|l| &mut l.rail_switcher),
    ),
];

const BARS: [(&str, BarPosition); 3] = [
    ("top", BarPosition::Top),
    ("bottom", BarPosition::Bottom),
    ("hidden", BarPosition::Hidden),
];
const SIDES: [(&str, SidebarSide); 5] = [
    ("left", SidebarSide::Left),
    ("right", SidebarSide::Right),
    ("top", SidebarSide::Top),
    ("bottom", SidebarSide::Bottom),
    ("floating", SidebarSide::Floating),
];

fn names<T>(values: &[(&str, T)]) -> String {
    let names: Vec<&str> = values.iter().map(|(name, _)| *name).collect();
    names.join(", ")
}

/// Refuses a setting that is not only about looks, and says which ones are. The clients ask
/// this before they connect.
pub(crate) fn check_look_setting(id: &str) -> Result<(), String> {
    if SETTINGS.contains(&id) || LAYOUT.iter().any(|(name, _, _)| *name == id) {
        return Ok(());
    }
    let known: Vec<&str> = catalog().map(|(id, _, _)| id).collect();
    let close = closest_names(id, known.iter().copied());
    let hint = match setting_descriptor(id).is_some() || close.is_empty() {
        true => String::new(),
        false => format!(
            "There is no setting `{id}`; close names are `{}`. ",
            close.join("`, `")
        ),
    };
    Err(format!(
        "{hint}A session can only change how the window looks: {}",
        known.join(", ")
    ))
}

/// Every setting a session may change: id, what it does, and what it accepts.
pub(super) fn catalog() -> impl Iterator<Item = (&'static str, &'static str, String)> {
    let settings = SETTINGS_CATALOG
        .iter()
        .filter(|s| SETTINGS.contains(&s.id))
        .map(|s| {
            let values = match s.control {
                SettingControl::Toggle => "true or false".to_owned(),
                SettingControl::Stepper { min, max, unit, .. } => {
                    let (min, max) = refined_bounds(s.id).unwrap_or((min, max));
                    format!("{min} to {max} {unit}").trim_end().to_owned()
                }
                SettingControl::Choice(names) => names.join(", "),
                SettingControl::ThemePicker => "a theme name, such as \"tokyo-night\"".to_owned(),
                SettingControl::FontPicker => "a font family, or \"auto\"".to_owned(),
                SettingControl::Text => String::new(),
            };
            (s.id, s.description, values)
        });
    let layout = LAYOUT.iter().map(|(id, what, value)| {
        let values = match value {
            LayoutValue::Bar(_) => names(&BARS),
            LayoutValue::Side(_) => names(&SIDES),
            LayoutValue::Switch(_) => "true or false".to_owned(),
            LayoutValue::Size(_, min, max) => format!("{min} to {max}"),
        };
        (*id, *what, values)
    });
    settings.chain(layout)
}

/// Refuses a number the window would not show as it is.
fn within(id: &str, n: i64, min: i64, max: i64) -> Result<(), String> {
    if (min..=max).contains(&n) {
        Ok(())
    } else {
        Err(format!("`{id}` accepts {min} to {max}, not {n}"))
    }
}

/// Sets `id` in `cfg`, or says what it accepts.
fn apply(cfg: &mut EditorConfig, id: &str, value: &Value) -> Result<(), String> {
    if SETTINGS.contains(&id) {
        let value = match value {
            Value::Bool(on) => SettingValue::Bool(*on),
            Value::String(text) => SettingValue::Str(text.clone()),
            Value::Number(n) => {
                let n = n
                    .as_i64()
                    .ok_or_else(|| format!("`{id}` expects a whole number"))?;
                if let Some((min, max)) = refined_bounds(id) {
                    within(id, n, min, max)?;
                }
                SettingValue::Int(n)
            }
            _ => return Err(format!("`{id}` expects a plain value")),
        };
        return cfg.apply_setting(id, &value);
    }
    let Some((_, _, slot)) = LAYOUT.iter().find(|(name, _, _)| *name == id) else {
        return Err(format!("`{id}` is not a setting a session can change"));
    };
    let layout = &mut cfg.layout;
    match (slot, value) {
        (LayoutValue::Switch(slot), Value::Bool(on)) => *slot(layout) = *on,
        (LayoutValue::Bar(slot), Value::String(text)) => {
            let found = BARS.iter().find(|(name, _)| name == text);
            *slot(layout) = found
                .ok_or_else(|| format!("`{id}` accepts: {}", names(&BARS)))?
                .1;
        }
        (LayoutValue::Side(slot), Value::String(text)) => {
            let found = SIDES.iter().find(|(name, _)| name == text);
            *slot(layout) = found
                .ok_or_else(|| format!("`{id}` accepts: {}", names(&SIDES)))?
                .1;
        }
        (LayoutValue::Size(slot, min, max), Value::Number(n)) => {
            let n = n
                .as_i64()
                .ok_or_else(|| format!("`{id}` expects a whole number"))?;
            within(id, n, i64::from(*min), i64::from(*max))?;
            *slot(layout) = u32::try_from(n).unwrap_or(*min);
        }
        (LayoutValue::Switch(_), _) => return Err(format!("`{id}` expects true or false")),
        (LayoutValue::Size(..), _) => return Err(format!("`{id}` expects a whole number")),
        (_, _) => return Err(format!("`{id}` expects a word")),
    }
    Ok(())
}

/// The lines of a `config.mr` that give the settings in `style` the values of `cfg`.
fn config_lines(cfg: &EditorConfig, style: &BTreeMap<String, Value>) -> String {
    let rendered = zeile_protocol::render_config_mr(cfg);
    let fields = style.keys().filter_map(|id| setting_descriptor(id));
    let mut lines: Vec<String> = fields
        .filter_map(|s| {
            let field = format!("{}: ", s.mr_field);
            let line = rendered
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with(&field))?;
            // Without the comment that says what the setting accepts.
            Some(
                line.rsplit_once(", // ")
                    .map_or_else(|| line.to_owned(), |(value, _)| format!("{value},")),
            )
        })
        .collect();
    let mut layout = cfg.layout.clone();
    let parts: Vec<String> = LAYOUT
        .iter()
        .filter(|(id, _, _)| style.contains_key(*id))
        .map(|(id, _, slot)| {
            let value = match slot {
                LayoutValue::Bar(slot) => format!("editor.BarPosition::{:?}", slot(&mut layout)),
                LayoutValue::Side(slot) => format!("editor.SidebarSide::{:?}", slot(&mut layout)),
                LayoutValue::Switch(slot) => slot(&mut layout).to_string(),
                LayoutValue::Size(slot, ..) => slot(&mut layout).to_string(),
            };
            format!("{}: {value}", id.trim_start_matches("layout."))
        })
        .collect();
    if !parts.is_empty() {
        lines.push(format!(
            "layout: editor.EditorLayout({}),",
            parts.join(", ")
        ));
    }
    lines.join("\n")
}

/// What a session's style was before a change.
#[derive(Default)]
pub(super) struct Before {
    /// The settings it changed: `None` for one it did not override.
    pub(super) settings: BTreeMap<String, Option<Value>>,
    /// Its tokens and rules, if they changed.
    pub(super) sheet: Option<StyleSheet>,
    /// Where the session stood among the others.
    pub(super) styled: u64,
}

/// The theme on screen in place of the person's.
struct ThemeOver {
    shown: String,
    person: String,
}

/// All sessions' overrides applied to the person's config.
#[derive(Default)]
pub(super) struct Overlay {
    config: Option<Box<EditorConfig>>,
    /// Counts recomputations, for caches.
    rev: u64,
    theme: Option<ThemeOver>,
    /// The person's config generation the overlay was computed from.
    based_on: u64,
    /// The settings overridden now.
    over: BTreeSet<String>,
    /// The person's own value of every setting that is overridden or that an undo could
    /// override again, to notice when they change it.
    own: BTreeMap<String, String>,
}

impl Controller {
    /// The config on screen: the person's, with what live sessions lay over it.
    pub(crate) fn shown_config(&self) -> &EditorConfig {
        self.live
            .style
            .config
            .as_deref()
            .unwrap_or_else(|| self.config.config())
    }

    /// Changes whenever [`Self::shown_config`] does without the config itself changing.
    pub(crate) const fn live_style_rev(&self) -> u64 {
        self.live.style.rev
    }

    fn overridden(&self, id: &str) -> bool {
        self.live.style.over.contains(id)
    }

    /// The toolbar and the zen column follow keys the person presses, unless a session
    /// overrides them.
    pub(crate) fn shown_minimal(&self) -> bool {
        if self.overridden("minimal_chrome") {
            self.shown_config().minimal_chrome
        } else {
            self.minimal_mode
        }
    }

    pub(crate) fn shown_zen_width(&self) -> u32 {
        if self.overridden("zen_width") {
            self.shown_config().zen_width
        } else {
            self.zen_width
        }
    }

    /// The layout on screen, with the panels of live modules docked in it and without those
    /// the person closed.
    pub(crate) fn shown_layout(&self) -> EditorLayout {
        let mut layout = self.shown_config().layout.clone();
        let own = &mut layout.panels;
        own.retain(|name, _| !self.plugins.rests(name) && !self.is_closed(name));
        layout.panels.extend(self.live_docks());
        layout
    }

    /// One request is one change: a mistake anywhere in it refuses all of it.
    pub(super) fn change_live_style(
        &mut self,
        session: &str,
        settings: BTreeMap<String, Value>,
        patch: &StyleSheet,
    ) -> Result<(), LiveError> {
        let invalid = |message: String| LiveError::new(LiveErrorCode::Invalid, message);
        let mut trial = EditorConfig::default();
        for (id, value) in &settings {
            check_look_setting(id).map_err(|why| LiveError::new(LiveErrorCode::NotFound, why))?;
            if value.is_null() {
                continue;
            }
            apply(&mut trial, id, value).map_err(invalid)?;
            if id == "theme" && self.themes.get(&trial.theme).is_none() {
                let some: Vec<&str> = self.themes.all().iter().map(|t| t.id.as_str()).collect();
                return Err(LiveError::new(
                    LiveErrorCode::NotFound,
                    format!("No theme has that name. These exist: {}", some.join(", ")),
                ));
            }
        }
        let sheet = match patch.is_empty() {
            true => None,
            false => Some(self.patched_sheet(session, patch)?),
        };
        let order = self.live.sessions.style_order();
        let Some(own) = self.live.sessions.get_mut(session) else {
            return Ok(());
        };
        let mut before = Before {
            styled: own.styled,
            ..Before::default()
        };
        if let Some(sheet) = sheet.filter(|sheet| *sheet != own.sheet) {
            before.sheet = Some(std::mem::replace(&mut own.sheet, sheet));
        }
        for (id, value) in settings {
            let new = (!value.is_null()).then_some(value);
            let old = own.style.get(&id).cloned();
            if old == new {
                continue;
            }
            match new {
                Some(value) => own.style.insert(id.clone(), value),
                None => own.style.remove(&id),
            };
            before.settings.insert(id, old);
        }
        if before.settings.is_empty() && before.sheet.is_none() {
            return Ok(());
        }
        own.styled = order;
        let client = own.client.clone();
        let restyled = match &before.sheet {
            Some(_) => super::sheet::note(patch),
            None => Vec::new(),
        };
        let ids: Vec<&str> = before.settings.keys().map(String::as_str).collect();
        let note = match ids.as_slice() {
            [id] if restyled.is_empty() => match own.style.get(*id) {
                Some(value) => format!("{id}: {}", value.to_string().trim_matches('"')),
                None => format!("{id} as before"),
            },
            ids => {
                let ids = ids.iter().map(|id| (*id).to_owned());
                super::one_line(&ids.chain(restyled).collect::<Vec<_>>().join(", "))
            }
        };
        let id = self.live.id();
        self.live.record(Change {
            id,
            session: session.to_owned(),
            client: client.clone(),
            module: String::new(),
            note,
            generation: 0,
            state: LiveChangeState::Applied,
            yours: false,
            before,
        });
        self.live
            .sessions
            .acted(session, super::CHANGED_LOOK.into());
        self.live.pulse(LivePulseTarget::Window, client);
        self.apply_live_style();
        Ok(())
    }

    /// Puts a session's overrides, and their place among those of other sessions, back to
    /// what they were before a change.
    pub(super) fn restore_live_style(&mut self, session: &str, mut before: Before) {
        if let Some(sheet) = before.sheet.take() {
            self.restore_sheet(session, sheet);
        }
        if let Some(own) = self.live.sessions.get_mut(session) {
            own.styled = before.styled;
            for (id, value) in before.settings {
                match value {
                    Some(value) => own.style.insert(id, value),
                    None => own.style.remove(&id),
                };
            }
        }
        self.apply_live_style();
    }

    /// Every override in force, the session that changed something last on top.
    pub(super) fn live_style(&self) -> BTreeMap<String, Value> {
        if self.live.paused {
            return BTreeMap::new();
        }
        let mut sessions: Vec<_> = self.live.sessions.list.iter().collect();
        sessions.sort_by_key(|s| s.styled);
        sessions.into_iter().flat_map(|s| s.style.clone()).collect()
    }

    /// The person's own choice for `id`, wherever they made it.
    fn own_value(&self, id: &str) -> String {
        let cfg = self.config.config();
        match id {
            "theme" => format!("{} {:?}", cfg.theme, self.chosen_theme),
            "minimal_chrome" => format!("{} {}", cfg.minimal_chrome, self.minimal_mode),
            "zen_width" => format!("{} {}", cfg.zen_width, self.zen_width),
            _ if id.starts_with("layout.") => {
                let mut layout = cfg.layout.clone();
                let slot = LAYOUT.iter().find(|(name, _, _)| *name == id);
                slot.map_or_else(String::new, |(_, _, slot)| match slot {
                    LayoutValue::Bar(slot) => format!("{:?}", slot(&mut layout)),
                    LayoutValue::Side(slot) => format!("{:?}", slot(&mut layout)),
                    LayoutValue::Switch(slot) => format!("{:?}", slot(&mut layout)),
                    LayoutValue::Size(slot, ..) => format!("{:?}", slot(&mut layout)),
                })
            }
            _ => cfg.get_setting_display(id),
        }
    }

    /// Computes what the window shows from the person's config and the sessions' overrides.
    pub(super) fn apply_live_style(&mut self) {
        self.apply_live_settings();
        self.refresh_styles();
    }

    fn apply_live_settings(&mut self) {
        let style = self.live_style();
        let undoable = self
            .live
            .changes
            .iter()
            .flat_map(|c| c.before.settings.keys());
        self.live.style.own = style
            .keys()
            .chain(undoable)
            .map(|id| (id.clone(), self.own_value(id)))
            .collect();
        let shown = &self.live.style;
        if style.is_empty() && shown.config.is_none() && shown.theme.is_none() {
            self.live.style.based_on = self.config.generation();
            return;
        }
        let mut cfg = self.config.config().clone();
        for (id, value) in &style {
            // Checked when the session sent it.
            let _ = apply(&mut cfg, id, value);
        }
        let theme = style.contains_key("theme").then(|| cfg.theme.clone());
        self.live.style.config = (!style.is_empty()).then(|| Box::new(cfg));
        self.live.style.over = style.into_keys().collect();
        self.live.style.based_on = self.config.generation();
        self.live.style.rev += 1;
        self.show_live_theme(theme);
        self.bump();
    }

    fn show_live_theme(&mut self, theme: Option<String>) {
        // The picker shows a preview and puts back what it found; do not swap that under it.
        if self.overlay.is_some() {
            return;
        }
        match (theme, self.live.style.theme.take()) {
            (Some(theme), over) => {
                let person = over.map_or_else(|| self.theme_id.clone(), |o| o.person);
                self.set_theme(&theme);
                self.live.style.theme = Some(ThemeOver {
                    shown: self.theme_id.clone(),
                    person,
                });
            }
            (None, Some(over)) => {
                if !self.set_theme(&over.person) {
                    self.set_theme(crate::themes::FALLBACK_DARK);
                }
            }
            (None, None) => {}
        }
    }

    /// Follows what the person changed themselves. Their newer choice wins: the session's
    /// override of that setting is dropped, not hidden, so it cannot come back later. An
    /// undo does not bring it back either.
    pub(super) fn settle_live_style(&mut self) {
        if self.live.style.own.is_empty() && self.live.style.theme.is_none() {
            return;
        }
        let taken: Vec<String> = self
            .live
            .style
            .own
            .iter()
            .filter(|(id, value)| self.own_value(id) != **value)
            .map(|(id, _)| id.clone())
            .collect();
        if !taken.is_empty() {
            if taken.iter().any(|id| id == "theme") {
                // Already theirs on screen.
                self.live.style.theme = None;
            }
            for session in &mut self.live.sessions.list {
                session.style.retain(|id, _| !taken.contains(id));
            }
            self.live.changes.retain_mut(|c| {
                c.before.settings.retain(|id, _| !taken.contains(id));
                !c.is_empty_style()
            });
            self.live.changed();
            self.apply_live_style();
            return;
        }
        let theme_moved = self.overlay.is_none()
            && match &self.live.style.theme {
                Some(over) => over.shown != self.theme_id || !self.overridden("theme"),
                None => self.overridden("theme"),
            };
        if theme_moved
            && let Some(over) = &mut self.live.style.theme
            && over.shown != self.theme_id
        {
            // The catalog was rebuilt with the person's theme.
            over.person.clone_from(&self.theme_id);
        }
        if theme_moved || self.live.style.based_on != self.config.generation() {
            self.apply_live_style();
        }
    }

    /// Which parts of the look sessions changed, such as `sidebar width`, `$accent` or
    /// `status`, for a sentence.
    pub(super) fn changed_look(&self) -> Option<String> {
        let (style, sheet) = (self.live_style(), self.live_sheet());
        let settings = style.keys().map(|id| {
            let name = id.rsplit('.').next().unwrap_or(id);
            name.replace('_', " ")
        });
        let colours = sheet.tokens.keys().map(|name| format!("${name}"));
        // A part counts once, whatever is new about it.
        let parts: BTreeSet<&str> = sheet.rules.iter().map(|r| r.part.as_str()).collect();
        let mut names = settings
            .chain(colours)
            .chain(parts.into_iter().map(str::to_owned));
        let first: Vec<String> = names.by_ref().take(3).collect();
        let more = names.count();
        if first.is_empty() {
            return None;
        }
        let first = first.join(", ");
        Some(if more == 0 {
            first
        } else {
            format!("{first} and {more} more")
        })
    }

    /// Writes the overrides into the person's config, because the person said so. One they
    /// wrote themselves stays as it is, and they learn what to add.
    pub(super) fn keep_live_style(&mut self) {
        let (style, sheet) = (self.live_style(), self.live_sheet());
        if style.is_empty() && sheet.is_empty() {
            let why = if self.live.paused {
                "Resume live changes to keep the look"
            } else {
                "No session changed the look"
            };
            self.status(Severity::Info, why);
            return;
        }
        let mut next = self.config.config().clone();
        for (id, value) in &style {
            let _ = apply(&mut next, id, value);
        }
        next.style.patch(&sheet);
        if let Err(e) = next.style.validate() {
            self.toast("warning", "Could not keep the look", &e.to_string());
            return;
        }
        if self.config_is_handwritten() {
            let settings = Some(config_lines(&next, &style)).filter(|lines| !lines.is_empty());
            let sheet = self.live_sheet_lines(&sheet);
            let lines: Vec<String> = settings.into_iter().chain(sheet).collect();
            let lines = lines.join("\n");
            self.toast_config_lines("Add this to config.mr to keep the look", &lines);
            return;
        }
        if !self.commit_config(&next) {
            return;
        }
        // Their earlier choices for this run would hide what they just kept.
        if style.contains_key("theme") {
            self.chosen_theme = None;
            self.live.style.theme = None;
            self.set_theme(&next.theme);
        }
        if style.contains_key("minimal_chrome") {
            self.minimal_mode = next.minimal_chrome;
        }
        if style.contains_key("zen_width") {
            self.zen_width = next.zen_width;
        }
        for session in &mut self.live.sessions.list {
            session.style.clear();
            session.sheet = StyleSheet::default();
        }
        self.live.personal.clear();
        self.note_config_sheet();
        self.live.changes.retain(|c| !c.module.is_empty());
        self.apply_live_style();
        self.live.changed();
        let over = self.plugins_over(&sheet);
        let detail = if over.is_empty() {
            "It is in your config.mr now.".to_owned()
        } else {
            let over: Vec<String> = over.into_iter().collect();
            format!(
                "It is in your config.mr now. Some of it does not show, because these plugins \
                 restyle the same: {}.",
                over.join(", ")
            )
        };
        self.toast("success", "Kept the look", &detail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_settings_about_looks_are_on_offer() {
        let offered: Vec<&str> = catalog().map(|(id, _, _)| id).collect();
        for setting in SETTINGS_CATALOG {
            let looks = !matches!(
                setting.id,
                "keymap" | "whichkey_delay_ms" | "agent_command" | "dev_stats" | "tab_width"
            );
            assert_eq!(offered.contains(&setting.id), looks, "{}", setting.id);
        }
        for id in [
            "agent_command",
            "keymap",
            "plugins",
            "keybindings",
            "layout.panels",
            "layout.sidebar_panel",
        ] {
            let before = EditorConfig::default();
            let mut cfg = before.clone();
            assert!(apply(&mut cfg, id, &json!("x")).is_err(), "{id}");
            assert_eq!(cfg, before);
        }
    }

    #[test]
    fn every_offered_setting_changes_the_config() {
        for (id, _, values) in catalog() {
            let defaults = EditorConfig::default();
            let candidates: Vec<Value> = if values.starts_with("true") {
                vec![json!(true), json!(false)]
            } else if let Some((min, rest)) = values.split_once(" to ") {
                let max = rest.split(' ').next().unwrap();
                let (min, max): (i64, i64) = (min.parse().unwrap(), max.parse().unwrap());
                for n in [min - 1, max + 1] {
                    let e = apply(&mut defaults.clone(), id, &json!(n)).unwrap_err();
                    assert!(e.contains(&format!("{min} to {max}")), "{e}");
                }
                assert!(apply(&mut defaults.clone(), id, &json!(300.5)).is_err());
                vec![json!(min), json!(max)]
            } else if values.contains("such as") || values.contains("family") {
                vec![json!("tokyo-night")]
            } else {
                values.split(", ").map(|v| json!(v)).collect()
            };
            let changed = candidates.iter().any(|value| {
                let mut cfg = defaults.clone();
                apply(&mut cfg, id, value).unwrap();
                cfg != defaults
            });
            assert!(changed, "{id} accepts {values}");
            assert!(apply(&mut defaults.clone(), id, &json!([1])).is_err());
        }
    }
}
