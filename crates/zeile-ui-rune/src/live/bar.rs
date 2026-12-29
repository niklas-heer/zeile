//! The live bar: who is connected, what they do, what they changed, and how to take it back.
//!
//! It floats over the bottom of the panes like the agent's follow pill. Its buttons never
//! take focus from the document on a click; the keyboard reaches them with F6.

use std::cell::Cell;

use rune::tok::TextStyle;
use rune::{Color, Cx, El, Icon, Tx, col, el, icon, row, text};

use super::place::{Anchor, Place, floating};
use super::{LiveChangeState, LiveChangeView, LiveCmd, LiveUi, grant, mark, plain, send};
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::theme::Theme;

pub(super) const DOCK: &str = "live-dock";
pub(super) const BAR: &str = "live-bar";
pub(super) const CARD: &str = "live-card";
const ACTIVITY: &str = "live-bar-activity";
const BAR_H: f32 = 34.0;
const GAP: f32 = 8.0;
const CARD_W: f32 = 360.0;
/// Changes listed in the card.
const MAX_ROWS: usize = 6;
/// How long End waits for the second press that discards changes.
const CONFIRM_SECS: f64 = 4.0;

static PLAY: Icon = Icon {
    name: "zeile-live-play",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><path d="M5 5a2 2 0 0 1 3.008-1.728l11.997 6.998a2 2 0 0 1 .003 3.458l-12 7A2 2 0 0 1 5 19z"/></g>"#,
};

static STOP: Icon = Icon {
    name: "zeile-live-stop",
    view: 24.0,
    body: r#"<rect x="5" y="5" width="14" height="14" rx="3" fill="currentColor"/>"#,
};

/// Which of the buttons that come and go are in the bar.
#[derive(Clone, Copy)]
struct Slots {
    undo: bool,
    keep: bool,
}

/// The bar as it was when the pointer came to it.
#[derive(Clone, Copy)]
struct Held {
    slots: Slots,
    width: f32,
    status_w: f32,
}

/// Keeps the buttons where they are while the pointer is on the bar. Someone who clicks Undo
/// twice must not hit what moved there after the first click.
///
/// Cells, because only the view knows what it drew.
#[derive(Default)]
pub(super) struct Still {
    hover: Cell<bool>,
    /// What was drawn last, and in how much room.
    drawn: Cell<Option<(f32, Slots)>>,
    held: Cell<Option<Held>>,
}

impl Still {
    /// Lays the bar out anew: whoever types has left the pointer behind.
    pub(super) fn let_go(&self) {
        self.held.take();
        self.drawn.take();
    }

    fn hold(&self, cx: &Cx<UiState>, room: f32, now: Slots) -> Option<Held> {
        // Asked for in every frame: a size is known only once something wanted it.
        let sizes = cx.layout_size(BAR).zip(cx.layout_size(ACTIVITY));
        let drawn = self.drawn.get().filter(|(r, _)| r.total_cmp(&room).is_eq());
        let (true, Some((_, slots))) = (self.hover.get(), drawn) else {
            self.held.take();
            self.drawn.set(Some((room, now)));
            return None;
        };
        if self.held.get().is_none()
            && let Some(([width, _], [status_w, _])) = sizes
        {
            self.held.set(Some(Held {
                slots,
                width,
                status_w,
            }));
        }
        self.held.get()
    }
}

pub(super) fn shown(s: &UiState) -> bool {
    // Inspect mode puts its own hint in this place.
    !s.inspect.active()
        && (s.host.live().is_some_and(LiveUi::has_bar) || grant::waiting(s).is_some())
}

/// Height the bar and the agent's pill take at their edge, for what floats next to them.
pub(super) fn height(s: &UiState) -> f32 {
    if !shown(s) {
        return 0.0;
    }
    if hud_shown(s) {
        BAR_H * 2.0 + GAP
    } else {
        BAR_H
    }
}

fn hud_shown(s: &UiState) -> bool {
    !s.zen.get()
        && s.host.agent_follow().is_some_and(|b| b.active)
        && s.host.agent_studio().is_none()
        && s.host.git_workbench().is_none()
        && s.host.settings_view().is_none()
}

