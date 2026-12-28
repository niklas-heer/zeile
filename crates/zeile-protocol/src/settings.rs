//! One catalog of the user-facing [`EditorConfig`] settings.
//!
//! The Config Studio and the Command Palette both read [`SETTINGS_CATALOG`], so a setting
//! has one id, one title, one control, and one valid range everywhere. Values are read with
//! [`EditorConfig::setting_value`] / [`EditorConfig::get_setting_display`] and changed with
//! [`EditorConfig::apply_setting`] / [`EditorConfig::toggle_setting`], which validate and
//! clamp before touching the config.
//!
//! `keybindings`, `plugins`, and `custom_themes` are structured values with no single
//! control; they are edited in `config.mr` itself ([`SOURCE_ONLY_FIELDS`]).

use crate::abi::{
    EditorConfig, FONT_FAMILY_AUTO, KEYMAP_PRESETS, MAX_FONT_SIZE, MAX_LINE_HEIGHT_PCT,
    MIN_FONT_SIZE, MIN_LINE_HEIGHT_PCT,
};

/// Longest font family name [`EditorConfig::apply_setting`] accepts, in characters.
pub const MAX_FONT_FAMILY_CHARS: usize = 128;

/// Longest theme name [`EditorConfig::apply_setting`] accepts, in characters.
pub const MAX_THEME_NAME_CHARS: usize = 64;

/// `EditorConfig` fields without a catalog entry: they are edited as `config.mr` source.
pub const SOURCE_ONLY_FIELDS: &[&str] = &[
    "keybindings",
    "plugins",
    "custom_themes",
    "replacements",
    "layout",
    "style",
];

/// A group of related settings, in the order the Config Studio lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SettingCategory {
    Appearance,
    Typography,
    Editor,
    Keymap,
    Workbench,
}

impl SettingCategory {
    /// Every category, in display order.
    pub const ALL: [Self; 5] = [
        Self::Appearance,
        Self::Typography,
        Self::Editor,
        Self::Keymap,
        Self::Workbench,
    ];

    /// Name shown as the category heading.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Typography => "Typography",
            Self::Editor => "Editor",
            Self::Keymap => "Keymap",
            Self::Workbench => "Workbench",
        }
    }

    /// Lucide icon name for the category.
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Appearance => "palette",
            Self::Typography => "type",
            Self::Editor => "pencil",
            Self::Keymap => "keyboard",
            Self::Workbench => "panel-right",
        }
    }

    /// The catalog entries in this category, in catalog order.
    pub fn settings(self) -> impl Iterator<Item = &'static SettingDescriptor> {
        SETTINGS_CATALOG
            .iter()
            .filter(move |setting| setting.category == self)
    }
}

/// How a setting is edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingControl {
    /// On or off ([`SettingValue::Bool`]).
    Toggle,
    /// A whole number between `min` and `max` ([`SettingValue::Int`]). `step` is how far
    /// one press of plus or minus moves it; `unit` is appended when it is displayed.
    Stepper {
        min: i64,
        max: i64,
        step: i64,
        unit: &'static str,
    },
    /// One of a fixed list of names ([`SettingValue::Str`]).
    Choice(&'static [&'static str]),
    /// A built-in or custom theme name ([`SettingValue::Str`]).
    ThemePicker,
    /// A font family name, or `"auto"` ([`SettingValue::Str`]).
    FontPicker,
    /// A command line: a program and its arguments separated by spaces
    /// ([`SettingValue::Str`]). Wrap an argument in double quotes to keep spaces in it.
    Text,
}

/// Everything a settings UI needs to show and edit one setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SettingDescriptor {
    /// Stable id used by [`EditorConfig::apply_setting`] and palette commands.
    pub id: &'static str,
    /// The `editor.EditorConfig` field this setting writes in `config.mr`.
    pub mr_field: &'static str,
    pub category: SettingCategory,
    pub title: &'static str,
    pub description: &'static str,
    /// Extra search terms for the Command Palette.
    pub keywords: &'static [&'static str],
    pub control: SettingControl,
}

/// A new value for [`EditorConfig::apply_setting`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SettingValue {
    Bool(bool),
    Int(i64),
    Str(String),
}

