//! Live sessions in the window: who is changing Zeile, what they changed, and the way out.
//!
//! Everything here floats. The bar, the Ask field, and the outlines take no room from a
//! pane, and none of them takes focus on its own: a key typed into the document stays in
//! the document. [`on_key`] runs before every other key handler, so the way out
//! (`Ctrl+Alt+Escape`) and the connection prompt come before any plugin or keymap.

mod ask;
mod bar;
mod grant;
mod ideas;
mod layout;
mod mark;
mod model;
mod news;
mod picture;
mod place;
mod pulse;

use rune::{Cx, El, Ime, Key, KeyEvent, Mods, Tx, el};
use zeile_protocol::EditorLayout;

pub(crate) use bar::pressable;
pub(crate) use grant::SHIELD;
pub(crate) use mark::{attributed, byline, mark, origin, panel_name};
pub use model::{
    LiveChangeState, LiveChangeView, LiveClientView, LiveCmd, LiveEvalView, LiveGrantPrompt,
    LiveLayoutRequest, LiveModuleLayout, LiveNeed, LiveNews, LivePermission, LivePulse,
    LivePulseTarget, LiveUi,
};

pub use picture::{Painter, Picture, PictureLook};

use crate::host::UiCommand;
use crate::state::UiState;
use crate::theme::Theme;

/// How the window names [`is_ask_chord`].
pub(crate) const ASK_KEYS: &[&str] = if cfg!(target_os = "macos") {
    &["⌘", "I"]
} else {
    &["Ctrl", "Alt", "Space"]
};

/// The same in one word.
pub const LIVE_ASK_KEYS: &str = if cfg!(target_os = "macos") {
    "⌘I"
} else {
    "Ctrl+Alt+Space"
};

/// How the window names [`is_way_out`].
const WAY_OUT_KEYS: &[&str] = if cfg!(target_os = "macos") {
    &["⌃", "⌥", "Esc"]
} else {
    &["Ctrl", "Alt", "Esc"]
};

/// How the window names the chord that points at a control.
pub(crate) const POINT_KEYS: [&str; 3] = if cfg!(target_os = "macos") {
    ["⇧", "⌘", "I"]
} else {
    ["Ctrl", "Shift", "I"]
};

/// The window's own state for live sessions. What is happening comes from the host.
#[derive(Default)]
pub(crate) struct LiveState {
    /// When a key last went to something other than a live prompt.
    typed_at: Option<f64>,
    grant: grant::Grant,
    ask: ask::Ask,
    /// The change whose card is open.
    card: Option<u64>,
    /// Until when a second press on End discards the changes.
    end_until: Option<f64>,
    still: bar::Still,
    /// What the host knows about the Ask field being open.
    asking: bool,
    /// Focus is in the bar, its card, or an agent's answer.
    focused: bool,
    pulses: pulse::Pulses,
    layout: layout::Layout,
    place: place::Placement,
    /// While drawing a picture: the slot whose bar the module fills.
    picture: Option<&'static str>,
    picture_width: f32,
}

impl LiveState {
    /// This draws a picture of a module, not the window.
    pub(crate) fn is_picture(&self) -> bool {
        self.picture_width > 0.0
    }

    /// The connection prompt is up.
    pub(crate) fn asks_to_connect(&self) -> bool {
        self.grant.shown.is_some()
    }
}

/// `text` as one plain line of at most `max` characters. Clients choose their own names and
/// notes, so control characters and direction overrides go: they could reorder a prompt.
pub(crate) fn plain(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let hidden = matches!(c,
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
        if hidden {
            continue;
        }
        let c = if c.is_control() || c.is_whitespace() {
            ' '
        } else {
            c
        };
        if c != ' ' || !(out.is_empty() || out.ends_with(' ')) {
            out.push(c);
        }
    }
    out.truncate(out.trim_end().len());
    if out.chars().count() > max {
        out = out.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
    }
    out
}

fn send(s: &mut UiState, cmd: LiveCmd) {
    s.host.command(UiCommand::Live(cmd));
}

/// Stops and hides live changes. Never turns them back on, so pressing it twice in a hurry
/// is safe.
fn pause(s: &mut UiState) {
    s.live.card = None;
    grant::refuse(s);
    ask::stop_pointing(s);
    if s.host.live().is_some_and(|l| !l.paused) {
        send(s, LiveCmd::Pause);
    }
}

/// `Ctrl+Alt+Escape`.
pub(crate) fn is_way_out(ev: &KeyEvent) -> bool {
    ev.key == Key::Escape && ev.mods.ctrl && ev.mods.alt
}

/// The way out for windows that have no other use for live keys.
pub(crate) fn way_out(s: &mut UiState, ev: &KeyEvent) -> bool {
    let out = is_way_out(ev) && s.host.live().is_some();
    if out {
        pause(s);
    }
    out
}

