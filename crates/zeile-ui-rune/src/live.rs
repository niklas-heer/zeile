//! Live sessions in the window: who is changing Zeile, what they changed, and the way out.
//!
//! Everything here floats. The bar, the Ask field, and the outlines take no room from a
//! pane, and none of them takes focus on its own: a key typed into the document stays in
//! the document. [`on_key`] runs before every other key handler, so the way out
//! (`Ctrl+Alt+Escape`) and the connection prompt come before any plugin or keymap.

mod ask;
mod bar;
mod grant;
mod layout;
mod mark;
mod model;
mod pulse;

use rune::{Cx, El, Ime, Key, KeyEvent, Mods, Tx, el};

pub(crate) use mark::{attributed, byline, mark, origin};
pub use model::{
    LiveChangeState, LiveChangeView, LiveClientView, LiveCmd, LiveEvalView, LiveGrantPrompt,
    LiveLayoutRequest, LiveModuleLayout, LivePulse, LivePulseTarget, LiveUi,
};

use crate::host::UiCommand;
use crate::state::UiState;
use crate::theme::Theme;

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
    pulses: pulse::Pulses,
    layout: layout::Layout,
}

impl LiveState {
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
fn is_ask_chord(ev: &KeyEvent, tx: &Tx) -> bool {
    let space = matches!(&ev.key, Key::Command(' '))
        || matches!(&ev.key, Key::Text(t) if t == " " || t == "\u{a0}");
    space && ev.mods.ctrl && ev.mods.alt && !tx.key_modifier_state().alt_graph()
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
    // Approval and quit prompts own the keyboard.
    if s.trusted_prompt() {
        return None;
    }
    if is_ask_chord(ev, tx) {
        ask::toggle(s, tx);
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
        && bar::shown(s)
    {
        if in_bar || in_card {
            tx.blur();
        } else {
            tx.focus(bar::BAR, true);
        }
        return Some(true);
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
    let mut changed = grant::poll(s, now, tx);
    if wants_ask && !s.trusted_prompt() {
        ask::open(s, tx);
        changed = true;
    }
    changed |= ask::poll(s, now, tx);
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
    bar::dock(s, t, cx, hud)
}

/// The Ask field and the outlines around what just changed.
pub(crate) fn top_layer(s: &UiState, t: &Theme, cx: &Cx<UiState>) -> Vec<El> {
    if s.trusted_prompt() || s.host.live().is_none() {
        return Vec::new();
    }
    let mut out = pulse::outlines(s, t, cx);
    out.extend(ask::field(s, t, cx));
    out
}

/// The connection prompt, over everything else.
pub(crate) fn prompt(s: &UiState, t: &Theme, window: (f32, f32)) -> Option<El> {
    grant::modal(s, t, window)
}

/// Keeps a toast clear of the bar: how far to lift the stack in the bottom right corner.
pub(crate) fn toast_lift(s: &UiState, cx: &Cx<UiState>, toast_w: f32) -> f32 {
    if !bar::shown(s) {
        return 0.0;
    }
    let (w, h) = cx.window_size();
    cx.window_layout(bar::DOCK)
        .filter(|[x, _, bw, _]| x + bw + 12.0 > w - toast_w)
        .map_or(0.0, |[_, y, ..]| (h - y).max(0.0))
}

/// Where floating live controls sit: the horizontal centre and the gap below them.
struct Anchor {
    center: f32,
    bottom: f32,
    /// Room for a control centred there.
    width: f32,
}

fn anchor(s: &UiState, cx: &Cx<UiState>) -> Anchor {
    const GAP: f32 = 18.0;
    /// Panes narrower than this leave the middle of the window as the better place.
    const MIN_PANES_W: f32 = 560.0;
    let (w, h) = cx.window_size();
    let whole = |bottom: f32| Anchor {
        center: w * 0.5,
        bottom,
        width: w - 24.0,
    };
    if s.zen.get() {
        // Clear of the pill that shows the `:` line.
        return whole(56.0);
    }
    if s.host.agent_studio().is_some() {
        return match cx.window_layout("agent-composer-dock") {
            Some([x, y, cw, _]) if cw > 0.0 => {
                let mut top = y;
                if let Some([_, ay, aw, _]) = cx.window_layout("agent-approval")
                    && aw > 0.0
                {
                    top = top.min(ay);
                }
                Anchor {
                    center: if cw >= MIN_PANES_W {
                        x + cw * 0.5
                    } else {
                        w * 0.5
                    },
                    bottom: h - top + 10.0,
                    width: if cw >= MIN_PANES_W {
                        cw - 24.0
                    } else {
                        w - 24.0
                    },
                }
            }
            _ => whole(crate::metrics::STATUS_H + GAP),
        };
    }
    let area = cx
        .window_layout("panes")
        .filter(|r| r[2] > 0.0 && r[3] > 0.0)
        .or_else(|| cx.window_layout("body"));
    match area {
        Some([x, y, aw, ah]) if ah > 0.0 => {
            let bottom = (h - (y + ah)).max(0.0) + GAP;
            if aw >= MIN_PANES_W {
                Anchor {
                    center: x + aw * 0.5,
                    bottom,
                    width: aw - 24.0,
                }
            } else {
                whole(bottom)
            }
        }
        _ => whole(crate::metrics::STATUS_H + GAP),
    }
}

/// A full-width strip that centres `child` on the anchor and lets presses beside it through.
fn floating(key: &str, a: &Anchor, lift: f32, window_w: f32, child: El) -> El {
    // The strip is as wide as twice the nearer edge distance, so its middle is the anchor.
    let half = a.center.min(window_w - a.center).max(0.0);
    rune::row()
        .key(key.to_owned())
        .pin(
            Some(a.center - half),
            None,
            Some(window_w - a.center - half),
            Some(a.bottom + lift),
        )
        .justify_center()
        .child(child)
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
