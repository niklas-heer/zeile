//! What an agent asks permission for.
//!
//! The question lies above the message field. When it has no room there, because the window is
//! small or a style makes what surrounds it large, it lies over the window instead. Nobody can
//! approve what Zeile does not show, so [`approve`] looks at the window first.

use rune::tok::TextStyle;
use rune::{Cx, El, ScrollSpec, Tx, col, el, row, text};

use super::{AgentApprovalView, AgentStudioCmd, AgentStudioView, StudioUi};
use crate::host::UiCommand;
use crate::state::UiState;
use crate::theme::Theme;
use crate::{icons, motion};

/// The place above the message field, and the question there.
const SPOT: &str = "agent-approval";
/// The question over the window.
const SHEET: &str = "agent-approval-sheet";
/// Narrower than this, the text beside the buttons is no longer readable.
const LEAST_W: f32 = 420.0;
/// How far the sheet stays away from the edges of the window.
const INSET: f32 = 12.0;

/// Where the question on screen is.
#[derive(Default)]
pub(crate) struct Question {
    /// The thread and the question.
    about: (String, String),
    /// It lies over the window.
    sheet: bool,
    /// The person wanted to approve it and could not see it, so it stays over the window.
    called: bool,
    /// The place it had above the message field.
    tall: f32,
    /// Where its words are.
    words: Option<[f32; 4]>,
}

fn asked(v: &AgentStudioView) -> Option<((String, String), &AgentApprovalView)> {
    let thread = v.thread.as_ref().filter(|_| v.compare.is_none())?;
    let question = thread.pending_approval.as_ref()?;
    Some(((thread.id.clone(), question.id.clone()), question))
}

fn words_key(question: &AgentApprovalView) -> String {
    format!("agent-approval-text-{}", question.id)
}

/// Finds out from the last frame whether the question has room above the message field.
pub(crate) fn watch(s: &UiState, cx: &Cx<UiState>) {
    let mut state = s.studio_ui.question.borrow_mut();
    let Some((v, (about, question))) = s.host.agent_studio().and_then(|v| Some((v, asked(v)?)))
    else {
        *state = Question::default();
        return;
    };
    if state.about != about {
        *state = Question {
            about,
            ..Question::default()
        };
    }
    state.words = cx.window_layout(&words_key(question));
    let spot = cx.window_layout(SPOT).filter(|_| !v.show_providers);
    if let (Some([_, y, w, h]), Some([_, top, _, room])) = (spot, cx.window_layout("agent-body")) {
        if !state.sheet {
            state.tall = h;
        }
        let end = (top + room).min(cx.window_size().1);
        state.sheet = w < LEAST_W || y < top - 0.5 || y + h > end + 0.5;
    }
    state.sheet |= state.called;
}

/// Approves what the agent asks for, if the person can read it. If not, it comes to where they
/// can, and waits for another try.
pub(crate) fn approve(s: &mut UiState, tx: &mut Tx) {
    let state = s.studio_ui.question.borrow();
    let about = state.about.clone();
    let shown = state.words.filter(|[_, _, w, h]| *w > 80.0 && *h > 10.0);
    drop(state);
    let Some([x, y, w, _]) = shown else {
        return call(s, &about);
    };
    // Both ends of the first line. Whatever lies over them is what the person sees.
    tx.elements_at(x + 4.0, y + 8.0, move |s: &mut UiState, stack, tx| {
        if !on_top(&stack) {
            return call(s, &about);
        }
        tx.elements_at(x + w - 4.0, y + 8.0, move |s: &mut UiState, stack, _| {
            let now = s.host.agent_studio().and_then(asked).map(|(now, _)| now);
            if now.as_ref() != Some(&about) {
                return;
            }
            if on_top(&stack) {
                s.host.command(UiCommand::Agent(AgentStudioCmd::Approve));
            } else {
                call(s, &about);
            }
        });
    });
}

fn on_top(stack: &[rune::Picked]) -> bool {
    let top = stack.first().map(|top| top.path());
    top.is_some_and(|path| path.split('/').any(|key| key == SPOT || key == SHEET))
}

