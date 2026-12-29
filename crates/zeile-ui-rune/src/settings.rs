//! The full-canvas Config Studio: every setting of `zeile_protocol::SETTINGS_CATALOG`,
//! searchable, grouped by category, and edited in place, live-synced with `config.mr`.
//!
//! A 48pt top bar (title, the live `config.mr` pill, the search box, Edit `config.mr`,
//! Reset, Close), a 210pt category rail, and a centered studio canvas: a live typography
//! card that draws the real code font, size, line height, ligatures, and Nerd Font glyphs, then
//! one row per setting with its control. Wide windows show the rendered `config.mr` beside it.
//! [`settings_key`] turns keys into [`SettingsCmd`]s: typing searches, `↓` walks the settings.

use rune::tok::TextStyle;
use rune::{Align, Color, El, ScrollSpec, Span, Transition, col, el, row, text};
use zeile_core::{KeyInput, LogicalKey};
use zeile_protocol::{Part, PartState};
use zeile_protocol::{
    SETTINGS_CATALOG, SettingCategory, SettingControl, SettingDescriptor, SettingValue,
};

use crate::chrome::keycap;
use crate::git_workbench::toggle_switch;
use crate::host::{FontOption, SettingsCategoryTab, SettingsCmd, SettingsView, UiCommand};
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::style::Wear;
use crate::theme::Theme;

/// Height of the top bar.
pub(crate) const TOP_H: f32 = 48.0;
/// Width of the category rail.
pub(crate) const RAIL_W: f32 = 186.0;
const ICON_RAIL_W: f32 = 53.0;
/// The studio canvas never runs wider than this.
const CANVAS_MAX_W: f32 = 780.0;
/// In a narrower window a wide control lies below what it is about and not beside it.
const STACKED_WINDOW_W: f32 = 800.0;
/// In a narrower window the rail only shows icons.
const ICON_RAIL_WINDOW_W: f32 = 600.0;
/// Width of the live `config.mr` column beside the canvas.
const SOURCE_COL_W: f32 = 340.0;
/// Windows at least this wide show the live `config.mr` beside the canvas.
pub(crate) const SPLIT_MIN_WINDOW_W: f32 = 1220.0;
/// The scroll container of the canvas.
pub(crate) const CANVAS_SCROLL: &str = "settings-canvas";
/// Font chips listed per picker.
const MAX_FONT_CHIPS: usize = 14;
/// Source lines drawn in the source tab.
const MAX_SOURCE_LINES: usize = 600;
/// Source lines drawn in the collapsible footer card.
const FOOTER_SOURCE_LINES: usize = 48;

/// The live typography sample: arrows, comparisons, and `&&` show what ligatures change.
pub(crate) const TYPE_SAMPLE: &str =
    r#"fn parse(x: &str) -> Result<bool, Error> { x != "" && x >= "0" }"#;

/// Nerd Font glyphs of the preview strip: Rust, Git branch, folder, terminal, search.
pub(crate) const NERD_GLYPHS: [(char, &str); 5] = [
    ('\u{e7a8}', "rust"),
    ('\u{e725}', "branch"),
    ('\u{f07b}', "folder"),
    ('\u{f489}', "terminal"),
    ('\u{f002}', "search"),
];

fn settings(cmd: SettingsCmd) -> UiCommand {
    UiCommand::Settings(cmd)
}

/// The key of setting `id`'s row.
pub(crate) fn setting_key(id: &str) -> String {
    format!("setting-{id}")
}

/// The rail key of `tab`.
fn tab_key(tab: SettingsCategoryTab) -> String {
    match tab {
        SettingsCategoryTab::All => "settings-tab-all".to_owned(),
        SettingsCategoryTab::Category(c) => {
            format!("settings-tab-{}", c.label().to_ascii_lowercase())
        }
        SettingsCategoryTab::MorrowSource => "settings-tab-source".to_owned(),
    }
}

/// Rail tabs in display order.
fn rail_tabs() -> Vec<SettingsCategoryTab> {
    let mut tabs = vec![SettingsCategoryTab::All];
    tabs.extend(SettingCategory::ALL.map(SettingsCategoryTab::Category));
    tabs.push(SettingsCategoryTab::MorrowSource);
    tabs
}

/// The icon of a category (the catalog's `type` icon is the typeface glyph here).
fn category_icon(c: SettingCategory) -> &'static str {
    match c.icon() {
        "type" => "typeface",
        other => other,
    }
}

/// Whether `d` matches every word of `query` (title, id, field, description, keywords,
/// category), ignoring case.
fn matches_query(d: &SettingDescriptor, query: &str) -> bool {
    let haystack = format!(
        "{} {} {} {} {} {}",
        d.title,
        d.id,
        d.mr_field,
        d.description,
        d.keywords.join(" "),
        d.category.label()
    )
    .to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|w| haystack.contains(w))
}

/// The settings the studio lists for `view`, in catalog order: a non-empty query searches
/// every category; otherwise the tab picks them (none on the Morrow source tab).
#[must_use]
pub fn visible_settings(view: &SettingsView) -> Vec<&'static SettingDescriptor> {
    let query = view.query.trim();
    SETTINGS_CATALOG
        .iter()
        .filter(|d| {
            if !query.is_empty() {
                return matches_query(d, query);
            }
            match view.tab {
                SettingsCategoryTab::All => true,
                SettingsCategoryTab::Category(c) => d.category == c,
                SettingsCategoryTab::MorrowSource => false,
            }
        })
        .collect()
}

// ----- Keys --------------------------------------------------------------------------------

/// The Config Studio command for `key`, or `None` when the studio has no use for it.
///
/// While the search box has the keyboard, typing filters and `↓`/`⏎` step into the list;
/// in the list `j`/`k` move, `space`/`⏎` toggle or edit, `h`/`l` (or `-`/`+`) step, cycle
/// choices and fonts, `e` opens `config.mr`, and `esc` or `/` return to the search box. `TAB`
/// switches categories and `C-e` opens `config.mr` from anywhere.
#[must_use]
pub fn settings_key(v: &SettingsView, key: KeyInput) -> Option<UiCommand> {
    if v.editing_text_id.is_some() {
        return text_edit_key(v, key);
    }
    if key.ctrl && matches!(key.key, LogicalKey::Char('e' | 'E')) {
        return Some(settings(SettingsCmd::OpenConfigSource));
    }
    if key.ctrl && matches!(key.key, LogicalKey::Char('f' | 'F')) {
        return Some(settings(SettingsCmd::FocusSetting(None)));
    }
    if key.ctrl || key.alt || key.super_key {
        return None;
    }
    if key.key == LogicalKey::Tab {
        return Some(settings(SettingsCmd::SetTab(step_tab(v.tab, !key.shift))));
    }
    let visible = visible_settings(v);
    match &v.focused_setting_id {
        Some(id) => list_key(v, &visible, id, key),
        None => search_key(v, &visible, key),
    }
}

/// The rail tab after (or before) `tab`, wrapping.
fn step_tab(tab: SettingsCategoryTab, forward: bool) -> SettingsCategoryTab {
    let tabs = rail_tabs();
    let at = tabs.iter().position(|t| *t == tab).unwrap_or(0);
    let n = tabs.len();
    tabs[if forward {
        (at + 1) % n
    } else {
        (at + n - 1) % n
    }]
}