pub(super) fn dock(
    s: &UiState,
    t: &Theme,
    cx: &Cx<UiState>,
    a: &Anchor,
    hud: Option<El>,
) -> Option<El> {
    if !shown(s) {
        s.live.still.let_go();
        s.live.still.hover.set(false);
        return None;
    }
    let live = s.host.live()?;
    let window_w = cx.window_size().0;
    let place = s.live.place.now();
    let mut parts = Vec::new();
    if !s.live.ask.open
        && let Some(open) = s.live.card
        && !live.changes.is_empty()
    {
        s.focus_zones.borrow_mut().push(CARD.to_owned());
        parts.push(card(t, live, open, CARD_W.min(window_w - 24.0)));
    }
    s.focus_zones.borrow_mut().push(BAR.to_owned());
    parts.extend(hud);
    parts.push(bar(s, t, cx, live, a.width));
    // The bar is always nearest to its edge, and the card opens away from it.
    if place == Place::Top {
        parts.reverse();
    }
    Some(floating(
        "live-bar-dock",
        a,
        place,
        0.0,
        window_w,
        col().key(DOCK).gap(GAP).items_center().children(parts),
    ))
}

/// How much fits at a width.
struct Fit {
    chips: usize,
    /// Buttons carry their words, not only icons.
    words: bool,
    /// The Ask button. Its shortcut still works without it.
    ask: bool,
    status_w: f32,
}

impl Fit {
    fn at(width: f32) -> Self {
        let (chips, words, status_w) = match width {
            w if w >= 1080.0 => (3, true, 250.0),
            w if w >= 900.0 => (2, true, 220.0),
            w if w >= 700.0 => (1, true, 200.0),
            w if w >= 520.0 => (0, false, 220.0),
            w if w >= 440.0 => (0, false, 170.0),
            _ => (0, false, 150.0),
        };
        Self {
            chips,
            words,
            ask: width >= 380.0,
            status_w,
        }
    }
}