/// Lays the question over the window.
fn call(s: &UiState, about: &(String, String)) {
    let mut state = s.studio_ui.question.borrow_mut();
    if state.about == *about {
        state.called = true;
    }
}

fn button(t: &Theme, key: &'static str, label: &'static str, primary: bool) -> El {
    motion::quick(
        el().key(key)
            .h(26.0)
            .px(12.0)
            .radius(6.0)
            .center()
            .fill(if primary { t.caret } else { t.raised })
            .border(1.0, if primary { t.caret } else { t.hairline_strong })
            .press_scale(0.97)
            .label(label)
            .on_press(move |s: &mut UiState, tx: &mut Tx| {
                if primary {
                    approve(s, tx);
                } else {
                    s.host.command(UiCommand::Agent(AgentStudioCmd::Deny));
                }
            })
            .child(
                text(label)
                    .font(TextStyle::new(12.0, 650.0))
                    .color(if primary { t.on_caret } else { t.text }),
            ),
    )
}

fn deny(t: &Theme) -> El {
    button(t, "agent-deny", "Deny", false)
}

fn yes(t: &Theme) -> El {
    button(t, "agent-approve", "Approve", true)
}

fn words(t: &Theme, a: &AgentApprovalView) -> El {
    col()
        .key(words_key(a))
        .min_w(0.0)
        .scroll(ScrollSpec::default())
        .gap(3.0)
        .child(
            text(a.summary.clone())
                .key("agent-approval-summary")
                .font(TextStyle::new(12.5, 650.0))
                .color(t.text)
                .min_w(0.0)
                .wrap(),
        )
        .child(
            text(a.command_or_path.clone())
                .key("agent-approval-command")
                .font(TextStyle::new(11.5, 550.0).mono())
                .color(t.muted)
                .min_w(0.0)
                .w_full()
                .wrap()
                .help(a.command_or_path.clone()),
        )
}

/// The question above the message field, or its place while it lies over the window.
pub(super) fn card(t: &Theme, a: &AgentApprovalView, ui: &StudioUi) -> El {
    let state = ui.question.borrow();
    let spot = row().key(SPOT).w_full().shrink_by(0.0);
    if state.sheet {
        return spot.h(state.tall);
    }
    spot.justify_center().px(24.0).py(8.0).child(
        // Its own ground, so the words are readable on any background of a style.
        el().w_full()
            .min_w(0.0)
            .max_w(860.)
            .radius(9.0)
            .fill(t.bg)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .px(14.0)
                    .py(10.0)
                    .gap(12.0)
                    .radius(9.0)
                    .center_y()
                    .fill(t.warning.alpha(0.08))
                    .border(1.0, t.warning)
                    .child(icons::glyph("alert", 15.0, t.warning))
                    .child(words(t, a).grow(1.0).w(0.).max_h(94.))
                    .child(deny(t))
                    .child(yes(t)),
            ),
    )
}

/// The question over the window, when it has no room above the message field.
pub(crate) fn sheet(s: &UiState, window: (f32, f32)) -> Option<El> {
    if !s.studio_ui.question.borrow().sheet {
        return None;
    }
    let (_, a) = s.host.agent_studio().and_then(asked)?;
    let t = &s.plain_theme();
    let card = col()
        .key(SHEET)
        .w((window.0 - 2.0 * INSET).clamp(0.0, 560.0))
        .max_h((window.1 - 2.0 * INSET).max(0.0))
        .radius(9.0)
        .fill(t.bg)
        .child(
            col()
                .w_full()
                .min_h(0.0)
                .shrink_by(1.0)
                .px(14.0)
                .py(10.0)
                .gap(10.0)
                .radius(9.0)
                .fill(t.warning.alpha(0.08))
                .border(1.0, t.warning)
                .child(words(t, a).w_full().min_h(0.0).shrink_by(1.0))
                .child(
                    row()
                        .w_full()
                        .shrink_by(0.0)
                        .justify_end()
                        .gap(12.0)
                        .child(deny(t))
                        .child(yes(t)),
                ),
        );
    Some(
        row()
            .key("agent-approval-layer")
            .pin(Some(0.0), None, Some(0.0), Some(INSET))
            .justify_center()
            .child(card),
    )
}
