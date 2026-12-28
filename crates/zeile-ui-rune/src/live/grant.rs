//! The prompt that lets a client into the window.
//!
//! It is Zeile's own: drawn last, over a scrim that covers every plugin, with a shield no
//! plugin can name. It opens on its own once the person has stopped typing, but then it
//! takes no key: whoever types on goes on where they were, and it waits in the bar. Its
//! buttons take clicks, and keys after F6 or Review, once it has been on screen,
//! undisturbed, for [`ARM_SECS`]. No answer but Deny starts out focused.

use rune::tok::TextStyle;
use rune::{El, Icon, Key, KeyEvent, Mods, ScrollSpec, Tx, col, el, icon, row, text};
use zeile_protocol::live::LiveScope;

use super::{LiveCmd, LiveGrantPrompt, WAY_OUT_KEYS, plain, send};
use crate::chrome::keycap;
use crate::motion;
use crate::overlay::{panel_card, scrim};
use crate::state::UiState;
use crate::theme::Theme;

/// Quiet time before the prompt takes an answer.
pub(super) const ARM_SECS: f64 = 0.5;
/// How long the person must have stopped typing before the prompt appears.
const PAUSE_SECS: f64 = 3.0;
/// How long focus must rest on a button before a key presses it.
const REST_SECS: f64 = ARM_SECS;
const CARD_W: f32 = 460.0;

const DENY: &str = "live-grant-deny";
const INTERFACE: &str = "live-grant-interface";
const EDIT: &str = "live-grant-edit";
/// Focus order. Deny comes first and has focus when the prompt opens.
const CHOICES: [&str; 3] = [DENY, INTERFACE, EDIT];
/// What each of [`CHOICES`] says.
const ANSWERS: [&str; 3] = [
    "Deny",
    "Allow the interface only",
    "Allow the interface and text edits",
];

/// Marks Zeile's own questions about agents. Not in the icon table plugins draw from.
pub(crate) static SHIELD: Icon = Icon {
    name: "zeile-trusted-shield",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/><path d="m9 12 2 2 4-4"/></g>"#,
};

/// The prompt on screen.
pub(super) struct Shown {
    pub prompt: LiveGrantPrompt,
    armed_at: f64,
    /// The person went to it, so it has the keyboard.
    entered: bool,
    /// Drawn as ready. Follows `armed_at` a frame behind.
    ready: bool,
    focus: usize,
    /// When focus last moved. A Tab typed in passing must not aim the Enter after it.
    moved_at: f64,
}

#[derive(Default)]
pub(super) struct Grant {
    pub shown: Option<Shown>,
    /// The person asked to see it now instead of at the next pause.
    pub review: bool,
    answered: Option<u64>,
    /// This one went back into the bar, and stays there until the person asks for it.
    aside: Option<u64>,
}

impl Grant {
    pub(super) fn is_uninvited(&self) -> bool {
        self.shown.as_ref().is_some_and(|shown| !shown.entered)
    }
}

/// The person goes to the open prompt. Deny is chosen, and nothing counts for a moment.
pub(super) fn enter(s: &mut UiState, tx: &mut Tx) {
    let now = tx.clock();
    let Some(shown) = &mut s.live.grant.shown else {
        return;
    };
    shown.entered = true;
    shown.ready = false;
    shown.focus = 0;
    shown.moved_at = now;
    shown.armed_at = now + ARM_SECS;
    // The key this came from may do nothing else in the window.
    s.live.grant.review = true;
    s.live.card = None;
    tx.focus_when_shown(DENY.to_owned(), true);
    tx.wake_after(std::time::Duration::from_secs_f64(ARM_SECS));
}

/// Takes the prompt down without an answer.
pub(super) fn step_back(s: &mut UiState) {
    let grant = &mut s.live.grant;
    grant.review = false;
    grant.aside = grant.shown.take().map(|shown| shown.prompt.id);
}

