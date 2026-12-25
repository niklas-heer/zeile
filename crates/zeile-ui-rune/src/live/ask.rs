//! The Ask field: one line to say what should change.
//!
//! It opens over the text, takes keys only while it has focus, and gives focus back to
//! where it came from. A leading `=` evaluates Morrow instead and answers in place.

use rune::tok::TextStyle;
use rune::{Cx, El, Ime, Key, KeyEvent, TextEdit, Tx, col, el, row, text};

use super::{Anchor, LiveCmd, bar, mark, plain, send};
use crate::chrome::keycap;
use crate::motion;
use crate::state::UiState;
use crate::theme::Theme;

const FIELD: &str = "live-ask-field";
const WIDTH: f32 = 560.0;
/// Longest wish or expression, in characters.
const MAX_CHARS: usize = 2000;
/// Longest wait for focus to reach the field.
const SETTLE_SECS: f64 = 0.4;

#[derive(Default)]
pub(super) struct Ask {
    pub open: bool,
    edit: TextEdit,
    /// Set while focus is on its way, to when it was asked for. Keys typed in between
    /// belong to the field too.
    settling: Option<f64>,
    /// What had focus before, or `None` for the document.
    return_to: Option<String>,
    /// The expression last evaluated here.
    evaluated: Option<String>,
}

pub(super) fn open(s: &mut UiState, tx: &mut Tx) {
    s.inspect.stop();
    s.guide = Default::default();
    s.surface_menu = None;
    s.live.card = None;
    let ask = &mut s.live.ask;
    if !ask.open {
        ask.return_to = tx.focused().map(str::to_owned);
        ask.open = true;
        ask.evaluated = None;
        // A draft left behind is still there, and typing replaces it.
        let len = ask.edit.text.len();
        ask.edit.set_selection(0, len);
    }
    ask.settling = Some(tx.clock());
    tx.focus_when_shown(FIELD, false);
}

/// Closes the field and puts focus back where it was.
fn close(s: &mut UiState, tx: &mut Tx) {
    let ask = &mut s.live.ask;
    ask.open = false;
    ask.settling = None;
    match ask.return_to.take() {
        Some(key) => tx.focus(key, true),
        None => tx.blur(),
    }
}

pub(super) fn toggle(s: &mut UiState, tx: &mut Tx) {
    if s.live.ask.open {
        close(s, tx);
    } else {
        open(s, tx);
    }
}

/// The expression after a leading `=`.
fn expression(text: &str) -> Option<&str> {
    text.trim_start().strip_prefix('=').map(str::trim)
}

fn submit(s: &mut UiState, tx: &mut Tx) {
    let draft = s.live.ask.edit.text.clone();
    if let Some(expr) = expression(&draft) {
        if !expr.is_empty() {
            s.live.ask.evaluated = Some(expr.to_owned());
            send(s, LiveCmd::Eval(expr.to_owned()));
        }
        return;
    }
    let wish = draft.trim();
    if !wish.is_empty() {
        send(s, LiveCmd::Ask(wish.to_owned()));
        s.live.ask.edit = TextEdit::new("");
    }
    close(s, tx);
}

pub(super) fn on_key(s: &mut UiState, ev: &KeyEvent, tx: &mut Tx) -> Option<bool> {
    if !s.live.ask.open {
        return None;
    }
    let focused = tx.focus_within(FIELD);
    if !focused && s.live.ask.settling.is_none() {
        return None;
    }
    match &ev.key {
        Key::Escape => close(s, tx),
        // One field: there is nowhere to go.
        Key::Tab => {}
        _ if focused => return Some(false),
        Key::Text(typed) if !ev.mods.cmd && !ev.mods.logo => s.live.ask.edit.insert(typed),
        _ => {}
    }
    Some(true)
}

pub(super) fn on_ime(s: &mut UiState, ev: &Ime, tx: &mut Tx) -> Option<bool> {
    if !s.live.ask.open {
        return None;
    }
    if tx.focus_within(FIELD) {
        return Some(false);
    }
    s.live.ask.settling?;
    if let Ime::Commit(typed) = ev {
        s.live.ask.edit.insert(typed);
    }
    Some(true)
}

pub(super) fn poll(s: &mut UiState, now: f64, tx: &mut Tx) -> bool {
    let Some(since) = s.live.ask.settling else {
        return false;
    };
    if tx.focus_within(FIELD) {
        s.live.ask.settling = None;
        return false;
    }
    if now - since > SETTLE_SECS {
        // Something else kept focus. Keys must not vanish into a field nobody is in.
        s.live.ask.settling = None;
        s.live.ask.open = false;
        return true;
    }
    tx.wake_after(std::time::Duration::from_millis(50));
    false
}