fn bar(s: &UiState, t: &Theme, cx: &Cx<UiState>, live: &LiveUi, width: f32) -> El {
    let mut fit = Fit::at(width);
    if live.changes.is_empty() && fit.words {
        // No chips yet, so what someone works on can stand there in more words.
        fit.status_w += 110.0;
    }
    // With modules to keep, the look has its own button on its change.
    let keep = live.to_keep();
    let now = Slots {
        undo: !live.changes.is_empty() && !live.paused,
        keep: keep.is_some() && !live.paused,
    };
    let held = s.live.still.hold(cx, width, now);
    let slots = held.map_or(now, |h| h.slots);
    let asks_to_end = s.live.end_until.is_some() && !live.changes.is_empty();
    let tone = if live.paused { t.warning } else { t.agent };
    let mut pill = motion::pop_in(
        row()
            .key(BAR)
            .h(BAR_H)
            .max_w(width)
            .pl(12.0)
            .pr(5.0)
            .gap(8.0)
            .radius(BAR_H * 0.5)
            .center_y()
            .fill(t.float.alpha(if t.dark { 0.86 } else { 0.92 }))
            .backdrop_blur(20.0)
            .border(1.0, tone.alpha(0.45))
            .shadow(12.0, 30.0, t.shadow)
            .shadow(0.0, 18.0, tone.alpha(0.14))
            .role("toolbar")
            .label("Live changes")
            .on_hover_change(|s: &mut UiState, inside, _: &mut Tx| s.live.still.hover.set(inside))
            .on_background_press(|_: &mut UiState| {}),
    )
    .child(status(t, live, &fit, held.map(|h| h.status_w)))
    .children(stop_button(t, live, &fit));
    if let Some(waiting) = grant::waiting(s) {
        let name = plain(&waiting.client, 24);
        let says = format!("“{name}” wants to connect");
        let shown = match fit.chips {
            0 => "Connect?",
            1 => "Someone wants to connect",
            _ => &says,
        };
        pill = pill.child(notice(t, &says, shown, &fit, |s| {
            s.live.grant.review = true;
        }));
    } else if let Some(waiting) = &live.permission {
        let says = match plain(&waiting.client, 24) {
            name if name.is_empty() => "Your change needs your permission".to_owned(),
            name => format!("{name} needs your permission"),
        };
        let shown = match fit.chips {
            0 => "",
            1 => "Needs your permission",
            _ => &says,
        };
        let module = waiting.module.clone();
        pill = pill.child(notice(t, &says, shown, &fit, move |s| {
            let module = module.clone();
            send(s, LiveCmd::Review { module });
        }));
    } else if !live.changes.is_empty() && (fit.chips > 0 || s.live.end_until.is_none()) {
        // A narrow bar gives this room to the question End asks.
        pill = pill.child(changes(t, live, s.live.card, &fit));
    }
    if let Some(held) = held {
        pill = pill.child(el().grow(1.0).min_w(0.0));
        pill = if asks_to_end {
            pill.min_w(held.width)
        } else {
            pill.w(held.width)
        };
    }
    let mut buttons = row()
        .key("live-bar-buttons")
        .gap(2.0)
        .center_y()
        .shrink_by(0.0);
    if fit.ask {
        buttons = buttons.child(button(
            t,
            &fit,
            Button::new("ask", "pencil", "Ask"),
            |s, tx| {
                super::ask::toggle(s, tx);
            },
        ));
    }
    if slots.undo {
        buttons = buttons.child(button(
            t,
            &fit,
            Button {
                help: "Undo the latest change",
                on: now.undo,
                ..Button::new("undo", "undo", "Undo")
            },
            |s, _| send(s, LiveCmd::Undo { to: None }),
        ));
    }
    buttons = buttons.child(if live.paused {
        button(
            t,
            &fit,
            Button {
                help: "Show and run live changes again",
                strong: true,
                // The same key as Pause, so focus stays on it.
                ..Button::new("pause", "", "Resume")
            },
            |s, _| send(s, LiveCmd::Resume),
        )
    } else {
        button(
            t,
            &fit,
            Button {
                help: "Stop and hide live changes",
                keys: super::WAY_OUT_KEYS,
                ..Button::new("pause", "pause", "Pause")
            },
            |s, _| super::pause(s),
        )
    });
    if slots.keep {
        buttons = buttons.child(button(
            t,
            &fit,
            Button {
                help: match &keep {
                    Some(LiveCmd::Keep { module: None }) => "Install what was built, so it stays",
                    Some(LiveCmd::Keep { module: Some(what) }) if what.is_empty() => {
                        "Write the look to config.mr, so it stays"
                    }
                    _ => "Write the keys to config.mr, so they stay",
                },
                on: now.keep,
                ..Button::new("keep", "check", "Keep")
            },
            move |s, _| {
                if let Some(keep) = &keep {
                    send(s, keep.clone());
                }
            },
        ));
    }
    pill.child(buttons.child(end_button(s, t, live, &fit)))
}

/// A module that could be installed.
fn keepable(c: &LiveChangeView) -> bool {
    c.of_module().is_some() && c.state == LiveChangeState::Applied
}

/// A change of keys, which is kept in the config too.
fn is_bound(c: &LiveChangeView) -> bool {
    c.is_keys() && c.state == LiveChangeState::Applied
}

/// A change to the look, which is kept in the config.
fn is_look(c: &LiveChangeView) -> bool {
    c.module.is_empty() && c.state == LiveChangeState::Applied
}

/// Stops an agent, right beside the status. Says whom, unless the status just named them.
fn stop_button(t: &Theme, live: &LiveUi, fit: &Fit) -> Option<El> {
    let i = live.clients.iter().position(|c| c.can_stop)?;
    let c = &live.clients[i];
    let session = c.session.clone();
    let name = plain(&c.name, 24);
    let shown = if i == 0 && !live.paused {
        "Stop".to_owned()
    } else {
        format!("Stop {}", plain(&c.name, 14))
    };
    Some(motion::quick(
        pressable(row().key("live-bar-stop"), t)
            .h(24.0)
            .px(if fit.words { 9.0 } else { 7.0 })
            .gap(5.0)
            .radius(12.0)
            .center_y()
            .shrink_by(0.0)
            .fill(t.raised)
            .border(1.0, t.hairline_strong)
            .hover_fill(t.error.alpha(0.16))
            .label(format!("Stop {name}"))
            .help(format!("Stop {name}. What it changed so far stays."))
            .on_press(move |s: &mut UiState| {
                let session = session.clone();
                send(s, LiveCmd::Stop { session });
            })
            .child(icon(&STOP, 10.0).color(t.error).shrink_by(0.0))
            .children(fit.words.then(|| {
                text(shown)
                    .font(TextStyle::new(11.0, 650.0))
                    .color(t.text)
                    .nowrap()
            })),
    ))
}

