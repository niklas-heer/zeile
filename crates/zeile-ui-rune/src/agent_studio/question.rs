//! What an agent asks permission for.
//!
//! The question lies above the message field. When it has no room there, because the window is
//! small or a style makes what surrounds it large, it lies over the window instead. Nobody can
//! approve a command that Zeile does not show, so [`approve`] looks at the window first: all of
//! the command was in sight for this question, and nothing lies over it or over the button.

use std::mem::{Discriminant, discriminant};
use std::time::{Duration, Instant};

use rune::tok::TextStyle;
use rune::{Cx, El, ScrollSpec, Tx, WakeKey, col, el, row, text};
use zeile_protocol::UiToast;

use super::{AgentApprovalView, AgentStudioCmd, AgentStudioView, StudioUi};
use crate::host::{UiCommand, UiOverlay};
use crate::sight::{self, Spot};
use crate::state::UiState;
use crate::theme::Theme;
use crate::{icons, motion};

/// The place above the message field, and the question there.
const SPOT: &str = "agent-approval";
/// The question over the window.
const SHEET: &str = "agent-approval-sheet";
/// The place of the command, the command in it, and the button that runs it.
const PLACE: &str = "agent-approval-text";
const COMMAND: &str = "agent-approval-command";
const APPROVE: &str = "agent-approve";
/// Narrower than this, the text beside the buttons is no longer readable.
const LEAST_W: f32 = 420.0;
/// How far the sheet stays away from the edges of the window.
const INSET: f32 = 12.0;
/// How much of what was read stays in sight when the key goes on through a long command.
const OVERLAP: f32 = 18.0;
/// What goes is drawn a little longer, where no look at the window finds it. Styles can make
/// that last 0.6 s.
const LEAVING: Duration = Duration::from_millis(1500);
/// How long after a frame a window at rest looks whether more of the command came into sight.
const LOOK: Duration = Duration::from_millis(100);
const LOOK_KEY: WakeKey = WakeKey::new(4);

/// Where the question on screen is.
#[derive(Default)]
pub(crate) struct Question {
    /// The thread and the question, with its words.
    about: Option<(String, AgentApprovalView)>,
    /// It lies over the window.
    sheet: bool,
    /// The person wanted to approve it and could not see it, so it stays over the window.
    called: bool,
    /// The place it had above the message field.
    tall: f32,
    /// Where the command has its place, and where all of it would be.
    place: Option<[f32; 4]>,
    command: Option<[f32; 4]>,
    button: Option<[f32; 4]>,
    /// How much of the command was in sight, from its start.
    read: f32,
    /// The window was drawn since [`poll`] last looked at it.
    drawn: bool,
    /// What there is that can lie over it, and when some of that went.
    over: Over,
    left: Option<Instant>,
}

/// Everything besides the studio that the window draws while that is open.
#[derive(Default)]
struct Over {
    /// What the window shows while the studio is closed.
    editor: bool,
    notices: Vec<UiToast>,
    overlay: Option<Discriminant<UiOverlay>>,
    command_line: bool,
    questions: [bool; 3],
}

impl Over {
    /// Goes on to what there is now. Returns whether something is gone.
    fn follow(&mut self, s: &UiState) -> bool {
        let notices = s.host.toasts();
        let now = Self {
            editor: s.host.agent_studio().is_none(),
            notices: Vec::new(),
            overlay: s.host.overlay().map(discriminant),
            command_line: s.host.workspace().command_line().is_some(),
            questions: [
                s.host.capability_prompt().is_some(),
                s.host.quit_confirm().is_some(),
                s.live.is_asking(),
            ],
        };
        let went = self.editor && !now.editor
            || self.notices.len() > notices.len()
            || self.notices.iter().any(|n| !notices.contains(n))
            || self.overlay.is_some() && self.overlay != now.overlay
            || self.command_line && !now.command_line
            || (0..3).any(|i| self.questions[i] && !now.questions[i]);
        let mut old = std::mem::replace(self, now).notices;
        if old != notices {
            old = notices.to_vec();
        }
        self.notices = old;
        went
    }
}

impl Question {
    /// The part of the command in sight, and what it covers of the whole.
    fn part(&self) -> Option<(Spot, (f32, f32))> {
        let ([x, y, w, h], [_, top, _, all]) = (self.place?, self.command?);
        let (from, to) = (y.max(top), (y + h).min(top + all));
        // Room for less than a line shows nothing.
        let enough = w > 80.0 && to - from >= all.min(12.0);
        let rect = [x, from, w, to - from];
        enough.then_some((Spot { rect, key: PLACE }, (from - top, to - top)))
    }

    /// Whether all of the command was in sight.
    fn is_read(&self) -> bool {
        self.command.is_some_and(|[.., h]| self.read >= h - 1.0)
    }

