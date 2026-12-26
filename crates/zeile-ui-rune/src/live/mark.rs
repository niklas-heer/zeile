//! The mark that sets a live change apart from Zeile's own controls.

use rune::tok::TextStyle;
use rune::{El, Icon, col, icon, row, text};
use zeile_protocol::live::{LIVE_PREFIX, is_live_plugin};

use super::plain;
use crate::state::UiState;
use crate::theme::Theme;

/// Not in the icon table plugins draw from, so no plugin can wear it or go without it.
static BOLT: Icon = Icon {
    name: "zeile-live-bolt",
    view: 24.0,
    body: r#"<path fill="currentColor" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" d="M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z"/>"#,
};

/// The bolt in `color`.
pub(super) fn bolt(size: f32, color: rune::Color) -> El {
    icon(&BOLT, size).color(color).shrink_by(0.0)
}

/// The mark, for a control of `plugin` when that is a live module.
pub(crate) fn mark(t: &Theme, plugin: &str, size: f32) -> Option<El> {
    is_live_plugin(plugin).then(|| bolt(size, t.agent))
}

/// What a person calls the module: `live_word_count` is `word count`.
pub(super) fn module_name(plugin: &str) -> String {
    plain(
        &plugin
            .strip_prefix(LIVE_PREFIX)
            .unwrap_or(plugin)
            .replace('_', " "),
        40,
    )
}

/// How a dock is titled: a live panel by its own title, others by their plugin name.
pub(crate) fn panel_name(plugin: &str, title: &str) -> String {
    if !is_live_plugin(plugin) {
        return plugin.to_owned();
    }
    let title = plain(title, 40);
    if title.is_empty() {
        module_name(plugin)
    } else {
        title
    }
}

/// How tooltips and accessible names call the owner of a control.
pub(crate) fn origin(plugin: &str) -> Option<String> {
    is_live_plugin(plugin).then(|| format!("Live change “{}”", module_name(plugin)))
}

/// The line above a live panel: the mark, the module, and who made it.
pub(crate) fn byline(s: &UiState, t: &Theme, plugin: &str) -> Option<El> {
    let mark = mark(t, plugin, 11.0)?;
    let name = module_name(plugin);
    let author = s
        .host
        .live()
        .and_then(|l| l.author(plugin))
        .map(|a| plain(a, 24))
        .filter(|a| !a.is_empty());
    let label = author.as_ref().map_or_else(
        || format!("Live change: {name}"),
        |a| format!("Live change: {name}, by {a}"),
    );
    Some(
        row()
            .key(format!("live-byline-{plugin}"))
            .w_full()
            .h(16.0)
            .gap(5.0)
            .center_y()
            .shrink_by(0.0)
            .min_w(0.0)
            .label(label)
            .child(mark)
            .child(
                text(name)
                    .font(TextStyle::new(11.0, 650.0))
                    .color(t.agent)
                    .min_w(0.0)
                    .truncate(),
            )
            .children(author.map(|a| {
                text(format!("by {a}"))
                    .font(TextStyle::new(11.0, 450.0))
                    .color(t.muted)
                    .min_w(0.0)
                    .truncate()
            })),
    )
}

/// `panel` under its [`byline`] when it belongs to a live module, else unchanged.
pub(crate) fn attributed(s: &UiState, t: &Theme, plugin: &str, panel: El) -> El {
    match byline(s, t, plugin) {
        Some(line) => col().w_full().min_w(0.0).gap(8.0).child(line).child(panel),
        None => panel,
    }
}