fn search_key(
    v: &SettingsView,
    visible: &[&'static SettingDescriptor],
    key: KeyInput,
) -> Option<UiCommand> {
    let cmd = match key.key {
        LogicalKey::Escape if !v.query.is_empty() => SettingsCmd::QueryInput(String::new()),
        LogicalKey::Escape => SettingsCmd::Close,
        LogicalKey::Down | LogicalKey::Enter => {
            SettingsCmd::FocusSetting(Some(visible.first()?.id.to_owned()))
        }
        LogicalKey::Backspace => {
            let mut q = v.query.clone();
            q.pop();
            SettingsCmd::QueryInput(q)
        }
        _ => SettingsCmd::QueryInput(format!("{}{}", v.query, key.printable_char()?)),
    };
    Some(settings(cmd))
}

fn list_key(
    v: &SettingsView,
    visible: &[&'static SettingDescriptor],
    id: &str,
    key: KeyInput,
) -> Option<UiCommand> {
    let at = visible.iter().position(|d| d.id == id);
    let focus = |d: &SettingDescriptor| SettingsCmd::FocusSetting(Some(d.id.to_owned()));
    let cmd = match key.key {
        LogicalKey::Escape | LogicalKey::Char('/') => SettingsCmd::FocusSetting(None),
        LogicalKey::Char('j') | LogicalKey::Down => match at {
            Some(i) => focus(visible.get(i + 1).unwrap_or(&visible[i])),
            None => focus(visible.first()?),
        },
        LogicalKey::Char('k') | LogicalKey::Up => match at {
            Some(0) | None => SettingsCmd::FocusSetting(None),
            Some(i) => focus(visible[i - 1]),
        },
        LogicalKey::Char('g') | LogicalKey::Home => focus(visible.first()?),
        LogicalKey::Char('G') | LogicalKey::End => focus(visible.last()?),
        LogicalKey::Char('e') => SettingsCmd::OpenConfigSource,
        LogicalKey::Char(' ') | LogicalKey::Enter => {
            let d = visible.get(at?)?;
            match d.control {
                SettingControl::Toggle => SettingsCmd::Toggle(d.id.to_owned()),
                SettingControl::Text => SettingsCmd::BeginTextEdit(d.id.to_owned()),
                SettingControl::ThemePicker => SettingsCmd::OpenThemePicker,
                SettingControl::Choice(_) | SettingControl::FontPicker => {
                    return adjust(v, d, true);
                }
                SettingControl::Stepper { .. } => return None,
            }
        }
        LogicalKey::Char('h' | '-') | LogicalKey::Left => {
            return adjust(v, visible.get(at?)?, false);
        }
        LogicalKey::Char('l' | '+' | '=') | LogicalKey::Right => {
            return adjust(v, visible.get(at?)?, true);
        }
        _ => return None,
    };
    Some(settings(cmd))
}

/// One step of setting `d` up (`forward`) or down: a stepper by its step, a choice or font
/// to its neighbour, a toggle on or off.
fn adjust(v: &SettingsView, d: &SettingDescriptor, forward: bool) -> Option<UiCommand> {
    let id = d.id.to_owned();
    let cmd = match d.control {
        SettingControl::Stepper { step, .. } => SettingsCmd::Step {
            id,
            delta: if forward { step } else { -step },
        },
        SettingControl::Toggle => {
            let on = matches!(v.config.setting_value(d.id), Some(SettingValue::Bool(true)));
            if on == forward {
                return None;
            }
            SettingsCmd::Toggle(id)
        }
        SettingControl::Choice(options) => {
            let value = cycle(options.iter().copied(), &current_str(v, d.id), forward)?;
            SettingsCmd::SetString { id, value }
        }
        SettingControl::FontPicker => {
            let families = font_choices(v, d.id);
            let value = cycle(
                families.iter().map(String::as_str),
                &current_str(v, d.id),
                forward,
            )?;
            SettingsCmd::SetString { id, value }
        }
        SettingControl::ThemePicker | SettingControl::Text => return None,
    };
    Some(settings(cmd))
}

/// The text value of setting `id`.
fn current_str(v: &SettingsView, id: &str) -> String {
    match v.config.setting_value(id) {
        Some(SettingValue::Str(s)) => s,
        Some(SettingValue::Int(n)) => n.to_string(),
        Some(SettingValue::Bool(b)) => b.to_string(),
        None => String::new(),
    }
}

/// The option after (or before) `current` in `options`, wrapping; the first one when
/// `current` is not among them.
fn cycle<'a>(
    options: impl Iterator<Item = &'a str>,
    current: &str,
    forward: bool,
) -> Option<String> {
    let options: Vec<&str> = options.collect();
    if options.is_empty() {
        return None;
    }
    let n = options.len();
    let next = match options.iter().position(|o| o.eq_ignore_ascii_case(current)) {
        Some(i) if forward => (i + 1) % n,
        Some(i) => (i + n - 1) % n,
        None => 0,
    };
    Some(options[next].to_owned())
}

/// The installed fonts a font setting offers.
fn font_options<'a>(v: &'a SettingsView, id: &str) -> &'a [FontOption] {
    if id == "ui_font_family" {
        &v.ui_fonts
    } else {
        &v.mono_fonts
    }
}

/// `auto`, then the installed families a font setting offers.
fn font_choices(v: &SettingsView, id: &str) -> Vec<String> {
    let mut out = vec![zeile_protocol::FONT_FAMILY_AUTO.to_owned()];
    out.extend(
        font_options(v, id)
            .iter()
            .take(MAX_FONT_CHIPS)
            .map(|f| f.family.clone()),
    );
    out
}

/// Committed IME text (dead keys, compose sequences, input methods) for the field that has
/// the keyboard: the open text edit, or the search box when no setting is focused. `None`
/// otherwise; the caller drops the text so it never reaches the buffer underneath.
pub fn settings_text(v: &SettingsView, text: &str) -> Option<UiCommand> {
    if text.is_empty() {
        return None;
    }
    let text = text.replace('\n', " ");
    if v.editing_text_id.is_some() {
        return Some(settings(SettingsCmd::TextDraftInput(format!(
            "{}{text}",
            v.text_draft
        ))));
    }
    v.focused_setting_id
        .is_none()
        .then(|| settings(SettingsCmd::QueryInput(format!("{}{text}", v.query))))
}

fn text_edit_key(v: &SettingsView, key: KeyInput) -> Option<UiCommand> {
    if key.ctrl && matches!(key.key, LogicalKey::Char('u' | 'U')) {
        return Some(settings(SettingsCmd::TextDraftInput(String::new())));
    }
    if key.ctrl || key.alt || key.super_key {
        return None;
    }
    let cmd = match key.key {
        LogicalKey::Escape => SettingsCmd::CancelTextEdit,
        LogicalKey::Enter => SettingsCmd::CommitTextEdit,
        LogicalKey::Backspace => {
            let mut d = v.text_draft.clone();
            d.pop();
            SettingsCmd::TextDraftInput(d)
        }
        _ => SettingsCmd::TextDraftInput(format!("{}{}", v.text_draft, key.printable_char()?)),
    };
    Some(settings(cmd))
}

// ----- The studio --------------------------------------------------------------------------

/// The Config Studio, filling the body of the window `window_w` points wide.
pub(crate) fn settings_studio(s: &UiState, t: &Theme, v: &SettingsView, window_w: f32) -> El {
    let split = window_w >= SPLIT_MIN_WINDOW_W && v.tab != SettingsCategoryTab::MorrowSource;
    let mut body = row()
        .key("settings-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(rail(t, v, window_w < ICON_RAIL_WINDOW_W))
        .child(canvas(s, t, v, split, window_w < STACKED_WINDOW_W));
    if split {
        body = body.child(source_column(t, v));
    }
    col()
        .key("settings-studio")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.bg)
        .transition(Transition::opacity())
        .child(top_bar(t, v, window_w))
        .child(body)
}

// ----- Top bar -----------------------------------------------------------------------------

/// The built width of the buttons in the top bar, with their names and without.
const ACTIONS_W: (f32, f32) = if cfg!(target_os = "macos") {
    (446.0, 160.0)
} else {
    (340.0, 125.0)
};
/// The width of the search box, and the least it keeps.
const SEARCH_W: (f32, f32) = (380.0, 200.0);
/// The width of the sign and the name in front of the search box.
const TITLE_W: f32 = 97.0;
/// The padding of the top bar and its two gaps.
const TOP_AROUND: f32 = 60.0;