/// Shows, updates, or takes down the prompt. Returns whether the window must repaint.
pub(super) fn poll(s: &mut UiState, now: f64, tx: &mut Tx) -> bool {
    // Approval and quit prompts are answered first; one trusted question at a time.
    let blocked = s.host.capability_prompt().is_some() || s.host.quit_confirm().is_some();
    let wanted = s
        .host
        .live()
        .and_then(|l| l.grant.clone())
        .filter(|p| !blocked && s.live.grant.answered != Some(p.id));
    let Some(prompt) = wanted else {
        if !blocked {
            s.live.grant.review = false;
        }
        return s.live.grant.shown.take().is_some();
    };
    if let Some(shown) = &mut s.live.grant.shown
        && shown.prompt == prompt
    {
        let left = shown.armed_at - now;
        if left > 0.0 {
            tx.wake_after(std::time::Duration::from_secs_f64(left));
        }
        let ready = left <= 0.0;
        return std::mem::replace(&mut shown.ready, ready) != ready;
    }
    let typed = s.live.typed_at.map_or(f64::INFINITY, |t| now - t);
    let entered = s.live.grant.review;
    // The bar already says that someone waits, so waiting itself repaints nothing.
    if !entered && (super::occupied(s) || s.live.grant.aside == Some(prompt.id)) {
        return s.live.grant.shown.take().is_some();
    }
    if typed < PAUSE_SECS && !entered {
        tx.wake_after(std::time::Duration::from_secs_f64(PAUSE_SECS - typed));
        return s.live.grant.shown.take().is_some();
    }
    s.live.grant.shown = Some(Shown {
        prompt,
        entered,
        armed_at: now + ARM_SECS,
        ready: false,
        focus: 0,
        moved_at: now,
    });
    if entered {
        s.inspect.stop();
        s.guide = Default::default();
        s.surface_menu = None;
        enter(s, tx);
    }
    tx.wake_after(std::time::Duration::from_secs_f64(ARM_SECS));
    true
}

/// Every key once the person went to the prompt. Nothing gets past it.
pub(super) fn on_key(s: &mut UiState, ev: &KeyEvent, tx: &mut Tx) {
    let now = tx.clock();
    let Some(shown) = &mut s.live.grant.shown else {
        return;
    };
    let aims = !tx.key_repeat();
    let armed = aims && now >= shown.armed_at && now >= shown.moved_at + REST_SECS;
    let plain_key = ev.mods == Mods::default();
    let page = match ev.key {
        Key::PageUp => -1,
        Key::PageDown => 1,
        _ => 0,
    };
    if plain_key && page != 0 {
        // An answer that scrolls away is no longer the one Enter gives.
        shown.focus = 0;
        shown.moved_at = now;
        tx.focus(DENY, true);
        // One of the two has more than fits.
        for area in ["live-grant-body", "live-grant-facts"] {
            tx.scroll_page(area, page);
        }
        return;
    }
    let step = match ev.key {
        Key::Tab if ev.mods.shift => Some(CHOICES.len() - 1),
        Key::Tab | Key::Right | Key::Down => Some(1),
        Key::Left | Key::Up => Some(CHOICES.len() - 1),
        _ => None,
    };
    if let Some(step) = step.filter(|_| aims && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.cmd) {
        shown.focus = (shown.focus + step) % CHOICES.len();
        shown.moved_at = now;
        tx.focus(CHOICES[shown.focus], true);
        // In a low window the choices scroll with the text.
        if shown.focus != 0 {
            tx.scroll_into_view(CHOICES[shown.focus]);
        }
        return;
    }
    // Not the space bar, which someone who types on is likely to press.
    let press = ev.key == Key::Enter;
    let choice = shown.focus;
    if armed && plain_key && press {
        answer(s, choice);
    } else if plain_key && ev.key == Key::Escape {
        step_back(s);
    } else {
        // Someone is typing: this is not an answer, and neither is what follows at once.
        shown.focus = 0;
        tx.focus(DENY, true);
        shown.armed_at = now + ARM_SECS;
        tx.wake_after(std::time::Duration::from_secs_f64(ARM_SECS));
    }
}

fn answer(s: &mut UiState, choice: usize) {
    let Some(shown) = s.live.grant.shown.take() else {
        return;
    };
    let id = shown.prompt.id;
    s.live.grant.answered = Some(id);
    s.live.grant.review = false;
    send(
        s,
        match choice {
            1 => LiveCmd::Grant {
                id,
                scope: LiveScope::Interface,
            },
            2 => LiveCmd::Grant {
                id,
                scope: LiveScope::Edit,
            },
            _ => LiveCmd::Deny { id },
        },
    );
}

/// Turns the client away as part of the way out, also while its prompt still waits for a
/// pause in typing.
pub(super) fn refuse(s: &mut UiState) {
    if let Some(id) = waiting(s).map(|prompt| prompt.id) {
        s.live.grant.answered = Some(id);
        send(s, LiveCmd::Deny { id });
    } else {
        answer(s, 0);
    }
}

