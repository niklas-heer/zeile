//! Live sessions in the window: who is changing Zeile, what they changed, and the way out.
//!
//! Everything here floats. The bar, the Ask field, and the outlines take no room from a
//! pane, and none of them takes focus on its own: a key typed into the document stays in
//! the document. [`way_out`] (`Ctrl+Alt+Escape`) runs before every other key handler, and
//! [`on_key`] right after it, so neither a plugin nor a keymap can take their keys.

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

use rune::tok::TextStyle;
use rune::{Cx, El, Ime, Key, KeyEvent, Mods, Tx, el, row, text};
use zeile_protocol::EditorLayout;

pub(crate) use bar::pressable;
pub(crate) use grant::SHIELD;
pub(crate) use mark::{attributed, byline, mark, origin, panel_name};
pub use model::{
    LIVE_KEYS, LiveAgent, LiveChangeState, LiveChangeView, LiveClientView, LiveCmd, LiveEvalView,
    LiveGrantPrompt, LiveLayoutRequest, LiveModuleLayout, LiveNeed, LiveNews, LivePermission,
    LivePulse, LivePulseTarget, LiveUi, StyleEdit,
};
pub(crate) use place::question_room;

pub use picture::{Painter, Picture, PictureLook};

use crate::host::{CapabilityAsk, UiCommand};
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
    /// The host was told to hold back its questions.
    held: bool,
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

    /// The field that asks an agent for a change is open.
    pub(crate) fn is_asking(&self) -> bool {
        self.ask.open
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

/// The Pause button of the bar: stops and hides live changes, and leaves plugins alone.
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

/// The way out. It comes before every other key handler of every window, whatever is open
/// and whether or not there are live sessions. The second press brings everything back, so a
/// key that is held counts once.
pub(crate) fn way_out(s: &mut UiState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_way_out(ev) {
        return false;
    }
    if !tx.key_repeat() {
        s.live.card = None;
        grant::refuse(s);
        ask::stop_pointing(s);
        // The next key is for the editor, also when a field of a plugin had the keyboard.
        s.surface_menu = None;
        if crate::plugin_has_focus(s, tx) {
            tx.blur();
        }
        s.host.command(UiCommand::PauseOverrides);
    }
    true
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

/// A question of an agent that opened on its own, over whatever the person was doing. It
/// takes no key and no text: those go where they went before.
pub(crate) fn uninvited(s: &UiState) -> bool {
    match s.host.capability_prompt() {
        Some(p) => p.ask.as_ref().is_some_and(CapabilityAsk::is_uninvited),
        None => s.live.grant.is_uninvited(),
    }
}

/// F6 on such a question: the person wants to answer it with the keyboard.
fn enter(s: &mut UiState, tx: &mut Tx) {
    if s.host.capability_prompt().is_some() {
        send(s, LiveCmd::EnterPrompt);
    } else {
        grant::enter(s, tx);
    }
}

/// Takes the open question down without an answer. It waits in the bar.
fn step_back(s: &mut UiState) {
    if s.host.capability_prompt().is_some() {
        send(s, LiveCmd::PutAside);
    } else {
        grant::step_back(s);
    }
}

/// Live keys, before anything else sees them. `Some(used)` ends the key's route.
pub(crate) fn on_key(s: &mut UiState, ev: &KeyEvent, tx: &mut Tx) -> Option<bool> {
    s.host.live()?;
    if uninvited(s) {
        let m = Mods {
            shift: false,
            ..ev.mods
        };
        if ev.key == Key::Function(6) && m == Mods::default() && !tx.key_repeat() {
            enter(s, tx);
            return Some(true);
        }
        step_back(s);
    }
    if s.live.asks_to_connect() {
        grant::on_key(s, ev, tx);
        return Some(true);
    }
    s.live.typed_at = Some(tx.clock());
    s.live.still.let_go();
    s.host.typed();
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
    let writes = matches!(ev, Ime::Commit(typed) | Ime::Preedit(typed, ..) if !typed.is_empty());
    if writes && uninvited(s) {
        step_back(s);
    }
    if s.live.asks_to_connect() && !uninvited(s) {
        return Some(true);
    }
    s.live.typed_at = Some(tx.clock());
    s.live.still.let_go();
    s.host.typed();
    ask::on_ime(s, ev, tx)
}

/// Something is open that a question would cover, and that takes keys of its own.
fn occupied(s: &UiState) -> bool {
    s.live.ask.open || s.guide.open || s.inspect.active() || s.surface_menu.is_some()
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
    let held = occupied(s) || s.live.asks_to_connect();
    if s.live.held != held {
        s.live.held = held;
        s.host.hold_questions(held);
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

/// Whether inspect mode was started to say what a wish is about.
pub(crate) fn pointing(s: &UiState) -> bool {
    ask::pointing(s)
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

/// Puts the `scrim` of a question over the window, with its card clear of the line being
/// edited. A press beside the card puts the question aside.
pub(crate) fn question(s: &UiState, cx: &Cx<UiState>, scrim: Option<El>) -> Option<El> {
    let Some(scrim) = scrim else {
        s.live.place.forget_question();
        return None;
    };
    let aside = scrim.on_background_press(|s: &mut UiState| step_back(s));
    Some(place::clear_of_line(s, cx, aside))
}

/// Which keys answer a question, or how to get to it with one.
/// `chosen` names the answer that Enter gives, for a card where it may scroll out of view.
pub(crate) fn question_hint(t: &Theme, entered: bool, chosen: Option<&str>) -> El {
    let answer = chosen.map_or_else(|| "to answer,".to_owned(), |c| format!("for “{c}”,"));
    let steps: &[(&str, &str)] = if entered {
        &[
            ("tab", "to choose,"),
            ("enter", &answer),
            ("esc", "to decide later."),
        ]
    } else {
        &[("F6", "to answer with the keyboard.")]
    };
    let words = |words: &str| {
        text(words.to_owned())
            .font(TextStyle::new(12.5, 400.0))
            .color(t.muted)
            .nowrap()
    };
    row()
        .key("live-question-hint")
        .w_full()
        .gaps(5.0, 4.0)
        .flex_wrap()
        .center_y()
        .children((!entered).then(|| words("Press")))
        .children(
            steps
                .iter()
                .flat_map(|(key, then)| [crate::chrome::keycap(t, key), words(then)]),
        )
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