fn status(t: &Theme, live: &LiveUi, fit: &Fit, held: Option<f32>) -> El {
    let strong = |s: String| {
        text(s)
            .font(TextStyle::new(11.5, 700.0))
            .color(t.text)
            .nowrap()
    };
    let quiet = |s: String| {
        text(s)
            .font(TextStyle::new(11.5, 500.0))
            .color(t.muted)
            .min_w(0.0)
            .truncate()
    };
    let n = live.changes.len();
    let counted = match n {
        1 => "1 change".to_owned(),
        n => format!("{n} changes"),
    };
    let (lead, name, rest) = if live.paused {
        let rest = if n == 0 {
            "live changes are off".to_owned()
        } else {
            format!("{counted} hidden")
        };
        let lead = el()
            .size(20.0, 20.0)
            .radius(10.0)
            .center()
            .shrink_by(0.0)
            .fill(t.warning)
            .child(icons::glyph("pause", 11.0, t.on_warning));
        (vec![lead], "Paused".to_owned(), rest)
    } else {
        let face = el()
            .size(20.0, 20.0)
            .radius(10.0)
            .center()
            .shrink_by(0.0)
            .fill(t.agent)
            .child(mark::bolt(11.0, t.on_agent));
        match live.clients.first() {
            Some(c) => {
                let name = plain(&c.name, 24);
                let does = plain(&c.activity, 80);
                (
                    vec![super::presence(t, c.working), face],
                    if name.is_empty() {
                        "A client".to_owned()
                    } else {
                        name
                    },
                    if does.is_empty() {
                        "is connected".to_owned()
                    } else {
                        does
                    },
                )
            }
            None if n == 0 => (vec![face], "Live".to_owned(), "nobody connected".to_owned()),
            None => (
                vec![face],
                "Live".to_owned(),
                format!("{counted}, not kept"),
            ),
        }
    };
    let spoken = format!("{name} {rest}");
    let more = live.clients.len().saturating_sub(1);
    row()
        .key("live-bar-status")
        .gap(8.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .children(lead)
        .child(
            // As wide as its text up to a limit, so a long activity never moves the buttons.
            held.map_or_else(row, |w| row().w(w))
                .key(ACTIVITY)
                .gap(4.0)
                .center_y()
                .min_w(0.0)
                .max_w(fit.status_w)
                .shrink()
                .live_region(rune::LiveRegion::Polite)
                .label(spoken.clone())
                .help(spoken)
                .child(strong(name).shrink_by(0.0))
                .child(quiet(rest)),
        )
        .children((more > 0 && !live.paused).then(|| {
            let names: Vec<String> = live.clients[1..]
                .iter()
                .map(|c| plain(&c.name, 40))
                .collect();
            el().key("live-bar-more")
                .h(18.0)
                .px(6.0)
                .radius(9.0)
                .center()
                .shrink_by(0.0)
                .fill(t.agent.alpha(0.16))
                .label(format!("Also connected: {}", names.join(", ")))
                .help(names.join("\n"))
                .child(
                    text(format!("+{more}"))
                        .font(TextStyle::new(10.5, 700.0))
                        .color(t.agent)
                        .nowrap(),
                )
        }))
}

/// Someone waits for an answer; the prompt itself waits until typing stops.
fn notice(
    t: &Theme,
    says: &str,
    shown: &str,
    fit: &Fit,
    review: impl Fn(&mut UiState) + 'static,
) -> El {
    let word = |s: &str, color| {
        text(s.to_owned())
            .font(TextStyle::new(11.0, 600.0))
            .color(color)
            .nowrap()
    };
    chip_shell(t, "live-bar-review".to_owned(), t.warning, false)
        .shrink_by(0.0)
        .label(format!("{says}. Review"))
        .help(says.to_owned())
        .on_press(review)
        .child(icons::glyph("bell", 11.0, t.warning))
        .children((!shown.is_empty()).then(|| word(shown, t.text).max_w(270.0).truncate()))
        .children((fit.words || shown.is_empty()).then(|| word("Review", t.warning)))
}

/// The latest changes as chips, newest last, next to the buttons that act on it.
fn changes(t: &Theme, live: &LiveUi, open: Option<u64>, fit: &Fit) -> El {
    let from = live.changes.len().saturating_sub(fit.chips);
    let mut out = row().key("live-bar-changes").gap(4.0).center_y();
    if fit.chips > 0 {
        out = out.min_w(0.0).shrink();
    } else {
        out = out.shrink_by(0.0);
    }
    if from > 0 {
        let newest = live.changes.last().map_or(0, |c| c.id);
        // The narrowest bar says it like the wide one does next to its chips.
        let count = fit.chips > 0 || fit.status_w <= 150.0;
        let label = if !count {
            match from {
                1 => "1 change".to_owned(),
                n => format!("{n} changes"),
            }
        } else {
            from.to_string()
        };
        let on = open.is_some() && fit.chips == 0;
        out = out.child(
            chip_shell(t, "live-bar-history".to_owned(), t.agent, on)
                .shrink_by(0.0)
                .label("Show live changes")
                .help("Show live changes")
                .on_press(move |s: &mut UiState, tx: &mut Tx| toggle_card(s, newest, tx))
                .children(count.then(|| icons::glyph("history", 11.0, t.muted)))
                .child(
                    text(label)
                        .font(TextStyle::new(11.0, 600.0))
                        .color(t.text)
                        .nowrap(),
                ),
        );
    }
    for c in &live.changes[from..] {
        let id = c.id;
        let title = title(c);
        let mut chip = chip_shell(t, format!("live-chip-{id}"), t.agent, open == Some(id))
            .label(format!("Live change: {title}"))
            .help(title.clone())
            .on_press(move |s: &mut UiState, tx: &mut Tx| toggle_card(s, id, tx));
        chip = chip.children(state_glyph(t, &c.state, 11.0)).child(
            text(title)
                .font(TextStyle::new(11.0, 550.0))
                .color(if live.paused { t.muted } else { t.text })
                .max_w(128.0)
                .min_w(0.0)
                .truncate(),
        );
        out = out.child(chip);
    }
    out
}

fn toggle_card(s: &mut UiState, id: u64, tx: &mut Tx) {
    if s.live.card.is_some() {
        // A chip for another change moves the card there.
        let close = s.live.card == Some(id);
        s.live.card = (!close).then_some(id);
    } else {
        s.live.card = Some(id);
    }
    // From the keyboard, the card is the next stop. A click leaves focus in the text.
    if s.live.card.is_some() && tx.focus_within(BAR) {
        tx.focus_when_shown(CARD, true);
    }
}

fn title(c: &LiveChangeView) -> String {
    let note = plain(&c.note, 240);
    if !note.is_empty() {
        return note;
    }
    match c.of_module() {
        Some(module) => mark::module_name(module),
        None if c.is_keys() => "Changed keys".to_owned(),
        None => "Style change".to_owned(),
    }
}

fn state_glyph(t: &Theme, state: &LiveChangeState, size: f32) -> Option<El> {
    match state {
        LiveChangeState::Applied => None,
        LiveChangeState::Waiting => Some(icons::glyph("clock", size, t.warning)),
        LiveChangeState::RolledBack(_) => Some(icons::glyph("alert", size, t.error)),
    }
}

fn chip_shell(t: &Theme, key: String, tone: Color, on: bool) -> El {
    motion::quick(
        pressable(row().key(key), t)
            .h(24.0)
            .px(9.0)
            .gap(5.0)
            .radius(12.0)
            .center_y()
            .min_w(0.0)
            .shrink()
            .fill(if on { tone.alpha(0.2) } else { t.raised })
            .border(
                1.0,
                if on {
                    tone.alpha(0.6)
                } else {
                    t.hairline_strong
                },
            )
            .hover_fill(tone.alpha(0.14)),
    )
}

/// A control that clicks without taking focus, and that the keyboard can reach.
pub(crate) fn pressable(e: El, t: &Theme) -> El {
    e.role("button")
        .focusable(true)
        .keyboard_focus_only()
        .preserve_focus_on_press(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.accent)
        .press_scale(0.96)
}

struct Button {
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    help: &'static str,
    keys: &'static [&'static str],
    strong: bool,
    /// Off only while the bar holds a place for it.
    on: bool,
}