fn top_bar(t: &Theme, v: &SettingsView, window_w: f32) -> El {
    let room = window_w - TOP_AROUND;
    // The search box is in the middle while both sides have room beside it. Then it moves and
    // shrinks, the buttons lose their names, and last the title does.
    let centred = room >= SEARCH_W.0 + 2.0 * ACTIONS_W.0;
    let icons_only = room < TITLE_W + SEARCH_W.1 + ACTIONS_W.0;
    let named = room >= TITLE_W + SEARCH_W.1 + ACTIONS_W.1;
    let pill = centred || room >= TITLE_W + 80.0 + SEARCH_W.0 + ACTIONS_W.0;
    let path = if v.config_path.is_empty() {
        "config.mr".to_owned()
    } else {
        v.config_path.clone()
    };
    let left = row()
        .key("settings-title")
        .grow(1.0)
        .w(0.0)
        .min_w(match (centred, named) {
            (true, _) => 0.0,
            (false, true) => TITLE_W,
            (false, false) => 26.0,
        })
        .gap(9.0)
        .center_y()
        .child(
            el().size(26.0, 26.0)
                .radius(7.0)
                .center()
                .shrink_by(0.0)
                .fill(t.accent_soft)
                .child(icons::glyph("sliders", 14.0, t.accent)),
        )
        .children(named.then(|| {
            text("Settings")
                .font(TextStyle::new(15.0, 700.0))
                .color(t.text)
                .shrink_by(0.0)
        }))
        .children(pill.then(|| {
            row()
                .key("settings-live-pill")
                .h(22.0)
                .px(8.0)
                .gap(6.0)
                .radius(11.0)
                .center_y()
                .min_w(0.0)
                .fill(t.success.alpha(0.11))
                .border(1.0, t.success.alpha(0.28))
                .help(format!("Every change is written to {path} right away"))
                .child(
                    el().size(6.0, 6.0)
                        .radius(3.0)
                        .shrink_by(0.0)
                        .fill(t.success)
                        .shadow(0.0, 6.0, t.success.alpha(0.6)),
                )
                .child(
                    text(format!("{path} · live"))
                        .font(TextStyle::new(11.0, 600.0))
                        .color(t.muted)
                        .min_w(0.0)
                        .truncate_head(),
                )
                .shrink_by(if centred { 0.0 } else { 1.0 })
        }));
    let right = row().key("settings-actions").grow(1.0);
    let grown = t.look(Part::Button, None).wider(8, 12.0, 9.0, 1, 7.0) > 0.0;
    let right = if grown {
        // Wide buttons take the room of the name, then a line below.
        right.min_w(0.0).shrink_by(1.0).flex_wrap()
    } else if centred {
        right.w(0.0).min_w(0.0)
    } else {
        right.grow(0.0).shrink_by(0.0)
    };
    let right = right.gap(6.0).center_y().justify_end();
    #[cfg(target_os = "macos")]
    let right = right.child(
        bar_button(
            t,
            icons_only,
            "settings-updates",
            "refresh-cw",
            "Updates…",
            None,
            false,
            UiCommand::CheckUpdates,
        )
        .help("Check for Updates…"),
    );
    let right = right
        .child(bar_button(
            t,
            icons_only,
            "settings-edit-source",
            "code",
            "Edit config.mr",
            Some("e"),
            true,
            settings(SettingsCmd::OpenConfigSource),
        ))
        .child(bar_button(
            t,
            icons_only,
            "settings-reset",
            "rotate-ccw",
            "Reset",
            None,
            false,
            settings(SettingsCmd::ResetDefaults),
        ))
        .child(bar_button(
            t,
            icons_only,
            "settings-close",
            "x",
            "Close",
            Some("esc"),
            false,
            settings(SettingsCmd::Close),
        ));
    let bar = row()
        .key("settings-top")
        .w_full()
        // Tall buttons make the bar taller.
        .min_h(TOP_H)
        .py(4.0)
        .shrink_by(0.0)
        .px(16.0)
        .gap(14.0)
        .center_y();
    let bar = if grown { bar.flex_wrap() } else { bar };
    bar.fill(t.chrome)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(left)
        // Without the title it gives way to the buttons.
        .child(search_box(t, v).min_w(if named { SEARCH_W.1 } else { 70.0 }))
        .child(right)
}

