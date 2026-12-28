//! A yes to one of Zeile's own questions, after which something is lost or allowed.
//!
//! It only counts while the person sees the whole question: nothing lies over it, and nothing
//! that just closed still fades out over it. A click has to wait a little longer, because the
//! second half of a double click lands on whatever is under the pointer by then.

use std::time::{Duration, Instant};

use rune::Tx;
use zeile_core::{KeyInput, LogicalKey};

use crate::host::{ConflictBanner, GitPromptKind, GitPromptState, QuitConfirm};
use crate::sight::{self, Seen, Spot};
use crate::state::UiState;

/// How long a question is in sight before a click on its yes counts.
const REST: Duration = Duration::from_millis(500);

/// The question that is in front, with all that a yes is about.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Question {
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
    fn now(s: &UiState) -> Option<Self> {
        if let Some(p) = s.host.capability_prompt() {
            return Some(Self::Permission {
                plugin: p.plugin.clone(),
                lines: p.lines.clone(),
                on_yes: p.ask.as_ref().is_some_and(|ask| ask.on_yes),
            });
        }
        if let Some(q) = s.host.quit_confirm() {
            return Some(Self::Quit(q.clone()));
        }
        let git = s.host.git_workbench().and_then(|g| g.prompt.as_ref());
        let discard = git.filter(|p| matches!(p.kind, GitPromptKind::ConfirmDiscard { .. }));
        if let Some(p) = discard {
            return Some(Self::Discard(p.clone()));
        }
        s.host.conflict().map(|c| Self::Conflict(c.clone()))
    }

    /// The element that shows all of it.
    const fn key(&self) -> &'static str {
        match self {
            Self::Permission { .. } => "capability-card",
            Self::Quit(_) => "quit-card",
            Self::Discard(_) => "git-prompt",
            Self::Conflict(_) => "conflict-banner",
        }
    }
}

/// Notes since when the question of this frame is in front of everything the person opened.
pub(crate) fn watch(s: &UiState) {
    let opened = s.host.overlay().is_some() || s.surface_menu.is_some();
    let now = Question::now(s).filter(|_| s.trusted_prompt() || !opened);
    let mut front = s.question.borrow_mut();
    if front.as_ref().map(|(q, _)| q) != now.as_ref() {
        *front = now.map(|q| (q, Instant::now()));
    }
}

/// Whether `key` says yes to the question that has the keyboard.
pub(crate) fn is_yes(s: &UiState, key: KeyInput) -> bool {
    if key.ctrl || key.alt || key.super_key {
        return false;
    }
    match s.host.capability_prompt() {
        Some(p) => match &p.ask {
            Some(ask) => ask.on_yes && key.key == LogicalKey::Enter,
            None => key.printable_char() == Some('a'),
        },
        None => s.host.quit_confirm().is_some() && key.printable_char() == Some('q'),
    }
}

/// Does `act` if the person sees the question it answers.
pub(crate) fn yes(s: &UiState, tx: &mut Tx, act: impl FnOnce(&mut UiState, &mut Tx) + 'static) {
    let Some(question) = Question::now(s) else {
        return;
    };
    let key = question.key();
    tx.read_layout(key, move |s: &mut UiState, rect, tx| {
        let Some(rect) = rect.filter(|at| sight::within(*at, s.window.get())) else {
            return;
        };
        sight::look(tx, &[Spot { rect, key }], move |s, seen, tx| {
            if seen == Seen::Clear && Question::now(s).as_ref() == Some(&question) {
                act(s, tx);
            }
        });
        // A window at rest looks as well.
        tx.wake_after(Duration::ZERO);
    });
}

/// The same for a click on the yes.
pub(crate) fn click(s: &UiState, tx: &mut Tx, act: impl FnOnce(&mut UiState, &mut Tx) + 'static) {
    let rested = s
        .question
        .borrow()
        .as_ref()
        .is_some_and(|(question, since)| {
            // A permission has a time of its own, which typing starts again.
            matches!(question, Question::Permission { .. }) || since.elapsed() >= REST
        });
    if rested {
        yes(s, tx, act);
    }
}