impl From<bool> for SettingValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for SettingValue {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<&str> for SettingValue {
    fn from(value: &str) -> Self {
        Self::Str(value.to_owned())
    }
}

impl From<String> for SettingValue {
    fn from(value: String) -> Self {
        Self::Str(value)
    }
}

/// Every user-facing setting, grouped by category in display order.
pub const SETTINGS_CATALOG: &[SettingDescriptor] = &[
    SettingDescriptor {
        id: "theme",
        mr_field: "theme",
        category: SettingCategory::Appearance,
        title: "Color theme",
        description: "The color theme for the whole editor: a built-in theme or one of your own.",
        keywords: &["color", "colour", "scheme", "palette", "dark", "light"],
        control: SettingControl::ThemePicker,
    },
    SettingDescriptor {
        id: "minimal_chrome",
        mr_field: "minimal_chrome",
        category: SettingCategory::Appearance,
        title: "Minimal chrome",
        description: "Hide the tab bars and status chrome.",
        keywords: &["zen", "focus", "distraction", "tabs", "status bar"],
        control: SettingControl::Toggle,
    },
    SettingDescriptor {
        id: "zen_width",
        mr_field: "zen_width",
        category: SettingCategory::Appearance,
        title: "Zen column width",
        description: "Width of the centered text column in zen layouts.",
        keywords: &["zen", "focus", "column", "margin", "centered"],
        control: SettingControl::Stepper {
            min: 400,
            max: 1600,
            step: 20,
            unit: "px",
        },
    },
    SettingDescriptor {
        id: "caret_glide",
        mr_field: "caret_glide",
        category: SettingCategory::Appearance,
        title: "Caret glide",
        description: "Animate the caret between positions instead of jumping.",
        keywords: &["cursor", "animation", "smooth", "motion"],
        control: SettingControl::Toggle,
    },
    SettingDescriptor {
        id: "font_family",
        mr_field: "font_family",
        category: SettingCategory::Typography,
        title: "Editor font",
        description: "The monospace font for code. Auto lets Zeile pick an installed coding font.",
        keywords: &["font", "typeface", "monospace", "code font"],
        control: SettingControl::FontPicker,
    },
    SettingDescriptor {
        id: "ui_font_family",
        mr_field: "ui_font_family",
        category: SettingCategory::Typography,
        title: "Interface font",
        description: "The proportional font for panels, menus, and prose. Auto lets Zeile pick.",
        keywords: &["font", "typeface", "ui font", "proportional", "sans"],
        control: SettingControl::FontPicker,
    },
    SettingDescriptor {
        id: "font_size",
        mr_field: "font_size",
        category: SettingCategory::Typography,
        title: "Font size",
        description: "Size of the code font in points.",
        keywords: &["font", "text size", "zoom", "bigger", "smaller"],
        control: SettingControl::Stepper {
            min: MIN_FONT_SIZE as i64,
            max: MAX_FONT_SIZE as i64,
            step: 1,
            unit: "pt",
        },
    },
    SettingDescriptor {
        id: "line_height_pct",
        mr_field: "line_height_pct",
        category: SettingCategory::Typography,
        title: "Line height",
        description: "Height of a code line as a percentage of the font size.",
        keywords: &["line spacing", "leading", "density", "compact"],
        control: SettingControl::Stepper {
            min: MIN_LINE_HEIGHT_PCT as i64,
            max: MAX_LINE_HEIGHT_PCT as i64,
            step: 5,
            unit: "%",
        },
    },
    SettingDescriptor {
        id: "ligatures",
        mr_field: "ligatures",
        category: SettingCategory::Typography,
        title: "Font ligatures",
        description: "Join character pairs such as -> and != into single glyphs.",
        keywords: &["ligature", "calt", "liga", "arrows", "glyphs"],
        control: SettingControl::Toggle,
    },
    SettingDescriptor {
        id: "nerd_font",
        mr_field: "nerd_font",
        category: SettingCategory::Typography,
        title: "Nerd Font icons",
        description: "Prefer installed Nerd Fonts and their icon glyphs when available.",
        keywords: &["nerd font", "icons", "glyphs", "symbols", "powerline"],
        control: SettingControl::Toggle,
    },
    SettingDescriptor {
        id: "tab_width",
        mr_field: "tab_width",
        category: SettingCategory::Editor,
        title: "Tab width",
        description: "How many columns a tab or one indentation level takes.",
        keywords: &["indent", "indentation", "tabs", "spaces"],
        control: SettingControl::Stepper {
            min: 1,
            max: 16,
            step: 1,
            unit: "",
        },
    },
    SettingDescriptor {
        id: "line_numbers",
        mr_field: "show_line_numbers",
        category: SettingCategory::Editor,
        title: "Line numbers",
        description: "Show line numbers in the gutter.",
        keywords: &["gutter", "numbers", "lines"],
        control: SettingControl::Toggle,
    },
    SettingDescriptor {
        id: "relative_numbers",
        mr_field: "relative_numbers",
        category: SettingCategory::Editor,
        title: "Relative line numbers",
        description: "Number lines by their distance from the cursor line.",
        keywords: &["gutter", "numbers", "relative", "jump", "motion"],
        control: SettingControl::Toggle,
    },
    SettingDescriptor {
        id: "indent_guides",
        mr_field: "indent_guides",
        category: SettingCategory::Editor,
        title: "Indent guides",
        description: "Draw a faint vertical guide for each indentation level.",
        keywords: &["indent", "indentation", "guides", "rulers", "lines"],
        control: SettingControl::Toggle,
    },
    SettingDescriptor {
        id: "markdown_live_conceal",
        mr_field: "markdown_live_conceal",
        category: SettingCategory::Editor,
        title: "Markdown live preview",
        description: "Hide Markdown markup away from the cursor and show it formatted.",
        keywords: &["markdown", "conceal", "preview", "rich", "formatting"],
        control: SettingControl::Toggle,
    },
    SettingDescriptor {
        id: "keymap",
        mr_field: "keymap",
        category: SettingCategory::Keymap,
        title: "Keymap",
        description: "The base key bindings. Your own key bindings apply on top of it.",
        keywords: &["keys", "bindings", "shortcuts", "vim", "modal", "preset"],
        control: SettingControl::Choice(KEYMAP_PRESETS),
    },
    SettingDescriptor {
        id: "whichkey_delay_ms",
        mr_field: "whichkey_delay_ms",
        category: SettingCategory::Keymap,
        title: "Key hint delay",
        description: "How long a pending key prefix waits before the key hint popup appears.",
        keywords: &["which-key", "whichkey", "hints", "popup", "leader", "delay"],
        control: SettingControl::Stepper {
            min: 0,
            max: 2000,
            step: 50,
            unit: "ms",
        },
    },
    SettingDescriptor {
        id: "agent_command",
        mr_field: "agent_command",
        category: SettingCategory::Workbench,
        title: "Agent command",
        description: "The coding agent Agent Studio runs: a program and its leading arguments. \
                      Zeile adds your prompt as the last argument. Leave empty to turn agent \
                      runs off.",
        keywords: &["agent", "ai", "assistant", "claude", "codex", "command"],
        control: SettingControl::Text,
    },
    SettingDescriptor {
        id: "dev_stats",
        mr_field: "dev_stats",
        category: SettingCategory::Workbench,
        title: "Developer stats",
        description: "Show frame and plugin timings.",
        keywords: &["debug", "performance", "fps", "frame time", "timings"],
        control: SettingControl::Toggle,
    },
];

/// The catalog entry with this `id`.
pub fn setting_descriptor(id: &str) -> Option<&'static SettingDescriptor> {
    SETTINGS_CATALOG.iter().find(|setting| setting.id == id)
}