/// The client that waits for a pause in typing before its prompt appears.
pub(super) fn waiting(s: &UiState) -> Option<&LiveGrantPrompt> {
    let grant = &s.live.grant;
    s.host
        .live()?
        .grant
        .as_ref()
        .filter(|p| grant.shown.is_none() && grant.answered != Some(p.id))
}

/// Draws the prompt, or nothing.
pub(super) fn modal(s: &UiState, t: &Theme, window: (f32, f32)) -> Option<El> {
    let shown = s.live.grant.shown.as_ref()?;
    let name = plain(&shown.prompt.client, 40);
    let quiet = |line: &str| {
        text(line.to_owned())
            .font(TextStyle::new(12.0, 400.0))
            .color(t.muted)
            .min_w(0.0)
            .wrap()
    };
    let head = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            el().size(36.0, 36.0)
                .radius(10.0)
                .center()
                .shrink_by(0.0)
                .fill(t.agent.alpha(0.16))
                .child(icon(&SHIELD, 20.0).color(t.agent)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("Let this client change Zeile?")
                        .font(TextStyle::new(16.0, 700.0))
                        .color(t.text)
                        .wrap(),
                )
                .child(quiet("It can change this window while you work.")),
        );
    let field = |label: &str, value: El| {
        col()
            .grow(1.0)
            .w(0.0)
            .min_w(0.0)
            .gap(3.0)
            .child(
                text(label.to_owned())
                    .font(TextStyle::new(10.5, 600.0))
                    .color(t.dim)
                    .nowrap(),
            )
            .child(value)
    };
    let who = row()
        .key("live-grant-who")
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(12.0)
        .radius(8.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .child(field(
            "It calls itself",
            text(if name.is_empty() {
                "(no name)".to_owned()
            } else {
                name.clone()
            })
            .key("live-grant-client")
            .font(TextStyle::new(15.0, 650.0))
            .color(t.text)
            .h(22.0)
            .min_w(0.0)
            .truncate(),
        ))
        .child(field(
            "Check that it shows this code",
            text(plain(&shown.prompt.code, 16))
                .key("live-grant-code")
                .font(TextStyle::new(15.5, 700.0).mono())
                .color(t.text)
                .h(22.0)
                .nowrap(),
        ));
    let fact = |mark: &'static str, tone, line: &str| {
        row()
            .w_full()
            .gap(8.0)
            .items_start()
            .child(
                el().h(17.0)
                    .center()
                    .shrink_by(0.0)
                    .child(crate::icons::glyph(mark, 12.0, tone)),
            )
            .child(
                text(line.to_owned())
                    .font(TextStyle::new(12.5, 450.0))
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            )
    };
    // `max` names of modules, each cut to `chars`, and how many more there are.
    let names = |all: &[String], max: usize, chars: usize| {
        let shown = all.iter().take(max);
        let mut names: Vec<_> = shown
            .map(|m| plain(&super::mark::module_name(m), chars))
            .collect();
        if all.len() > max {
            names.push(format!("{} more", all.len() - max));
        }
        names.join(", ")
    };
    let continues = (!shown.prompt.continues.is_empty()).then(|| {
        fact(
            "history",
            t.warning,
            &format!(
                "It takes over what a client with this name left here: {}.",
                names(&shown.prompt.continues, 4, 24)
            ),
        )
        .key("live-grant-continues")
    });
    // The yes covers these too, so the person reads them before anything about later questions.
    // Names may be cut, but no permission may be.
    let keeps = &shown.prompt.keeps;
    let kept = (!keeps.is_empty()).then(|| {
        let each = keeps.iter();
        let each = each.map(|(may, modules)| format!("{may} ({})", names(modules, 2, 14)));
        let all = each.collect::<Vec<_>>().join(", ");
        fact(
            "shield-alert",
            t.warning,
            &format!("Already allowed: {all}."),
        )
        .key("live-grant-keeps")
    });
    let (ask_first, any_button) = if keeps.is_empty() {
        ("It must ask you first", "a button")
    } else {
        ("Apart from that, it must ask you first", "any other button")
    };
    let facts = col()
        .key("live-grant-facts")
        .w_full()
        .gap(6.0)
        .px(2.0)
        .children(continues)
        .children(kept)
        .child(fact(
            "check",
            t.success,
            "It can add and restyle panels, buttons and commands, move around, and read the open file and its folder’s file names.",
        ))
        .child(fact(
            "circle-help",
            t.warning,
            &format!("{ask_first} to run commands, read other files, use Git, or go online."),
        ))
        .child(fact(
            "x",
            t.error,
            "It can never approve its own requests or save a change for next time. Only you can.",
        ));
    let choice = |index: usize, title: &str, detail: &str| {
        let key = CHOICES[index];
        motion::quick(
            row()
                .key(key)
                .w_full()
                .px(12.0)
                .py(9.0)
                .gap(10.0)
                .radius(9.0)
                .center_y()
                .fill(t.raised)
                .border(1.0, t.hairline_strong)
                .hover_fill(t.agent.alpha(0.12))
                .hover_border(t.agent.alpha(0.6))
                .role("button")
                .label(format!("{title}. {detail}"))
                .focusable(true)
                .keyboard_focus_only()
                .focus_ring(2.0, 1.0, t.accent)
                .on_press(move |s: &mut UiState, tx: &mut Tx| click(s, index, tx))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(title.to_owned())
                                .font(TextStyle::new(13.0, 650.0))
                                .color(t.text),
                        )
                        .child(quiet(detail)),
                )
                .child(crate::icons::glyph("chevron-right", 13.0, t.muted)),
        )
    };
    let choices = col()
        .w_full()
        .gap(6.0)
        .child(choice(
            1,
            ANSWERS[1],
            &format!("It must ask you before {any_button} may edit your text."),
        ))
        .child(choice(
            2,
            ANSWERS[2],
            "Its buttons may also edit open files, when you press them.",
        ));
    let foot = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .center_y()
                .children(WAY_OUT_KEYS.iter().map(|k| keycap(t, &k.to_lowercase())))
                .child(quiet("pauses it at any time.").pl(3.0)),
        )
        .child(motion::quick(
            row()
                .key(DENY)
                .h(32.0)
                .px(16.0)
                .gap(8.0)
                .radius(8.0)
                .center_y()
                .shrink_by(0.0)
                .fill(t.raised)
                .border(1.0, t.hairline_strong)
                .hover_fill(t.surface_alt)
                .role("button")
                .label("Deny")
                .focusable(true)
                .keyboard_focus_only()
                .focus_ring(2.0, 1.0, t.accent)
                .on_press(|s: &mut UiState, tx: &mut Tx| click(s, 0, tx))
                .child(
                    text("Deny")
                        .font(TextStyle::new(13.0, 650.0))
                        .color(t.text)
                        .nowrap(),
                ),
        ));
    // Only the facts scroll, so the answers stay in view. A low window has no room for that,
    // and there everything above Deny scrolls.
    let (body, facts) = if window.1 < 560.0 {
        (col().scroll(ScrollSpec::default()), facts.shrink_by(0.0))
    } else {
        let facts = facts.min_h(0.0).shrink_by(1.0);
        (col(), facts.scroll(ScrollSpec::default()))
    };
    let card = panel_card(t, "live-grant-card", CARD_W.min(window.0 - 24.0))
        .max_h(super::question_room(window.1))
        .padding(18.0)
        .gap(14.0)
        .child(
            body.key("live-grant-body")
                .w_full()
                .min_w(0.0)
                .min_h(0.0)
                .shrink_by(1.0)
                .gap(14.0)
                .child(head)
                .child(who)
                .child(facts)
                // Dim until it takes an answer, so an early click is no surprise.
                .child(choices.opacity(if shown.ready { 1.0 } else { 0.55 })),
        )
        .child(super::question_hint(t, shown.entered, Some(ANSWERS[shown.focus])).shrink_by(0.0))
        .child(foot.shrink_by(0.0));
    let scrim = scrim(t, "overlay-live-grant", false)
        .role("alertdialog")
        .label(format!("{name} wants to change Zeile"))
        .child(card);
    Some(if shown.entered {
        scrim.modal_trap()
    } else {
        scrim
    })
}

fn click(s: &mut UiState, choice: usize, tx: &mut Tx) {
    let armed = s
        .live
        .grant
        .shown
        .as_ref()
        .is_some_and(|g| tx.clock() >= g.armed_at);
    if armed {
        answer(s, choice);
    }
}