    fn saw(&mut self, (from, to): (f32, f32)) {
        if from <= self.read + 1.0 {
            self.read = self.read.max(to);
        }
    }

    /// Whether something that goes may still be drawn over the question. The sheet lies above
    /// all of that.
    fn clears(&self) -> bool {
        !self.sheet && self.left.is_some_and(|at| at.elapsed() < LEAVING)
    }
}

fn asked(v: &AgentStudioView) -> Option<(&str, &AgentApprovalView)> {
    let thread = v.thread.as_ref().filter(|_| v.compare.is_none())?;
    Some((&thread.id, thread.pending_approval.as_ref()?))
}

fn place_key(question: &AgentApprovalView) -> String {
    format!("{PLACE}-{}", question.id)
}

/// Finds out from the last frame where the question is, and whether it has room above the
/// message field.
pub(crate) fn watch(s: &UiState, cx: &Cx<UiState>) {
    let mut state = s.studio_ui.question.borrow_mut();
    if state.over.follow(s) {
        state.left = Some(Instant::now());
    }
    let Some((v, (thread, question))) = s.host.agent_studio().and_then(|v| Some((v, asked(v)?)))
    else {
        if state.about.is_some() {
            *state = Question {
                over: std::mem::take(&mut state.over),
                left: state.left,
                ..Question::default()
            };
        }
        return;
    };
    let same = state.about.as_ref();
    if !same.is_some_and(|(id, about)| id == thread && about == question) {
        *state = Question {
            about: Some((thread.to_owned(), question.clone())),
            over: std::mem::take(&mut state.over),
            left: state.left,
            ..Question::default()
        };
    }
    state.drawn = true;
    let command = cx.window_layout(COMMAND);
    // In a place of another width the lines are others.
    let size = |rect: Option<[f32; 4]>| rect.map(|[.., w, h]| (w, h));
    if size(command) != size(state.command) {
        state.read = 0.0;
    }
    state.command = command;
    state.place = sight::inside(cx, &place_key(question));
    state.button = sight::inside(cx, APPROVE);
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

/// Remembers what of the command the last frame showed.
pub(crate) fn poll(s: &UiState, tx: &mut Tx) {
    let mut state = s.studio_ui.question.borrow_mut();
    if state.about.is_none() || state.is_read() || state.clears() {
        return;
    }
    // Without another frame the answer would be the same.
    if !std::mem::take(&mut state.drawn) {
        return;
    }
    let Some((spot, part)) = state.part() else {
        return;
    };
    let new = part.0 <= state.read + 1.0 && part.1 > state.read;
    if new {
        let (about, read) = (state.about.clone(), state.read);
        sight::look(tx, &[spot], move |s, clear, tx| {
            let mut state = s.studio_ui.question.borrow_mut();
            if clear && state.about == about && state.read == read {
                state.saw(part);
            }
            // The hint goes at the end, and nothing else shows how far it is.
            if !state.is_read() {
                tx.live_only();
            }
        });
    }
}

/// Wakes a window at rest for the next look at the question.
pub(crate) fn wake(s: &UiState, tx: &mut Tx) {
    let state = s.studio_ui.question.borrow();
    let Some((thread, question)) = s.host.agent_studio().and_then(asked) else {
        return;
    };
    let same = state.about.as_ref();
    let same = same.is_some_and(|(id, about)| id == thread && about == question);
    if !same || !state.is_read() && state.drawn {
        let left = state.left.map_or(LEAVING, |at| at.elapsed());
        let fades = LEAVING.saturating_sub(left);
        tx.wake_after_key(LOOK_KEY, if state.sheet { LOOK } else { fades.max(LOOK) });
    }
}

/// Approves what the agent asks for, if the person can read it. If not, it comes to where they
/// can, and waits for another try. In a long command every try goes on by a page.
pub(crate) fn approve(s: &mut UiState, tx: &mut Tx) {
    let state = s.studio_ui.question.borrow();
    let about = state.about.clone();
    let (Some((spot, part)), Some(button), false) = (state.part(), state.button, state.clears())
    else {
        drop(state);
        return call(s, about.as_ref());
    };
    let button = Spot {
        rect: button,
        key: APPROVE,
    };
    drop(state);
    sight::look(tx, &[spot, button], move |s, clear, tx| {
        let now = s.host.agent_studio().and_then(asked);
        let same = now.is_some_and(|(id, question)| {
            about
                .as_ref()
                .is_some_and(|(was, about)| was == id && about == question)
        });
        if !same {
            return;
        }
        if !clear {
            return call(s, about.as_ref());
        }
        let mut state = s.studio_ui.question.borrow_mut();
        state.saw(part);
        if state.is_read() {
            drop(state);
            s.host.command(UiCommand::Agent(AgentStudioCmd::Approve));
        } else if state.sheet {
            if let Some((_, question)) = &state.about {
                tx.scroll_to_instant(place_key(question), 0.0, (state.read - OVERLAP).max(0.0));
            }
        } else {
            drop(state);
            call(s, about.as_ref());
        }
    });
}

/// Lays the question over the window.
fn call(s: &UiState, about: Option<&(String, AgentApprovalView)>) {
    let mut state = s.studio_ui.question.borrow_mut();
    if state.about.is_some() && state.about.as_ref() == about {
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
    button(t, APPROVE, "Approve", true)
}

/// `command` with every character that draws nothing or reorders the text written out, so
/// that what is in sight is what runs.
fn spelled(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    for c in command.chars() {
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

/// The words of the agent and the command. When both have too little room, the words give way
/// first, down to one line.
fn words(t: &Theme, a: &AgentApprovalView, state: &Question) -> El {
    let command = spelled(&a.command_or_path);
    let long = state.place.zip(state.command);
    let long = long.is_some_and(|([.., room], [.., all])| all > room + 1.0);
    let hint = (long && !state.is_read()).then(|| {
        text("Scroll through all of it to approve.")
            .key("agent-approval-more")
            .shrink_by(0.0)
            .font(TextStyle::new(11.5, 600.0))
            .color(t.text)
    });
    col()
        .min_w(0.0)
        .gap(3.0)
        .child(
            col()
                .key(format!("agent-approval-why-{}", a.id))
                .w_full()
                .min_h(15.0)
                .shrink_by(100.0)
                .scroll(ScrollSpec::default())
                .child(
                    text(a.summary.clone())
                        .key("agent-approval-summary")
                        .font(TextStyle::new(12.5, 650.0))
                        .color(t.text)
                        .min_w(0.0)
                        .wrap(),
                ),
        )
        .child(
            col().key(PLACE).w_full().min_h(0.0).shrink_by(1.0).child(
                col()
                    .key(place_key(a))
                    .w_full()
                    .min_h(0.0)
                    .shrink_by(1.0)
                    .scroll(ScrollSpec::default())
                    // Another part of it is in sight, so [`watch`] has to see that.
                    .on_scroll_offset_state(|_: &mut UiState, _, _| ())
                    .child(
                        text(command.clone())
                            .key(COMMAND)
                            .font(TextStyle::new(11.5, 550.0).mono())
                            .color(t.muted)
                            .min_w(0.0)
                            .w_full()
                            .wrap_anywhere()
                            .help(command),
                    ),
            ),
        )
        .children(hint)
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
                    .child(words(t, a, &state).grow(1.0).w(0.).max_h(94.))
                    .child(deny(t))
                    .child(yes(t)),
            ),
    )
}

/// The question over the window, when it has no room above the message field.
pub(crate) fn sheet(s: &UiState, window: (f32, f32)) -> Option<El> {
    let state = s.studio_ui.question.borrow();
    if !state.sheet {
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
                .child(words(t, a, &state).w_full().min_h(0.0).shrink_by(1.0))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_draws_nothing_is_written_out() {
        assert_eq!(spelled("ls -l\n\tgrün"), "ls -l\n\tgrün");
        assert_eq!(
            spelled("rm\u{202e}x\u{200b}\r"),
            "rm\\u{202e}x\\u{200b}\\u{d}"
        );
    }

    /// Drawing again and again for a question that waits would cost a whole core.
    #[test]
    fn a_window_that_waits_for_the_end_of_a_command_rests() {
        let mut host = crate::SimpleHost::new(zeile_core::Workspace::with_text("text\n"));
        host.set_agent_studio(Some(AgentStudioView {
            thread: Some(crate::AgentThreadDetail {
                pending_approval: Some(AgentApprovalView {
                    command_or_path: "echo step &&\n".repeat(60),
                    ..AgentApprovalView::default()
                }),
                ..crate::AgentThreadDetail::default()
            }),
            ..AgentStudioView::default()
        }));
        let mut rt = crate::build_app(Box::new(host), crate::LaunchSpec::default())
            .headless_runtime((1280.0, 800.0), rune::Env::new(true, 2.0));
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        assert!(!rt.state.studio_ui.question.borrow().is_read());
        assert!(!crate::poll(&mut rt.state, 1.0, &mut Tx::default()));
        assert_eq!(rt.next_wake(), None);
    }

    #[test]
    fn a_command_is_read_when_no_part_was_left_out() {
        let mut q = Question {
            command: Some([0.0, 0.0, 300.0, 100.0]),
            ..Question::default()
        };
        q.saw((0.0, 40.0));
        q.saw((60.0, 100.0));
        assert!(!q.is_read(), "a part in the middle was skipped");
        q.saw((38.0, 70.0));
        q.saw((60.0, 100.0));
        assert!(q.is_read());
    }
}