impl Button {
    const fn new(id: &'static str, icon: &'static str, label: &'static str) -> Self {
        Self {
            id,
            icon,
            label,
            help: "",
            keys: &[],
            strong: false,
            on: true,
        }
    }
}

fn button(t: &Theme, fit: &Fit, b: Button, press: impl Fn(&mut UiState, &mut Tx) + 'static) -> El {
    let help = if b.help.is_empty() { b.label } else { b.help };
    let color = if b.strong { t.on_warning } else { t.muted };
    let glyph = if b.icon.is_empty() {
        icon(&PLAY, 11.0).color(color).shrink_by(0.0)
    } else {
        icons::glyph(b.icon, 12.0, color)
    };
    let (help, keys) = if b.id == "ask" {
        ("Say what should change", super::ASK_KEYS)
    } else {
        (help, b.keys)
    };
    let mut e = pressable(row().key(format!("live-bar-{}", b.id)), t)
        .h(24.0)
        .px(if fit.words { 8.0 } else { 7.0 })
        // Pause and Resume take the same room.
        .min_w(if b.id == "pause" && fit.words {
            76.0
        } else {
            0.0
        })
        .justify_center()
        .gap(5.0)
        .radius(12.0)
        .center_y()
        .shrink_by(0.0)
        .label(b.label)
        .disabled(!b.on)
        .opacity(if b.on { 1.0 } else { 0.4 })
        .help(help)
        .child(glyph);
    if b.on {
        e = e.on_press(press);
    }
    e = if b.strong {
        e.fill(t.warning).hover_fill(t.warning.alpha(0.85))
    } else if b.on {
        e.hover_fill(t.raised)
    } else {
        e
    };
    if !keys.is_empty() {
        e = e.help_keys(keys.iter().copied());
    }
    if fit.words || b.strong {
        e = e.child(
            text(b.label)
                .font(TextStyle::new(11.0, 650.0))
                .color(if b.strong { t.on_warning } else { t.text })
                .nowrap(),
        );
    }
    motion::quick(e)
}

