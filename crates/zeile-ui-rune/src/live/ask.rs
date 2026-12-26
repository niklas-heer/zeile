//! The Ask field: one line to say what should change.
//!
//! It opens over the text, takes keys only while it has focus, and gives focus back to
//! where it came from. A leading `=` evaluates Morrow instead and answers in place.
//!
//! Pointing at something in inspect mode puts a reference to it into the field, as a chip
//! that goes along with the wish.

use rune::tok::TextStyle;
use rune::{Cx, El, Ime, Key, KeyEvent, TextEdit, Tx, col, el, row, text};

use zeile_protocol::live::is_live_plugin;

use super::place::{self, floating};
use super::{LiveCmd, bar, mark, plain, send};
use crate::chrome::{keycap, keycaps};
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::theme::Theme;

pub(super) const FIELD: &str = "live-ask-field";
pub(super) const WIDTH: f32 = 560.0;
/// Gap between the bar and the field.
const LIFT: f32 = 10.0;
/// Room the field takes next to the bar, with an answer of one line.
pub(super) const HEIGHT: f32 = LIFT + 74.0;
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
    /// What the person pointed at.
    about: Option<Reference>,
    /// Inspect mode is on to choose [`Self::about`]. The field is away until then.
    pointing: bool,
    sent: Option<Sent>,
}

/// A wish on its way, until the host has said whether it reached an agent.
struct Sent {
    draft: String,
    about: Option<Reference>,
    /// [`LiveUi::refused_asks`](super::LiveUi::refused_asks) before it left.
    refused: u64,
}

/// An element of the window, by the names inspect mode gives it.
struct Reference {
    target: String,
    node: String,
}

impl Reference {
    /// Plugins choose their node ids, and these end up in a request to an agent.
    fn new(target: &str, node: &str) -> Self {
        let clean = |s: &str| plain(&s.replace('`', ""), 80);
        Self {
            target: clean(target),
            node: clean(node),
        }
    }

    fn plugin(&self) -> Option<&str> {
        self.target.strip_prefix("plugin:")
    }

    fn label(&self) -> String {
        let owner = match self.plugin() {
            Some(plugin) => mark::module_name(plugin),
            None => self.target.replace('_', " "),
        };
        format!("{owner} · {}", self.node)
    }

    /// The reference in words, for the agent.
    fn sentence(&self) -> String {
        match self.plugin() {
            Some(plugin) => format!(
                "This is about the node `{}` of the plugin `{plugin}`.",
                self.node
            ),
            None => format!(
                "This is about the element `{}` in Zeile's `{}`.",
                self.node, self.target
            ),
        }
    }
}

impl Ask {
    /// The caret is before the first letter, with nothing selected.
    fn at_start(&self) -> bool {
        self.edit.anchor == 0 && self.edit.focus == 0
    }
}

