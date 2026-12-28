//! A yes to one of Zeile's own questions, after which something is lost or allowed.
//!
//! It only counts while the person sees the whole question: nothing lies over it, nothing that
//! just closed still fades out over it, and all of a text that scrolls was in sight. A click
//! has to wait a little longer, because the second half of a double click lands on whatever is
//! under the pointer by then.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rune::{Tx, WakeKey};
use zeile_core::{KeyInput, LogicalKey};

use crate::git_workbench::{DISCARD_LINES, DISCARD_TEXT};
use crate::host::{
    CapabilityPrompt, ConflictBanner, EditorHost, GitPromptKind, GitPromptState, QuitConfirm,
};
use crate::overlay::{PROMPT_LINES, PROMPT_TEXT, QUIT_LINES, QUIT_TEXT};
use crate::sight::{self, Seen, Spot};
use crate::state::UiState;

/// How long a question is in sight before a click on its yes counts, and how long it
/// stays as it is before any yes counts again.
const REST: Duration = Duration::from_millis(500);
/// A permission says itself when it takes an answer, a little later than this.
const PERMISSION_REST: Duration = Duration::from_millis(350);
/// How long after a frame a window at rest looks at a question again.
const LOOK: Duration = Duration::from_millis(100);
const LOOK_KEY: WakeKey = WakeKey::new(5);
/// Longer than anything takes to arrive in its place, in time and in looks. A computer that
/// is busy draws few frames in that time.
const MOVES: (Duration, u32) = (Duration::from_secs(1), 30);
/// How much of what was read stays in sight when a yes goes on through a long text.
const OVERLAP: f32 = 18.0;

/// Which question a yes is for. Two of them can be open at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Permission,
    Quit,
    Discard,
    Conflict,
}

impl Kind {
    const ALL: [Self; 4] = [Self::Permission, Self::Quit, Self::Discard, Self::Conflict];

    /// The element that shows all of it.
    const fn card(self) -> &'static str {
        match self {
            Self::Permission => "capability-card",
            Self::Quit => "quit-card",
            Self::Discard => "git-prompt",
            Self::Conflict => "conflict-banner",
        }
    }

    /// The place in the card where a long text scrolls, and that text.
    const fn text(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Permission => Some((PROMPT_LINES, PROMPT_TEXT)),
            Self::Quit => Some((QUIT_LINES, QUIT_TEXT)),
            Self::Discard => Some((DISCARD_LINES, DISCARD_TEXT)),
            Self::Conflict => None,
        }
    }
}

/// All that a yes is about.
#[derive(Debug, Clone, PartialEq)]
enum Question {
    Permission {
        plugin: String,
        lines: Vec<String>,
        on_yes: bool,
    },
    Quit(QuitConfirm),
    Discard(GitPromptState),
    Conflict(ConflictBanner),
}

impl Question {
    fn open(host: &dyn EditorHost, kind: Kind) -> Option<Self> {
        Some(match kind {
            Kind::Permission => {
                let p = host.capability_prompt()?;
                Self::Permission {
                    plugin: p.plugin.clone(),
                    lines: p.lines.clone(),
                    on_yes: p.ask.as_ref().is_some_and(|ask| ask.on_yes),
                }
            }
            Kind::Quit => Self::Quit(host.quit_confirm()?.clone()),
            Kind::Discard => {
                let prompt = host.git_workbench()?.prompt.as_ref();
                let discard =
                    |p: &&GitPromptState| matches!(p.kind, GitPromptKind::ConfirmDiscard { .. });
                Self::Discard(prompt.filter(discard)?.clone())
            }
            Kind::Conflict => Self::Conflict(host.conflict()?.clone()),
        })
    }

    /// Whether `next` asks the same. Which answer the keys chose changes nothing about it.
    fn is(&self, next: &Self) -> bool {
        match (self, next) {
            (
                Self::Permission { plugin, lines, .. },
                Self::Permission {
                    plugin: p,
                    lines: l,
                    ..
                },
            ) => plugin == p && lines == l,
            _ => self == next,
        }
    }
}

/// What the person saw of a question that is open.
#[derive(Debug)]
pub(crate) struct Asked {
    kind: Kind,
    about: Question,
    /// Where it lies, and since when all of it is in sight there.
    at: Option<[f32; 4]>,
    since: Option<Instant>,
    /// The size of a text that scrolls, and how much of it was in sight, from its start.
    text: Option<(f32, f32)>,
    read: f32,
    /// When it last moved, or more of it came into sight than the first look showed.
    stirred: Option<Instant>,
    /// When the window was drawn, how often [`poll`] looked since then, and whether it has to
    /// look again.
    drawn: Instant,
    looks: u32,
    look: bool,
}