/// End takes live changes down, so with something to lose it asks once more, in place.
fn end_button(s: &UiState, t: &Theme, live: &LiveUi, fit: &Fit) -> El {
    let n = live.changes.len();
    let sure = s.live.end_until.is_some() && n > 0;
    // The question whether to lose them is Zeile's own, so no style can hide it.
    let plain = s.plain_theme();
    let t = if sure { &*plain } else { t };
    let label = match (sure, n) {
        (false, _) => "End".to_owned(),
        (true, 1) => "Discard 1 change?".to_owned(),
        (true, n) => format!("Discard {n} changes?"),
    };
    let mut e = pressable(row().key("live-bar-end"), t)
        .h(24.0)
        .px(if fit.words || sure { 8.0 } else { 7.0 })
        .gap(5.0)
        .radius(12.0)
        .center_y()
        .shrink_by(0.0)
        .label(if sure {
            format!("{label} Press again to end")
        } else {
            "End live sessions".to_owned()
        })
        .help(if sure {
            "Press again to end and take the changes down"
        } else {
            "End live sessions and take down what you did not keep"
        })
        .on_press(|s: &mut UiState, tx: &mut Tx| {
            let lose = s.host.live().is_some_and(|l| !l.changes.is_empty());
            if lose && s.live.end_until.is_none() {
                s.live.end_until = Some(tx.clock() + CONFIRM_SECS);
                tx.wake_after(std::time::Duration::from_secs_f64(CONFIRM_SECS));
            } else {
                s.live.end_until = None;
                s.live.card = None;
                send(s, LiveCmd::End { session: None });
            }
        })
        .child(icons::glyph(
            "x",
            12.0,
            if sure { t.error } else { t.muted },
        ));
    e = if sure {
        e.fill(t.error.alpha(0.16)).hover_fill(t.error.alpha(0.26))
    } else {
        e.hover_fill(t.raised)
    };
    if fit.words || sure {
        e = e.child(
            text(label)
                .font(TextStyle::new(11.0, 650.0))
                .color(if sure { t.error } else { t.text })
                .nowrap(),
        );
    }
    let e = motion::quick(e);
    if s.host.style().layers.is_empty() {
        return e;
    }
    // Always there, so the button keeps the keyboard when it starts to ask.
    let ground = el().shrink_by(0.0).radius(12.0);
    let ground = if sure { ground.fill(t.bg) } else { ground };
    ground.child(e)
}