/// A borrowed `EditorConfig` field behind a setting id.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Slot<'a> {
    Bool(bool),
    Int(u32),
    Str(&'a str),
    Argv(&'a [String]),
}

enum SlotMut<'a> {
    Bool(&'a mut bool),
    Int(&'a mut u32),
    Str(&'a mut String),
    Argv(&'a mut Vec<String>),
}

/// Map each setting id to its `EditorConfig` field once, for reading and writing.
macro_rules! setting_slots {
    ($($id:literal => $kind:ident($field:ident)),+ $(,)?) => {
        /// The field behind setting `id`.
        pub(crate) fn slot<'a>(config: &'a EditorConfig, id: &str) -> Option<Slot<'a>> {
            match id {
                $($id => Some(setting_slots!(@read $kind, config.$field)),)+
                _ => None,
            }
        }

        fn slot_mut<'a>(config: &'a mut EditorConfig, id: &str) -> Option<SlotMut<'a>> {
            match id {
                $($id => Some(SlotMut::$kind(&mut config.$field)),)+
                _ => None,
            }
        }
    };
    (@read Bool, $place:expr) => { Slot::Bool($place) };
    (@read Int, $place:expr) => { Slot::Int($place) };
    (@read Str, $place:expr) => { Slot::Str(&$place) };
    (@read Argv, $place:expr) => { Slot::Argv(&$place) };
}

