//! Frosted toasts in the bottom-right corner, from [`EditorHost::toasts`](crate::EditorHost::toasts).

use rune::tok::TextStyle;
use rune::{El, col, el, row, text};
use zeile_core::CommandId;
use zeile_protocol::{Part, PopupData, PopupItem, UiToast};

use crate::asked;
use crate::host::{ToastButton, UiCommand};
use crate::icons;
use crate::metrics::Bars;
use crate::motion;
use crate::popup::{Ink, Popup, document, drawn};
use crate::state::UiState;
use crate::theme::Theme;

/// Toasts beyond this many wait their turn.
const MAX_SHOWN: usize = 4;
pub(crate) const TOAST_W: f32 = 340.0;

/// The stack, newest at the bottom, or `None` with nothing to say.
/// `lift` raises it over whatever floats in the same corner. `last` stands under the toasts,
/// where it stays put while they come and go.
pub(crate) fn toast_stack(s: &UiState, t: &Theme, lift: f32, last: Option<El>) -> Option<El> {
    let toasts = s.host.toasts();
    if toasts.is_empty() && last.is_none() {
        return None;
    }
    let skip = toasts.len().saturating_sub(MAX_SHOWN);
    let plain = s.plain_theme();
    let mut stack = col().key("toasts").w(width(s, t)).gap(8.0).items_end();
    for (i, toast) in toasts.iter().enumerate().skip(skip) {
        let card = if is_ours(toast) {
            native_card(s, &plain, i, toast).w(card_width(&plain))
        } else {
            toast_card(s, t, i, toast)
        };
        stack = stack.child(card);
    }
    stack = stack.children(last);
    Some(
        col()
            .key("toast-dock")
            .pin(
                None,
                None,
                Some(16.0),
                Some((Bars::of(t, false).status + 14.0).max(lift + 10.0)),
            )
            .child(stack),
    )
}

/// How wide the stack is.
pub(crate) fn width(s: &UiState, t: &Theme) -> f32 {
    let styled = card_width(t);
    if s.host.toasts().iter().any(is_ours) {
        return styled.max(card_width(&s.plain_theme()));
    }
    styled
}

fn card_width(t: &Theme) -> f32 {
    t.part(Part::Toast).width.map_or(TOAST_W, f32::from)
}

/// Whether no plugin and no style has a say in `toast`, because its button can lose work or
/// is one of the ways out. One whose command Zeile cannot tell here counts too.
fn is_ours(toast: &UiToast) -> bool {
    let cmd = command_text(&toast.action_cmd);
    if cmd.is_empty() || cmd.starts_with("plugin.") {
        return false;
    }
    CommandId::from_name(cmd).is_none_or(|c| c.is_sealed() || c.can_lose_work())
}

fn command_text(cmd: &str) -> &str {
    cmd.trim().trim_start_matches(':').trim()
}

/// Icon and tone of a severity (`info`, `success`, `warning`, `error`).
fn severity(t: &Theme, s: &str) -> (&'static str, rune::Color) {
    match s {
        "success" => ("circle-check", t.success),
        "warning" => ("alert", t.warning),
        "error" => ("circle-x", t.error),
        _ => ("info", t.accent),
    }
}

fn toast_card(s: &UiState, t: &Theme, i: usize, toast: &UiToast) -> El {
    if let Some(doc) = drawn(s, "toasts", || popup_data(s, i, toast)) {
        let body = document(s, t, "toasts", i, &doc, 240.0).grow(1.0);
        return card(t, i).child(body).child(close(t, i));
    }
    native_card(s, t, i, toast)
}

/// What the button of the toast at `index` really does, or `None` without one.
pub(crate) fn action_name(s: &UiState, index: usize) -> Option<String> {
    let toast = s.host.toasts().get(index)?;
    (!toast.action_cmd.is_empty()).then(|| button_label(toast, &s.host.toast_button(index)))
}

/// The same name with the plugin whose action it is, as in the context menu.
pub(crate) fn full_name(s: &UiState, index: usize) -> Option<String> {
    let name = action_name(s, index)?;
    let command = CommandId::from_name(command_text(&s.host.toasts()[index].action_cmd));
    let plain = |text: &str| crate::live::plain(text, usize::MAX);
    Some(match command {
        Some(CommandId::PluginCommand { plugin, action }) => {
            format!("{}: {}", plain(&plugin), plain(&action))
        }
        _ => name,
    })
}

/// The notice whose button, drawn by a plugin, the person clicked once.
pub(crate) fn asked_notice(s: &UiState) -> Option<(usize, asked::Deed)> {
    if !s.host.draws_popup("toasts") {
        return None;
    }
    let ours = |i: &usize| is_ours(&s.host.toasts()[*i]);
    (0..s.host.toasts().len())
        .filter(|i| !ours(i))
        .filter_map(|i| Some((i, asked::deed(s, asked::NOTICES, i)?)))
        .find(|(_, deed)| asked::is_asked(s, deed))
}