/// `Ctrl+Alt+Space`. AltGr also arrives as `Ctrl+Alt`, and there it types a space.
///
/// macOS takes that key to switch the input source once there are two, so `⌘I` does the
/// same there.
fn is_ask_chord(ev: &KeyEvent, tx: &Tx) -> bool {
    let m = ev.mods;
    if cfg!(target_os = "macos") && ev.is_command('i') && !(m.shift || m.ctrl || m.alt) {
        return true;
    }
    let space = matches!(&ev.key, Key::Command(' '))
        || matches!(&ev.key, Key::Text(t) if t == " " || t == "\u{a0}");
    space && ev.mods.ctrl && ev.mods.alt && !tx.key_modifier_state().alt_graph()
}

/// A key someone presses who has not noticed a question, or has no time for it.
fn goes_on_typing(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    // AltGr is Ctrl and Alt.
    let types = matches!(ev.key, Key::Text(_)) && m.ctrl == m.alt;
    (types || matches!(ev.key, Key::Backspace | Key::Delete)) && !m.cmd && !m.logo
}

/// Takes the question about an agent's change down. It stays in the bar, and what was typed
/// goes where it was meant to.
fn put_aside(s: &mut UiState) {
    let prompt = s.host.capability_prompt();
    if prompt.is_some_and(|p| p.ask.as_ref().is_some_and(|ask| ask.can_wait)) {
        send(s, LiveCmd::PutAside);
    }
}

/// Live keys, before anything else sees them. `Some(used)` ends the key's route.
pub(crate) fn on_key(s: &mut UiState, ev: &KeyEvent, tx: &mut Tx) -> Option<bool> {
    s.host.live()?;
    if way_out(s, ev) {
        return Some(true);
    }
    if s.live.asks_to_connect() {
        grant::on_key(s, ev, tx);
        return Some(true);
    }
    s.live.typed_at = Some(tx.clock());
    s.live.still.let_go();
    s.host.typed();
    if goes_on_typing(ev) && !tx.key_repeat() {
        put_aside(s);
    }
    // A click may just have ended pointing. This key is for the field already.
    ask::after_pointing(s, tx);
    // Approval and quit prompts own the keyboard.
    if s.trusted_prompt() {
        return None;
    }
    if is_ask_chord(ev, tx) {
        if s.inspect.active() {
            ask::from_inspect(s, tx);
        } else {
            ask::toggle(s, tx);
        }
        return Some(true);
    }
    if let Some(used) = ask::on_key(s, ev, tx) {
        return Some(used);
    }
    let in_bar = tx.focus_within(bar::BAR);
    let in_card = tx.focus_within(bar::CARD);
    if s.live.card.is_some() {
        if ev.key == Key::Escape && (in_bar || in_card) {
            s.live.card = None;
            if in_card {
                tx.focus(bar::BAR, true);
            }
            return Some(true);
        }
        if !in_bar && !in_card {
            // Going back to the text puts the card away without taking the key.
            s.live.card = None;
        }
    }
    // The full canvases have no focus route of their own.
    let canvas = s.host.agent_studio().is_some()
        || s.host.git_workbench().is_some()
        || s.host.settings_view().is_some();
    if canvas
        && ev.key == Key::Function(6)
        && ev.mods == Mods::default()
        && s.host.overlay().is_none()
    {
        let bar = bar::shown(s).then_some(bar::BAR);
        let news = news::shown(s).then_some(news::CARD);
        let next = if tx.focus_within(news::CARD) {
            None
        } else if in_bar || in_card {
            news
        } else {
            bar.or(news)
        };
        if let Some(next) = next {
            tx.focus(next, true);
            return Some(true);
        }
        if bar.or(news).is_some() {
            tx.blur();
            return Some(true);
        }
    }
    None
}

/// Composed text. `Some(used)` ends its route.
pub(crate) fn on_ime(s: &mut UiState, ev: &Ime, tx: &mut Tx) -> Option<bool> {
    s.host.live()?;
    if s.live.asks_to_connect() {
        return Some(true);
    }
    s.live.typed_at = Some(tx.clock());
    s.live.still.let_go();
    s.host.typed();
    if matches!(ev, Ime::Commit(typed) | Ime::Preedit(typed, ..) if !typed.is_empty()) {
        put_aside(s);
    }
    ask::on_ime(s, ev, tx)
}