setting_slots! {
    "theme" => Str(theme),
    "minimal_chrome" => Bool(minimal_chrome),
    "zen_width" => Int(zen_width),
    "caret_glide" => Bool(caret_glide),
    "font_family" => Str(font_family),
    "ui_font_family" => Str(ui_font_family),
    "font_size" => Int(font_size),
    "line_height_pct" => Int(line_height_pct),
    "ligatures" => Bool(ligatures),
    "nerd_font" => Bool(nerd_font),
    "tab_width" => Int(tab_width),
    "line_numbers" => Bool(show_line_numbers),
    "relative_numbers" => Bool(relative_numbers),
    "indent_guides" => Bool(indent_guides),
    "markdown_live_conceal" => Bool(markdown_live_conceal),
    "keymap" => Str(keymap),
    "whichkey_delay_ms" => Int(whichkey_delay_ms),
    "agent_command" => Argv(agent_command),
    "dev_stats" => Bool(dev_stats),
}

impl EditorConfig {
    /// The current value of setting `id` in the form [`Self::apply_setting`] accepts, or
    /// `None` for an unknown id.
    ///
    /// A stepper reports its value clamped to the control's range, so a hand-written
    /// `font_size: 40` reads as `28`. A [`SettingControl::Text`] setting reports its
    /// command line as one string.
    pub fn setting_value(&self, id: &str) -> Option<SettingValue> {
        let control = setting_descriptor(id)?.control;
        Some(match slot(self, id)? {
            Slot::Bool(on) => SettingValue::Bool(on),
            Slot::Int(n) => SettingValue::Int(clamp_to(control, i64::from(n))),
            Slot::Str(s) => SettingValue::Str(s.to_owned()),
            Slot::Argv(args) => SettingValue::Str(format_command_line(args)),
        })
    }

    /// Setting `id` as short display text: `"ON"` / `"OFF"`, `"14pt"`, `"145%"`,
    /// `"JetBrainsMono Nerd Font"`, `"Auto"`. Unknown ids give an empty string.
    pub fn get_setting_display(&self, id: &str) -> String {
        let Some(descriptor) = setting_descriptor(id) else {
            return String::new();
        };
        match (descriptor.control, slot(self, id)) {
            (_, Some(Slot::Bool(true))) => "ON".to_owned(),
            (_, Some(Slot::Bool(false))) => "OFF".to_owned(),
            (control @ SettingControl::Stepper { unit, .. }, Some(Slot::Int(n))) => {
                format!("{}{unit}", clamp_to(control, i64::from(n)))
            }
            (_, Some(Slot::Int(n))) => n.to_string(),
            (SettingControl::FontPicker, Some(Slot::Str(FONT_FAMILY_AUTO))) => "Auto".to_owned(),
            (_, Some(Slot::Str(s))) => s.to_owned(),
            (_, Some(Slot::Argv([]))) => "Not set".to_owned(),
            (_, Some(Slot::Argv(args))) => format_command_line(args),
            (_, None) => String::new(),
        }
    }