fn native_card(s: &UiState, t: &Theme, i: usize, toast: &UiToast) -> El {
    let (icon_name, tone) = severity(t, &toast.severity);
    let ink = Ink::card(t, Part::Toast, 12.5);
    let mut body = col().grow(1.0).min_w(0.0).gap(3.0).child(
        ink.label(
            text(toast.title.clone()),
            TextStyle::new(12.5, 600.0),
            t.text,
        )
        .min_w(0.0)
        .wrap(),
    );
    if !toast.detail.is_empty() {
        body = body.child(
            ink.detail(
                t,
                toast.detail.clone(),
                TextStyle::new(11.5, 450.0),
                t.muted,
                false,
            )
            .min_w(0.0)
            .wrap(),
        );
    }
    if !toast.action_cmd.is_empty() {
        let button = s.host.toast_button(i);
        let id = button.id;
        body = body.child(
            el().key(format!("toast-{i}-action"))
                .mt(4.0)
                .px(9.0)
                .py(3.0)
                .radius(6.0)
                .fill(t.raised)
                .border(1.0, t.hairline_strong)
                .hover_fill(t.float)
                .on_press(move |s: &mut UiState| {
                    s.host.command(UiCommand::ToastAction(id));
                })
                .child(
                    text(button_label(toast, &button))
                        .font(TextStyle::new(11.5, 600.0))
                        .color(t.text)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    card(t, i)
        .child(el().mt(1.0).child(icons::glyph(icon_name, 15.0, tone)))
        .child(body)
        .child(close(t, i))
}

/// A notice as a popup gets it. Its action, if it has one, is the only row.
fn popup_data(s: &UiState, i: usize, toast: &UiToast) -> PopupData {
    let action = (!toast.action_cmd.is_empty()).then(|| PopupItem {
        label: button_label(toast, &s.host.toast_button(i)),
        kind: "action".into(),
        ..PopupItem::default()
    });
    let items = Vec::from_iter(action);
    PopupData {
        title: toast.title.clone(),
        query: toast.severity.clone(),
        text: toast.detail.clone(),
        selected: -1,
        total: items.len(),
        items,
        ..PopupData::default()
    }
}

fn card(t: &Theme, i: usize) -> El {
    motion::pop_in(
        row()
            .key(format!("toast-{i}"))
            .w_full()
            .px(12.0)
            .py(10.0)
            .gap(10.0)
            .items_start()
            .radius(10.0)
            .fill(t.float.alpha(0.86))
            .backdrop_blur(20.0)
            .border(1.0, t.hairline_strong)
            .shadow(10.0, 28.0, t.shadow),
    )
    .card_look(t, Part::Toast, motion::POP)
}

/// The button that takes a notice away. It is the editor's, also on one a plugin draws.
fn close(t: &Theme, i: usize) -> El {
    el().key(format!("toast-{i}-close"))
        .size(18.0, 18.0)
        .radius(5.0)
        .center()
        .hover_fill(t.raised)
        .label("Dismiss")
        .on_press(move |s: &mut UiState| s.host.command(UiCommand::DismissToast(i)))
        .child(icons::glyph("x", 12.0, t.dim))
}

/// What the button of `toast` does, by name. One that throws something away says what.
fn button_label(toast: &UiToast, button: &ToastButton) -> String {
    let command = CommandId::from_name(command_text(&toast.action_cmd));
    match (command, button.about.as_str()) {
        (Some(CommandId::CloseBufferForce), "") => "Discard changes".to_owned(),
        (Some(CommandId::CloseBufferForce), about) => format!("Discard changes to {about}"),
        _ => action_label(&toast.action_cmd),
    }
}

/// A readable button label for a toast's command: `open_wrapped` -> `Open wrapped`. Of the
/// name, only what says nothing about the action is left out.
fn action_label(cmd: &str) -> String {
    if cmd == "live keep look" {
        return "Keep the look".to_owned();
    }
    let name = match CommandId::from_name(command_text(cmd)) {
        Some(CommandId::PluginCommand { plugin, action }) => {
            let own = action.strip_prefix(&*plugin);
            let own = own.and_then(|rest| rest.strip_prefix([':', '.']));
            own.unwrap_or(&action).to_owned()
        }
        _ => cmd.strip_prefix("editor:").unwrap_or(cmd).to_owned(),
    };
    let words = name.replace(['_', '-'], " ");
    let mut chars = words.trim().chars();
    chars.next().map_or_else(
        || "Open".to_owned(),
        |c| c.to_uppercase().chain(chars).collect(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn action_labels_read_as_words() {
        assert_eq!(super::action_label("open_wrapped"), "Open wrapped");
        assert_eq!(super::action_label("editor:reload-config"), "Reload config");
        assert_eq!(super::action_label("live keep look"), "Keep the look");
        assert_eq!(super::action_label(""), "Open");
        for (cmd, label) in [
            ("plugin_command:board:refresh_all", "Refresh all"),
            ("plugin_command:board:board.refresh", "Refresh"),
            ("plugin_command:board:delete_all.keep", "Delete all.keep"),
        ] {
            assert_eq!(super::action_label(cmd), label);
        }
    }
}