/// The changes, newest first, with the open one spelled out.
fn card(t: &Theme, live: &LiveUi, open: u64, width: f32) -> El {
    let mut list = col()
        .key(CARD)
        .w(width)
        .padding(6.0)
        .gap(2.0)
        .radius(12.0)
        .fill(t.float.alpha(0.96))
        .backdrop_blur(20.0)
        .border(1.0, t.hairline_strong)
        .shadow(12.0, 30.0, t.shadow)
        .shadow(1.0, 3.0, t.shadow)
        .role("group")
        .label("Live changes, newest first")
        .on_background_press(|_: &mut UiState| {});
    let at = live.changes.iter().rposition(|c| c.id == open);
    let at = at.unwrap_or(live.changes.len() - 1);
    // The newest rows, or the ones around an older open change.
    let end = (at + MAX_ROWS.div_ceil(2))
        .max(MAX_ROWS)
        .min(live.changes.len());
    let end = if live.changes.len() - at <= MAX_ROWS {
        live.changes.len()
    } else {
        end
    };
    let start = end.saturating_sub(MAX_ROWS);
    for i in (start..end).rev() {
        list = list.child(change_row(t, live, i, i == at));
    }
    motion::pop_in(list)
}

fn change_row(t: &Theme, live: &LiveUi, i: usize, open: bool) -> El {
    let c = &live.changes[i];
    let id = c.id;
    let newer = live.changes.len() - 1 - i;
    let head = motion::quick(
        pressable(row().key(format!("live-change-{id}")), t)
            .w_full()
            .min_h(28.0)
            .py(if open { 6.0 } else { 0.0 })
            .px(8.0)
            .gap(8.0)
            .radius(7.0)
            .center_y()
            .hover_fill(t.raised)
            .label(title(c))
            .expanded(open)
            .on_press(move |s: &mut UiState| s.live.card = Some(id))
            .child(state_glyph(t, &c.state, 12.0).unwrap_or_else(|| {
                el().size(12.0, 12.0).center().shrink_by(0.0).child(
                    el().size(6.0, 6.0).radius(3.0).fill(if open {
                        t.agent
                    } else {
                        t.agent.alpha(0.45)
                    }),
                )
            }))
            .child({
                let line = text(title(c))
                    .font(TextStyle::new(12.0, if open { 650.0 } else { 500.0 }))
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0);
                if open { line.wrap() } else { line.truncate() }
            })
            .children((!open).then(|| {
                text(module_label(c))
                    .font(TextStyle::new(11.0, 450.0))
                    .color(t.dim)
                    .max_w(110.0)
                    .min_w(0.0)
                    .truncate()
            })),
    );
    if !open {
        return head;
    }
    let quiet = |s: String, color| {
        text(s)
            .font(TextStyle::new(11.5, 450.0))
            .color(color)
            .min_w(0.0)
            .wrap()
    };
    let mut meta = vec![module_label(c)];
    if c.of_module().is_some() {
        meta.push(format!("version {}", c.generation));
    }
    let by = if c.yours {
        "you".to_owned()
    } else {
        plain(&c.client, 32)
    };
    if !by.is_empty() {
        meta.push(format!("by {by}"));
    }
    let state = match &c.state {
        LiveChangeState::Applied => None,
        LiveChangeState::Waiting => Some(quiet(
            if c.is_keys() {
                "Waits for you, because some of these keys do something already."
            } else {
                "Waits for your approval of what it may do."
            }
            .to_owned(),
            t.warning,
        )),
        LiveChangeState::RolledBack(why) => Some(quiet(
            format!("Zeile took it back: {}", plain(why, 200)),
            t.error,
        )),
    };
    let undo = match newer {
        0 => small(
            t,
            format!("live-change-{id}-undo"),
            "undo",
            ("Undo", " this change"),
            move |s, _| {
                // Another change may have landed since this was drawn.
                let newest = s.host.live().and_then(|l| l.changes.last());
                if newest.is_some_and(|c| c.id == id) {
                    send(s, LiveCmd::Undo { to: None });
                }
            },
        ),
        n => {
            let changes = if n == 1 { " change" } else { " changes" };
            small(
                t,
                // Another key than the button above: a press that began on one must not end
                // on the other.
                format!("live-change-{id}-undo-newer"),
                "undo",
                (&format!("Undo {n} newer"), changes),
                move |s, _| {
                    s.live.card = None;
                    send(s, LiveCmd::Undo { to: Some(id) });
                },
            )
        }
    };
    let mut actions = row().w_full().gap(6.0).pt(3.0).child(undo);
    if c.of_module().is_some() && !matches!(c.state, LiveChangeState::RolledBack(_)) {
        let module = c.module.clone();
        actions = actions.child(small(
            t,
            format!("live-change-{id}-edit"),
            "code",
            (
                "Edit code",
                &format!(" of {}", mark::module_name(&c.module)),
            ),
            move |s, tx| {
                s.live.card = None;
                // The keyboard goes to the tab.
                tx.blur();
                let module = module.clone();
                send(s, LiveCmd::Edit { module });
            },
        ));
    }
    if keepable(c) || is_look(c) || is_bound(c) {
        let module = c.module.clone();
        let (keep, what) = if is_look(c) {
            ("Keep the look", String::new())
        } else if is_bound(c) {
            ("Keep the keys", String::new())
        } else {
            ("Keep", format!(" {}", mark::module_name(&c.module)))
        };
        actions = actions.child(small(
            t,
            format!("live-change-{id}-keep"),
            "check",
            (keep, &what),
            move |s, _| {
                send(
                    s,
                    LiveCmd::Keep {
                        module: Some(module.clone()),
                    },
                );
            },
        ));
    }
    col()
        .key(format!("live-change-{id}-open"))
        .w_full()
        .radius(8.0)
        .fill(t.agent.alpha(0.08))
        .child(head)
        .child(
            col()
                .w_full()
                .pl(28.0)
                .pr(8.0)
                .pb(9.0)
                .gap(4.0)
                .child(quiet(meta.join(" · "), t.muted))
                .children(state)
                .child(actions),
        )
}

fn module_label(c: &LiveChangeView) -> String {
    match c.of_module() {
        Some(module) => mark::module_name(module),
        None if c.is_keys() => "keys".to_owned(),
        None => "appearance".to_owned(),
    }
}

/// A small button that reads `shown`, and `rest` after it for who cannot see what it is about.
fn small(
    t: &Theme,
    key: String,
    glyph: &'static str,
    (shown, rest): (&str, &str),
    press: impl Fn(&mut UiState, &mut Tx) + 'static,
) -> El {
    motion::quick(
        pressable(row().key(key), t)
            .h(24.0)
            .px(9.0)
            .gap(5.0)
            .radius(7.0)
            .center_y()
            .min_w(0.0)
            .shrink()
            .fill(t.raised)
            .border(1.0, t.hairline_strong)
            .hover_fill(t.agent.alpha(0.14))
            .label(format!("{shown}{rest}"))
            .on_press(press)
            .child(icons::glyph(glyph, 12.0, t.muted))
            .child(
                text(shown.to_owned())
                    .font(TextStyle::new(11.0, 600.0))
                    .color(t.text)
                    .min_w(0.0)
                    .truncate(),
            ),
    )
}