    /// Set setting `id` to `value`.
    ///
    /// Numbers are clamped to the stepper's range. A choice must name one of its options;
    /// a theme or font name must be non-empty printable text; a command line must have
    /// balanced quotes. The config is unchanged when this returns an error.
    pub fn apply_setting(&mut self, id: &str, value: &SettingValue) -> Result<(), String> {
        let descriptor = setting_descriptor(id).ok_or_else(|| format!("unknown setting `{id}`"))?;
        let slot = slot_mut(self, id).ok_or_else(|| format!("unknown setting `{id}`"))?;
        let wrong_type = |expected: &str| {
            Err(format!(
                "`{id}` expects {expected}, got {}",
                value_kind(value)
            ))
        };
        match (slot, value) {
            (SlotMut::Bool(field), SettingValue::Bool(on)) => *field = *on,
            (SlotMut::Bool(_), _) => return wrong_type("on or off"),
            (SlotMut::Int(field), SettingValue::Int(n)) => {
                let clamped = clamp_to(descriptor.control, *n);
                *field = u32::try_from(clamped)
                    .map_err(|_| format!("`{id}` cannot be set to {clamped}"))?;
            }
            (SlotMut::Int(_), _) => return wrong_type("a whole number"),
            (SlotMut::Str(field), SettingValue::Str(text)) => {
                *field = checked_name(descriptor, text)?;
            }
            (SlotMut::Str(_), _) => return wrong_type("text"),
            (SlotMut::Argv(field), SettingValue::Str(text)) => {
                *field = parse_command_line(text).map_err(|e| format!("`{id}`: {e}"))?;
            }
            (SlotMut::Argv(_), _) => return wrong_type("a command line"),
        }
        Ok(())
    }

    /// Flip the on/off setting `id` and return its new value. Fails for an unknown id or a
    /// setting that is not a [`SettingControl::Toggle`].
    pub fn toggle_setting(&mut self, id: &str) -> Result<bool, String> {
        match slot_mut(self, id) {
            Some(SlotMut::Bool(field)) => {
                *field = !*field;
                Ok(*field)
            }
            Some(_) => Err(format!("`{id}` is not an on/off setting")),
            None => Err(format!("unknown setting `{id}`")),
        }
    }
}

/// `value` limited to a stepper's range; other controls leave it alone.
fn clamp_to(control: SettingControl, value: i64) -> i64 {
    match control {
        SettingControl::Stepper { min, max, .. } => value.clamp(min, max),
        _ => value,
    }
}

const fn value_kind(value: &SettingValue) -> &'static str {
    match value {
        SettingValue::Bool(_) => "on or off",
        SettingValue::Int(_) => "a number",
        SettingValue::Str(_) => "text",
    }
}

/// Validate and normalize a theme, font, or choice name.
fn checked_name(descriptor: &SettingDescriptor, text: &str) -> Result<String, String> {
    let id = descriptor.id;
    let name = text.trim();
    let max_chars = match descriptor.control {
        SettingControl::Choice(options) => {
            return if options.contains(&name) {
                Ok(name.to_owned())
            } else {
                Err(format!(
                    "`{id}` cannot be `{name}`; choose one of: {}",
                    options.join(", ")
                ))
            };
        }
        SettingControl::FontPicker => MAX_FONT_FAMILY_CHARS,
        _ => MAX_THEME_NAME_CHARS,
    };
    if name.is_empty() {
        return Err(format!("`{id}` cannot be empty"));
    }
    if name.chars().any(char::is_control) {
        return Err(format!("`{id}` cannot contain control characters"));
    }
    if name.chars().count() > max_chars {
        return Err(format!("`{id}` is longer than {max_chars} characters"));
    }
    if descriptor.control == SettingControl::FontPicker
        && name.eq_ignore_ascii_case(FONT_FAMILY_AUTO)
    {
        return Ok(FONT_FAMILY_AUTO.to_owned());
    }
    Ok(name.to_owned())
}

/// Split a command line into a program and its arguments.
///
/// Arguments are separated by whitespace. Double quotes keep whitespace inside an
/// argument, and inside quotes `\"` is a quote and `\\` a backslash. A backslash anywhere
/// else is an ordinary character, so `C:\tools\agent.exe` needs no escaping.
fn parse_command_line(text: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                in_word = true;
            }
            '\\' if in_quotes && matches!(chars.peek(), Some('"' | '\\')) => {
                current.extend(chars.next());
            }
            c if c.is_whitespace() && !in_quotes => {
                if in_word {
                    args.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            c => {
                current.push(c);
                in_word = true;
            }
        }
    }
    if in_quotes {
        return Err("a double quote is never closed".to_owned());
    }
    if in_word {
        args.push(current);
    }
    Ok(args)
}