/// The search box: its query, the 1.5pt amber caret while it has the keyboard, the result
/// count, and a clear button.
fn search_box(t: &Theme, v: &SettingsView) -> El {
    let focused = v.focused_setting_id.is_none() && v.editing_text_id.is_none();
    let look = t.look(Part::Input, focused.then_some(PartState::Focused));
    let mut field = row()
        .key("settings-search")
        .w(SEARCH_W.0)
        .min_w(SEARCH_W.1)
        .shrink()
        .tall(30.0, &look)
        .pl(10.0)
        .pr(6.0)
        .gap(8.0)
        .radius(8.0)
        .center_y()
        .fill(t.bg)
        .border(
            if focused { 1.5 } else { 1.0 },
            if focused {
                t.accent.alpha(0.7)
            } else {
                t.hairline_strong
            },
        )
        .wear(&look)
        .label("Search settings")
        .on_press(|s: &mut UiState| s.host.command(settings(SettingsCmd::FocusSetting(None))))
        .child(icons::glyph(
            "search",
            13.0,
            if focused { t.accent } else { t.dim },
        ));
    let caret = || {
        el().key("settings-search-caret")
            .w(1.5)
            .h(16.0)
            .radius(0.75)
            .shrink_by(0.0)
            .fill(t.caret)
            .shadow(0.0, 6.0, t.caret.alpha(0.55))
    };
    if v.query.is_empty() {
        if focused {
            field = field.child(caret());
        }
        field = field.child(
            text("Search settings, fonts, keys…")
                .font(look.font(TextStyle::new(12.5, 450.0)))
                .color(t.dim)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    } else {
        field = field
            .child(
                text(v.query.clone())
                    .key("settings-query")
                    .font(look.font(TextStyle::new(12.5, 550.0)))
                    .color(t.text)
                    .ink(&look)
                    .min_w(0.0)
                    .truncate_head(),
            )
            .children(focused.then(caret))
            .child(el().grow(1.0))
            .child(
                text(format!("{}", visible_settings(v).len()))
                    .key("settings-result-count")
                    .font(TextStyle::new(11.0, 600.0))
                    .color(t.dim)
                    .shrink_by(0.0),
            )
            .child(motion::quick(
                el().key("settings-search-clear")
                    .size(20.0, 20.0)
                    .radius(5.0)
                    .center()
                    .shrink_by(0.0)
                    .hover_fill(t.raised)
                    .label("Clear search")
                    .on_press(|s: &mut UiState| {
                        s.host
                            .command(settings(SettingsCmd::QueryInput(String::new())));
                    })
                    .child(icons::glyph("x", 11.0, t.muted)),
            ));
    }
    field
}

/// A top-bar button: icon, label, and an optional keycap.
#[allow(clippy::too_many_arguments)]
fn bar_button(
    t: &Theme,
    icon_only: bool,
    key: &'static str,
    icon: &'static str,
    label: &'static str,
    keys: Option<&'static str>,
    primary: bool,
    cmd: UiCommand,
) -> El {
    let look = t.look(Part::Button, None);
    let mut b = row()
        .key(key)
        .tall(28.0, &look)
        .pl(if icon_only { 7.0 } else { 9.0 })
        .pr(match keys {
            _ if icon_only => 7.0,
            Some(_) => 5.0,
            None => 10.0,
        })
        .gap(7.0)
        .radius(7.0)
        .center_y()
        .shrink_by(0.0)
        .fill(if primary {
            t.accent_soft
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if primary {
                t.accent.alpha(0.4)
            } else {
                Color::TRANSPARENT
            },
        )
        .hover_fill(if primary { t.accent_soft } else { t.raised })
        .press_scale(0.96)
        .wear(&look)
        .label(label)
        .help(label)
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(icons::glyph(icon, 13.0, if primary { t.accent } else { t.muted }).ink(&look))
        .children((!icon_only).then(|| {
            text(label)
                .font(look.font(TextStyle::new(12.0, 600.0)))
                .color(if primary { t.accent } else { t.text })
                .ink(&look)
                .nowrap()
        }));
    if let Some(k) = keys {
        b = b
            .help_keys([k])
            .children((!icon_only).then(|| keycap(t, k)));
    }
    motion::quick(b)
}

// ----- Rail --------------------------------------------------------------------------------

fn rail(t: &Theme, v: &SettingsView, icons: bool) -> El {
    let width = if icons { ICON_RAIL_W } else { RAIL_W };
    let mut r = col()
        .key("settings-rail")
        .w(width)
        .min_w(width)
        .h_full()
        .shrink_by(0.0)
        .px(10.0)
        .py(12.0)
        .gap(2.0)
        .fill(t.chrome)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.hairline);
    for tab in rail_tabs() {
        if tab == SettingsCategoryTab::MorrowSource {
            r = r.child(el().w_full().h(1.0).my(8.0).fill(t.hairline));
        }
        r = r.child(rail_item(t, v, tab, icons));
    }
    if icons {
        return r;
    }
    r.child(el().grow(1.0)).child(
        text("Changes apply instantly and are written to config.mr.")
            .font(TextStyle::new(10.5, 450.0))
            .color(t.dim)
            .px(6.0)
            .wrap(),
    )
}

fn rail_item(t: &Theme, v: &SettingsView, tab: SettingsCategoryTab, icon_only: bool) -> El {
    let on = v.tab == tab && v.query.trim().is_empty();
    let (icon, label, count) = match tab {
        SettingsCategoryTab::All => ("sliders", "All settings", SETTINGS_CATALOG.len()),
        SettingsCategoryTab::Category(c) => (category_icon(c), c.label(), c.settings().count()),
        SettingsCategoryTab::MorrowSource => ("code", "Morrow Source", 0),
    };
    let look = t.row_look(on);
    let mut item = row()
        .key(tab_key(tab))
        .w_full()
        .tall(30.0, &look)
        .px(9.0)
        .gap(9.0)
        .radius(7.0)
        .center_y()
        .fill(if on { t.raised } else { Color::TRANSPARENT })
        .hover_fill(t.raised)
        .wear(&look)
        .label(label)
        .on_press(move |s: &mut UiState| s.host.command(settings(SettingsCmd::SetTab(tab))))
        .child(icons::glyph(icon, 14.0, if on { t.accent } else { t.muted }).ink(&look));
    if icon_only {
        item = item.help(label);
    } else {
        item = item.child(
            text(label)
                .font(look.font(TextStyle::new(12.5, if on { 650.0 } else { 500.0 })))
                .color(if on { t.text } else { t.muted })
                .ink(&look)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    }
    if tab != SettingsCategoryTab::MorrowSource && !icon_only {
        item = item.child(
            text(count.to_string())
                .font(TextStyle::new(10.5, 600.0))
                .color(t.dim)
                .ink(&look)
                .shrink_by(0.0),
        );
    }
    if on {
        item = item.child(
            el().absolute(0.0, 7.0)
                .size(2.5, 16.0)
                .radius(1.25)
                .fill(t.caret),
        );
    }
    motion::quick(item)
}

// ----- Canvas ------------------------------------------------------------------------------

fn canvas(s: &UiState, t: &Theme, v: &SettingsView, split: bool, stacked: bool) -> El {
    let mut inner = col()
        .key("settings-column")
        .w_full()
        .max_w(CANVAS_MAX_W)
        .px(24.0)
        .pt(22.0)
        .pb(40.0)
        .gap(18.0);
    if v.is_handwritten_source || v.was_handwritten {
        inner = inner.child(handwritten_banner(t, v.is_handwritten_source));
    }
    let query = v.query.trim();
    if v.tab == SettingsCategoryTab::MorrowSource && query.is_empty() {
        inner = inner.child(source_view(t, v));
    } else {
        let show_preview = query.is_empty()
            && matches!(
                v.tab,
                SettingsCategoryTab::All
                    | SettingsCategoryTab::Category(SettingCategory::Typography)
            );
        if !query.is_empty() {
            inner = inner.child(
                text(format!("Results for “{query}”"))
                    .key("settings-results-title")
                    .font(TextStyle::new(12.0, 600.0))
                    .color(t.muted),
            );
        }
        if show_preview {
            inner = inner.child(typography_preview(t, v));
        }
        let visible = visible_settings(v);
        if visible.is_empty() {
            inner = inner.child(
                col()
                    .key("settings-empty")
                    .w_full()
                    .py(40.0)
                    .gap(8.0)
                    .items_center()
                    .child(icons::glyph("search", 22.0, t.dim))
                    .child(
                        text("No settings match")
                            .font(TextStyle::new(13.0, 600.0))
                            .color(t.muted),
                    )
                    .child(
                        text("Try another word, or edit config.mr directly with C-e.")
                            .font(TextStyle::new(11.5, 400.0))
                            .color(t.dim),
                    ),
            );
        }
        for cat in SettingCategory::ALL {
            let rows: Vec<&SettingDescriptor> = visible
                .iter()
                .copied()
                .filter(|d| d.category == cat)
                .collect();
            if !rows.is_empty() {
                inner = inner.child(category_section(t, v, cat, &rows, stacked));
            }
        }
        if v.tab == SettingsCategoryTab::All && query.is_empty() && !split {
            inner = inner.child(source_card(s, t, v));
        }
    }
    col()
        .key(CANVAS_SCROLL)
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .scroll(ScrollSpec::default())
        .child(row().w_full().justify_center().child(inner))
}

fn handwritten_banner(t: &Theme, still: bool) -> El {
    // Both take the same room, so the settings below stay where they are.
    let says = if still {
        "You wrote this config.mr by hand. Zeile backs it up before a change here rewrites it."
    } else {
        "You wrote config.mr by hand. Zeile backed it up beside it, and now writes it for you."
    };
    let tone = if still { t.warning } else { t.info };
    row()
        .key("settings-handwritten-banner")
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .radius(10.0)
        .center_y()
        .fill(tone.alpha(0.11))
        .border(1.0, tone.alpha(0.35))
        .child(icons::glyph(
            if still { "alert" } else { "info" },
            15.0,
            tone,
        ))
        .child(
            text(says)
                .font(TextStyle::new(12.0, 500.0))
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}

/// A titled card of one category's setting rows.
fn category_section(
    t: &Theme,
    v: &SettingsView,
    cat: SettingCategory,
    rows: &[&SettingDescriptor],
    stacked: bool,
) -> El {
    let mut card = col()
        .key(format!(
            "settings-card-{}",
            cat.label().to_ascii_lowercase()
        ))
        .w_full()
        .radius(12.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .clip_rounded(12.0);
    for (i, d) in rows.iter().enumerate() {
        if i > 0 {
            card = card.child(el().w_full().h(1.0).fill(t.hairline));
        }
        card = card.child(setting_row(t, v, d, stacked));
    }
    col()
        .w_full()
        .gap(8.0)
        .child(
            row()
                .key(format!(
                    "settings-section-{}",
                    cat.label().to_ascii_lowercase()
                ))
                .gap(7.0)
                .px(4.0)
                .center_y()
                .child(icons::glyph(category_icon(cat), 13.0, t.muted))
                .child(
                    text(cat.label().to_ascii_uppercase())
                        .font(TextStyle::new(10.5, 750.0))
                        .color(t.muted),
                )
                .child(
                    text(rows.len().to_string())
                        .font(TextStyle::new(10.5, 600.0))
                        .color(t.dim),
                ),
        )
        .child(card)
}

fn setting_row(t: &Theme, v: &SettingsView, d: &SettingDescriptor, stacked: bool) -> El {
    // A switch has room at the side in any window.
    let stacked = stacked && !matches!(d.control, SettingControl::Toggle);
    let focused = v.focused_setting_id.as_deref() == Some(d.id);
    let id = d.id.to_owned();
    let look = t.row_look(focused);
    let badge = t.look(Part::Badge, None);
    let frame = if stacked { col() } else { row().center_y() };
    let mut r = frame
        .key(setting_key(d.id))
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(if stacked { 10.0 } else { 18.0 })
        .fill(if focused {
            t.accent_soft
        } else {
            Color::TRANSPARENT
        })
        .wear(&look)
        .label(d.title)
        .on_press(move |s: &mut UiState| {
            s.host
                .command(settings(SettingsCmd::FocusSetting(Some(id.clone()))));
        })
        .child(
            if stacked {
                col().w_full()
            } else {
                col().grow(1.0).w(0.0)
            }
            .min_w(0.0)
            .gap(4.0)
            .child(
                // The name in the file goes below the title where both have no room.
                row()
                    .w_full()
                    .flex_wrap()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text(d.title)
                            .font(look.font(TextStyle::new(13.0, 600.0)))
                            .color(t.text)
                            .ink(&look)
                            .min_w(0.0)
                            .wrap(),
                    )
                    .child(
                        el().px(5.0)
                            .tall(16.0, &badge)
                            .radius(4.0)
                            .center()
                            .shrink_by(0.0)
                            .fill(t.float)
                            .border(1.0, t.hairline)
                            .wear(&badge)
                            .child(
                                text(d.mr_field)
                                    .font(badge.font(TextStyle::new(10.0, 500.0).mono()))
                                    .color(t.dim)
                                    .ink(&badge),
                            ),
                    ),
            )
            .child(
                text(d.description)
                    .font(TextStyle::new(11.5, 400.0))
                    .color(t.muted)
                    .ink(&look)
                    .wrap(),
            ),
        )
        .child(control(t, v, d, stacked));
    if focused {
        r = r.child(
            el().key(format!("setting-indicator-{}", d.id))
                .absolute(0.0, 10.0)
                .size(2.5, 22.0)
                .radius(1.25)
                .fill(t.caret),
        );
    }
    r
}

/// The control of setting `d`.
fn control(t: &Theme, v: &SettingsView, d: &SettingDescriptor, stacked: bool) -> El {
    // In a column of its own a control may take all of the width, and more than one line.
    let own_line = |e: El| if stacked { e.w_full().flex_wrap() } else { e };
    match d.control {
        SettingControl::Toggle => toggle_control(t, v, d),
        SettingControl::Stepper { min, max, step, .. } => {
            let stepper = stepper(t, v, d, min, max, step);
            // Its frame keeps the size of what is in it.
            if stacked {
                row().child(stepper)
            } else {
                stepper
            }
        }
        SettingControl::Choice(options) => own_line(choice(t, v, d, options)),
        SettingControl::FontPicker => font_picker(t, v, d, stacked),
        SettingControl::ThemePicker => own_line(theme_control(t, v)),
        SettingControl::Text if stacked => text_control(t, v, d).w_full(),
        SettingControl::Text => text_control(t, v, d),
    }
}

fn toggle_control(t: &Theme, v: &SettingsView, d: &SettingDescriptor) -> El {
    let on = matches!(v.config.setting_value(d.id), Some(SettingValue::Bool(true)));
    let id = d.id.to_owned();
    row()
        .key(format!("setting-toggle-{}", d.id))
        .gap(8.0)
        .center_y()
        .shrink_by(0.0)
        .press_scale(0.96)
        .label(format!("{} {}", d.title, if on { "on" } else { "off" }))
        .on_press(move |s: &mut UiState| s.host.command(settings(SettingsCmd::Toggle(id.clone()))))
        .child(
            text(if on { "On" } else { "Off" })
                .font(TextStyle::new(11.5, 600.0))
                .color(if on { t.accent } else { t.dim }),
        )
        .child(toggle_switch(t, on))
}

fn stepper(
    t: &Theme,
    v: &SettingsView,
    d: &SettingDescriptor,
    min: i64,
    max: i64,
    step: i64,
) -> El {
    let value = match v.config.setting_value(d.id) {
        Some(SettingValue::Int(n)) => n,
        _ => min,
    };
    let look = t.look(Part::Button, None).square();
    let button =
        |key: String, icon: &'static str, label: &'static str, delta: i64, enabled: bool| {
            let id = d.id.to_owned();
            motion::quick(
                el().key(key)
                    .size(26.0, 26.0)
                    .radius(6.0)
                    .center()
                    .fill(Color::TRANSPARENT)
                    .hover_fill(if enabled { t.float } else { Color::TRANSPARENT })
                    .press_scale(0.92)
                    .wear(&look)
                    .label(label)
                    .on_press(move |s: &mut UiState| {
                        if enabled {
                            s.host.command(settings(SettingsCmd::Step {
                                id: id.clone(),
                                delta,
                            }));
                        }
                    })
                    .child(
                        icons::glyph(icon, 13.0, if enabled { t.text } else { t.dim.alpha(0.5) })
                            .ink(&look),
                    ),
            )
        };
    row()
        .key(format!("setting-stepper-{}", d.id))
        .min_h(30.0)
        .px(2.0)
        .gap(2.0)
        .radius(8.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.bg)
        .border(1.0, t.hairline_strong)
        .child(button(
            format!("setting-dec-{}", d.id),
            "minus",
            "Decrease",
            -step,
            value > min,
        ))
        .child(
            text(v.config.get_setting_display(d.id))
                .key(format!("setting-value-{}", d.id))
                .font(TextStyle::new(12.5, 650.0).mono())
                .font_features([(*b"tnum", 1)])
                .color(t.text)
                .w(62.0)
                .align(Align::Center),
        )
        .child(button(
            format!("setting-inc-{}", d.id),
            "plus",
            "Increase",
            step,
            value < max,
        ))
}

fn choice(t: &Theme, v: &SettingsView, d: &SettingDescriptor, options: &[&str]) -> El {
    let current = current_str(v, d.id);
    let mut seg = row()
        .key(format!("setting-choice-{}", d.id))
        .gap(1.0)
        .padding(2.0)
        .radius(8.0)
        .shrink_by(0.0)
        .fill(t.bg)
        .border(1.0, t.hairline);
    for opt in options {
        let on = opt.eq_ignore_ascii_case(&current);
        let id = d.id.to_owned();
        let value = (*opt).to_owned();
        let look = t.look_on(Part::Button, on);
        seg = seg.child(motion::quick(
            el().key(format!("setting-choice-{}-{opt}", d.id))
                .tall(24.0, &look)
                .px(10.0)
                .radius(6.0)
                .center()
                .fill(if on {
                    t.accent_soft
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(if on { t.accent_soft } else { t.raised })
                .wear(&look)
                .label(*opt)
                .on_press(move |s: &mut UiState| {
                    s.host.command(settings(SettingsCmd::SetString {
                        id: id.clone(),
                        value: value.clone(),
                    }));
                })
                .child(
                    text(title_case(opt))
                        .font(look.font(TextStyle::new(11.5, if on { 650.0 } else { 500.0 })))
                        .color(if on { t.accent } else { t.muted })
                        .ink(&look),
                ),
        ));
    }
    seg
}

/// `helix` → `Helix`, `vscode` → `VS Code`.
fn title_case(s: &str) -> String {
    if s == "vscode" {
        return "VS Code".to_owned();
    }
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_uppercase().chain(chars).collect::<String>()
    })
}

/// A small `NF` / `Lig` badge.
fn tiny_badge(t: &Theme, label: &str, tone: Color) -> El {
    let look = t.look(Part::Badge, None);
    el().px(4.0)
        .tall(14.0, &look)
        .radius(3.5)
        .center()
        .shrink_by(0.0)
        .fill(tone.alpha(0.15))
        .wear(&look)
        .child(
            text(label.to_owned())
                .font(look.font(TextStyle::new(9.0, 750.0)))
                .color(tone)
                .ink(&look),
        )
}

fn font_picker(t: &Theme, v: &SettingsView, d: &SettingDescriptor, stacked: bool) -> El {
    let current = current_str(v, d.id);
    let auto = current.trim().is_empty()
        || current
            .trim()
            .eq_ignore_ascii_case(zeile_protocol::FONT_FAMILY_AUTO);
    let resolved = if d.id == "ui_font_family" {
        &v.resolved_ui
    } else {
        &v.resolved_mono
    };
    let mono = d.id != "ui_font_family";
    let chip = |key: String, label: String, value: String, on: bool, nf: bool, lig: bool| {
        let id = d.id.to_owned();
        let look = t.look_on(Part::Button, on);
        let mut c = row()
            .key(key)
            .tall(26.0, &look)
            .px(9.0)
            .gap(5.0)
            .radius(7.0)
            .center_y()
            .fill(if on { t.accent_soft } else { t.bg })
            .border(
                1.0,
                if on {
                    t.accent.alpha(0.6)
                } else {
                    t.hairline_strong
                },
            )
            .hover_border(t.accent.alpha(0.45))
            .press_scale(0.96)
            .wear(&look)
            .label(label.clone())
            .on_press(move |s: &mut UiState| {
                s.host.command(settings(SettingsCmd::SetString {
                    id: id.clone(),
                    value: value.clone(),
                }));
            })
            .child(
                text(label)
                    .font(look.font(TextStyle::new(11.5, if on { 650.0 } else { 500.0 })))
                    .color(if on { t.accent } else { t.text })
                    .ink(&look)
                    .max_w(200.0)
                    .truncate(),
            );
        if nf {
            c = c.child(tiny_badge(t, "NF", t.agent));
        }
        if lig {
            c = c.child(tiny_badge(t, "Lig", t.success));
        }
        motion::quick(c)
    };
    let mut chips = row()
        .key(format!("setting-fonts-{}", d.id))
        .w_full()
        .gap(6.0)
        .flex_wrap()
        .child(chip(
            format!("setting-font-{}-auto", d.id),
            if resolved.is_empty() {
                "Auto".to_owned()
            } else {
                format!("Auto · {resolved}")
            },
            zeile_protocol::FONT_FAMILY_AUTO.to_owned(),
            auto,
            false,
            false,
        ));
    let options = font_options(v, d.id);
    for (i, f) in options.iter().take(MAX_FONT_CHIPS).enumerate() {
        let on = !auto && f.family.eq_ignore_ascii_case(current.trim());
        chips = chips.child(chip(
            format!("setting-font-{}-{i}", d.id),
            f.family.clone(),
            f.family.clone(),
            on,
            f.is_nerd_font,
            mono && f.supports_ligatures,
        ));
    }
    let c = col()
        .key(format!("setting-fontpicker-{}", d.id))
        .shrink_by(0.0)
        .gap(6.0);
    let (mut c, chips) = if stacked {
        (c.w_full(), chips)
    } else {
        (c.w(340.0).items_end(), chips.justify_end())
    };
    c = c.child(chips);
    if options.len() > MAX_FONT_CHIPS {
        c = c.child(
            text(format!(
                "{} more installed · set any family in config.mr",
                options.len() - MAX_FONT_CHIPS
            ))
            .font(TextStyle::new(10.5, 450.0))
            .color(t.dim),
        );
    } else if options.is_empty() {
        c = c.child(
            text("Scanning installed fonts…")
                .font(TextStyle::new(10.5, 450.0))
                .color(t.dim),
        );
    }
    c
}

fn theme_control(t: &Theme, v: &SettingsView) -> El {
    let look = t.look(Part::Button, None);
    let swatches = [t.accent, t.success, t.agent, t.warning, t.caret];
    let mut dots = row().gap(3.0).center_y().shrink_by(0.0);
    for c in swatches {
        dots = dots.child(el().size(9.0, 9.0).radius(4.5).fill(c));
    }
    row()
        .key("setting-theme")
        .gap(8.0)
        .center_y()
        .shrink_by(0.0)
        .child(
            row()
                .key("setting-theme-chip")
                .h(28.0)
                .px(9.0)
                .gap(8.0)
                .radius(7.0)
                .center_y()
                .fill(t.bg)
                .border(1.0, t.hairline_strong)
                .child(dots)
                .child(
                    text(v.config.get_setting_display("theme"))
                        .font(TextStyle::new(12.0, 600.0))
                        .color(t.text)
                        .max_w(180.0)
                        .truncate(),
                ),
        )
        .child(motion::quick(
            row()
                .key("setting-theme-browse")
                .tall(28.0, &look)
                .px(10.0)
                .gap(6.0)
                .radius(7.0)
                .center_y()
                .fill(t.accent_soft)
                .border(1.0, t.accent.alpha(0.4))
                .press_scale(0.96)
                .wear(&look)
                .label("Browse themes")
                .on_press(|s: &mut UiState| {
                    s.host.command(settings(SettingsCmd::OpenThemePicker));
                })
                .child(icons::glyph("palette", 13.0, t.accent).ink(&look))
                .child(
                    text("Browse themes")
                        .font(look.font(TextStyle::new(12.0, 600.0)))
                        .color(t.accent)
                        .ink(&look),
                ),
        ))
}

fn text_control(t: &Theme, v: &SettingsView, d: &SettingDescriptor) -> El {
    let editing = v.editing_text_id.as_deref() == Some(d.id);
    let id = d.id.to_owned();
    let look = t.look(Part::Input, editing.then_some(PartState::Focused));
    let press = t.look(Part::Button, None).square();
    if editing {
        let caret = el()
            .w(1.5)
            .h(15.0)
            .radius(0.75)
            .shrink_by(0.0)
            .fill(t.caret);
        return row()
            .key(format!("setting-text-{}", d.id))
            .w(300.0)
            .shrink_by(0.0)
            .gap(6.0)
            .center_y()
            .child(
                row()
                    .key(format!("setting-field-{}", d.id))
                    .grow(1.0)
                    .min_w(0.0)
                    .tall(30.0, &look)
                    .px(10.0)
                    .radius(7.0)
                    .center_y()
                    .fill(t.bg)
                    .border(1.5, t.accent.alpha(0.7))
                    .wear(&look)
                    .child(
                        text(v.text_draft.clone())
                            .key(format!("setting-draft-{}", d.id))
                            .font(look.font(TextStyle::new(12.0, 500.0).mono()))
                            .color(t.text)
                            .ink(&look)
                            .min_w(0.0)
                            .truncate_head(),
                    )
                    .child(caret),
            )
            .child(motion::quick(
                el().key(format!("setting-text-save-{}", d.id))
                    .size(26.0, 26.0)
                    .radius(6.0)
                    .center()
                    .fill(t.accent_soft)
                    .wear(&press)
                    .label("Save")
                    .on_press(|s: &mut UiState| {
                        s.host.command(settings(SettingsCmd::CommitTextEdit))
                    })
                    .child(icons::glyph("check", 13.0, t.accent).ink(&press)),
            ))
            .child(motion::quick(
                el().key(format!("setting-text-cancel-{}", d.id))
                    .size(26.0, 26.0)
                    .radius(6.0)
                    .center()
                    .hover_fill(t.raised)
                    .wear(&press)
                    .label("Cancel")
                    .on_press(|s: &mut UiState| {
                        s.host.command(settings(SettingsCmd::CancelTextEdit))
                    })
                    .child(icons::glyph("x", 13.0, t.muted).ink(&press)),
            ));
    }
    let value = v.config.get_setting_display(d.id);
    let unset = value.is_empty() || value == "Not set";
    motion::quick(
        row()
            .key(format!("setting-text-{}", d.id))
            .w(300.0)
            .tall(30.0, &look)
            .px(10.0)
            .gap(8.0)
            .radius(7.0)
            .center_y()
            .shrink_by(0.0)
            .fill(t.bg)
            .border(1.0, t.hairline_strong)
            .hover_border(t.accent.alpha(0.45))
            .wear(&look)
            .label(format!("Edit {}", d.title))
            .on_press(move |s: &mut UiState| {
                s.host
                    .command(settings(SettingsCmd::BeginTextEdit(id.clone())));
            })
            .child(
                text(if unset { "Not set".to_owned() } else { value })
                    .font(look.font(TextStyle::new(12.0, 500.0).mono()))
                    .color(if unset { t.dim } else { t.text })
                    .ink(&look)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(icons::glyph("pencil", 12.0, t.dim)),
    )
}

// ----- Typography preview ------------------------------------------------------------------

/// Syntax colours for the typography sample, by byte range.
fn sample_spans(t: &Theme, sample: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut i = 0;
    let bytes = sample.as_bytes();
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'"' {
            let end = sample[i + 1..]
                .find('"')
                .map_or(sample.len(), |e| i + 1 + e + 1);
            spans.push(Span::new(i, end).color(t.string));
            i = end;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let end = sample[i..]
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .map_or(sample.len(), |e| i + e);
            let word = &sample[i..end];
            let tone = match word {
                "fn" | "let" | "pub" | "impl" | "match" | "if" | "else" | "return" => {
                    Some(t.keyword)
                }
                "str" | "bool" => Some(t.type_),
                w if w.starts_with(char::is_uppercase) => Some(t.type_),
                _ if sample[end..].starts_with('(') => Some(t.function),
                _ => None,
            };
            if let Some(c) = tone {
                spans.push(Span::new(i, end).color(c));
            }
            i = end;
        } else if b"-=!<>&|".contains(&c) {
            let end = sample[i..]
                .find(|ch: char| !"-=!<>&|".contains(ch))
                .map_or(sample.len(), |e| i + e);
            spans.push(Span::new(i, end).color(t.operator));
            i = end;
        } else {
            i += 1;
        }
    }
    spans
}

/// The live typography card: the real code font at the configured size and line height,
/// with ligatures as configured, and the Nerd Font glyph strip.
fn typography_preview(t: &Theme, v: &SettingsView) -> El {
    let c = &v.config;
    let size = c.clamped_font_size();
    let lh = size * c.clamped_line_height();
    let nerd = c.nerd_font && v.nerd_font_active;
    let family = if v.resolved_mono.is_empty() {
        crate::host::FALLBACK_MONO_FAMILY.to_owned()
    } else {
        v.resolved_mono.clone()
    };
    let badge = {
        let mut b = row()
            .key("settings-font-badge")
            .shrink_by(1.0)
            .clip_x()
            .h(22.0)
            .px(8.0)
            .gap(6.0)
            .radius(6.0)
            .center_y()
            .min_w(0.0)
            .fill(t.float)
            .border(1.0, t.hairline_strong)
            .child(
                text(family)
                    .font(TextStyle::new(11.0, 600.0).mono())
                    .color(t.text)
                    .min_w(0.0)
                    .max_w(240.0)
                    .truncate(),
            );
        if nerd {
            b = b.child(tiny_badge(t, "NF", t.agent));
        }
        b.child(
            text(if c.ligatures {
                "Ligatures ON"
            } else {
                "Ligatures OFF"
            })
            .key("settings-ligature-state")
            .font(TextStyle::new(10.5, 650.0))
            .color(if c.ligatures { t.success } else { t.dim })
            .shrink_by(0.0),
        )
    };
    // The font and its size stay together, on a line of their own where they have no room.
    let font = row()
        .min_w(0.0)
        .shrink_by(1.0)
        .gap(8.0)
        .center_y()
        .child(badge)
        .child(
            text(format!(
                "{}pt · {}%",
                size as u32,
                c.line_height_pct.clamp(115, 200)
            ))
            .key("settings-size-badge")
            .font(TextStyle::new(10.5, 600.0).mono())
            .color(t.muted)
            .shrink_by(0.0),
        );
    let header = row()
        .w_full()
        .min_h(42.0)
        .px(16.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(icons::glyph("typeface", 14.0, t.accent))
        .child(
            text("Live preview")
                .font(TextStyle::new(12.5, 650.0))
                .color(t.text)
                .shrink_by(0.0),
        )
        .child(el().grow(1.0))
        .child(font);
    let sample = crate::metrics::apply_code_ligatures(
        text(TYPE_SAMPLE)
            .key("settings-sample-code")
            .font(TextStyle::new(size, 400.0).mono().lh(lh)),
        TYPE_SAMPLE.len(),
        c.ligatures,
    )
    .color(t.text)
    .spans(sample_spans(t, TYPE_SAMPLE))
    .nowrap();
    let glyphs: El = if nerd {
        let tones = [t.warning, t.accent, t.info, t.success, t.agent];
        let mut strip = row()
            .key("settings-nerd-glyphs")
            .w_full()
            .flex_wrap()
            .gap(16.0)
            .center_y();
        for (i, (glyph, label)) in NERD_GLYPHS.iter().enumerate() {
            strip = strip.child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        // Nerd glyphs often draw wider than their advance; a fixed
                        // box keeps them clear of the label.
                        el().size((size + 4.0) * 1.5, size + 8.0).center().child(
                            text(glyph.to_string())
                                .font(TextStyle::new(size + 4.0, 400.0).mono())
                                .color(tones[i % tones.len()]),
                        ),
                    )
                    .child(text(*label).font(TextStyle::new(10.5, 500.0)).color(t.dim)),
            );
        }
        strip
    } else {
        row()
            .key("settings-nerd-hint")
            .gap(8.0)
            .center_y()
            .child(icons::glyph("info", 13.0, t.dim))
            .child(
                text(if c.nerd_font {
                    "No Nerd Font found. Install any Nerd Font (JetBrainsMono Nerd Font, for example) to draw file and Git icons in code."
                } else {
                    "Nerd Font glyphs are off."
                })
                .font(TextStyle::new(11.5, 450.0))
                .color(t.muted)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
            )
    };
    col()
        .key("settings-typography-preview")
        .w_full()
        .radius(12.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .clip_rounded(12.0)
        .child(header)
        .child(
            col()
                .w_full()
                .px(18.0)
                .py(16.0)
                .gap(14.0)
                .fill(t.bg)
                .child(
                    row()
                        .w_full()
                        .clip_x()
                        .clip_fade_x_edges(0.0, 24.0)
                        .child(sample),
                )
                .child(el().w_full().h(1.0).fill(t.hairline))
                .child(glyphs),
        )
}

// ----- Morrow source -----------------------------------------------------------------------

/// Morrow syntax colours for one source line, by byte range.
fn morrow_spans(t: &Theme, line: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let code_end = line.find("//").unwrap_or(line.len());
    if code_end < line.len() {
        spans.push(Span::new(code_end, line.len()).color(t.comment));
    }
    let code = &line[..code_end];
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'"' {
            let end = code[i + 1..]
                .find('"')
                .map_or(code.len(), |e| i + 1 + e + 1);
            spans.push(Span::new(i, end).color(t.string));
            i = end;
        } else if c.is_ascii_digit() {
            let end = code[i..]
                .find(|ch: char| !ch.is_ascii_digit())
                .map_or(code.len(), |e| i + e);
            spans.push(Span::new(i, end).color(t.number));
            i = end;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let end = code[i..]
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '.'))
                .map_or(code.len(), |e| i + e);
            let word = &code[i..end];
            let rest = code[end..].trim_start();
            let tone = match word {
                "let" | "fn" | "pub" | "import" | "export" | "return" | "if" | "else" | "match"
                | "use" | "mod" | "type" | "struct" | "enum" | "extern" => Some(t.keyword),
                "true" | "false" => Some(t.number),
                w if w.contains('.') || w.starts_with(char::is_uppercase) => Some(t.type_),
                _ if rest.starts_with(':') && !rest.starts_with("::") => Some(t.attribute),
                _ => None,
            };
            if let Some(c) = tone {
                spans.push(Span::new(i, end).color(c));
            }
            i = end;
        } else {
            i += 1;
        }
    }
    spans.sort_by_key(|s| s.start);
    spans
}