impl Asked {
    fn new(kind: Kind, about: Question) -> Self {
        Self {
            kind,
            about,
            at: None,
            since: None,
            text: None,
            read: 0.0,
            stirred: None,
            drawn: Instant::now(),
            looks: 0,
            look: true,
        }
    }

    /// Whether all of it is at its place for long enough that a click is meant for it.
    fn rested(&self) -> bool {
        let rest = match self.kind {
            Kind::Permission => PERMISSION_REST,
            _ => REST,
        };
        self.since.is_some_and(|at| at.elapsed() >= rest)
    }

    fn is_read(&self) -> bool {
        self.text.is_none_or(|(_, h)| self.read >= h - 1.0)
    }

    /// Takes in what a look found.
    fn saw(&mut self, found: Option<&Found>) {
        let Some(found) = found.filter(|f| f.seen == Seen::Clear) else {
            self.since = None;
            return;
        };
        if self.at != Some(found.at) {
            if self.at.is_some() {
                self.stirred = Some(Instant::now());
            }
            self.at = Some(found.at);
            self.since = None;
        }
        self.since.get_or_insert_with(Instant::now);
        // In a place of another width the lines are others.
        let size = found.text.map(|[.., w, h]| (w, h));
        let first = self.text.is_none();
        if size != self.text {
            self.text = size;
            self.read = 0.0;
        }
        if let Some((from, to)) = found.part
            && from <= self.read + 1.0
            && to > self.read
        {
            self.read = to;
            if !first {
                self.stirred = Some(Instant::now());
            }
        }
    }
}

/// What a look at a question found.
struct Found {
    at: [f32; 4],
    seen: Seen,
    /// All of a text that scrolls, and the part of it in sight.
    text: Option<[f32; 4]>,
    part: Option<(f32, f32)>,
}

/// Notes in every frame which questions are open.
pub(crate) fn watch(s: &UiState) {
    let mut open = s.questions.borrow_mut();
    let mut was = std::mem::take(&mut *open);
    for kind in Kind::ALL {
        let Some(about) = Question::open(&*s.host, kind) else {
            continue;
        };
        let old = was
            .iter()
            .position(|q| q.kind == kind && q.about.is(&about));
        open.push(match old {
            Some(i) => Asked {
                about,
                drawn: Instant::now(),
                looks: 0,
                look: true,
                ..was.swap_remove(i)
            },
            None => Asked::new(kind, about),
        });
    }
}

/// Looks after a new frame what of the open questions is in sight.
pub(crate) fn poll(s: &UiState, tx: &mut Tx) {
    let mut open = s.questions.borrow_mut();
    let looks = open.iter_mut().filter_map(|q| {
        let look = std::mem::take(&mut q.look);
        look.then_some(q.kind)
    });
    for kind in looks {
        look(s.window.get(), tx, kind, move |s, found, tx| {
            let mut open = s.questions.borrow_mut();
            let Some(asked) = open.iter_mut().find(|q| q.kind == kind) else {
                return tx.live_only();
            };
            let hint = asked.is_read();
            asked.saw(found.as_ref());
            // Something still fades out over it, or it may still move to its place. What stays
            // over it for longer only goes with another frame of the view.
            let seen = found.map(|f| f.seen);
            asked.looks += 1;
            let settled = asked.drawn.elapsed() >= MOVES.0 && asked.looks >= MOVES.1;
            let moves = seen != Some(Seen::Clear) && !settled;
            if moves || seen == Some(Seen::Fading) {
                asked.look = true;
                tx.wake_after_key(LOOK_KEY, LOOK);
            }
            if asked.is_read() == hint {
                tx.live_only();
            }
        });
    }
}

/// Wakes a window at rest for the first look at a question.
pub(crate) fn wake(s: &UiState, tx: &mut Tx) {
    let open = s.questions.borrow();
    let is_new = |kind| {
        Question::open(&*s.host, kind).is_some_and(|now| {
            let same = open.iter().find(|q| q.kind == kind && q.about.is(&now));
            same.is_none_or(|q| q.look)
        })
    };
    if Kind::ALL.into_iter().any(is_new) {
        tx.wake_after_key(LOOK_KEY, LOOK);
    }
}

/// Whether part of the text of a question was not in sight yet.
pub(crate) fn has_more(s: &UiState, kind: Kind) -> bool {
    let open = s.questions.borrow();
    open.iter().any(|q| q.kind == kind && !q.is_read())
}