/// Runs with the app's poll. Returns whether the window must repaint.
pub(crate) fn poll(s: &mut UiState, now: f64, tx: &mut Tx) -> bool {
    let wants_ask = s.host.take_live_ask_request();
    if s.host.live().is_none() {
        let was_up = s.live.asks_to_connect() || s.live.ask.open;
        s.live = LiveState::default();
        return was_up;
    }
    s.live.focused = [bar::BAR, bar::CARD, news::CARD]
        .iter()
        .any(|key| tx.focus_within(key));
    let mut changed = grant::poll(s, now, tx);
    if wants_ask && !s.trusted_prompt() {
        ask::open(s, tx);
        changed = true;
    }
    changed |= ask::poll(s, now, tx);
    if s.live.ask.open != s.live.asking {
        s.live.asking = s.live.ask.open;
        s.host.hold_questions(s.live.asking);
    }
    changed |= place::poll(s, now, tx);
    changed |= pulse::poll(s, now, tx);
    changed |= layout::poll(s, now, tx);
    if let Some(until) = s.live.end_until {
        if now >= until {
            s.live.end_until = None;
            changed = true;
        } else {
            tx.wake_after(std::time::Duration::from_secs_f64(until - now));
        }
    }
    changed
}

/// Inspect mode is about to report an element. `true` when the Ask field wanted it instead.
pub(crate) fn pointed_at(s: &mut UiState, target: &str, node: &str) -> bool {
    ask::pointed_at(s, target, node)
}

/// When the live button with focus goes, the keyboard goes back to the document. On the button
/// beside it, the next Enter would do something nobody asked for.
pub(crate) fn keep_focus(s: &UiState, cx: &mut Cx<UiState>) {
    if s.live.focused {
        cx.no_focus_rescue();
    }
}

/// How much of a scrolling page the bar covers at its end.
pub(crate) fn bar_room(s: &UiState) -> f32 {
    if bar::shown(s) {
        bar::height(s) + place::GAP
    } else {
        0.0
    }
}

/// Whether the bar is up, and so takes in the agent's pill.
pub(crate) fn bar_shown(s: &UiState) -> bool {
    bar::shown(s)
}

/// The bar and its card, over the panes and under every overlay. `hud` is the agent's
/// follow pill, which shares the spot and moves in above the bar.
pub(crate) fn bar_layer(s: &UiState, t: &Theme, cx: &Cx<UiState>, hud: Option<El>) -> Option<El> {
    s.live
        .layout
        .note_drawn(s.host.live().and_then(|l| l.layout_request.as_ref()));
    let anchor = place::anchor(s, cx);
    place::settle(s, cx, &anchor);
    bar::dock(s, t, cx, &anchor, hud)
}

/// The Ask field, how to point at something for it, and the outlines around what just changed.
pub(crate) fn top_layer(s: &UiState, t: &Theme, cx: &Cx<UiState>) -> Vec<El> {
    if s.trusted_prompt() || s.host.live().is_none() {
        return Vec::new();
    }
    let mut out = pulse::outlines(s, t, cx);
    out.extend(ask::field(s, t, cx));
    out.extend(ask::pointing_hint(s, t));
    out
}

/// The connection prompt, over everything else.
pub(crate) fn prompt(s: &UiState, t: &Theme, window: (f32, f32)) -> Option<El> {
    grant::modal(s, t, window)
}

/// Keeps a toast clear of the bar and the Ask field: how far to lift the stack in the bottom
/// right corner.
pub(crate) fn toast_lift(s: &UiState, cx: &Cx<UiState>, toast_w: f32) -> f32 {
    if s.live.place.now() != place::Place::Bottom {
        return 0.0;
    }
    let (w, h) = cx.window_size();
    [
        bar::shown(s).then_some(bar::DOCK),
        s.live.ask.open.then_some(ask::BOX),
    ]
    .into_iter()
    .flatten()
    .filter_map(|key| cx.window_layout(key))
    .filter(|[x, _, bw, _]| x + bw + 12.0 > w - toast_w)
    .fold(0.0, |lift, [_, y, ..]| lift.max(h - y))
}

/// What an agent said when it was done, to go with the toasts.
pub(crate) fn news(s: &UiState, t: &Theme, cx: &Cx<UiState>, layout: &EditorLayout) -> Option<El> {
    news::card(s, t, cx, layout)
}

/// The violet dot of someone at work, or its outline while they wait.
fn presence(t: &Theme, working: bool) -> El {
    let dot = el().size(8.0, 8.0).radius(4.0).shrink_by(0.0);
    if working {
        dot.fill(t.agent).shadow(0.0, 8.0, t.agent.alpha(0.6))
    } else {
        dot.border(1.5, t.agent.alpha(0.7))
    }
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn client_text_stays_on_one_line_and_in_reading_order() {
        assert_eq!(plain("  Claude\n\tCode  ", 40), "Claude Code");
        assert_eq!(plain("a\u{202e}b\u{200b}c\u{2066}", 40), "abc");
        assert_eq!(plain("abcdef", 4), "abc…");
        assert_eq!(plain("\u{7}", 4), "");
    }
}