/// `rendered_mr` as numbered, highlighted mono lines.
fn source_code(t: &Theme, source: &str, key: &str, max_lines: usize) -> El {
    let mut lines = col().key(key.to_owned()).w_full().py(10.0);
    let total = source.lines().count();
    for (i, line) in source.lines().take(max_lines).enumerate() {
        let shown = if line.is_empty() { " " } else { line };
        lines = lines.child(
            row()
                .w_full()
                .h(19.0)
                .gap(12.0)
                .center_y()
                .child(
                    text((i + 1).to_string())
                        .font(TextStyle::new(10.5, 450.0).mono())
                        .color(t.dim)
                        .w(30.0)
                        .shrink_by(0.0)
                        .align(Align::End),
                )
                .child(
                    text(shown.to_owned())
                        .font(TextStyle::new(12.0, 400.0).mono())
                        .color(t.text)
                        .spans(if line.is_empty() {
                            Vec::new()
                        } else {
                            morrow_spans(t, line)
                        })
                        .shrink_by(0.0)
                        .nowrap(),
                ),
        );
    }
    if total > max_lines {
        lines = lines.child(
            text(format!("⋯ {} more lines", total - max_lines))
                .font(TextStyle::new(11.0, 500.0))
                .color(t.dim)
                .pl(42.0)
                .pt(4.0),
        );
    }
    lines
}