/// Calls `then` with what the person sees of a question, or with nothing if it is not whole
/// inside the window.
fn look(
    window: (f32, f32),
    tx: &mut Tx,
    kind: Kind,
    then: impl FnOnce(&mut UiState, Option<Found>, &mut Tx) + 'static,
) {
    let text = Rc::new(Cell::new((None, None)));
    if let Some((place, all)) = kind.text() {
        let found = text.clone();
        tx.read_layout(place, move |_: &mut UiState, rect, tx| {
            found.set((rect, None));
            tx.live_only();
        });
        let found = text.clone();
        tx.read_layout(all, move |_: &mut UiState, rect, tx| {
            found.set((found.get().0, rect));
            tx.live_only();
        });
    }
    let key = kind.card();
    tx.read_layout(key, move |s: &mut UiState, rect, tx| {
        let Some(at) = rect.filter(|at| sight::within(*at, window)) else {
            return then(s, None, tx);
        };
        let (place, text) = text.get();
        sight::look(tx, &[Spot { rect: at, key }], move |s, seen, tx| {
            // The place may be larger than what the card leaves of it.
            let place = place.map(|p| sight::common(p, at));
            let found = Found {
                at,
                seen,
                text,
                part: place.zip(text).and_then(|(p, t)| sight::part(p, t)),
            };
            then(s, Some(found), tx);
        });
        // A window at rest looks as well.
        tx.wake_after(Duration::ZERO);
        tx.live_only();
    });
}

/// Which question `key` says yes to, if one has the keyboard.
pub(crate) fn is_yes(s: &UiState, key: KeyInput) -> Option<Kind> {
    if key.ctrl || key.alt || key.super_key {
        return None;
    }
    let allows = |p: &CapabilityPrompt| match &p.ask {
        Some(ask) => ask.on_yes && key.key == LogicalKey::Enter,
        None => key.printable_char() == Some('a'),
    };
    match s.host.capability_prompt() {
        Some(p) => allows(p).then_some(Kind::Permission),
        None => (s.host.quit_confirm().is_some() && key.printable_char() == Some('q'))
            .then_some(Kind::Quit),
    }
}

/// Does `act` if the person sees the question it answers, and saw it before the key. If only a
/// part of its text was in sight, the yes goes on to the next part.
pub(crate) fn yes(
    s: &UiState,
    tx: &mut Tx,
    kind: Kind,
    act: impl FnOnce(&mut UiState, &mut Tx) + 'static,
) {
    answer(s, tx, kind, |asked| asked.since.is_some(), act);
}

/// The same for a click on the yes.
pub(crate) fn click(
    s: &UiState,
    tx: &mut Tx,
    kind: Kind,
    act: impl FnOnce(&mut UiState, &mut Tx) + 'static,
) {
    answer(s, tx, kind, Asked::rested, act);
}

/// Does `act` if the question is `ready`, both by what was known of it and in the last frame.
fn answer(
    s: &UiState,
    tx: &mut Tx,
    kind: Kind,
    ready: fn(&Asked) -> bool,
    act: impl FnOnce(&mut UiState, &mut Tx) + 'static,
) {
    let mut open = s.questions.borrow_mut();
    let Some(asked) = open.iter_mut().find(|q| q.kind == kind) else {
        return;
    };
    if !ready(asked) {
        // Whoever wants to answer sees it, or soon will, so this looks again for a while.
        asked.drawn = Instant::now();
        asked.looks = 0;
        asked.look = true;
        tx.wake_after_key(LOOK_KEY, LOOK);
        return;
    }
    drop(open);
    let Some(question) = Question::open(&*s.host, kind) else {
        return;
    };
    look(s.window.get(), tx, kind, move |s, found, tx| {
        if Question::open(&*s.host, kind).as_ref() != Some(&question) {
            return;
        }
        let mut open = s.questions.borrow_mut();
        let Some(asked) = open.iter_mut().find(|q| q.kind == kind) else {
            return;
        };
        asked.saw(found.as_ref());
        if !ready(asked) || asked.stirred.is_some_and(|at| at.elapsed() < REST) {
            return;
        }
        if asked.is_read() {
            drop(open);
            act(s, tx);
        } else if let Some((place, _)) = kind.text() {
            asked.stirred = Some(Instant::now());
            tx.scroll_to_instant(place, 0.0, (asked.read - OVERLAP).max(0.0));
        }
    });
}

/// `text` with every character that draws nothing or reorders the text written out, so
/// that what is in sight is what runs.
pub(crate) fn spelled(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = matches!(c,
            '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
            | '\u{e0000}'..='\u{e007f}');
        if hidden || c.is_control() && !matches!(c, '\n' | '\t') {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// The same for a name, where a line break or any space but the common one is part of what
/// tells two of them apart.
pub(crate) fn spelled_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in spelled(name).chars() {
        if c.is_whitespace() && c != ' ' {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}
