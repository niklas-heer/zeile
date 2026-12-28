//! The Ask field: a line or a few to say what should change.
//!
//! It opens over the text, takes keys only while it has focus, and gives focus back to
//! where it came from. A leading `=` evaluates Morrow instead and answers in place.
//!
//! Pointing at something in inspect mode puts a reference to it into the field, as a chip
//! that goes along with the wish.
//!
//! An empty field has [ideas](super::ideas) under it. For the keyboard, everything the field
//! can hold is one list: older wishes above what is being written, ideas below it. Up and
//! Down walk through it, and focus never leaves the field. Tab does the same for the agents
//! that could get the wish.

use std::cell::Cell;

use rune::tok::TextStyle;
use rune::{Cx, El, Ime, Key, KeyEvent, Mods, TextEdit, Tx, col, el, row, text};

use zeile_protocol::live::is_live_plugin;

use super::ideas::{self, Idea};
use super::place::{self, floating};
use super::{ASK_KEYS, LiveAgent, LiveCmd, POINT_KEYS, bar, mark, plain, send};
use crate::chrome::keycap;
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::theme::Theme;

pub(super) const FIELD: &str = "live-ask-field";
/// The field and the room under it.
pub(super) const BOX: &str = "live-ask-box";
pub(super) const WIDTH: f32 = 560.0;
/// Gap between the bar and the field.
const LIFT: f32 = 10.0;
/// Height of the field itself, and with an answer of one line under it.
const FIELD_H: f32 = 46.0;
const ANSWER_H: f32 = 28.0;
/// Lines a wish may take before it scrolls, and the height of one.
const MAX_LINES: usize = 5;
const LINE_H: f32 = 17.0;
/// Room for a question of two lines over the field.
const QUESTION_H: f32 = 42.0;
const IDEA_H: f32 = 28.0;
/// The line that names the keys, under the ideas.
const KEYS_H: f32 = 26.0;
/// Room for the reason why there is nobody to ask, and for what works anyway.
const REFUSAL_H: f32 = 88.0;
/// Ideas would cover too much of a window that is less tall than this.
const IDEAS_MIN_WINDOW_H: f32 = 420.0;
/// A field narrower than this has no room for more than the wish.
const NARROW: f32 = 420.0;
/// Wishes Up can bring back.
const MAX_EARLIER: usize = 50;
/// Longest wish or expression, in characters.
pub(super) const MAX_CHARS: usize = 2000;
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
    /// Who gets the wish, when it answers someone.
    to: Option<Recipient>,
    /// Inspect mode is on to choose [`Self::about`]. The field is away until then.
    pointing: bool,
    sent: Option<Sent>,
    /// Chosen when the field opened, so that nothing is searched while someone types.
    ideas: Vec<Idea>,
    /// The window is too low to show them.
    no_room: Cell<bool>,
    /// The idea Down and Up are on.
    pick: Option<usize>,
    /// The agent that Tab is on, while their list shows.
    choosing: Option<usize>,
    /// What was sent or evaluated here, oldest first. It ends with the window.
    earlier: Vec<String>,
    /// The entry of [`Self::earlier`] in the field, and what was being written before it.
    recalled: Option<(usize, String)>,
}

/// A wish on its way, until the host has said whether it reached an agent.
struct Sent {
    draft: String,
    about: Option<Reference>,
    to: Option<Recipient>,
    /// [`LiveUi::refused_asks`](super::LiveUi::refused_asks) before it left.
    refused: u64,
}

/// The agent that [`LiveNews`](super::LiveNews) came from.
#[derive(Clone)]
pub(super) struct Recipient {
    pub thread: String,
    pub name: String,
    /// What it asked, for the wish that answers it.
    pub question: Option<String>,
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
    /// The ideas on screen: only under a field with nothing in it.
    fn offered(&self) -> &[Idea] {
        if self.question().is_none()
            && self.edit.text.is_empty()
            && self.recalled.is_none()
            && self.choosing.is_none()
            && !self.no_room.get()
        {
            &self.ideas
        } else {
            &[]
        }
    }