pub(super) fn open(s: &mut UiState, tx: &mut Tx) {
    take_back(s);
    s.live.ask.sent = None;
    s.inspect.stop();
    s.guide = Default::default();
    s.surface_menu = None;
    s.live.card = None;
    let ask = &mut s.live.ask;
    if std::mem::take(&mut ask.pointing) {
        // Back from pointing: the wish goes on where it was.
        ask.open = true;
    } else if !ask.open {
        ask.return_to = tx.focused().map(str::to_owned);
        ask.open = true;
        ask.evaluated = None;
        if ask.edit.text.is_empty() {
            ask.about = None;
        }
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

/// Puts the field away and turns inspect mode on, to choose what the wish is about.
fn point(s: &mut UiState, tx: &mut Tx) {
    if s.trusted_prompt() {
        return;
    }
    let ask = &mut s.live.ask;
    if !ask.open && !ask.pointing {
        ask.return_to = tx.focused().map(str::to_owned);
        ask.about = None;
    }
    ask.pointing = true;
    ask.open = false;
    ask.settling = None;
    tx.blur();
    if !s.inspect.active() {
        crate::inspect::toggle(s);
    }
}

/// Inspect mode chose an element. `true` when the Ask field takes it.
pub(super) fn pointed_at(s: &mut UiState, target: &str, node: &str) -> bool {
    let ask = &mut s.live.ask;
    if ask.pointing {
        ask.about = Some(Reference::new(target, node));
    }
    ask.pointing
}

/// Opens the field with whatever inspect mode highlights.
pub(super) fn from_inspect(s: &mut UiState, tx: &mut Tx) {
    point(s, tx);
    crate::inspect::pick_highlighted(s);
    open(s, tx);
}

/// Stops pointing without coming back to the field.
pub(super) fn stop_pointing(s: &mut UiState) {
    if std::mem::take(&mut s.live.ask.pointing) {
        s.live.ask.return_to = None;
        s.inspect.stop();
    }
}

/// Brings the field back once inspect mode is over, whichever way it ended.
pub(super) fn after_pointing(s: &mut UiState, tx: &mut Tx) -> bool {
    if !s.live.ask.pointing || s.inspect.active() {
        return false;
    }
    if s.trusted_prompt() {
        stop_pointing(s);
    } else {
        open(s, tx);
    }
    true
}

/// `Ctrl+Shift+I` or `Cmd+Shift+I`, as inspect mode has it. On macOS only `Cmd` makes a
/// command: a letter with `Ctrl` arrives as text.
fn is_point_chord(ev: &KeyEvent) -> bool {
    let letter = matches!(&ev.key, Key::Command('i' | 'I'))
        || matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("i"));
    letter && ev.mods.shift && !ev.mods.alt && (ev.mods.ctrl || ev.mods.cmd || ev.mods.logo)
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
    if wish.is_empty() && s.live.ask.about.is_some() {
        // Pointing at something says what, not yet what to do with it.
        return;
    }
    if !wish.is_empty() {
        let about = s.live.ask.about.take();
        let wish = match &about {
            Some(about) => format!("{wish}\n\n{}", about.sentence()),
            None => wish.to_owned(),
        };
        s.live.ask.sent = Some(Sent {
            draft,
            about,
            refused: s.host.live().map_or(0, |l| l.refused_asks),
        });
        send(s, LiveCmd::Ask(wish));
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
        _ if is_point_chord(ev) => point(s, tx),
        Key::Backspace if s.live.ask.at_start() && s.live.ask.about.is_some() => {
            s.live.ask.about = None;
        }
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

/// Gives a wish back that reached nobody, for the next time the field opens.
fn take_back(s: &mut UiState) {
    let refused = s.host.live().map_or(0, |l| l.refused_asks);
    let ask = &mut s.live.ask;
    let Some(sent) = ask.sent.take_if(|sent| refused > sent.refused) else {
        return;
    };
    if ask.edit.text.is_empty() {
        ask.edit = TextEdit::new(sent.draft);
        ask.about = sent.about;
    }
}

pub(super) fn poll(s: &mut UiState, now: f64, tx: &mut Tx) -> bool {
    take_back(s);
    if after_pointing(s, tx) {
        return true;
    }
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
    let a = place::anchor(s, cx);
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
        .placeholder(
            if ask.about.is_some() {
                "What should change here?"
            } else {
                "Change Zeile…"
            },
            t.dim,
        )
        .caret(t.caret, t.selection)
        .color(t.text)
        .no_focus_ring()
        .label("Change Zeile")
        .on_edit(rune::edit_access(|s: &mut UiState| &mut s.live.ask.edit))
        .on_submit(submit)
        .on_focus_change(|s: &mut UiState, focused, _: &mut Tx| {
            if focused {
                s.live.ask.settling = None;
            } else if s.live.ask.settling.is_none() && !s.live.ask.pointing {
                // Focus moved on, so nothing is owed to where it came from.
                s.live.ask.open = false;
                s.live.ask.return_to = None;
            }
        })
        .grow(1.0)
        .min_w(0.0);
    let to = live.ask_to.as_ref().map(|name| plain(name, 24));
    let about = ask.about.as_ref().filter(|_| expr.is_none());
    let hint = if expr.is_some() || width < 420.0 || (about.is_some() && ask.edit.text.is_empty()) {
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
        .children(about.map(|about| chip(t, about, if width < 420.0 { 120.0 } else { 200.0 })))
        .child(input)
        .children(hint.map(|h| {
            text(h)
                .key("live-ask-hint")
                .font(TextStyle::new(11.5, 450.0))
                .color(t.dim)
                .shrink_by(0.0)
                .nowrap()
        }))
        .children(
            // A narrow field needs the room for the wish. The keys still point.
            (expr.is_none() && !(about.is_some() && width < 420.0)).then(|| point_button(t)),
        )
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
    let bar_h = bar::height(s);
    let lift = if bar_h > 0.0 { bar_h + LIFT } else { 0.0 };
    Some(floating(
        "live-ask-dock",
        &a,
        s.live.place.now(),
        lift,
        window_w,
        motion::morph_in(card),
    ))
}

/// What the wish is about, with a way to take it out again.
fn chip(t: &Theme, about: &Reference, max_w: f32) -> El {
    let label = about.label();
    let live = about.plugin().is_some_and(is_live_plugin);
    row()
        .key("live-ask-about")
        .h(22.0)
        .max_w(max_w)
        .pl(8.0)
        .pr(2.0)
        .gap(4.0)
        .radius(11.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.accent_soft)
        .border(1.0, t.accent.alpha(0.45))
        .role("group")
        .label(format!("About {label}"))
        .help(about.sentence())
        .children(live.then(|| mark::bolt(10.0, t.agent)))
        .child(
            text(label.clone())
                .font(TextStyle::new(11.5, 600.0))
                .color(t.text)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            bar::pressable(el().key("live-ask-about-remove"), t)
                .size(18.0, 18.0)
                .radius(9.0)
                .center()
                .shrink_by(0.0)
                .hover_fill(t.raised)
                .label(format!("Remove {label}"))
                .help("Remove")
                .help_keys(["Backspace"])
                .on_press(|s: &mut UiState| s.live.ask.about = None)
                .child(icons::glyph("x", 10.0, t.muted)),
        )
}

fn point_button(t: &Theme) -> El {
    motion::quick(
        bar::pressable(el().key("live-ask-point"), t)
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .shrink_by(0.0)
            .hover_fill(t.raised)
            .label("Point at something")
            .help("Point at what should change")
            .help_keys(["Ctrl", "Shift", "I"])
            .on_press(point)
            .child(icons::glyph("zoom-in", 14.0, t.muted)),
    )
}

/// While inspect mode is on: what a click does when it was turned on from the field, or how
/// to take the highlighted element there. It sits above inspect mode's own hint.
pub(super) fn pointing_hint(s: &UiState, t: &Theme) -> Option<El> {
    let pointing = s.live.ask.pointing;
    if !s.inspect.active() || !(pointing || s.host.live().is_some_and(super::LiveUi::has_bar)) {
        return None;
    }
    let say = |s: &'static str| {
        text(s)
            .font(TextStyle::new(11.5, 550.0))
            .color(t.text)
            .nowrap()
    };
    // Picks skip what inspect mode draws, by this prefix.
    let pill = row()
        .key("inspect-ask-hint")
        .h(28.0)
        .px(12.0)
        .gap(7.0)
        .radius(14.0)
        .center_y()
        .fill(t.float.alpha(0.92))
        .backdrop_blur(18.0)
        .border(1.0, t.agent.alpha(0.55))
        .child(mark::bolt(11.0, t.agent));
    let pill = if pointing {
        pill.child(say("Your click goes into the Ask field"))
    } else {
        pill.child(keycaps(t, &super::ASK_KEYS.join(" "), "inspect-ask-keys"))
            .child(say("asks for a change to it"))
    };
    Some(
        row()
            .key("inspect-ask-hint-dock")
            .pin(Some(0.0), None, Some(0.0), Some(78.0))
            .justify_center()
            .inert()
            .child(pill),
    )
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