/// The bordered code block around [`source_code`].
fn source_block(t: &Theme, source: &str, key: &str, max_lines: usize) -> El {
    col()
        .w_full()
        .radius(10.0)
        .fill(t.bg)
        .border(1.0, t.hairline)
        .clip_rounded(10.0)
        .clip_x()
        .clip_fade_x_edges(0.0, 24.0)
        .child(source_code(t, source, key, max_lines))
}

fn open_source_button(t: &Theme, key: &'static str) -> El {
    bar_button(
        t,
        false,
        key,
        "arrow-up-right",
        "Open in Editor",
        Some("e"),
        true,
        settings(SettingsCmd::OpenConfigSource),
    )
}

/// The Morrow Source tab.
fn source_view(t: &Theme, v: &SettingsView) -> El {
    let path = if v.config_path.is_empty() {
        "config.mr".to_owned()
    } else {
        v.config_path.clone()
    };
    col()
        .key("settings-source")
        .w_full()
        .gap(12.0)
        .child(
            row()
                .w_full()
                .gap(9.0)
                .center_y()
                .child(icons::glyph("code", 15.0, t.accent))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text("config.mr")
                                .font(TextStyle::new(14.0, 700.0).mono())
                                .color(t.text),
                        )
                        .child(
                            text(format!(
                                "{path} · rendered from the live settings, verified by Morrow"
                            ))
                            .font(TextStyle::new(11.0, 450.0))
                            .color(t.dim)
                            .min_w(0.0)
                            .truncate_head(),
                        ),
                )
                .child(open_source_button(t, "settings-open-source")),
        )
        .child(source_block(
            t,
            &v.rendered_mr,
            "settings-source-code",
            MAX_SOURCE_LINES,
        ))
}