    fn question(&self) -> Option<&str> {
        self.to.as_ref()?.question.as_deref()
    }

    /// Puts `text` into the field, to be changed before it goes anywhere.
    fn fill(&mut self, text: &str) {
        // In place: a new `TextEdit` would drop focus.
        self.edit.replace_text(text);
        self.edit.set_caret(text.len());
        self.pick = None;
    }

    fn remember(&mut self, wish: &str) {
        self.recalled = None;
        self.pick = None;
        if self.earlier.last().is_none_or(|last| last != wish) {
            self.earlier.push(wish.to_owned());
        }
        if self.earlier.len() > MAX_EARLIER {
            self.earlier.remove(0);
        }
    }

    /// The recalled wish. One that was changed is something new to come back to.
    fn unchanged(&mut self) -> Option<(usize, String)> {
        let same = self.is_recalled();
        self.recalled.take().filter(|_| same)
    }

    fn is_recalled(&self) -> bool {
        let at = self.recalled.as_ref().map(|(at, _)| *at);
        at.is_some_and(|at| self.earlier[at] == self.edit.text)
    }

    /// One step up: out of the ideas, then to the wish before. `false` leaves the key to
    /// the text field.
    fn up(&mut self) -> bool {
        if let Some(i) = self.pick {
            self.pick = i.checked_sub(1);
            return true;
        }
        let kept = self.unchanged();
        let (at, draft) = kept.unwrap_or_else(|| (self.earlier.len(), self.edit.text.clone()));
        let Some(older) = at.checked_sub(1) else {
            self.recalled = (at < self.earlier.len()).then_some((at, draft));
            return self.recalled.is_some();
        };
        let wish = self.earlier[older].clone();
        self.fill(&wish);
        self.recalled = Some((older, draft));
        true
    }

    /// One step down: to the next newer wish, back to the draft, then into the ideas.
    fn down(&mut self) -> bool {
        if let Some((at, draft)) = self.unchanged() {
            if let Some(wish) = self.earlier.get(at + 1).cloned() {
                self.fill(&wish);
                self.recalled = Some((at + 1, draft));
            } else {
                self.fill(&draft);
            }
            return true;
        }
        let n = self.offered().len();
        if n == 0 {
            return false;
        }
        self.pick = Some(self.pick.map_or(0, |i| (i + 1).min(n - 1)));
        true
    }

    /// The caret is before the first letter, with nothing selected.
    fn at_start(&self) -> bool {
        self.edit.anchor == 0 && self.edit.focus == 0
    }
}

pub(super) fn open(s: &mut UiState, tx: &mut Tx) {
    open_for(s, None, tx);
}

fn open_for(s: &mut UiState, to: Option<Recipient>, tx: &mut Tx) {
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
        ask.recalled = None;
        if ask.edit.text.is_empty() {
            ask.about = None;
            ask.to = None;
        }
        // A draft left behind is still there, and typing replaces it.
        let len = ask.edit.text.len();
        ask.edit.set_selection(0, len);
    }
    ask.to = to.or(ask.to.take());
    ask.choosing = None;
    ask.settling = Some(tx.clock());
    tx.focus_when_shown(FIELD, false);
    find_ideas(s);
    look_for_agents(s);
}

/// Opens the field for `to`, with `wish` in it unless something else is there already.
pub(super) fn open_again(s: &mut UiState, wish: &str, to: Recipient, tx: &mut Tx) {
    open_for(s, Some(to), tx);
    let ask = &mut s.live.ask;
    if ask.edit.text.is_empty() {
        ask.fill(wish);
    }
}

fn find_ideas(s: &mut UiState) {
    let ask = &s.live.ask;
    let ideas = ideas::now(s, ask.about.is_some(), &ask.earlier);
    s.live.ask.ideas = ideas;
    s.live.ask.pick = None;
}

/// Nobody could be asked. An agent may have been installed since.
fn look_for_agents(s: &mut UiState) {
    if refusal(s).is_some() {
        send(s, LiveCmd::FindAgents);
    }
}

