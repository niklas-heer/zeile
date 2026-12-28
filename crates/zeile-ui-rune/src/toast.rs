//! Frosted toasts in the bottom-right corner, from [`EditorHost::toasts`](crate::EditorHost::toasts).

use rune::tok::TextStyle;
use rune::{El, col, el, row, text};
use zeile_protocol::UiToast;

use crate::host::UiCommand;
use crate::icons;
use crate::metrics::STATUS_H;
use crate::motion;
use crate::state::UiState;
use crate::theme::Theme;

/// Toasts beyond this many wait their turn.
const MAX_SHOWN: usize = 4;
pub(crate) const TOAST_W: f32 = 340.0;

/// The stack, newest at the bottom, or `None` with nothing to say.
/// `lift` raises it over whatever floats in the same corner. `last` stands under the toasts,
/// where it stays put while they come and go.
pub(crate) fn toast_stack(
    t: &Theme,
    toasts: &[UiToast],
    lift: f32,
    last: Option<El>,
) -> Option<El> {
    if toasts.is_empty() && last.is_none() {
        return None;
    }
    let skip = toasts.len().saturating_sub(MAX_SHOWN);
    let mut stack = col().key("toasts").w(TOAST_W).gap(8.0).items_end();
    for (i, toast) in toasts.iter().enumerate().skip(skip) {
        stack = stack.child(toast_card(t, i, toast));
    }
    stack = stack.children(last);
    Some(
        col()
            .key("toast-dock")
            .pin(
                None,
                None,
                Some(16.0),
                Some((STATUS_H + 14.0).max(lift + 10.0)),
            )
            .child(stack),
    )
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

fn toast_card(t: &Theme, i: usize, toast: &UiToast) -> El {
    let (icon_name, tone) = severity(t, &toast.severity);
    let mut body = col().grow(1.0).min_w(0.0).gap(3.0).child(
        text(toast.title.clone())
            .font(TextStyle::new(12.5, 600.0))
            .color(t.text)
            .min_w(0.0)
            .wrap(),
    );
    if !toast.detail.is_empty() {
        body = body.child(
            text(toast.detail.clone())
                .font(TextStyle::new(11.5, 450.0))
                .color(t.muted)
                .min_w(0.0)
                .wrap(),
        );
    }
    if !toast.action_cmd.is_empty() {
        let cmd = toast.action_cmd.clone();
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
                    s.host.command(UiCommand::ToastAction(cmd.clone()));
                })
                .child(
                    text(action_label(&toast.action_cmd))
                        .font(TextStyle::new(11.5, 600.0))
                        .color(t.text),
                ),
        );
    }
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
            .shadow(10.0, 28.0, t.shadow)
            .child(el().mt(1.0).child(icons::glyph(icon_name, 15.0, tone)))
            .child(body)
            .child(
                el().key(format!("toast-{i}-close"))
                    .size(18.0, 18.0)
                    .radius(5.0)
                    .center()
                    .hover_fill(t.raised)
                    .label("Dismiss")
                    .on_press(move |s: &mut UiState| s.host.command(UiCommand::DismissToast(i)))
                    .child(icons::glyph("x", 12.0, t.dim)),
            ),
    )
}

/// A readable button label for a toast's command: `open_wrapped` -> `Open wrapped`.
fn action_label(cmd: &str) -> String {
    if cmd == "live keep look" {
        return "Keep the look".to_owned();
    }
    let last = cmd.rsplit([':', '.']).next().unwrap_or(cmd);
    let words = last.replace(['_', '-'], " ");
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
    }
}