/// The collapsible `config.mr` card at the foot of the All tab.
fn source_card(s: &UiState, t: &Theme, v: &SettingsView) -> El {
    let open = s.settings_source_open;
    let lines = v.rendered_mr.lines().count();
    let header = row()
        .key("settings-source-card-header")
        .w_full()
        .min_h(40.0)
        .py(4.0)
        .px(14.0)
        .gap(8.0)
        .center_y()
        .wrap_for(&t.look(Part::Button, None))
        .label(if open {
            "Hide config.mr"
        } else {
            "Show config.mr"
        })
        .on_press(|s: &mut UiState| s.settings_source_open = !s.settings_source_open)
        .child(icons::glyph(
            if open {
                "chevron-down"
            } else {
                "chevron-right"
            },
            12.0,
            t.muted,
        ))
        .child(icons::glyph("code", 13.0, t.accent))
        .child(
            text("config.mr")
                .font(TextStyle::new(12.5, 650.0).mono())
                .color(t.text),
        )
        .child(
            text(format!("{lines} lines · live"))
                .font(TextStyle::new(11.0, 450.0))
                .color(t.dim)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(open_source_button(t, "settings-source-card-open"));
    let mut card = col()
        .key("settings-source-card")
        .w_full()
        .radius(12.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .clip_rounded(12.0)
        .child(header);
    if open {
        card = card.child(col().w_full().px(10.0).pb(10.0).child(source_block(
            t,
            &v.rendered_mr,
            "settings-source-card-code",
            FOOTER_SOURCE_LINES,
        )));
    }
    card
}

/// The live `config.mr` beside the canvas in wide windows.
fn source_column(t: &Theme, v: &SettingsView) -> El {
    col()
        .key("settings-source-column")
        .w(SOURCE_COL_W)
        .min_w(SOURCE_COL_W)
        .h_full()
        .shrink_by(0.0)
        .fill(t.chrome)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.hairline)
        .child(
            row()
                .w_full()
                .min_h(40.0)
                .py(4.0)
                .px(14.0)
                .gap(8.0)
                .center_y()
                .wrap_for(&t.look(Part::Button, None))
                .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
                .child(icons::glyph("code", 13.0, t.accent))
                .child(
                    text("config.mr")
                        .font(TextStyle::new(12.5, 650.0).mono())
                        .color(t.text),
                )
                .child(
                    text("live")
                        .font(TextStyle::new(10.5, 650.0))
                        .color(t.success)
                        .grow(1.0),
                )
                .child(open_source_button(t, "settings-source-column-open")),
        )
        .child(
            col()
                .key("settings-source-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(10.0)
                .scroll(ScrollSpec::default())
                .child(source_block(
                    t,
                    &v.rendered_mr,
                    "settings-source-column-code",
                    MAX_SOURCE_LINES,
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeile_protocol::EditorConfig;

    fn view() -> SettingsView {
        SettingsView {
            config: EditorConfig::default(),
            mono_fonts: vec![
                FontOption {
                    family: "JetBrainsMono Nerd Font".into(),
                    is_nerd_font: true,
                    supports_ligatures: true,
                },
                FontOption {
                    family: "Fira Code".into(),
                    is_nerd_font: false,
                    supports_ligatures: true,
                },
            ],
            ..SettingsView::default()
        }
    }

    fn cmd(v: &SettingsView, k: KeyInput) -> Option<SettingsCmd> {
        match settings_key(v, k) {
            Some(UiCommand::Settings(c)) => Some(c),
            _ => None,
        }
    }

    #[test]
    fn the_query_searches_every_category() {
        let mut v = view();
        assert_eq!(visible_settings(&v).len(), SETTINGS_CATALOG.len());
        v.tab = SettingsCategoryTab::Category(SettingCategory::Typography);
        assert!(
            visible_settings(&v)
                .iter()
                .all(|d| d.category == SettingCategory::Typography)
        );
        v.query = "LIGATURE".into();
        let ids: Vec<&str> = visible_settings(&v).iter().map(|d| d.id).collect();
        assert_eq!(ids, ["ligatures"]);
        v.query = "font size".into();
        assert!(visible_settings(&v).iter().any(|d| d.id == "font_size"));
        v.query = "zzz-nothing".into();
        assert!(visible_settings(&v).is_empty());
        v.query.clear();
        v.tab = SettingsCategoryTab::MorrowSource;
        assert!(visible_settings(&v).is_empty());
    }

    #[test]
    fn typing_searches_and_arrows_walk_the_settings() {
        let mut v = view();
        assert_eq!(
            cmd(&v, KeyInput::char('l')),
            Some(SettingsCmd::QueryInput("l".into())),
            "letters search instead of acting"
        );
        v.query = "lig".into();
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Backspace)),
            Some(SettingsCmd::QueryInput("li".into()))
        );
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Escape)),
            Some(SettingsCmd::QueryInput(String::new())),
            "escape clears the query first"
        );
        v.query = "ligatures".into();
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Down)),
            Some(SettingsCmd::FocusSetting(Some("ligatures".into())))
        );
        v.query.clear();
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Escape)),
            Some(SettingsCmd::Close)
        );
        assert_eq!(
            cmd(&v, KeyInput::ctrl('e')),
            Some(SettingsCmd::OpenConfigSource)
        );
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Tab)),
            Some(SettingsCmd::SetTab(SettingsCategoryTab::Category(
                SettingCategory::Appearance
            )))
        );
    }

    #[test]
    fn list_keys_toggle_step_and_cycle() {
        let mut v = view();
        v.focused_setting_id = Some("ligatures".into());
        assert_eq!(
            cmd(&v, KeyInput::char(' ')),
            Some(SettingsCmd::Toggle("ligatures".into()))
        );
        assert_eq!(cmd(&v, KeyInput::char('l')), None, "already on");
        assert_eq!(
            cmd(&v, KeyInput::char('h')),
            Some(SettingsCmd::Toggle("ligatures".into()))
        );
        assert_eq!(
            cmd(&v, KeyInput::char('e')),
            Some(SettingsCmd::OpenConfigSource)
        );
        v.focused_setting_id = Some("font_size".into());
        assert_eq!(
            cmd(&v, KeyInput::char('+')),
            Some(SettingsCmd::Step {
                id: "font_size".into(),
                delta: 1
            })
        );
        v.focused_setting_id = Some("line_height_pct".into());
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Left)),
            Some(SettingsCmd::Step {
                id: "line_height_pct".into(),
                delta: -5
            })
        );
        v.focused_setting_id = Some("keymap".into());
        assert_eq!(
            cmd(&v, KeyInput::char('l')),
            Some(SettingsCmd::SetString {
                id: "keymap".into(),
                value: "neovim".into()
            })
        );
        v.focused_setting_id = Some("font_family".into());
        assert_eq!(
            cmd(&v, KeyInput::char('l')),
            Some(SettingsCmd::SetString {
                id: "font_family".into(),
                value: "JetBrainsMono Nerd Font".into()
            })
        );
        v.focused_setting_id = Some("agent_command".into());
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Enter)),
            Some(SettingsCmd::BeginTextEdit("agent_command".into()))
        );
        v.focused_setting_id = Some("theme".into());
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Enter)),
            Some(SettingsCmd::OpenThemePicker)
        );
        let first = visible_settings(&v)[0].id;
        v.focused_setting_id = Some(first.into());
        assert_eq!(
            cmd(&v, KeyInput::char('k')),
            Some(SettingsCmd::FocusSetting(None)),
            "up from the first setting returns to the search box"
        );
    }

    #[test]
    fn text_edits_type_into_the_draft() {
        let mut v = view();
        v.editing_text_id = Some("agent_command".into());
        v.text_draft = "claud".into();
        assert_eq!(
            cmd(&v, KeyInput::char('e')),
            Some(SettingsCmd::TextDraftInput("claude".into()))
        );
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Enter)),
            Some(SettingsCmd::CommitTextEdit)
        );
        assert_eq!(
            cmd(&v, KeyInput::new(LogicalKey::Escape)),
            Some(SettingsCmd::CancelTextEdit)
        );
    }

    #[test]
    fn sample_and_source_spans_stay_on_char_boundaries() {
        let t = crate::theme::Theme::from_palette(&crate::theme::ThemePalette::dark());
        for s in sample_spans(&t, TYPE_SAMPLE) {
            assert!(s.start < s.end && s.end as usize <= TYPE_SAMPLE.len());
        }
        let src = zeile_protocol::render_config_mr(&EditorConfig::default());
        for line in src.lines() {
            for s in morrow_spans(&t, line) {
                let (a, b) = (s.start as usize, s.end as usize);
                assert!(a <= b && b <= line.len(), "{line}");
                assert!(line.is_char_boundary(a) && line.is_char_boundary(b));
            }
        }
        assert_eq!(title_case("helix"), "Helix");
        assert_eq!(title_case("vscode"), "VS Code");
        assert_eq!(title_case("zed"), "Zed");
        assert_eq!(
            cycle(["a", "b"].into_iter(), "b", true).as_deref(),
            Some("a")
        );
        assert_eq!(
            cycle(["a", "b"].into_iter(), "x", false).as_deref(),
            Some("a")
        );
    }
}