/// Why nobody would get what is in the field.
fn refusal(s: &UiState) -> Option<&str> {
    // Whether that one can be reached turns out when it is sent.
    let live = s.host.live().filter(|_| s.live.ask.to.is_none())?;
    live.ask_refusal.as_deref()
}

fn paused(s: &UiState) -> bool {
    s.host.live().is_some_and(|live| live.paused)
}

/// Closes the field and puts focus back where it was.
fn close(s: &mut UiState, tx: &mut Tx) {
    let ask = &mut s.live.ask;
    ask.open = false;
    ask.settling = None;
    ask.pick = None;
    ask.choosing = None;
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

pub(super) fn pointing(s: &UiState) -> bool {
    s.live.ask.pointing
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
            s.live.ask.remember(draft.trim());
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
    if refusal(s).is_some() {
        // The field says why, and the wish stays in it.
        look_for_agents(s);
        return;
    }
    if !wish.is_empty() && paused(s) {
        // Nothing an agent does would arrive. The next Enter sends the wish.
        send(s, LiveCmd::Resume);
        return;
    }
    if !wish.is_empty() {
        s.live.ask.remember(wish);
        let about = s.live.ask.about.take();
        let to = s.live.ask.to.take();
        let wish = match &about {
            Some(about) => format!("{wish}\n\n{}", about.sentence()),
            None => wish.to_owned(),
        };
        let cmd = match to.clone() {
            Some(Recipient { thread, .. }) => LiveCmd::Answer { thread, text: wish },
            None => LiveCmd::Ask(wish),
        };
        s.live.ask.sent = Some(Sent {
            draft,
            about,
            to,
            refused: s.host.live().map_or(0, |l| l.refused_asks),
        });
        send(s, cmd);
        s.live.ask.edit = TextEdit::new("");
    }
    close(s, tx);
}

/// The agents to choose from: none while that would change nothing.
fn agents(s: &UiState) -> &[LiveAgent] {
    let all = s.host.live().map_or(&[][..], |live| &live.ask_agents);
    let other = all.iter().any(|a| !gets_it(s, a));
    if other { all } else { &[] }
}

/// Whether `agent` gets what is in the field, as things are.
fn gets_it(s: &UiState, agent: &LiveAgent) -> bool {
    let to = s.live.ask.to.as_ref();
    to.map_or(agent.next, |to| to.name == agent.name)
}

/// Opens the list of agents, or goes `step` further in it and around its end.
fn walk_agents(s: &mut UiState, step: isize) {
    let agents = agents(s);
    let now = agents.iter().position(|a| gets_it(s, a)).unwrap_or(0);
    let next = s.live.ask.choosing.map_or(now, |at| {
        let n = agents.len().max(1) as isize;
        (at as isize + step).rem_euclid(n) as usize
    });
    let next = (!agents.is_empty()).then_some(next);
    let ask = &mut s.live.ask;
    ask.choosing = next;
    ask.pick = None;
}

fn choose_agent(s: &mut UiState, at: usize) {
    let chosen = agents(s).get(at).cloned();
    s.live.ask.choosing = None;
    if let Some(agent) = chosen.filter(|agent| !gets_it(s, agent)) {
        // It has not heard the question that another one asked.
        s.live.ask.to = None;
        send(s, LiveCmd::AskOf { provider: agent.id });
    }
}

pub(super) fn on_key(s: &mut UiState, ev: &KeyEvent, tx: &mut Tx) -> Option<bool> {
    if !s.live.ask.open {
        return None;
    }
    let focused = tx.focus_within(FIELD);
    if !focused && s.live.ask.settling.is_none() {
        return None;
    }
    // In a wish of several lines, Up and Down go through those first.
    let edge = |top| tx.input_at_visual_edge(FIELD, top).unwrap_or(true);
    let (first, last) = (edge(true), edge(false));
    let recalled = s.live.ask.is_recalled();
    let evaluates = expression(&s.live.ask.edit.text).is_some();
    if let Some(at) = s.live.ask.choosing.filter(|_| ev.mods == Mods::default()) {
        match &ev.key {
            Key::Up => walk_agents(s, -1),
            Key::Down => walk_agents(s, 1),
            Key::Enter => choose_agent(s, at),
            Key::Escape => s.live.ask.choosing = None,
            _ => {}
        }
        if matches!(ev.key, Key::Up | Key::Down | Key::Enter | Key::Escape) {
            return Some(true);
        }
    }
    if ev.key != Key::Tab {
        s.live.ask.choosing = None;
    }
    match &ev.key {
        Key::Escape => close(s, tx),
        // One field: there is nowhere else to go.
        Key::Tab if evaluates => {}
        Key::Tab => walk_agents(s, if ev.mods.shift { -1 } else { 1 }),
        _ if is_point_chord(ev) => point(s, tx),
        Key::Up if ev.mods == Mods::default() && (recalled || first) && s.live.ask.up() => {}
        Key::Down if ev.mods == Mods::default() && (recalled || last) && s.live.ask.down() => {}
        Key::Enter if s.live.ask.pick.is_some() => {
            let ask = &mut s.live.ask;
            let wish = ask.pick.and_then(|i| ask.offered().get(i)).map(|i| i.wish);
            ask.fill(wish.unwrap_or_default());
        }
        Key::Backspace if s.live.ask.at_start() && s.live.ask.about.is_some() => {
            s.live.ask.about = None;
            find_ideas(s);
        }
        _ if focused => {
            s.live.ask.pick = None;
            return Some(false);
        }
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
    let live = s.host.live();
    let refused = live.map_or(0, |l| l.refused_asks);
    // Without its card that agent cannot be reached any more, so the wish is for anyone.
    let news = live.and_then(|l| l.news.as_ref());
    let from = news.map(|news| news.thread.clone());
    let ask = &mut s.live.ask;
    let Some(sent) = ask.sent.take_if(|sent| refused > sent.refused) else {
        return;
    };
    if ask.edit.text.is_empty() {
        ask.edit = TextEdit::new(sent.draft);
        ask.about = sent.about;
        ask.to = sent.to.filter(|to| from.as_ref() == Some(&to.thread));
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
    let window_h = cx.window_size().1;
    ask.no_room.set(window_h < IDEAS_MIN_WINDOW_H);
    let width = WIDTH.min(window_w - 24.0);
    let narrow = width < NARROW;
    let expr = expression(&ask.edit.text);
    let agents = if expr.is_some() { &[] } else { agents(s) };
    let choosing = ask.choosing.filter(|at| *at < agents.len());
    let quiet = expr.is_none() && choosing.is_none();
    let refusal = refusal(s).filter(|_| quiet);
    let paused = live.paused && refusal.is_none() && quiet;
    let offered = if refusal.is_some() || paused {
        &[]
    } else {
        ask.offered()
    };
    let mut style = TextStyle::new(13.5, 450.0);
    if expr.is_some() {
        style = style.mono();
    }
    let to = ask.to.as_ref().map(|to| to.name.clone());
    let asks = match &to {
        _ if ask.about.is_some() => "What should change here?".to_owned(),
        Some(name) => format!("Reply to {name}"),
        None => "What should change in Zeile?".to_owned(),
    };
    let input = rune::text_input(&ask.edit, style)
        .key(FIELD)
        .max_len(MAX_CHARS)
        .placeholder(asks, t.dim)
        .caret(t.caret, t.selection)
        .color(t.text)
        .no_focus_ring()
        .label(to.as_ref().map_or_else(
            || "What should change in Zeile".to_owned(),
            |name| format!("Reply to {name}"),
        ))
        .active_descendant(
            choosing
                .map(agent_key)
                .or_else(|| ask.pick.map(idea_key))
                .unwrap_or_default(),
        )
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
        .w_full()
        .min_w(0.0);
    // With a key, it stays the same field when something appears before it.
    let input = col()
        .key("live-ask-text")
        .grow(1.0)
        .min_w(0.0)
        .py((26.0 - LINE_H) * 0.5)
        .child(rune::auto_grow(input, 1, MAX_LINES));
    let answers = to.is_some();
    let next = live.ask_agents.iter().find(|a| a.next).map(|a| &a.name);
    let to = to.or_else(|| live.ask_to.as_ref().or(next).map(|name| plain(name, 24)));
    let about = ask.about.as_ref().filter(|_| expr.is_none());
    let hint = if expr.is_some() || narrow || (about.is_some() && ask.edit.text.is_empty()) {
        None
    } else if !agents.is_empty() {
        Some(to.map_or_else(|| "Choose an agent".to_owned(), |n| format!("to {n}")))
    } else if ask.edit.text.is_empty()
        && offered.is_empty()
        && refusal.is_none()
        && !answers
        && choosing.is_none()
    {
        Some("= evaluates Morrow".to_owned())
    } else {
        to.filter(|n| !n.is_empty()).map(|n| format!("to {n}"))
    };
    let line = row()
        .key("live-ask-line")
        .w_full()
        .min_h(26.0)
        .px(6.0)
        .gap(9.0)
        .items_start()
        .child(
            beside().child(
                el().size(20.0, 20.0)
                    .radius(10.0)
                    .center()
                    .fill(t.agent)
                    .child(mark::bolt(11.0, t.on_agent)),
            ),
        )
        .children(
            about.map(|about| beside().child(chip(t, about, if narrow { 120.0 } else { 200.0 }))),
        )
        .child(input)
        .child(
            beside()
                .children(hint.map(|h| {
                    let hint = text(h.clone())
                        .key("live-ask-hint")
                        .font(TextStyle::new(11.5, 450.0))
                        .color(t.dim)
                        .nowrap();
                    if agents.is_empty() {
                        hint
                    } else {
                        agent_button(t, &h, hint, choosing.is_some())
                    }
                }))
                .children(
                    // A narrow field needs the room for the wish. The keys still point.
                    (expr.is_none() && !(about.is_some() && narrow)).then(|| point_button(t)),
                )
                .child(keycap(
                    t,
                    if ask.pick.is_none()
                        && choosing.is_none()
                        && (ask.edit.text.trim().is_empty() || refusal.is_some())
                    {
                        "esc"
                    } else {
                        "enter"
                    },
                )),
        );
    let card = col()
        .key("live-ask")
        .w(width)
        .px(6.0)
        .py(9.0)
        .gap(7.0)
        .radius(14.0)
        .fill(t.float.alpha(0.94))
        .backdrop_blur(22.0)
        .border(1.0, t.agent.alpha(0.55))
        .shadow(18.0, 44.0, t.shadow)
        .shadow(1.0, 3.0, t.shadow)
        // A click beside the words is no reason to leave.
        .preserve_focus_on_press(true)
        .on_background_press(|_: &mut UiState| {})
        .children(ask.question().map(|q| question(t, q)))
        .child(line)
        .children(expr.map(|e| answer(s, t, e)))
        .children(choosing.map(|at| agent_list(s, t, agents, at)))
        .children(refusal.map(|why| nobody(t, why, !agents.is_empty())))
        .children(paused.then(|| paused_note(t, !ask.edit.text.trim().is_empty())))
        .children((!offered.is_empty()).then(|| ideas_list(t, ask, offered, !agents.is_empty())));
    // What stands under the field comes and goes, and the field must not move for it.
    let card = col()
        .key(BOX)
        .w(width)
        .min_h(height(s) - LIFT)
        .child(motion::morph_in(card));
    let bar_h = bar::height(s);
    let lift = if bar_h > 0.0 { bar_h + LIFT } else { 0.0 };
    Some(floating(
        "live-ask-dock",
        &a,
        s.live.place.now(),
        lift,
        window_w,
        card,
    ))
}

/// Room the field takes next to the bar, with everything that can stand under it.
pub(super) fn height(s: &UiState) -> f32 {
    let ask = &s.live.ask;
    let under = if refusal(s).is_some() || paused(s) {
        REFUSAL_H
    } else if ask.ideas.is_empty() || ask.no_room.get() || ask.question().is_some() {
        ANSWER_H
    } else {
        ask.ideas.len() as f32 * IDEA_H + KEYS_H + 12.0
    };
    let under = under.max(agents(s).len() as f32 * IDEA_H + 12.0);
    let over = if ask.question().is_some() {
        QUESTION_H
    } else {
        0.0
    };
    // More lines of a wish take the room under it, so that the first one stays in place.
    LIFT + over + FIELD_H + under.max((MAX_LINES - 1) as f32 * LINE_H)
}

/// What stands next to the first line of the wish.
fn beside() -> El {
    row().h(26.0).gap(9.0).center_y().shrink_by(0.0)
}

/// What the agent asked, over the field that answers it.
fn question(t: &Theme, question: &str) -> El {
    text(plain(question, 320))
        .key("live-ask-question")
        .font(TextStyle::new(12.5, 500.0))
        .color(t.muted)
        .w_full()
        .min_w(0.0)
        .pl(35.0)
        .pr(9.0)
        .wrap()
}

fn idea_key(i: usize) -> String {
    format!("live-ask-idea-{i}")
}

fn agent_key(i: usize) -> String {
    format!("live-ask-agent-{i}")
}

/// Says who gets the wish, and shows who else could.
fn agent_button(t: &Theme, says: &str, hint: El, open: bool) -> El {
    motion::quick(
        bar::pressable(row().key("live-ask-agent"), t)
            .h(24.0)
            .px(7.0)
            .gap(4.0)
            .radius(12.0)
            .center_y()
            .shrink_by(0.0)
            .hover_fill(t.raised)
            .label(format!("The wish goes {says}"))
            .expanded(open)
            .help("Choose another agent")
            .help_keys(["Tab"])
            .on_press(|s: &mut UiState| match s.live.ask.choosing {
                Some(_) => s.live.ask.choosing = None,
                None => walk_agents(s, 1),
            })
            .child(hint)
            .child(icons::glyph("chevron-down", 11.0, t.dim)),
    )
}

fn agent_list(s: &UiState, t: &Theme, agents: &[LiveAgent], at: usize) -> El {
    let mut list = col()
        .key("live-ask-agents")
        .w_full()
        .role("listbox")
        .label("Agents");
    for (i, agent) in agents.iter().enumerate() {
        let now = gets_it(s, agent);
        let name = plain(&agent.name, 40);
        list = list.child(
            choice(t, agent_key(i), &name, i == at)
                .checked(now)
                .position_in_set(i + 1, agents.len())
                .on_press(move |s: &mut UiState| choose_agent(s, i))
                .child(icons::glyph(
                    if now { "check" } else { "bot" },
                    14.0,
                    if now || i == at { t.agent } else { t.muted },
                ))
                .child(
                    text(name)
                        .font(TextStyle::new(12.5, 500.0))
                        .color(t.text)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    list
}

/// A line of a list under the field. The keyboard is `on` one of them.
fn choice(t: &Theme, key: String, label: &str, on: bool) -> El {
    let fill = if on {
        t.agent.alpha(0.18)
    } else {
        rune::Color::TRANSPARENT
    };
    row()
        .key(key)
        .w_full()
        .h(IDEA_H)
        .px(9.0)
        .gap(12.0)
        .radius(8.0)
        .center_y()
        .shrink_by(0.0)
        .fill(fill)
        .hover_fill(t.agent.alpha(if on { 0.18 } else { 0.1 }))
        .role("option")
        .checked(on)
        .label(label)
        .preserve_focus_on_press(true)
}

fn ideas_list(t: &Theme, ask: &Ask, offered: &[Idea], agents: bool) -> El {
    let mut list = col()
        .key("live-ask-ideas")
        .w_full()
        .role("listbox")
        .label("Ideas");
    for (i, idea) in offered.iter().enumerate() {
        let on = ask.pick == Some(i);
        let wish = idea.wish;
        list = list.child(
            choice(t, idea_key(i), wish, on)
                .position_in_set(i + 1, offered.len())
                .on_press(move |s: &mut UiState| s.live.ask.fill(wish))
                .child(icons::glyph(
                    idea.icon,
                    14.0,
                    if on { t.agent } else { t.muted },
                ))
                .child(
                    text(wish)
                        .font(TextStyle::new(12.5, 500.0))
                        .color(t.text)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    let mut keys = vec!["↓ picks an idea"];
    if !ask.earlier.is_empty() {
        keys.push("↑ brings back a wish");
    }
    if agents {
        keys.push("tab picks an agent");
    }
    keys.push("= evaluates Morrow");
    list.child(
        text(keys.join("   ·   "))
            .key("live-ask-keys")
            .font(TextStyle::new(11.0, 450.0))
            .color(t.dim)
            .h(KEYS_H - 6.0)
            .mt(6.0)
            .pl(35.0)
            .truncate(),
    )
}

/// Why there is nobody to ask, and what works without an agent.
fn nobody(t: &Theme, why: &str, others: bool) -> El {
    let say = |s: String, color| {
        text(s)
            .font(TextStyle::new(12.0, 500.0))
            .color(color)
            .min_w(0.0)
            .wrap()
    };
    let instead = |code: &str, does: &str| {
        row()
            .gap(8.0)
            .items_start()
            .child(
                text(code.to_owned())
                    .font(TextStyle::new(11.5, 600.0).mono())
                    .color(t.text)
                    .w(72.0)
                    .shrink_by(0.0)
                    .nowrap(),
            )
            .child(say(does.to_owned(), t.muted))
    };
    let why = plain(why, 240);
    let why = why.strip_suffix('.').unwrap_or(&why);
    let nobody = col()
        .key("live-ask-nobody")
        .w_full()
        .pl(35.0)
        .pr(9.0)
        .pb(4.0)
        .gap(5.0)
        .live_region(rune::LiveRegion::Polite)
        .child(say(format!("{why}."), t.text).mb(2.0));
    if others {
        return nobody.child(say("Press Tab to choose another agent.".into(), t.muted));
    }
    nobody
        .child(instead("=", "evaluates a line of Morrow right here"))
        .child(instead(
            "zeile live",
            "in a terminal sends code you write yourself",
        ))
}

/// Why a wish would come to nothing now, and the way out of that.
fn paused_note(t: &Theme, wish: bool) -> El {
    row()
        .key("live-ask-paused")
        .w_full()
        .pl(35.0)
        .pr(4.0)
        .pb(2.0)
        .gap(10.0)
        .center_y()
        .child(
            text(if wish {
                "Live changes are paused. Enter resumes them, and your text stays here."
            } else {
                "Live changes are paused. Resume them to ask for one."
            })
            .font(TextStyle::new(12.0, 500.0))
            .color(t.text)
            .grow(1.0)
            .min_w(0.0)
            .wrap()
            .live_region(rune::LiveRegion::Polite),
        )
        .child(
            bar::pressable(el().key("live-ask-resume"), t)
                .h(24.0)
                .px(9.0)
                .radius(12.0)
                .center()
                .shrink_by(0.0)
                .fill(t.warning)
                .label("Resume")
                .preserve_focus_on_press(true)
                .on_press(|s: &mut UiState| send(s, LiveCmd::Resume))
                .child(
                    text("Resume")
                        .font(TextStyle::new(11.0, 650.0))
                        .color(t.on_warning)
                        .nowrap(),
                ),
        )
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
                .on_press(|s: &mut UiState| {
                    s.live.ask.about = None;
                    find_ideas(s);
                })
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
            .help_keys(POINT_KEYS)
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
        pill.children(ASK_KEYS.iter().map(|k| keycap(t, k)))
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
        .pl(35.0)
        .pr(6.0)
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