/// Join a program and its arguments into the text [`parse_command_line`] reads back.
fn format_command_line(args: &[String]) -> String {
    let mut out = String::new();
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let plain = !arg.is_empty() && !arg.contains(|c: char| c.is_whitespace() || c == '"');
        if plain {
            out.push_str(arg);
            continue;
        }
        out.push('"');
        for c in arg.chars() {
            if matches!(c, '"' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// A value `apply_setting` must accept for `control`, different from the default.
    fn sample_value(setting: &SettingDescriptor) -> SettingValue {
        match setting.control {
            SettingControl::Toggle => {
                let SettingValue::Bool(on) = EditorConfig::default()
                    .setting_value(setting.id)
                    .expect("toggle has a value")
                else {
                    panic!("`{}` is a toggle without a Bool value", setting.id);
                };
                SettingValue::Bool(!on)
            }
            SettingControl::Stepper { min, max, step, .. } => {
                let SettingValue::Int(now) = EditorConfig::default()
                    .setting_value(setting.id)
                    .expect("stepper has a value")
                else {
                    panic!("`{}` is a stepper without an Int value", setting.id);
                };
                SettingValue::Int(if now + step <= max { now + step } else { min })
            }
            SettingControl::Choice(options) => SettingValue::from(options[options.len() - 1]),
            SettingControl::ThemePicker => SettingValue::from("Tokyo Night"),
            SettingControl::FontPicker => SettingValue::from("JetBrainsMono Nerd Font"),
            SettingControl::Text => SettingValue::from("claude -p \"be brief\""),
        }
    }

    #[test]
    fn every_catalog_entry_reads_displays_and_applies() {
        for setting in SETTINGS_CATALOG {
            let id = setting.id;
            let mut config = EditorConfig::default();
            let before = config.setting_value(id).expect(id);
            assert!(!config.get_setting_display(id).is_empty(), "{id} displays");

            let value = sample_value(setting);
            assert_ne!(value, before, "{id}: the sample changes the default");
            config.apply_setting(id, &value).expect(id);
            assert_eq!(config.setting_value(id), Some(value), "{id} reads back");
            assert_ne!(config, EditorConfig::default(), "{id} changed the config");

            config.apply_setting(id, &before).expect(id);
            assert_eq!(
                config,
                EditorConfig::default(),
                "{id} touches only its field"
            );
        }
    }

    #[test]
    fn catalog_ids_and_fields_are_unique_and_cover_editor_config() {
        let ids: BTreeSet<_> = SETTINGS_CATALOG.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), SETTINGS_CATALOG.len(), "duplicate setting id");
        let mut fields: BTreeSet<_> = SETTINGS_CATALOG.iter().map(|s| s.mr_field).collect();
        assert_eq!(fields.len(), SETTINGS_CATALOG.len(), "duplicate mr_field");
        fields.extend(SOURCE_ONLY_FIELDS);

        // Every `EditorConfig` field is either a catalog setting or listed as source-only,
        // so a field added later cannot be forgotten here.
        let serde_json::Value::Object(json) =
            serde_json::to_value(EditorConfig::default()).unwrap()
        else {
            panic!("EditorConfig serializes as an object");
        };
        let actual: BTreeSet<_> = json.keys().map(String::as_str).collect();
        assert_eq!(fields, actual);

        for setting in SETTINGS_CATALOG {
            assert!(!setting.title.is_empty() && !setting.description.is_empty());
            assert!(!setting.keywords.is_empty(), "{} has keywords", setting.id);
            if let SettingControl::Stepper {
                min,
                max,
                step,
                unit: _,
            } = setting.control
            {
                assert!(
                    0 <= min && min < max && max <= i64::from(u32::MAX) && step > 0,
                    "{} has a usable range",
                    setting.id
                );
            }
        }
    }

    #[test]
    fn categories_partition_the_catalog_in_display_order() {
        let grouped: Vec<_> = SettingCategory::ALL
            .into_iter()
            .flat_map(SettingCategory::settings)
            .map(|s| s.id)
            .collect();
        let listed: Vec<_> = SETTINGS_CATALOG.iter().map(|s| s.id).collect();
        assert_eq!(grouped, listed, "the catalog is grouped by category");
        for category in SettingCategory::ALL {
            assert!(category.settings().next().is_some(), "{category:?}");
            assert!(!category.label().is_empty() && !category.icon().is_empty());
        }
        assert_eq!(SettingCategory::Typography.label(), "Typography");
        assert_eq!(SettingCategory::Typography.icon(), "type");
    }

    #[test]
    fn display_text_matches_the_control() {
        let mut config = EditorConfig::default();
        assert_eq!(config.get_setting_display("ligatures"), "ON");
        assert_eq!(config.get_setting_display("relative_numbers"), "OFF");
        assert_eq!(config.get_setting_display("font_size"), "14pt");
        assert_eq!(config.get_setting_display("line_height_pct"), "145%");
        assert_eq!(config.get_setting_display("whichkey_delay_ms"), "200ms");
        assert_eq!(config.get_setting_display("zen_width"), "780px");
        assert_eq!(config.get_setting_display("tab_width"), "4");
        assert_eq!(config.get_setting_display("keymap"), "helix");
        assert_eq!(config.get_setting_display("theme"), "dark");
        assert_eq!(config.get_setting_display("font_family"), "Auto");
        assert_eq!(config.get_setting_display("agent_command"), "Not set");
        assert_eq!(config.get_setting_display("no_such_setting"), "");
        assert_eq!(config.setting_value("no_such_setting"), None);

        config.font_family = "JetBrainsMono Nerd Font".to_owned();
        config.agent_command = vec!["claude".to_owned(), "-p".to_owned()];
        assert_eq!(
            config.get_setting_display("font_family"),
            "JetBrainsMono Nerd Font"
        );
        assert_eq!(config.get_setting_display("agent_command"), "claude -p");

        // A hand-written value outside the range shows as the clamped value.
        config.font_size = 40;
        assert_eq!(config.get_setting_display("font_size"), "28pt");
        assert_eq!(
            config.setting_value("font_size"),
            Some(SettingValue::Int(28))
        );
    }

    #[test]
    fn typography_helpers_clamp_hand_written_values() {
        let mut config = EditorConfig::default();
        assert_eq!(config.clamped_font_size(), 14.0);
        assert_eq!(config.clamped_line_height(), 1.45);
        for (size, expected) in [(0, 10.0), (10, 10.0), (28, 28.0), (u32::MAX, 28.0)] {
            config.font_size = size;
            assert_eq!(config.clamped_font_size(), expected, "font_size {size}");
        }
        for (pct, expected) in [(0, 1.15), (115, 1.15), (200, 2.0), (u32::MAX, 2.0)] {
            config.line_height_pct = pct;
            assert_eq!(config.clamped_line_height(), expected, "pct {pct}");
        }
    }

    #[test]
    fn numbers_are_clamped_to_the_stepper_range() {
        let mut config = EditorConfig::default();
        config
            .apply_setting("font_size", &SettingValue::Int(99))
            .unwrap();
        assert_eq!(config.font_size, 28);
        config
            .apply_setting("font_size", &SettingValue::Int(-5))
            .unwrap();
        assert_eq!(config.font_size, 10);
        config
            .apply_setting("line_height_pct", &SettingValue::Int(i64::MAX))
            .unwrap();
        assert_eq!(config.line_height_pct, 200);
        config
            .apply_setting("line_height_pct", &SettingValue::Int(i64::MIN))
            .unwrap();
        assert_eq!(config.line_height_pct, 115);
        config
            .apply_setting("tab_width", &SettingValue::Int(0))
            .unwrap();
        assert_eq!(config.tab_width, 1);
    }

    #[test]
    fn invalid_values_are_rejected_and_change_nothing() {
        let mut config = EditorConfig::default();
        let rejected = [
            ("no_such_setting", SettingValue::Bool(true)),
            ("ligatures", SettingValue::Int(1)),
            ("font_size", SettingValue::from("16")),
            ("font_size", SettingValue::Bool(true)),
            ("theme", SettingValue::Bool(true)),
            ("theme", SettingValue::from("   ")),
            ("theme", SettingValue::from("dark\nlight")),
            ("theme", SettingValue::Str("x".repeat(65))),
            ("font_family", SettingValue::from("")),
            ("font_family", SettingValue::Str("f".repeat(129))),
            ("keymap", SettingValue::from("neovm")),
            ("keymap", SettingValue::Int(2)),
            ("agent_command", SettingValue::from("claude \"unclosed")),
            ("agent_command", SettingValue::Bool(false)),
        ];
        for (id, value) in rejected {
            let error = config.apply_setting(id, &value).unwrap_err();
            assert!(error.contains(id), "{error}");
            assert_eq!(config, EditorConfig::default(), "{id} = {value:?}");
        }
        let error = config
            .apply_setting("keymap", &SettingValue::from("neovm"))
            .unwrap_err();
        assert!(error.contains("helix, neovim, emacs, doom"), "{error}");
    }

    #[test]
    fn names_are_trimmed_and_auto_is_normalized() {
        let mut config = EditorConfig::default();
        config
            .apply_setting("font_family", &SettingValue::from("  Fira Code "))
            .unwrap();
        assert_eq!(config.font_family, "Fira Code");
        config
            .apply_setting("font_family", &SettingValue::from("AUTO"))
            .unwrap();
        assert_eq!(config.font_family, FONT_FAMILY_AUTO);
        config
            .apply_setting("theme", &SettingValue::from(" SynthWave '84 "))
            .unwrap();
        assert_eq!(config.theme, "SynthWave '84");
        config
            .apply_setting("keymap", &SettingValue::from(" neovim "))
            .unwrap();
        assert_eq!(config.keymap, "neovim");
    }

    #[test]
    fn toggles_flip_and_report_the_new_value() {
        let mut config = EditorConfig::default();
        for setting in SETTINGS_CATALOG {
            let id = setting.id;
            if setting.control == SettingControl::Toggle {
                let before = config.setting_value(id);
                let on = config.toggle_setting(id).expect(id);
                assert_eq!(config.setting_value(id), Some(SettingValue::Bool(on)));
                assert_ne!(config.setting_value(id), before);
                assert_eq!(config.toggle_setting(id), Ok(!on));
            } else {
                let error = config.toggle_setting(id).unwrap_err();
                assert!(error.contains("not an on/off setting"), "{error}");
            }
        }
        assert_eq!(config, EditorConfig::default());
        assert!(config.toggle_setting("no_such_setting").is_err());

        assert_eq!(config.toggle_setting("ligatures"), Ok(false));
        assert!(!config.ligatures);
        assert_eq!(config.toggle_setting("line_numbers"), Ok(false));
        assert!(!config.show_line_numbers);
    }

    #[test]
    fn command_lines_round_trip_through_their_text_form() {
        let cases: &[&[&str]] = &[
            &[],
            &["claude", "-p"],
            &["codex", "exec", "--model", "gpt 5"],
            &["agent", ""],
            &["say", "a \"quoted\" word"],
            &[r"C:\tools\agent.exe", r"back\slash and space"],
            &["tab\tinside", "trailing\\"],
        ];
        for case in cases {
            let args: Vec<String> = case.iter().map(|s| (*s).to_owned()).collect();
            let text = format_command_line(&args);
            assert_eq!(parse_command_line(&text), Ok(args), "{text}");
        }
        assert_eq!(
            parse_command_line("  claude   -p  \"be brief\"  "),
            Ok(vec![
                "claude".to_owned(),
                "-p".to_owned(),
                "be brief".to_owned()
            ])
        );
        assert_eq!(
            parse_command_line(r#"--flag="two words""#),
            Ok(vec!["--flag=two words".to_owned()])
        );
        assert_eq!(parse_command_line("   "), Ok(Vec::new()));
        assert!(parse_command_line("\"open").is_err());

        let mut config = EditorConfig::default();
        config
            .apply_setting("agent_command", &SettingValue::from("claude -p"))
            .unwrap();
        assert_eq!(config.agent_command, ["claude", "-p"]);
        config
            .apply_setting("agent_command", &SettingValue::from(""))
            .unwrap();
        assert!(config.agent_command.is_empty());
    }
}