pub(super) fn field(s: &UiState, t: &Theme, cx: &Cx<UiState>) -> Option<El> {
    let ask = &s.live.ask;
    if !ask.open {
        return None;
    }
    let live = s.host.live()?;
    let a: Anchor = super::anchor(s, cx);
    let window_w = cx.window_size().0;
    let width = WIDTH.min(window_w - 24.0);
    let expr = expression(&ask.edit.text);
    let mut style = TextStyle::new(13.5, 450.0);
    if expr.is_some() {
        style = style.mono();
    }
    let input = rune::text_input(&ask.edit, style)
        .key(FIELD)
        .single_line()
        .max_len(MAX_CHARS)
        .placeholder("Change Zeile…", t.dim)
        .caret(t.caret, t.selection)
        .color(t.text)
        .no_focus_ring()
        .label("Change Zeile")
        .on_edit(rune::edit_access(|s: &mut UiState| &mut s.live.ask.edit))
        .on_submit(submit)
        .on_focus_change(|s: &mut UiState, focused, _: &mut Tx| {
            if focused {
                s.live.ask.settling = None;
            } else if s.live.ask.settling.is_none() {
                // Focus moved on, so nothing is owed to where it came from.
                s.live.ask.open = false;
                s.live.ask.return_to = None;
            }
        })
        .grow(1.0)
        .min_w(0.0);
    let to = live.clients.first().map(|c| plain(&c.name, 24));
    let hint = if expr.is_some() || width < 420.0 {
        None
    } else if ask.edit.text.is_empty() {
        Some("= evaluates Morrow".to_owned())
    } else {
        to.filter(|n| !n.is_empty()).map(|n| format!("to {n}"))
    };
    let line = row()
        .w_full()
        .h(26.0)
        .gap(9.0)
        .center_y()
        .child(
            el().size(20.0, 20.0)
                .radius(10.0)
                .center()
                .shrink_by(0.0)
                .fill(t.agent)
                .child(mark::bolt(11.0, t.on_agent)),
        )
        .child(input)
        .children(hint.map(|h| {
            text(h)
                .key("live-ask-hint")
                .font(TextStyle::new(11.5, 450.0))
                .color(t.dim)
                .shrink_by(0.0)
                .nowrap()
        }))
        .child(keycap(
            t,
            if ask.edit.text.trim().is_empty() {
                "esc"
            } else {
                "enter"
            },
        ));
    let card = col()
        .key("live-ask")
        .w(width)
        .px(12.0)
        .py(9.0)
        .gap(7.0)
        .radius(14.0)
        .fill(t.float.alpha(0.94))
        .backdrop_blur(22.0)
        .border(1.0, t.agent.alpha(0.55))
        .shadow(18.0, 44.0, t.shadow)
        .shadow(1.0, 3.0, t.shadow)
        .on_background_press(|_: &mut UiState| {})
        .child(line)
        .children(expr.map(|e| answer(s, t, e)));
    let lift = bar::height(s) + 10.0;
    Some(super::floating(
        "live-ask-dock",
        &a,
        lift,
        window_w,
        motion::morph_in(card),
    ))
}

/// The line under an expression: how to run it, that it runs, or what came back.
fn answer(s: &UiState, t: &Theme, expr: &str) -> El {
    let ran = s.live.ask.evaluated.as_deref() == Some(expr) && !expr.is_empty();
    let result = s
        .host
        .live()
        .and_then(|l| l.eval.as_ref())
        .filter(|e| ran && e.expression == expr)
        .and_then(|e| e.result.as_ref());
    let (shown, color, mono) = match result {
        Some(Ok(value)) => (plain(value, 2000), t.text, true),
        Some(Err(error)) => (plain(error, 2000), t.error, false),
        None if ran => ("Running…".to_owned(), t.muted, false),
        None => ("Enter evaluates this in Morrow".to_owned(), t.dim, false),
    };
    let style = TextStyle::new(12.5, 450.0);
    row()
        .key("live-ask-answer")
        .w_full()
        .pl(29.0)
        .gap(7.0)
        .items_start()
        .child(
            text("→")
                .font(TextStyle::new(12.5, 600.0))
                .color(if result.is_some() { color } else { t.dim })
                .shrink_by(0.0),
        )
        .child(
            text(shown)
                .key("live-ask-result")
                .font(if mono { style.mono() } else { style })
                .color(color)
                .grow(1.0)
                .min_w(0.0)
                .max_h(88.0)
                .wrap()
                .live_region(rune::LiveRegion::Polite),
        )
}
