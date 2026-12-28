//! The full-canvas Git Workbench: a keyboard-first status, log, branch, stash, and forge
//! review view with a structured, syntax-highlighted, hunk-by-hunk diff.
//!
//! Top to bottom: a responsive strip (branch, ahead/behind, `HEAD`, the five tabs, remote
//! actions in one 44pt row on wide and medium windows, two rows on narrow
//! windows), the list (35%) beside the diff (65%) behind a 1pt hairline, and a 30pt keybar
//! naming the keys of whatever has focus. Diff lines carry Tree-sitter syntax colors and
//! intraline emphasis on the exact changed words. The Reviews tab lists the forge's pull or
//! merge requests and shows the selected one's summary, checks, and comments above its
//! multi-file diff. The commit composer, review composers, prompts, and the keycap sheet
//! float over it, frosted. [`git_key`] turns keys into [`GitWorkbenchCmd`]s; the host runs Git
//! and the forge CLI and hands back a fresh [`GitWorkbenchView`].

use rune::tok::TextStyle;
use rune::{Align, Color, El, ScrollSpec, Span, Transition, Tx, col, el, row, text};
use zeile_core::{KeyInput, LogicalKey};
use zeile_protocol::{Part, PartState};

use crate::chrome::{keycap, keycaps};
use crate::consent;
use crate::host::{
    GitBranchView, GitCheckOutcome, GitCommitComposer, GitCreateReviewComposer, GitDiffHunkView,
    GitDiffLine, GitDiffLineKind, GitLogView, GitPromptKind, GitPromptState, GitReviewCheckView,
    GitReviewCommentView, GitReviewDetailView, GitReviewFilter, GitReviewSummaryView,
    GitSectionKind, GitStashView, GitStatusItem, GitSubmitReviewComposer, GitWorkbenchCmd,
    GitWorkbenchFocus, GitWorkbenchTab, GitWorkbenchView, UiCommand,
};
use crate::icons;
use crate::metrics::CodeMetrics;
use crate::motion;
use crate::option_key::meta;
use crate::state::UiState;
use crate::style::{Look, Wear};
use crate::theme::Theme;

/// Height of the single-row top strip.
pub(crate) const STRIP_H: f32 = 44.0;
/// Heights of the two rows when the top strip stacks on narrow windows.
const STACKED_PRIMARY_H: f32 = 38.0;
const STACKED_TABS_H: f32 = 34.0;
/// Breakpoints for the responsive top strip.
const STRIP_WIDE_MIN_W: f32 = 1220.0;
const STRIP_WIDE_BUSY_HEAD_PILL_MIN_W: f32 = 1280.0;
const STRIP_COMPACT_MIN_W: f32 = 1000.0;
const STRIP_COMPACT_HEAD_PILL_MIN_W: f32 = 1040.0;
const STRIP_STACKED_LABELS_MIN_W: f32 = 680.0;
const STRIP_STACKED_BUSY_LABELS_MIN_W: f32 = 780.0;
const STRIP_STACKED_COMPACT_TABS_MAX_W: f32 = 560.0;
const STRIP_STACKED_COMMIT_LABEL_MIN_W: f32 = 500.0;
/// Fallback when Rune has yet to report a usable window size.
const DEFAULT_STRIP_W: f32 = 1280.0;
/// Height of the bottom keybar.
pub(crate) const KEYBAR_H: f32 = 30.0;
/// The scroll container of the list.
pub(crate) const LIST_SCROLL: &str = "git-list-scroll";
/// The scroll container of the diff.
pub(crate) const DIFF_SCROLL: &str = "git-diff-scroll";
/// Diff lines drawn at most, over all hunks; the rest is summarized.
const MAX_DIFF_LINES: usize = 3000;
/// Ref badges shown on one log row before `+N`.
const MAX_REF_BADGES: usize = 3;
/// CI check pills shown on a review card before `+N`.
const MAX_CHECK_PILLS: usize = 8;
/// Latest comments shown on a review card.
const MAX_CARD_COMMENTS: usize = 2;
/// Description characters shown on a review card; the diff stays the star.
const MAX_CARD_BODY_CHARS: usize = 600;
/// Points the changed-word box reaches past its glyphs.
const EMPHASIS_PAD: f32 = 1.0;

fn git(cmd: GitWorkbenchCmd) -> UiCommand {
    UiCommand::Git(cmd)
}

/// The key of row `i` of `tab`'s list.
pub(crate) fn row_key(tab: GitWorkbenchTab, i: usize) -> String {
    match tab {
        GitWorkbenchTab::Status => format!("git-file-{i}"),
        GitWorkbenchTab::Log => format!("git-log-{i}"),
        GitWorkbenchTab::Branches => format!("git-branch-{i}"),
        GitWorkbenchTab::Stashes => format!("git-stash-{i}"),
        GitWorkbenchTab::Reviews => format!("git-review-{i}"),
    }
}

/// The key of the card of hunk `index`.
pub(crate) fn hunk_key(index: usize) -> String {
    format!("git-hunk-{index}")
}

// ----- Keys --------------------------------------------------------------------------------

/// The Git Workbench command for `key`, or `None` when the workbench has no use for it.
///
/// Magit and Lazygit muscle memory: `j`/`k` move, `TAB` switches between the list and the
/// hunks, `s`/`u` stage and unstage (the file, or the hunk when the diff has focus), `S`/`U`
/// all, `x` discards, `c` commits, `f` fetches, `F` pulls, `P` pushes, `1`-`5` switch tabs,
/// `?` shows every key. On the Reviews tab `a` approves, `r` reviews, `o` checks out, `M`
/// merges, `n` opens a new pull/merge request, `R` refreshes, and `[`/`]` cycle the filter.
/// While the commit composer, a review composer, or a prompt is open, keys type into it.
#[must_use]
pub fn git_key(g: &GitWorkbenchView, key: KeyInput) -> Option<UiCommand> {
    if let Some(p) = &g.prompt {
        return prompt_key(p, key);
    }
    if let Some(c) = &g.composer {
        return composer_key(c, key);
    }
    if let Some(c) = &g.create_review {
        return create_review_key(c, key);
    }
    if let Some(c) = &g.submit_review {
        return submit_review_key(c, key);
    }
    if key.ctrl || key.alt || key.super_key {
        return None;
    }
    if g.show_help && matches!(key.key, LogicalKey::Escape | LogicalKey::Char('?' | 'q')) {
        return Some(git(GitWorkbenchCmd::ToggleHelp));
    }
    let diff = g.focus == GitWorkbenchFocus::Diff && !g.diff_hunks.is_empty();
    let last_row = g.list_len().saturating_sub(1);
    // Hunk commands carry `GitDiffHunkView::index`; `at` is the selected hunk's position.
    let at = g
        .diff_hunks
        .iter()
        .position(|h| h.index == g.selected_hunk)
        .unwrap_or(0);
    let hunk_at = |p: usize| g.diff_hunks.get(p).map_or(0, |h| h.index);
    let last_hunk = hunk_at(g.diff_hunks.len().saturating_sub(1));
    let hunk = hunk_at(at);
    let status = g.tab == GitWorkbenchTab::Status;
    let reviews = g.tab == GitWorkbenchTab::Reviews;
    let review = g.selected_review().map(|r| r.number);
    let cmd = match key.key {
        LogicalKey::Escape if g.focus == GitWorkbenchFocus::Diff => {
            GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::List)
        }
        LogicalKey::Escape | LogicalKey::Char('q') => GitWorkbenchCmd::Close,
        LogicalKey::Char(c @ '1'..='5') => {
            GitWorkbenchCmd::SwitchTab(GitWorkbenchTab::ALL[(c as usize) - ('1' as usize)])
        }
        LogicalKey::Tab => GitWorkbenchCmd::SetFocus(match g.focus {
            GitWorkbenchFocus::List => GitWorkbenchFocus::Diff,
            GitWorkbenchFocus::Diff => GitWorkbenchFocus::List,
        }),
        LogicalKey::Char('h') | LogicalKey::Left => {
            GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::List)
        }
        LogicalKey::Char('l') | LogicalKey::Right => {
            GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff)
        }
        LogicalKey::Char('j') | LogicalKey::Down if diff => {
            GitWorkbenchCmd::SelectHunk(hunk_at((at + 1).min(g.diff_hunks.len() - 1)))
        }
        LogicalKey::Char('k') | LogicalKey::Up if diff => {
            GitWorkbenchCmd::SelectHunk(hunk_at(at.saturating_sub(1)))
        }
        LogicalKey::Char('j') | LogicalKey::Down => GitWorkbenchCmd::Move(1),
        LogicalKey::Char('k') | LogicalKey::Up => GitWorkbenchCmd::Move(-1),
        LogicalKey::PageDown => GitWorkbenchCmd::Move(10),
        LogicalKey::PageUp => GitWorkbenchCmd::Move(-10),
        LogicalKey::Char('g') | LogicalKey::Home if diff => GitWorkbenchCmd::SelectHunk(hunk_at(0)),
        LogicalKey::Char('G') | LogicalKey::End if diff => GitWorkbenchCmd::SelectHunk(last_hunk),
        LogicalKey::Char('g') | LogicalKey::Home => GitWorkbenchCmd::SelectIndex(0),
        LogicalKey::Char('G') | LogicalKey::End => GitWorkbenchCmd::SelectIndex(last_row),
        LogicalKey::Char('s') if status && diff && !g.diff_staged => {
            GitWorkbenchCmd::StageHunk(hunk)
        }
        LogicalKey::Char('u') if status && diff && g.diff_staged => {
            GitWorkbenchCmd::UnstageHunk(hunk)
        }
        LogicalKey::Char('x') if status && diff && !g.diff_staged => {
            GitWorkbenchCmd::RequestDiscardHunk(hunk)
        }
        LogicalKey::Char('s') if status && !diff => GitWorkbenchCmd::StageSelected,
        LogicalKey::Char('u') if status && !diff => GitWorkbenchCmd::UnstageSelected,
        LogicalKey::Char('x') if status && !diff => GitWorkbenchCmd::RequestDiscard,
        LogicalKey::Char(' ') if status => match g.selected_status() {
            Some(item) if item.section == GitSectionKind::Staged => {
                GitWorkbenchCmd::UnstageSelected
            }
            Some(_) => GitWorkbenchCmd::StageSelected,
            None => return None,
        },
        LogicalKey::Char('n') if reviews => {
            if !g.forge_ready {
                return None;
            }
            GitWorkbenchCmd::OpenCreateReview
        }
        LogicalKey::Char('r') if reviews => GitWorkbenchCmd::OpenSubmitReview {
            number: review?,
            verdict: GitSubmitReviewComposer::COMMENT.to_owned(),
        },
        LogicalKey::Char('a') if reviews => GitWorkbenchCmd::ApproveReview(review?),
        LogicalKey::Char('o') if reviews => GitWorkbenchCmd::CheckoutReview(review?),
        LogicalKey::Char('M') if reviews => GitWorkbenchCmd::MergeReview {
            number: review?,
            squash: false,
        },
        LogicalKey::Char('R') if reviews => GitWorkbenchCmd::RefreshReviews,
        LogicalKey::Char(']') if reviews => {
            GitWorkbenchCmd::SetReviewFilter(g.review_filter.cycle(1))
        }
        LogicalKey::Char('[') if reviews => {
            GitWorkbenchCmd::SetReviewFilter(g.review_filter.cycle(-1))
        }
        LogicalKey::Char('S') => GitWorkbenchCmd::StageAll,
        LogicalKey::Char('U') => GitWorkbenchCmd::UnstageAll,
        LogicalKey::Char('c') => GitWorkbenchCmd::OpenCommitComposer,
        LogicalKey::Char('f') => GitWorkbenchCmd::Fetch,
        LogicalKey::Char('F') => GitWorkbenchCmd::Pull,
        LogicalKey::Char('P') => GitWorkbenchCmd::Push,
        LogicalKey::Char('b' | 'n') => GitWorkbenchCmd::OpenNewBranch,
        LogicalKey::Char('z') => GitWorkbenchCmd::OpenStashPush,
        LogicalKey::Char('r') => GitWorkbenchCmd::Refresh,
        LogicalKey::Char('?') => GitWorkbenchCmd::ToggleHelp,
        LogicalKey::Enter | LogicalKey::Char('o') => match g.tab {
            GitWorkbenchTab::Status => GitWorkbenchCmd::OpenSelectedInEditor,
            GitWorkbenchTab::Log => GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff),
            GitWorkbenchTab::Branches => match g.selected_branch() {
                Some(b) if !b.is_current => GitWorkbenchCmd::CheckoutBranch(b.name.clone()),
                _ => return None,
            },
            GitWorkbenchTab::Stashes => GitWorkbenchCmd::StashApply(g.selected_stash()?.index),
            GitWorkbenchTab::Reviews => {
                review?;
                GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff)
            }
        },
        LogicalKey::Char('a') if g.tab == GitWorkbenchTab::Stashes => {
            GitWorkbenchCmd::StashApply(g.selected_stash()?.index)
        }
        LogicalKey::Char('p') if g.tab == GitWorkbenchTab::Stashes => {
            GitWorkbenchCmd::StashPop(g.selected_stash()?.index)
        }
        LogicalKey::Char('d' | 'D') if g.tab == GitWorkbenchTab::Stashes => {
            GitWorkbenchCmd::StashDrop(g.selected_stash()?.index)
        }
        LogicalKey::Char('d' | 'D') if g.tab == GitWorkbenchTab::Branches => {
            match g.selected_branch() {
                Some(b) if !b.is_current => GitWorkbenchCmd::DeleteBranch(b.name.clone()),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(git(cmd))
}

/// Keys while the commit composer is open: typing edits the focused field.
fn composer_key(c: &GitCommitComposer, key: KeyInput) -> Option<UiCommand> {
    let edit = |text: String| {
        Some(git(if c.focus_body {
            GitWorkbenchCmd::ComposerBody(text)
        } else {
            GitWorkbenchCmd::ComposerSubject(text)
        }))
    };
    let current = if c.focus_body { &c.body } else { &c.subject };
    if (key.ctrl || key.super_key) && key.key == LogicalKey::Enter {
        return Some(git(GitWorkbenchCmd::CommitSubmit));
    }
    if key.alt && key.key == LogicalKey::Char('a') {
        return Some(git(GitWorkbenchCmd::ToggleAmend));
    }
    if key.ctrl && matches!(key.key, LogicalKey::Char('u' | 'U')) {
        return edit(String::new());
    }
    if key.ctrl || key.alt || key.super_key {
        return None;
    }
    match key.key {
        LogicalKey::Escape => Some(git(GitWorkbenchCmd::CommitCancel)),
        LogicalKey::Tab => Some(git(GitWorkbenchCmd::ComposerFocusBody(!c.focus_body))),
        LogicalKey::Enter if !c.focus_body => Some(git(GitWorkbenchCmd::ComposerFocusBody(true))),
        LogicalKey::Enter => edit(format!("{current}\n")),
        LogicalKey::Backspace => {
            let mut text = current.clone();
            text.pop();
            edit(text)
        }
        _ => key
            .printable_char()
            .and_then(|ch| edit(format!("{current}{ch}"))),
    }
}

/// Runs what a key of the workbench stands for. A yes to a discard only counts while the
/// person sees what it is about, and with a key that was `meant` for it.
pub(crate) fn run(s: &mut UiState, tx: &mut Tx, cmd: UiCommand, meant: bool) {
    if cmd == git(GitWorkbenchCmd::ConfirmDiscard) {
        if meant {
            consent::yes(s, tx, consent::Kind::Discard, move |s, _| {
                s.host.command(cmd);
            });
        }
    } else {
        s.host.command(cmd);
    }
}

/// Keys while a prompt is open: confirm or cancel, or type its input.
fn prompt_key(p: &GitPromptState, key: KeyInput) -> Option<UiCommand> {
    if let GitPromptKind::ConfirmDiscard { .. } = p.kind {
        if key.ctrl || key.alt || key.super_key {
            return None;
        }
        return match key.key {
            LogicalKey::Enter | LogicalKey::Char('y' | 'Y') => {
                Some(git(GitWorkbenchCmd::ConfirmDiscard))
            }
            LogicalKey::Escape | LogicalKey::Char('n' | 'N' | 'q') => {
                Some(git(GitWorkbenchCmd::PromptCancel))
            }
            _ => None,
        };
    }
    if key.ctrl && matches!(key.key, LogicalKey::Char('u' | 'U')) {
        return Some(git(GitWorkbenchCmd::PromptInput(String::new())));
    }
    if key.ctrl || key.alt || key.super_key {
        return None;
    }
    match key.key {
        LogicalKey::Escape => Some(git(GitWorkbenchCmd::PromptCancel)),
        LogicalKey::Enter => Some(git(GitWorkbenchCmd::PromptSubmit)),
        LogicalKey::Backspace => {
            let mut input = p.input.clone();
            input.pop();
            Some(git(GitWorkbenchCmd::PromptInput(input)))
        }
        _ => {
            let ch = key.printable_char()?;
            // Branch names never hold spaces: type them as dashes.
            let ch = if p.kind == GitPromptKind::NewBranch && ch == ' ' {
                '-'
            } else {
                ch
            };
            Some(git(GitWorkbenchCmd::PromptInput(format!(
                "{}{ch}",
                p.input
            ))))
        }
    }
}

/// The command that replaces field `field` of the new-review composer with `text`.
fn create_review_edit(field: u8, text: String) -> UiCommand {
    git(match field {
        GitCreateReviewComposer::FIELD_BASE => GitWorkbenchCmd::CreateReviewBase(text),
        GitCreateReviewComposer::FIELD_BODY => GitWorkbenchCmd::CreateReviewBody(text),
        _ => GitWorkbenchCmd::CreateReviewTitle(text),
    })
}

/// `text` as it may join field `field`: branch names never hold whitespace (typed as
/// dashes), the title is one line, and the body keeps its line breaks.
fn create_review_clean(field: u8, text: &str) -> String {
    match field {
        GitCreateReviewComposer::FIELD_BASE => text
            .chars()
            .map(|c| if c.is_whitespace() { '-' } else { c })
            .collect(),
        GitCreateReviewComposer::FIELD_BODY => text.to_owned(),
        _ => text.replace(['\n', '\r'], " "),
    }
}

/// Keys while the new-review composer is open: typing edits the focused field, `TAB` moves
/// between title, base, and body, `M-d` toggles draft, `C-⏎` creates, `esc` cancels.
fn create_review_key(c: &GitCreateReviewComposer, key: KeyInput) -> Option<UiCommand> {
    let field = c.focus_field.min(GitCreateReviewComposer::FIELDS - 1);
    let current = c.focused_text();
    if (key.ctrl || key.super_key) && key.key == LogicalKey::Enter {
        return Some(git(GitWorkbenchCmd::CreateReviewSubmit));
    }
    if key.alt && matches!(key.key, LogicalKey::Char('d' | 'D')) {
        return Some(git(GitWorkbenchCmd::CreateReviewToggleDraft));
    }
    if key.ctrl && matches!(key.key, LogicalKey::Char('u' | 'U')) {
        return Some(create_review_edit(field, String::new()));
    }
    if key.ctrl || key.alt || key.super_key {
        return None;
    }
    let step = |by: i32| {
        let n = i32::from(GitCreateReviewComposer::FIELDS);
        let next = (i32::from(field) + by).rem_euclid(n);
        Some(git(GitWorkbenchCmd::CreateReviewFocus(
            u8::try_from(next).unwrap_or(0),
        )))
    };
    match key.key {
        LogicalKey::Escape => Some(git(GitWorkbenchCmd::CreateReviewCancel)),
        LogicalKey::Tab if key.shift => step(-1),
        LogicalKey::Tab => step(1),
        LogicalKey::Enter if field != GitCreateReviewComposer::FIELD_BODY => step(1),
        LogicalKey::Enter => Some(create_review_edit(field, format!("{current}\n"))),
        LogicalKey::Backspace => {
            let mut text = current.to_owned();
            text.pop();
            Some(create_review_edit(field, text))
        }
        _ => {
            let ch = key.printable_char()?;
            let typed = create_review_clean(field, &ch.to_string());
            Some(create_review_edit(field, format!("{current}{typed}")))
        }
    }
}

/// Keys while the verdict composer is open: typing edits the body, `TAB` cycles the
/// verdict (`M-a`, `M-r`, `M-c` pick one), `C-⏎` submits, `esc` cancels.
fn submit_review_key(c: &GitSubmitReviewComposer, key: KeyInput) -> Option<UiCommand> {
    let verdict = |v: &str| Some(git(GitWorkbenchCmd::SubmitReviewVerdict(v.to_owned())));
    if (key.ctrl || key.super_key) && key.key == LogicalKey::Enter {
        return Some(git(GitWorkbenchCmd::SubmitReviewSubmit));
    }
    if key.alt {
        match key.key {
            LogicalKey::Char('a' | 'A') => return verdict(GitSubmitReviewComposer::APPROVE),
            LogicalKey::Char('r' | 'R') => {
                return verdict(GitSubmitReviewComposer::REQUEST_CHANGES);
            }
            LogicalKey::Char('c' | 'C') => return verdict(GitSubmitReviewComposer::COMMENT),
            _ => {}
        }
    }
    if key.ctrl && matches!(key.key, LogicalKey::Char('u' | 'U')) {
        return Some(git(GitWorkbenchCmd::SubmitReviewBody(String::new())));
    }
    if key.ctrl || key.alt || key.super_key {
        return None;
    }
    let body = |text: String| Some(git(GitWorkbenchCmd::SubmitReviewBody(text)));
    match key.key {
        LogicalKey::Escape => Some(git(GitWorkbenchCmd::SubmitReviewCancel)),
        LogicalKey::Tab => verdict(c.cycle_verdict(if key.shift { -1 } else { 1 })),
        LogicalKey::Enter => body(format!("{}\n", c.body)),
        LogicalKey::Backspace => {
            let mut text = c.body.clone();
            text.pop();
            body(text)
        }
        _ => key
            .printable_char()
            .and_then(|ch| body(format!("{}{ch}", c.body))),
    }
}

/// Committed IME text (dead keys, compose sequences, input methods) for the open composer,
/// review composer, or prompt. `None` when no text field is open: the caller drops the text
/// so it never reaches the buffer underneath.
pub fn git_text(g: &GitWorkbenchView, text: &str) -> Option<UiCommand> {
    if text.is_empty() {
        return None;
    }
    if let Some(p) = &g.prompt {
        if let GitPromptKind::ConfirmDiscard { .. } = p.kind {
            return None;
        }
        let text: String = if p.kind == GitPromptKind::NewBranch {
            text.chars()
                .map(|c| if c.is_whitespace() { '-' } else { c })
                .collect()
        } else {
            text.replace('\n', " ")
        };
        return Some(git(GitWorkbenchCmd::PromptInput(format!(
            "{}{text}",
            p.input
        ))));
    }
    if let Some(c) = &g.composer {
        return Some(git(if c.focus_body {
            GitWorkbenchCmd::ComposerBody(format!("{}{text}", c.body))
        } else {
            GitWorkbenchCmd::ComposerSubject(format!("{}{}", c.subject, text.replace('\n', " ")))
        }));
    }
    if let Some(c) = &g.create_review {
        let field = c.focus_field.min(GitCreateReviewComposer::FIELDS - 1);
        return Some(create_review_edit(
            field,
            format!("{}{}", c.focused_text(), create_review_clean(field, text)),
        ));
    }
    let c = g.submit_review.as_ref()?;
    Some(git(GitWorkbenchCmd::SubmitReviewBody(format!(
        "{}{text}",
        c.body
    ))))
}

// ----- The canvas --------------------------------------------------------------------------

/// The least height of a window that shows the keys below the workbench.
const KEYBAR_MIN_H: f32 = 320.0;

/// The workbench, filling the body of a `window`.
pub(crate) fn git_workbench(
    s: &UiState,
    t: &Theme,
    g: &GitWorkbenchView,
    window: (f32, f32),
) -> El {
    let (window_w, window_h) = window;
    let m = s.metrics();
    let mut root = col()
        .key("git-workbench")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.bg)
        .transition(Transition::opacity())
        .child(top_strip(t, g, window_w))
        .child(
            row()
                .key("git-body")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(list_pane(s, t, g))
                .child(
                    el().key("git-split")
                        .w(1.0)
                        .h_full()
                        .shrink_by(0.0)
                        .fill(t.hairline),
                )
                .child(if g.tab == GitWorkbenchTab::Reviews {
                    review_pane(t, m, g)
                } else {
                    diff_pane(t, m, g)
                }),
        )
        .children((window_h >= KEYBAR_MIN_H).then(|| keybar(t, g)));
    if g.show_help {
        root = root.child(help_sheet(t, g));
    }
    if let Some(c) = &g.composer {
        root = root.child(composer_modal(t, c));
    } else if let Some(p) = &g.prompt {
        // The question before a discard is in [`discard_question`].
        if !is_discard(p) {
            root = root.child(prompt_modal(t, p));
        }
    } else if let Some(c) = &g.create_review {
        root = root.child(create_review_modal(t, g, c));
    } else if let Some(c) = &g.submit_review {
        root = root.child(submit_review_modal(t, g, c));
    }
    root
}

// ----- Top strip ---------------------------------------------------------------------------

/// Responsive layout plan for the Git Workbench top strip at a given window width.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TopStripLayout {
    /// Stack into two rows: branch + actions on top, centered scrollable tabs underneath.
    stacked: bool,
    /// Tighter padding inside each tab segment for narrow single-row or very narrow widths.
    compact_tabs: bool,
    /// Show Fetch / Pull / Push as icon-only buttons (tooltips keep labels and shortcuts).
    compact_remote_actions: bool,
    /// Show Commit as an icon-only button on ultra-narrow viewports.
    compact_commit_action: bool,
    /// Show the short `HEAD` SHA pill beside the branch and ahead/behind indicator.
    show_head_pill: bool,
    /// Maximum width of the branch label before ellipsis truncation.
    branch_max_w: f32,
    /// Horizontal outer padding of the strip.
    pad_x: f32,
    /// Gap between major sections in a row.
    section_gap: f32,
}

impl TopStripLayout {
    fn for_width(window_w: f32, busy: bool) -> Self {
        let w = if window_w.is_finite() && window_w > 0.0 {
            window_w
        } else {
            DEFAULT_STRIP_W
        };
        if w >= STRIP_WIDE_MIN_W {
            Self {
                stacked: false,
                compact_tabs: false,
                compact_remote_actions: false,
                compact_commit_action: false,
                show_head_pill: !busy || w >= STRIP_WIDE_BUSY_HEAD_PILL_MIN_W,
                branch_max_w: 220.0,
                pad_x: 14.0,
                section_gap: 12.0,
            }
        } else if w >= STRIP_COMPACT_MIN_W {
            Self {
                stacked: false,
                compact_tabs: true,
                compact_remote_actions: true,
                compact_commit_action: false,
                show_head_pill: !busy && w >= STRIP_COMPACT_HEAD_PILL_MIN_W,
                branch_max_w: if busy { 130.0 } else { 170.0 },
                pad_x: 12.0,
                section_gap: 10.0,
            }
        } else {
            let compact_remote_actions =
                w < STRIP_STACKED_LABELS_MIN_W || (busy && w < STRIP_STACKED_BUSY_LABELS_MIN_W);
            Self {
                stacked: true,
                compact_tabs: w < STRIP_STACKED_COMPACT_TABS_MAX_W,
                compact_remote_actions,
                compact_commit_action: w < STRIP_STACKED_COMMIT_LABEL_MIN_W,
                show_head_pill: !busy && w >= STRIP_STACKED_LABELS_MIN_W,
                branch_max_w: 220.0,
                pad_x: 12.0,
                section_gap: 10.0,
            }
        }
    }
}

/// How much wider than built the tabs and buttons of the strip are under a rule.
fn strip_extra(t: &Theme, g: &GitWorkbenchView) -> f32 {
    let press = t.look(Part::Button, None);
    let badge = t.look(Part::Badge, None);
    if press.is_plain() && badge.is_plain() {
        return 0.0;
    }
    let tabs: f32 = GitWorkbenchTab::ALL
        .iter()
        .map(|&tab| {
            let title = if tab == GitWorkbenchTab::Reviews {
                g.reviews_title()
            } else {
                tab.label()
            };
            press.wider(title.chars().count(), 12.0, 9.0, 2, 6.0)
                + badge.wider(2, 10.0, 5.0, 0, 0.0)
        })
        .sum();
    let actions: f32 = ["Fetch", "Pull", "Push", "Commit"]
        .iter()
        .map(|label| press.wider(label.len(), 12.0, 9.0, 1, 6.0))
        .sum();
    tabs + actions + 2.0 * press.wider(0, 12.0, 6.0, 0, 0.0) + badge.wider(7, 11.0, 8.0, 0, 0.0)
}

fn top_strip(t: &Theme, g: &GitWorkbenchView, window_w: f32) -> El {
    // Buttons that a rule makes wider leave the strip as if the window were narrower, so the
    // branch keeps its name.
    let layout = TopStripLayout::for_width(window_w, g.busy.is_some());
    let extra = strip_extra(t, g);
    let grown = extra > 0.0;
    let layout = if grown && window_w.is_finite() && window_w > 0.0 {
        TopStripLayout::for_width((window_w - extra).max(1.0), g.busy.is_some())
    } else {
        layout
    };
    let badge = t.look(Part::Badge, None);
    let branch = if g.branch.is_empty() {
        "detached HEAD".to_owned()
    } else {
        g.branch.clone()
    };
    let mut left = row()
        .key("git-head")
        .grow(1.0)
        .min_w(0.0)
        .gap(if layout.compact_tabs { 6.0 } else { 8.0 })
        .center_y()
        .clip_x()
        .child(
            el().size(26.0, 26.0)
                .radius(7.0)
                .center()
                .shrink_by(0.0)
                .fill(t.accent_soft)
                .child(icons::glyph("git-branch", 14.0, t.accent)),
        )
        .child(
            text(branch)
                .key("git-branch-name")
                .font(TextStyle::new(14.0, 700.0))
                .color(t.text)
                .shrink()
                .min_w(0.0)
                .max_w(layout.branch_max_w)
                .truncate(),
        );
    if g.upstream.is_some() || g.ahead > 0 || g.behind > 0 {
        left = left.child(ahead_behind(t, g));
    }
    if layout.show_head_pill && !g.head_short.is_empty() {
        left = left.child(
            row()
                .key("git-head-pill")
                .tall(22.0, &badge)
                .px(8.0)
                .radius(6.0)
                .center_y()
                .shrink_by(0.0)
                .fill(t.raised)
                .border(1.0, t.hairline)
                .wear(&badge)
                .help(format!("HEAD {} {}", g.head_short, g.head_subject))
                .child(
                    text(g.head_short.clone())
                        .font(badge.font(TextStyle::new(11.0, 650.0).mono()))
                        .color(t.caret)
                        .ink(&badge)
                        .shrink_by(0.0)
                        .nowrap(),
                ),
        );
    }
    let mut tabs = row()
        .key("git-tabs")
        .gap(1.0)
        .padding(2.0)
        .radius(8.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.raised);
    for tab in GitWorkbenchTab::ALL {
        tabs = tabs.child(tab_segment(t, g, tab, layout.compact_tabs));
    }
    let mut right = row().key("git-actions").gap(3.0).center_y().justify_end();
    if grown && layout.stacked {
        // Buttons a rule makes larger go on in the next line of a narrow window.
        right = right.shrink_by(1.0).min_w(0.0).flex_wrap();
    } else if layout.stacked {
        right = right.shrink_by(0.0);
    } else {
        // Grow equally with `git-head` to center `git-tabs` on wide windows while keeping
        // automatic `min-width` (intrinsic button width) so actions never shrink below
        // their contents or spill leftward onto the Reviews tab.
        right = right.grow(1.0);
    }
    if let Some(busy) = &g.busy {
        right = right.child(busy_pill(t, busy, layout.compact_tabs));
    }
    right = right
        .child(strip_button(
            t,
            StripButton {
                icon_only: layout.compact_remote_actions,
                ..StripButton::new(
                    "git-fetch",
                    "refresh-cw",
                    "Fetch",
                    "f",
                    GitWorkbenchCmd::Fetch,
                )
            },
        ))
        .child(strip_button(
            t,
            StripButton {
                icon_only: layout.compact_remote_actions,
                ..StripButton::new("git-pull", "download", "Pull", "F", GitWorkbenchCmd::Pull)
            },
        ))
        .child(strip_button(
            t,
            StripButton {
                icon_only: layout.compact_remote_actions,
                ..StripButton::new("git-push", "upload", "Push", "P", GitWorkbenchCmd::Push)
            },
        ))
        .child(strip_button(
            t,
            StripButton {
                primary: true,
                icon_only: layout.compact_commit_action,
                ..StripButton::new(
                    "git-commit",
                    "git-commit",
                    "Commit",
                    "c",
                    GitWorkbenchCmd::OpenCommitComposer,
                )
            },
        ))
        .child(el().w(1.0).h(14.0).mx(3.0).shrink_by(0.0).fill(t.hairline))
        .child(strip_button(
            t,
            StripButton {
                icon_only: true,
                ..StripButton::new(
                    "git-help-button",
                    "circle-help",
                    "All keys",
                    "?",
                    GitWorkbenchCmd::ToggleHelp,
                )
            },
        ))
        .child(strip_button(
            t,
            StripButton {
                icon_only: true,
                ..StripButton::new("git-close", "x", "Close Git", "esc", GitWorkbenchCmd::Close)
            },
        ));
    if layout.stacked {
        let primary = row()
            .key("git-top-primary")
            .w_full()
            .min_h(STACKED_PRIMARY_H)
            .py(3.0)
            .shrink_by(0.0)
            .px(layout.pad_x)
            .gap(layout.section_gap)
            .center_y();
        let primary = if grown { primary.flex_wrap() } else { primary };
        col()
            .key("git-top")
            .w_full()
            .shrink_by(0.0)
            .fill(t.chrome)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
            .child(primary.child(left).child(right))
            .child(
                row()
                    .key("git-top-tabs")
                    .w_full()
                    .min_h(STACKED_TABS_H)
                    .shrink_by(0.0)
                    .px(layout.pad_x)
                    .pb(6.0)
                    .center_y()
                    .child(
                        row()
                            .key("git-tabs-scroll")
                            .w_full()
                            .min_w(0.0)
                            .scroll_x()
                            .scroll_edge_fade(16.0)
                            .child(row().w_full().justify_center().child(tabs)),
                    ),
            )
    } else {
        row()
            .key("git-top")
            .w_full()
            // Large buttons make the strip taller.
            .min_h(STRIP_H)
            .py(3.0)
            .shrink_by(0.0)
            .px(layout.pad_x)
            .gap(layout.section_gap)
            .center_y()
            .fill(t.chrome)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
            .child(left)
            .child(tabs)
            .child(right)
    }
}

/// `↑2 ↓1 origin/main`.
fn ahead_behind(t: &Theme, g: &GitWorkbenchView) -> El {
    let tone = |n: u32, c: Color| if n > 0 { c } else { t.dim };
    let upstream = g.upstream.clone().unwrap_or_default();
    row()
        .key("git-ahead-behind")
        .h(22.0)
        .px(8.0)
        .gap(6.0)
        .radius(6.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.raised)
        .help(format!(
            "{} ahead, {} behind {}",
            g.ahead,
            g.behind,
            if upstream.is_empty() {
                "upstream"
            } else {
                &upstream
            }
        ))
        .child(
            text(format!("↑{}", g.ahead))
                .font(TextStyle::new(11.0, 650.0).mono())
                .color(tone(g.ahead, t.success)),
        )
        .child(
            text(format!("↓{}", g.behind))
                .font(TextStyle::new(11.0, 650.0).mono())
                .color(tone(g.behind, t.warning)),
        )
}

/// One tab of the segmented control: its digit key, its title, and a count.
fn tab_segment(t: &Theme, g: &GitWorkbenchView, tab: GitWorkbenchTab, compact: bool) -> El {
    let on = g.tab == tab;
    let count = match tab {
        GitWorkbenchTab::Status => g.status_items.len(),
        GitWorkbenchTab::Log => 0,
        GitWorkbenchTab::Branches => g.branches.iter().filter(|b| !b.is_remote).count(),
        GitWorkbenchTab::Stashes => g.stashes.len(),
        GitWorkbenchTab::Reviews => g.reviews.len(),
    };
    let title = if tab == GitWorkbenchTab::Reviews {
        g.reviews_title().to_owned()
    } else {
        tab.label().to_owned()
    };
    let look = t.look_on(Part::Button, on);
    let badge = t.look(Part::Badge, None);
    let mut seg = row()
        .key(format!("git-tab-{}", tab.label().to_ascii_lowercase()))
        .tall(24.0, &look)
        .px(if compact { 7.0 } else { 9.0 })
        .gap(if compact { 4.0 } else { 6.0 })
        .radius(6.0)
        .center_y()
        .shrink_by(0.0)
        .fill(if on { t.bg } else { Color::TRANSPARENT })
        .border(
            1.0,
            if on {
                t.hairline_strong
            } else {
                Color::TRANSPARENT
            },
        )
        .hover_fill(if on { t.bg } else { t.float })
        .wear(&look)
        .label(title.clone())
        .help(title.clone())
        .help_keys([tab.key().to_string()])
        .on_press(move |s: &mut UiState| s.host.command(git(GitWorkbenchCmd::SwitchTab(tab))))
        .child(
            text(tab.key().to_string())
                .font(TextStyle::new(10.5, 700.0).mono())
                .color(if on { t.accent } else { t.dim })
                .ink(&look),
        )
        .child(
            text(title)
                .key(format!(
                    "git-tab-title-{}",
                    tab.label().to_ascii_lowercase()
                ))
                .font(look.font(TextStyle::new(12.0, if on { 650.0 } else { 500.0 })))
                .color(if on { t.text } else { t.muted })
                .ink(&look)
                .nowrap(),
        );
    if count > 0 {
        seg = seg.child(
            el().px(5.0)
                .tall(15.0, &badge)
                .radius(7.5)
                .center()
                .fill(if on { t.accent_soft } else { t.float })
                .wear(&badge)
                .child(
                    text(count.to_string())
                        .font(badge.font(TextStyle::new(10.0, 650.0)))
                        .color(if on { t.accent } else { t.dim })
                        .ink(&badge),
                ),
        );
    }
    motion::quick(seg)
}

/// A running Git operation: a live dot and its label.
fn busy_pill(t: &Theme, busy: &str, compact: bool) -> El {
    let look = t.look(Part::Badge, None);
    row()
        .key("git-busy")
        .tall(22.0, &look)
        .px(if compact { 7.0 } else { 8.0 })
        .gap(if compact { 5.0 } else { 6.0 })
        .mr(if compact { 2.0 } else { 4.0 })
        .radius(11.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.accent_soft)
        .wear(&look)
        .child(
            el().size(6.0, 6.0)
                .radius(3.0)
                .shrink_by(0.0)
                .fill(t.accent)
                .shadow(0.0, 6.0, t.accent.alpha(0.6)),
        )
        .child(
            text(busy.to_owned())
                .font(look.font(TextStyle::new(11.5, 550.0)))
                .color(t.accent)
                .ink(&look)
                .max_w(if compact { 84.0 } else { 110.0 })
                .truncate(),
        )
}

/// One strip button.
struct StripButton {
    key: &'static str,
    icon: &'static str,
    label: &'static str,
    keys: &'static str,
    cmd: GitWorkbenchCmd,
    primary: bool,
    icon_only: bool,
}

impl StripButton {
    fn new(
        key: &'static str,
        icon: &'static str,
        label: &'static str,
        keys: &'static str,
        cmd: GitWorkbenchCmd,
    ) -> Self {
        Self {
            key,
            icon,
            label,
            keys,
            cmd,
            primary: false,
            icon_only: false,
        }
    }
}

fn strip_button(t: &Theme, b: StripButton) -> El {
    let StripButton {
        key,
        icon,
        label,
        keys,
        cmd,
        primary,
        icon_only,
    } = b;
    let (fill, fg) = if primary {
        (t.accent, t.on_accent)
    } else {
        (Color::TRANSPARENT, t.muted)
    };
    let look = t.look(Part::Button, None);
    let mut e = row()
        .key(key)
        .tall(26.0, &look)
        .px(if icon_only { 6.0 } else { 9.0 })
        .gap(6.0)
        .radius(7.0)
        .center_y()
        .shrink_by(0.0)
        .fill(fill)
        .hover_fill(if primary { t.accent } else { t.raised })
        .press_scale(0.96)
        .wear(&look)
        .label(label)
        .help(label)
        .help_keys([keys])
        .on_press(move |s: &mut UiState| s.host.command(git(cmd.clone())))
        .child(icons::glyph(icon, 14.0, fg).ink(&look));
    if !icon_only {
        e = e.child(
            text(label)
                .font(look.font(TextStyle::new(12.0, 600.0)))
                .color(if primary { t.on_accent } else { t.text })
                .ink(&look)
                .nowrap(),
        );
    }
    motion::quick(e)
}

// ----- List --------------------------------------------------------------------------------

fn list_pane(s: &UiState, t: &Theme, g: &GitWorkbenchView) -> El {
    let body = match g.tab {
        GitWorkbenchTab::Status => status_list(s, t, g),
        GitWorkbenchTab::Log => log_list(t, g),
        GitWorkbenchTab::Branches => branch_list(s, t, g),
        GitWorkbenchTab::Stashes => stash_list(s, t, g),
        GitWorkbenchTab::Reviews => review_list(t, g),
    };
    let header = if g.tab == GitWorkbenchTab::Reviews {
        review_list_header(t, g)
    } else {
        list_header(t, g)
    };
    // Buttons a rule makes larger wrap in the heading. Where that leaves no room for a row,
    // the heading gives way.
    let least = if t.look(Part::Button, None).is_plain() {
        0.0
    } else {
        40.0
    };
    let header = if least > 0.0 {
        header.min_h(0.0).shrink_by(1.0).clip_y()
    } else {
        header
    };
    let chosen = g.list_len().checked_sub(1);
    let chosen = chosen.map(|last| row_key(g.tab, g.selected_index.min(last)));
    col()
        .key("git-list")
        .grow(35.0)
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .fill(t.chrome)
        .child(header)
        .child(
            col()
                .key(LIST_SCROLL)
                .w_full()
                .grow(1.0)
                .min_h(least)
                .scroll(ScrollSpec::default())
                // A bar above that grows takes room from the list.
                .on_layout_tx(move |_: &mut UiState, _, tx: &mut Tx| {
                    if let Some(row) = &chosen {
                        tx.scroll_into_view_in(LIST_SCROLL, row.clone());
                    }
                    tx.live_only();
                })
                .child(body.w_full().pt(2.0).pb(10.0)),
        )
}

/// The list's heading: what it lists, how many, and its bulk actions.
fn list_header(t: &Theme, g: &GitWorkbenchView) -> El {
    let (title, detail) = match g.tab {
        GitWorkbenchTab::Status => {
            let staged = g.staged_count();
            (
                "Changes",
                format!(
                    "{} staged · {} unstaged",
                    staged,
                    g.status_items.len() - staged
                ),
            )
        }
        GitWorkbenchTab::Log => ("History", format!("{} commits", g.log.len())),
        GitWorkbenchTab::Branches => (
            "Branches",
            format!(
                "{} local · {} remote",
                g.branches.iter().filter(|b| !b.is_remote).count(),
                g.branches.iter().filter(|b| b.is_remote).count()
            ),
        ),
        GitWorkbenchTab::Stashes => ("Stashes", format!("{} saved", g.stashes.len())),
        GitWorkbenchTab::Reviews => ("Reviews", format!("{} open", g.reviews.len())),
    };
    let focused = g.focus == GitWorkbenchFocus::List;
    let mut r = row()
        .key("git-list-header")
        .w_full()
        .min_h(34.0)
        .py(4.0)
        .shrink_by(0.0)
        .pl(14.0)
        .pr(8.0)
        .gap(8.0)
        .center_y()
        .wrap_for(&t.look(Part::Button, None))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(
            text(title)
                .font(TextStyle::new(12.5, 700.0))
                .color(if focused { t.text } else { t.muted }),
        )
        .child(
            text(detail)
                .font(TextStyle::new(11.0, 450.0))
                .color(t.dim)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    let chip = |key: &'static str, label: &'static str, keys: &'static str, cmd| {
        small_button(
            t,
            key.to_owned(),
            label,
            Some(keys),
            ButtonTone::Quiet,
            git(cmd),
        )
    };
    r = match g.tab {
        GitWorkbenchTab::Status if !g.status_items.is_empty() => r
            .child(chip(
                "git-stage-all",
                "Stage all",
                "S",
                GitWorkbenchCmd::StageAll,
            ))
            .child(chip(
                "git-unstage-all",
                "Unstage all",
                "U",
                GitWorkbenchCmd::UnstageAll,
            )),
        GitWorkbenchTab::Branches => r.child(chip(
            "git-new-branch",
            "New",
            "n",
            GitWorkbenchCmd::OpenNewBranch,
        )),
        GitWorkbenchTab::Stashes => r.child(chip(
            "git-stash-push",
            "Stash",
            "z",
            GitWorkbenchCmd::OpenStashPush,
        )),
        _ => r,
    };
    r
}

/// The calm message of an empty list or diff.
fn empty_state(t: &Theme, key: &str, icon: &str, title: &str, detail: &str) -> El {
    col()
        .key(key.to_owned())
        .w_full()
        .py(44.0)
        .px(20.0)
        .gap(8.0)
        .items_center()
        .child(icons::glyph(icon, 22.0, t.dim))
        .child(
            text(title.to_owned())
                .font(TextStyle::new(13.0, 600.0))
                .color(t.muted),
        )
        .child(
            text(detail.to_owned())
                .font(TextStyle::new(11.5, 400.0))
                .color(t.dim)
                .align(Align::Center)
                .wrap(),
        )
}

/// The style of row `i` of the list on the left.
fn row_look(t: &Theme, g: &GitWorkbenchView, i: usize) -> Look {
    t.row_look(i == g.selected_index)
}

/// A list row's shared frame: selection wash, warm amber indicator bar, hover tracking.
fn list_row(t: &Theme, g: &GitWorkbenchView, i: usize, h: f32) -> El {
    let sel = i == g.selected_index;
    let focused = g.focus == GitWorkbenchFocus::List;
    let tab = g.tab;
    let fill = match (sel, focused) {
        (true, true) => t.accent_soft,
        (true, false) => t.raised,
        _ => Color::TRANSPARENT,
    };
    let look = row_look(t, g, i);
    let swells = look.swells();
    let mut r = row()
        .key(row_key(tab, i))
        .w_full()
        .tall(h, &look)
        .pl(14.0)
        .pr(8.0)
        .gap(8.0)
        .center_y()
        .fill(fill)
        .hover_fill(if sel { fill } else { t.raised })
        .wear(&look)
        .on_hover_change(move |s: &mut UiState, on: bool, tx: &mut Tx| {
            if swells {
                crate::swell::changed(s, &row_key(tab, i), on, tx);
            }
            if on {
                s.git_hover = Some((tab, i));
            } else if s.git_hover == Some((tab, i)) {
                s.git_hover = None;
            }
        })
        .on_press(move |s: &mut UiState| {
            s.host.command(git(GitWorkbenchCmd::SelectIndex(i)));
            s.host
                .command(git(GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::List)));
        });
    if sel {
        r = r.child(
            el().key(format!("git-indicator-{i}"))
                .pin(Some(0.0), Some(4.0), None, Some(4.0))
                .w(2.5)
                .radius(1.25)
                .fill(if focused {
                    t.caret
                } else {
                    t.caret.alpha(0.45)
                }),
        );
    }
    r
}

fn hovered(s: &UiState, g: &GitWorkbenchView, i: usize) -> bool {
    s.git_hover == Some((g.tab, i)) || g.selected_index == i
}

fn section_tone(t: &Theme, section: GitSectionKind) -> Color {
    match section {
        GitSectionKind::Staged => t.success,
        GitSectionKind::Unstaged => t.warning,
        GitSectionKind::Untracked => t.muted,
        GitSectionKind::Conflicted => t.error,
    }
}

/// The color of a short status code.
fn status_tone(t: &Theme, item: &GitStatusItem) -> Color {
    match item.status.trim().chars().next() {
        _ if item.section == GitSectionKind::Conflicted => t.error,
        Some('A') => t.success,
        Some('D') => t.error,
        Some('R' | 'C') => t.info,
        Some('?') => t.dim,
        Some('U') => t.error,
        _ => t.warning,
    }
}

fn status_list(s: &UiState, t: &Theme, g: &GitWorkbenchView) -> El {
    let mut c = col();
    if g.status_items.is_empty() {
        return c.child(empty_state(
            t,
            "git-clean",
            "circle-check",
            "Working tree clean",
            "Nothing to stage or commit.",
        ));
    }
    let mut last: Option<GitSectionKind> = None;
    for (i, item) in g.status_items.iter().enumerate() {
        if last != Some(item.section) {
            let n = g
                .status_items
                .iter()
                .filter(|x| x.section == item.section)
                .count();
            c = c.child(section_header(t, item.section, n));
            last = Some(item.section);
        }
        c = c.child(status_row(s, t, g, i, item));
    }
    c
}

fn section_header(t: &Theme, section: GitSectionKind, n: usize) -> El {
    let tone = section_tone(t, section);
    row()
        .key(format!(
            "git-section-{}",
            section.label().to_ascii_lowercase()
        ))
        .w_full()
        .h(26.0)
        .pt(6.0)
        .pl(14.0)
        .gap(7.0)
        .center_y()
        .child(el().size(5.0, 5.0).radius(2.5).fill(tone))
        .child(
            text(section.label())
                .font(TextStyle::new(10.5, 750.0))
                .color(tone),
        )
        .child(
            text(n.to_string())
                .font(TextStyle::new(10.5, 600.0))
                .color(t.dim),
        )
}

/// `src/app/` and `main.rs` of a path.
fn split_path(path: &str) -> (&str, &str) {
    match path.trim_end_matches('/').rfind('/') {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    }
}

fn status_row(s: &UiState, t: &Theme, g: &GitWorkbenchView, i: usize, item: &GitStatusItem) -> El {
    let sel = i == g.selected_index;
    let (dir, name) = split_path(&item.path);
    let icon_name = icons::file_icon(&item.path);
    let staged = item.section == GitSectionKind::Staged;
    let look = row_look(t, g, i);
    let outside = t;
    let t = &*t.inside(look.now());
    let mut r = list_row(outside, g, i, 27.0)
        .label(format!("{} {}", item.status, item.path))
        .on_double_press(|s: &mut UiState| {
            s.host.command(git(GitWorkbenchCmd::OpenSelectedInEditor));
        })
        .child(
            text(item.status.trim().chars().next().unwrap_or(' ').to_string())
                .font(TextStyle::new(11.5, 750.0).mono())
                .color(status_tone(t, item))
                .w(12.0)
                .shrink_by(0.0)
                .align(Align::Center),
        )
        .child(icons::glyph(
            icon_name,
            13.0,
            icons::file_tone(t, icon_name),
        ))
        .child(
            text(name.to_owned())
                .font(look.font(TextStyle::new(12.5, if sel { 620.0 } else { 500.0 })))
                .color(t.text)
                .ink(&look)
                .shrink_by(0.0)
                .max_w(240.0)
                .truncate_middle(),
        )
        .child(
            text(dir.to_owned())
                .font(TextStyle::new(11.5, 400.0))
                .color(t.dim)
                .ink(&look)
                .grow(1.0)
                .min_w(0.0)
                .truncate_head(),
        );
    if s.git_hover == Some((g.tab, i)) {
        let (key, label, cmd) = if staged {
            (
                format!("git-unstage-{i}"),
                "Unstage",
                GitWorkbenchCmd::UnstageSelected,
            )
        } else {
            (
                format!("git-stage-{i}"),
                "Stage",
                GitWorkbenchCmd::StageSelected,
            )
        };
        let press = t.look(Part::Button, None);
        r = r.child(motion::pop_in(
            row()
                .key(key)
                .tall(19.0, &press)
                .px(8.0)
                .radius(9.5)
                .center_y()
                .shrink_by(0.0)
                .fill(if staged {
                    t.raised
                } else {
                    t.success.alpha(0.16)
                })
                .border(
                    1.0,
                    if staged {
                        t.hairline_strong
                    } else {
                        t.success.alpha(0.4)
                    },
                )
                .press_scale(0.95)
                .wear(&press)
                .label(label)
                .on_press(move |s: &mut UiState| {
                    s.host.command(git(GitWorkbenchCmd::SelectIndex(i)));
                    s.host.command(git(cmd.clone()));
                })
                .child(
                    text(label)
                        .font(press.font(TextStyle::new(10.5, 650.0)))
                        .color(if staged { t.muted } else { t.success })
                        .ink(&press),
                ),
        ));
    } else {
        r = r.children(line_counts(t, item.added, item.removed));
    }
    r
}

/// `+12 −3` in mono, or nothing when unknown.
fn line_counts(t: &Theme, added: Option<usize>, removed: Option<usize>) -> Option<El> {
    if added.is_none() && removed.is_none() {
        return None;
    }
    let mut r = row().gap(5.0).center_y().shrink_by(0.0);
    if let Some(a) = added {
        r = r.child(
            text(format!("+{a}"))
                .font(TextStyle::new(10.5, 600.0).mono())
                .color(if a > 0 { t.success } else { t.dim }),
        );
    }
    if let Some(d) = removed {
        r = r.child(
            text(format!("−{d}"))
                .font(TextStyle::new(10.5, 600.0).mono())
                .color(if d > 0 { t.error } else { t.dim }),
        );
    }
    Some(r)
}

/// The colours of the log's graph rails, cycling by column.
fn rail_colors(t: &Theme) -> [Color; 5] {
    [t.accent, t.success, t.agent, t.warning, t.info]
}

/// The `git log --graph` rails, each column in its own colour and commits as amber dots.
fn graph_text(t: &Theme, look: &Look, graph: &str) -> Option<El> {
    let graph = graph.trim_end();
    if graph.is_empty() {
        return None;
    }
    let colors = rail_colors(t).map(|tone| look.sign(t, tone));
    let spans: Vec<Span> = graph
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace())
        .map(|(b, c)| {
            let col = graph[..b].chars().count();
            let end = b + c.len_utf8();
            if c == '*' || c == '●' || c == 'o' {
                Span::new(b, end).color(look.sign(t, t.caret)).weight(800.0)
            } else {
                Span::new(b, end).color(colors[(col / 2) % colors.len()])
            }
        })
        .collect();
    Some(
        text(graph.to_owned())
            .key("git-graph")
            .font(TextStyle::new(12.0, 500.0).mono())
            .color(t.dim)
            .spans(spans)
            .shrink_by(0.0)
            .nowrap(),
    )
}

/// A ref name pill: the checked-out branch in the accent, tags in amber, remotes muted.
fn ref_badge(t: &Theme, name: &str) -> El {
    let (label, tone, icon) = if let Some(tag) = name.strip_prefix("tag: ") {
        (tag, t.warning, Some("tag"))
    } else if let Some(branch) = name.strip_prefix("HEAD -> ") {
        (branch, t.accent, Some("git-branch"))
    } else if name == "HEAD" {
        ("HEAD", t.accent, None)
    } else if name.contains('/') {
        (name, t.muted, None)
    } else {
        (name, t.success, Some("git-branch"))
    };
    let look = t.look(Part::Badge, None);
    let mut r = row()
        .tall(17.0, &look)
        .px(6.0)
        .gap(4.0)
        .radius(5.0)
        .center_y()
        .shrink_by(0.0)
        .fill(tone.alpha(0.13))
        .border(1.0, tone.alpha(0.32))
        .wear(&look);
    if let Some(i) = icon {
        r = r.child(icons::glyph(i, 10.0, tone).ink(&look));
    }
    r.child(
        text(label.to_owned())
            .font(look.font(TextStyle::new(10.5, 650.0)))
            .color(tone)
            .ink(&look)
            .max_w(140.0)
            .truncate(),
    )
}

fn log_list(t: &Theme, g: &GitWorkbenchView) -> El {
    let mut c = col();
    if g.log.is_empty() {
        return c.child(empty_state(
            t,
            "git-log-empty",
            "history",
            "No commits yet",
            "Make the first commit with c.",
        ));
    }
    for (i, commit) in g.log.iter().enumerate() {
        c = c.child(log_row(t, g, i, commit));
    }
    c
}

fn log_row(t: &Theme, g: &GitWorkbenchView, i: usize, commit: &GitLogView) -> El {
    let sel = i == g.selected_index;
    let focused = g.focus == GitWorkbenchFocus::List;
    let fill = match (sel, focused) {
        (true, true) => t.accent_soft,
        (true, false) => t.raised,
        _ => Color::TRANSPARENT,
    };
    let look = row_look(t, g, i);
    let t = &*t.inside(look.now());
    let mut r = row()
        .key(row_key(GitWorkbenchTab::Log, i))
        .w_full()
        .tall(28.0, &look)
        .pl(12.0)
        .pr(10.0)
        .gap(8.0)
        .center_y()
        .fill(fill)
        .hover_fill(if sel { fill } else { t.raised })
        .wear(&look)
        .label(format!("{} {}", commit.short_sha, commit.subject))
        .on_press(move |s: &mut UiState| {
            s.host.command(git(GitWorkbenchCmd::SelectIndex(i)));
            s.host
                .command(git(GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::List)));
        });
    if sel {
        r = r.child(
            el().key(format!("git-indicator-{i}"))
                .pin(Some(0.0), Some(4.0), None, Some(4.0))
                .w(2.5)
                .radius(1.25)
                .fill(if focused {
                    t.caret
                } else {
                    t.caret.alpha(0.45)
                }),
        );
    }
    r = r.children(graph_text(t, &look, &commit.graph)).child(
        text(commit.short_sha.clone())
            .font(TextStyle::new(11.5, 650.0).mono())
            .color(look.sign(t, t.caret))
            .shrink_by(0.0)
            .nowrap(),
    );
    for name in commit.refs.iter().take(MAX_REF_BADGES) {
        r = r.child(ref_badge(t, name));
    }
    if commit.refs.len() > MAX_REF_BADGES {
        r = r.child(
            text(format!("+{}", commit.refs.len() - MAX_REF_BADGES))
                .font(TextStyle::new(10.5, 600.0))
                .color(t.dim),
        );
    }
    r.child(
        text(commit.subject.clone())
            .font(look.font(TextStyle::new(12.5, if sel { 600.0 } else { 450.0 })))
            .color(t.text)
            .ink(&look)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    )
    .child(
        text(if commit.relative_time.is_empty() {
            commit.author.clone()
        } else {
            format!("{} · {}", commit.author, commit.relative_time)
        })
        .font(TextStyle::new(11.0, 450.0))
        .color(t.dim)
        .ink(&look)
        .shrink_by(0.0)
        .max_w(170.0)
        .truncate(),
    )
}

fn branch_list(s: &UiState, t: &Theme, g: &GitWorkbenchView) -> El {
    let mut c = col();
    if g.branches.is_empty() {
        return c.child(empty_state(
            t,
            "git-branches-empty",
            "git-branch",
            "No branches",
            "Create one with n.",
        ));
    }
    let mut remote_header = false;
    for (i, b) in g.branches.iter().enumerate() {
        if b.is_remote && !remote_header {
            remote_header = true;
            c = c.child(
                row()
                    .key("git-section-remote")
                    .h(26.0)
                    .pt(6.0)
                    .pl(14.0)
                    .center_y()
                    .child(
                        text("REMOTE")
                            .font(TextStyle::new(10.5, 750.0))
                            .color(t.dim),
                    ),
            );
        }
        c = c.child(branch_row(s, t, g, i, b));
    }
    c
}

fn branch_row(s: &UiState, t: &Theme, g: &GitWorkbenchView, i: usize, b: &GitBranchView) -> El {
    let dot = if b.is_current {
        el().key(format!("git-current-{i}"))
            .size(7.0, 7.0)
            .radius(3.5)
            .shrink_by(0.0)
            .fill(t.caret)
            .shadow(0.0, 8.0, t.caret.alpha(0.6))
    } else {
        el().size(7.0, 7.0).shrink_by(0.0)
    };
    let look = row_look(t, g, i);
    let outside = t;
    let t = &*t.inside(look.now());
    let mut r = list_row(outside, g, i, 30.0)
        .label(format!("Branch {}", b.name))
        .child(dot)
        .child(
            icons::glyph(
                "git-branch",
                13.0,
                if b.is_remote { t.dim } else { t.muted },
            )
            .ink(&look),
        )
        .child(
            text(b.name.clone())
                .font(look.font(TextStyle::new(
                    12.5,
                    if b.is_current { 700.0 } else { 550.0 },
                )))
                .color(if b.is_remote { t.muted } else { t.text })
                .ink(&look)
                .shrink_by(0.0)
                .max_w(220.0)
                .truncate(),
        );
    if b.ahead > 0 {
        r = r.child(
            text(format!("↑{}", b.ahead))
                .font(TextStyle::new(10.5, 650.0).mono())
                .color(t.success),
        );
    }
    if b.behind > 0 {
        r = r.child(
            text(format!("↓{}", b.behind))
                .font(TextStyle::new(10.5, 650.0).mono())
                .color(t.warning),
        );
    }
    r = r.child(
        text(b.subject.clone())
            .font(TextStyle::new(11.5, 400.0))
            .color(t.dim)
            .ink(&look)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );
    if hovered(s, g, i) && !b.is_current {
        let name = b.name.clone();
        r = r.child(small_button(
            t,
            format!("git-checkout-{i}"),
            "Checkout",
            Some("⏎"),
            ButtonTone::Accent,
            git(GitWorkbenchCmd::CheckoutBranch(name)),
        ));
        if !b.is_remote {
            r = r.child(icon_button(
                t,
                format!("git-delete-branch-{i}"),
                "trash",
                "Delete branch",
                t.error,
                git(GitWorkbenchCmd::DeleteBranch(b.name.clone())),
            ));
        }
    }
    r
}

fn stash_list(s: &UiState, t: &Theme, g: &GitWorkbenchView) -> El {
    let mut c = col();
    if g.stashes.is_empty() {
        return c.child(empty_state(
            t,
            "git-stashes-empty",
            "archive",
            "No stashes",
            "Set work aside with z.",
        ));
    }
    for (i, st) in g.stashes.iter().enumerate() {
        c = c.child(stash_row(s, t, g, i, st));
    }
    c
}

fn stash_row(s: &UiState, t: &Theme, g: &GitWorkbenchView, i: usize, st: &GitStashView) -> El {
    let index = st.index;
    let look = row_look(t, g, i);
    let outside = t;
    let t = &*t.inside(look.now());
    let mut r = list_row(outside, g, i, 30.0)
        .label(format!("{} {}", st.selector, st.message))
        .child(icons::glyph("archive", 13.0, t.muted).ink(&look))
        .child(
            text(st.selector.clone())
                .font(TextStyle::new(11.5, 650.0).mono())
                .color(look.sign(t, t.caret))
                .shrink_by(0.0)
                .nowrap(),
        );
    if !st.branch.is_empty() {
        r = r.child(ref_badge(t, &st.branch));
    }
    r = r.child(
        text(st.message.clone())
            .font(look.font(TextStyle::new(12.0, 450.0)))
            .color(t.text)
            .ink(&look)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );
    if hovered(s, g, i) {
        // A dropped stash is gone, so no style makes this look like another button.
        let plain = &s.plain_theme();
        r = r
            .child(small_button(
                t,
                format!("git-stash-apply-{i}"),
                "Apply",
                Some("a"),
                ButtonTone::Quiet,
                git(GitWorkbenchCmd::StashApply(index)),
            ))
            .child(small_button(
                t,
                format!("git-stash-pop-{i}"),
                "Pop",
                Some("p"),
                ButtonTone::Quiet,
                git(GitWorkbenchCmd::StashPop(index)),
            ))
            .child(s.on_plain_ground(icon_button(
                plain,
                format!("git-stash-drop-{i}"),
                "trash",
                "Drop stash",
                plain.error,
                git(GitWorkbenchCmd::StashDrop(index)),
            )));
    }
    r
}

// ----- Reviews -----------------------------------------------------------------------------

/// The icon, tone, and word of a review's state: changes requested or CI failing (red),
/// approved (green), waiting on reviewers or CI (amber), or simply open.
fn review_status(t: &Theme, r: &GitReviewSummaryView) -> (&'static str, Color, &'static str) {
    if r.ci_failed() {
        ("alert", t.error, "CI failing")
    } else if r.changes_requested() {
        ("alert", t.error, "Changes requested")
    } else if r.approved() {
        ("check", t.success, "Approved")
    } else if r.ci_pending() || r.review_decision.eq_ignore_ascii_case("review_required") {
        ("clock", t.warning, "Waiting for review")
    } else if r.draft {
        ("circle-dot", t.dim, "Draft")
    } else {
        ("circle-dot", t.info, "Open")
    }
}

/// `CI ✓`, `CI ✗`, or `CI ●` in the rollup's tone; nothing for a review without checks.
fn ci_mark(t: &Theme, r: &GitReviewSummaryView) -> Option<(&'static str, Color)> {
    if r.ci_failed() {
        Some(("CI ✗", t.error))
    } else if r.ci_passed() {
        Some(("CI ✓", t.success))
    } else if r.ci_pending() {
        Some(("CI ●", t.warning))
    } else {
        None
    }
}

/// The tone of a review verdict: green approves, red requests changes, accent comments.
fn verdict_tone(t: &Theme, verdict: &str) -> Color {
    match verdict {
        GitSubmitReviewComposer::APPROVE => t.success,
        GitSubmitReviewComposer::REQUEST_CHANGES => t.error,
        _ => t.accent,
    }
}

/// The key suffix of a filter pill.
fn filter_slug(f: GitReviewFilter) -> &'static str {
    match f {
        GitReviewFilter::All => "all",
        GitReviewFilter::Mine => "mine",
        GitReviewFilter::ToReview => "to-review",
        GitReviewFilter::CiFailed => "ci-failed",
    }
}

/// A muted `·` between facts on one line.
fn dot_sep(t: &Theme) -> El {
    text("·")
        .font(TextStyle::new(11.0, 700.0))
        .color(t.dim)
        .shrink_by(0.0)
}

/// A small `Draft` pill.
fn draft_pill(t: &Theme, key: String) -> El {
    let look = t.look(Part::Badge, None);
    el().key(key)
        .px(6.0)
        .tall(16.0, &look)
        .radius(4.0)
        .center()
        .shrink_by(0.0)
        .fill(t.float)
        .border(1.0, t.hairline_strong)
        .wear(&look)
        .child(
            text("Draft")
                .font(look.font(TextStyle::new(9.5, 700.0)))
                .color(t.muted)
                .ink(&look),
        )
}

/// A branch name chip in `tone`.
fn branch_chip(t: &Theme, key: String, name: &str, tone: Color) -> El {
    let look = t.look(Part::Badge, None);
    row()
        .key(key)
        .tall(20.0, &look)
        .px(7.0)
        .gap(4.0)
        .radius(5.0)
        .center_y()
        .shrink_by(0.0)
        .fill(tone.alpha(0.12))
        .border(1.0, tone.alpha(0.3))
        .wear(&look)
        .child(icons::glyph("git-branch", 10.0, tone).ink(&look))
        .child(
            text(name.to_owned())
                .font(look.font(TextStyle::new(10.5, 600.0).mono()))
                .color(if tone == t.muted { t.text } else { tone })
                .ink(&look)
                .max_w(220.0)
                .truncate_middle(),
        )
}

/// A round initial for a login.
fn avatar(t: &Theme, login: &str) -> El {
    let initial = login
        .chars()
        .find(|c| c.is_alphanumeric())
        .map_or_else(|| "?".to_owned(), |c| c.to_uppercase().collect());
    el().size(18.0, 18.0)
        .radius(9.0)
        .center()
        .shrink_by(0.0)
        .fill(t.accent_soft)
        .child(
            text(initial)
                .font(TextStyle::new(9.5, 750.0))
                .color(t.accent),
        )
}

/// The forge and its CLI, with a green dot when signed in (amber when not).
fn forge_badge(t: &Theme, g: &GitWorkbenchView) -> El {
    let label = if g.forge_label.trim().is_empty() {
        "No forge".to_owned()
    } else {
        g.forge_label.clone()
    };
    let tone = if g.forge_ready { t.success } else { t.warning };
    let look = t.look(Part::Badge, None);
    let help = if g.forge_ready || g.forge_hint.trim().is_empty() {
        label.clone()
    } else {
        g.forge_hint.clone()
    };
    row()
        .key("git-forge-badge")
        .tall(20.0, &look)
        .px(7.0)
        .gap(5.0)
        .radius(10.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.float)
        .border(1.0, t.hairline_strong)
        .wear(&look)
        .help(help)
        .child(el().size(6.0, 6.0).radius(3.0).fill(tone))
        .child(
            text(label)
                .key("git-forge-label")
                .font(look.font(TextStyle::new(10.5, 600.0)))
                .color(t.muted)
                .ink(&look)
                .max_w(140.0)
                .truncate(),
        )
}

/// The Reviews list's heading (the forge's noun, its count, the forge badge, and `+ New`)
/// over the filter pills.
fn review_list_header(t: &Theme, g: &GitWorkbenchView) -> El {
    let focused = g.focus == GitWorkbenchFocus::List;
    let mut top = row()
        .key("git-list-header")
        .w_full()
        .min_h(34.0)
        .py(4.0)
        .shrink_by(0.0)
        .pl(14.0)
        .pr(8.0)
        .gap(8.0)
        .center_y()
        .wrap_for(&t.look(Part::Button, None))
        .child(icons::glyph(
            "git-pull-request",
            13.0,
            if focused { t.accent } else { t.muted },
        ))
        .child(
            text(g.reviews_title().to_owned())
                .key("git-reviews-title")
                .font(TextStyle::new(12.5, 700.0))
                .color(if focused { t.text } else { t.muted })
                .shrink_by(0.0)
                .nowrap(),
        )
        .child(
            text(if g.forge_ready {
                format!("{} open", g.reviews.len())
            } else {
                String::new()
            })
            .font(TextStyle::new(11.0, 450.0))
            .color(t.dim)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
        )
        .child(forge_badge(t, g));
    if g.forge_ready {
        top = top.child(small_button(
            t,
            "git-review-new".to_owned(),
            "+ New",
            Some("n"),
            ButtonTone::Accent,
            git(GitWorkbenchCmd::OpenCreateReview),
        ));
    }
    let mut header = col()
        .key("git-review-header")
        .w_full()
        .shrink_by(0.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(top);
    if g.forge_ready {
        let mut filters = row()
            .key("git-review-filters")
            .w_full()
            .min_h(32.0)
            .px(10.0)
            .pb(4.0)
            .gap(4.0)
            .center_y()
            .clip_x()
            .wrap_for(&t.look(Part::Button, None));
        for f in GitReviewFilter::ALL {
            filters = filters.child(filter_pill(t, g, f));
        }
        header = header.child(filters);
    }
    header
}

/// One filter pill: its label and how many reviews it passes.
fn filter_pill(t: &Theme, g: &GitWorkbenchView, f: GitReviewFilter) -> El {
    let on = g.review_filter == f;
    let n = g.reviews.iter().filter(|r| f.matches(r)).count();
    let tone = if f == GitReviewFilter::CiFailed && n > 0 {
        t.error
    } else {
        t.accent
    };
    let look = t.look_on(Part::Button, on);
    let mut pill = row()
        .key(format!("git-review-filter-{}", filter_slug(f)))
        .tall(22.0, &look)
        .px(9.0)
        .gap(5.0)
        .radius(11.0)
        .center_y()
        .shrink_by(0.0)
        .fill(if on {
            tone.alpha(0.16)
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if on {
                tone.alpha(0.45)
            } else {
                t.hairline_strong
            },
        )
        .hover_fill(if on { tone.alpha(0.16) } else { t.raised })
        .press_scale(0.96)
        .wear(&look)
        .label(f.label())
        .help(f.label())
        .help_keys(["[", "]"])
        .on_press(move |s: &mut UiState| s.host.command(git(GitWorkbenchCmd::SetReviewFilter(f))))
        .child(
            text(f.label())
                .font(look.font(TextStyle::new(11.5, if on { 650.0 } else { 520.0 })))
                .color(if on { tone } else { t.muted })
                .ink(&look)
                .nowrap(),
        );
    if n > 0 {
        pill = pill.child(
            text(n.to_string())
                .font(TextStyle::new(10.0, 650.0))
                .color(if on { tone } else { t.dim })
                .ink(&look),
        );
    }
    motion::quick(pill)
}

fn review_list(t: &Theme, g: &GitWorkbenchView) -> El {
    let mut c = col();
    if !g.forge_ready {
        let hint = if g.forge_hint.trim().is_empty() {
            "Install gh, glab, or tea and sign in."
        } else {
            g.forge_hint.as_str()
        };
        return c.child(empty_state(
            t,
            "git-reviews-unavailable",
            "git-pull-request",
            "No forge connected",
            hint,
        ));
    }
    let shown: Vec<&GitReviewSummaryView> = g.filtered_reviews().collect();
    if shown.is_empty() {
        let noun = g.reviews_title().to_lowercase();
        let (title, detail) = if g.reviews.is_empty() {
            (
                format!("No open {noun}"),
                "Open one for this branch with n.".to_owned(),
            )
        } else {
            (
                format!("No {noun} match {}", g.review_filter.label()),
                "Press [ or ] for another filter.".to_owned(),
            )
        };
        return c.child(empty_state(
            t,
            "git-reviews-empty",
            "git-pull-request",
            &title,
            &detail,
        ));
    }
    for (i, r) in shown.into_iter().enumerate() {
        c = c.child(review_row(t, g, i, r));
    }
    c
}

/// One review: its state icon, `#42 Title`, and `head → base · @author · +12 −3 · CI ✓`.
fn review_row(t: &Theme, g: &GitWorkbenchView, i: usize, r: &GitReviewSummaryView) -> El {
    let sel = i == g.selected_index;
    let (icon, tone, state) = review_status(t, r);
    let look = row_look(t, g, i);
    let outside = t;
    let t = &*t.inside(look.now());
    let mut title = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            text(format!("#{}", r.number))
                .font(TextStyle::new(11.5, 650.0).mono())
                .color(look.sign(t, t.caret))
                .shrink_by(0.0)
                .nowrap(),
        )
        .child(
            text(r.title.clone())
                .key(format!("git-review-title-{i}"))
                .font(look.font(TextStyle::new(12.5, if sel { 620.0 } else { 520.0 })))
                .color(t.text)
                .ink(&look)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    if r.draft {
        title = title.child(draft_pill(t, format!("git-review-draft-{i}")));
    }
    let mut meta = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            text(format!("{} → {}", r.head_branch, r.base_branch))
                .font(TextStyle::new(11.0, 450.0))
                .color(t.muted)
                .ink(&look)
                .min_w(0.0)
                .truncate_middle(),
        )
        .child(dot_sep(t))
        .child(
            text(format!("@{}", r.author))
                .font(TextStyle::new(11.0, 500.0))
                .color(t.dim)
                .shrink_by(0.0)
                .max_w(120.0)
                .truncate(),
        );
    if r.additions > 0 || r.deletions > 0 {
        meta =
            meta.child(dot_sep(t))
                .children(line_counts(t, Some(r.additions), Some(r.deletions)));
    }
    if let Some((label, ci)) = ci_mark(t, r) {
        meta = meta.child(dot_sep(t)).child(
            text(label)
                .key(format!("git-review-ci-{i}"))
                .font(TextStyle::new(10.5, 650.0))
                .color(ci)
                .shrink_by(0.0)
                .nowrap(),
        );
    }
    if r.comments_count > 0 {
        meta = meta.child(
            row()
                .gap(3.0)
                .center_y()
                .shrink_by(0.0)
                .child(icons::glyph("message-square", 11.0, t.dim))
                .child(
                    text(r.comments_count.to_string())
                        .font(TextStyle::new(10.5, 600.0))
                        .color(t.dim),
                ),
        );
    }
    list_row(outside, g, i, 50.0)
        .label(format!("#{} {} ({state})", r.number, r.title))
        .on_double_press(|s: &mut UiState| {
            s.host
                .command(git(GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff)));
        })
        .child(
            el().key(format!("git-review-status-{i}"))
                .size(22.0, 22.0)
                .radius(11.0)
                .center()
                .shrink_by(0.0)
                .fill(tone.alpha(0.13))
                .child(icons::glyph(icon, 12.0, tone)),
        )
        .child(
            col()
                .grow(1.0)
                .w(0.0)
                .min_w(0.0)
                .gap(4.0)
                .child(title)
                .child(meta),
        )
}

/// `body` trimmed for a card: blank-line runs folded to one, at most `max` characters.
fn card_excerpt(body: &str, max: usize) -> String {
    let mut out = String::new();
    let mut blank = false;
    for line in body.trim().lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank = true;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank { "\n\n" } else { "\n" });
        }
        blank = false;
        out.push_str(line);
    }
    if out.chars().count() > max {
        let cut: String = out.chars().take(max).collect();
        format!("{}…", cut.trim_end())
    } else {
        out
    }
}

/// One CI check: its name and `✓`, `✗`, `●`, or `–` in its tone.
fn check_pill(t: &Theme, i: usize, c: &GitReviewCheckView) -> El {
    let (mark, tone) = match c.outcome() {
        GitCheckOutcome::Passed => ("✓", t.success),
        GitCheckOutcome::Failed => ("✗", t.error),
        GitCheckOutcome::Running => ("●", t.warning),
        GitCheckOutcome::Skipped => ("–", t.dim),
    };
    let look = t.look(Part::Badge, None);
    let state = if c.conclusion.is_empty() {
        &c.status
    } else {
        &c.conclusion
    };
    row()
        .key(format!("git-review-check-{i}"))
        .tall(20.0, &look)
        .px(7.0)
        .gap(5.0)
        .radius(10.0)
        .center_y()
        .shrink_by(0.0)
        .fill(tone.alpha(0.12))
        .border(1.0, tone.alpha(0.32))
        .wear(&look)
        .help(format!("{} · {state}", c.name))
        .child(
            text(c.name.clone())
                .font(look.font(TextStyle::new(10.5, 600.0)))
                .color(t.text)
                .ink(&look)
                .max_w(160.0)
                .truncate(),
        )
        .child(text(mark).font(TextStyle::new(10.5, 800.0)).color(tone))
}

/// One comment: who, when, where, and its first lines.
fn comment_block(t: &Theme, k: usize, c: &GitReviewCommentView) -> El {
    let mut head = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(avatar(t, &c.author))
        .child(
            text(format!("@{}", c.author))
                .font(TextStyle::new(11.5, 650.0))
                .color(t.text)
                .shrink_by(0.0)
                .max_w(160.0)
                .truncate(),
        )
        .child(
            text(c.created_at.clone())
                .font(TextStyle::new(10.5, 450.0))
                .color(t.dim)
                .min_w(0.0)
                .truncate(),
        );
    if let Some(loc) = c.location.as_deref().filter(|l| !l.is_empty()) {
        head = head.child(el().grow(1.0)).child(
            el().px(6.0)
                .h(16.0)
                .radius(4.0)
                .center()
                .shrink_by(0.0)
                .fill(t.float)
                .child(
                    text(loc.to_owned())
                        .font(TextStyle::new(10.0, 550.0).mono())
                        .color(t.info)
                        .max_w(220.0)
                        .truncate_head(),
                ),
        );
    }
    col()
        .key(format!("git-review-comment-{k}"))
        .w_full()
        .gap(5.0)
        .padding(9.0)
        .radius(8.0)
        .fill(t.bg)
        .border(1.0, t.hairline)
        .child(head)
        .child(
            text(card_excerpt(&c.body, 400))
                .font(TextStyle::new(12.0, 420.0))
                .color(t.text)
                .wrap()
                .max_lines(3)
                .w_full(),
        )
}

/// The summary card above a review's diff: `#42 Title`, who and which branches, the quick
/// actions, CI checks, a capped description, and the latest comments.
fn review_card(t: &Theme, r: &GitReviewSummaryView, detail: Option<&GitReviewDetailView>) -> El {
    let number = r.number;
    let (icon, tone, state) = review_status(t, r);
    let mut title_row = row()
        .w_full()
        .gap(7.0)
        .items_start()
        .child(
            text(format!("#{number}"))
                .key("git-review-card-number")
                .font(TextStyle::new(15.0, 700.0).mono())
                .color(t.caret)
                .shrink_by(0.0)
                .nowrap(),
        )
        .child(
            text(r.title.clone())
                .key("git-review-card-title")
                .font(TextStyle::new(15.0, 700.0))
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(2),
        );
    if r.draft {
        title_row = title_row.child(draft_pill(t, "git-review-card-draft".to_owned()));
    }
    let heading = row()
        .w_full()
        .gap(10.0)
        .items_start()
        .child(
            el().size(28.0, 28.0)
                .radius(8.0)
                .center()
                .shrink_by(0.0)
                .fill(tone.alpha(0.14))
                .child(icons::glyph(icon, 15.0, tone)),
        )
        .child(
            col()
                .grow(1.0)
                .w(0.0)
                .min_w(0.0)
                .gap(3.0)
                .child(title_row)
                .child(
                    text(state)
                        .key("git-review-card-state")
                        .font(TextStyle::new(11.0, 650.0))
                        .color(tone),
                ),
        );
    let mut who = row()
        .key("git-review-card-meta")
        .w_full()
        .gap(7.0)
        .center_y()
        .flex_wrap()
        .child(avatar(t, &r.author))
        .child(
            text(format!("@{}", r.author))
                .font(TextStyle::new(12.0, 600.0))
                .color(t.text)
                .shrink_by(0.0)
                .nowrap(),
        )
        .child(
            text("wants to merge")
                .font(TextStyle::new(11.5, 450.0))
                .color(t.dim)
                .shrink_by(0.0)
                .nowrap(),
        )
        .child(branch_chip(
            t,
            "git-review-card-head".to_owned(),
            &r.head_branch,
            t.accent,
        ))
        .child(
            text("→")
                .font(TextStyle::new(12.0, 600.0))
                .color(t.dim)
                .shrink_by(0.0),
        )
        .child(branch_chip(
            t,
            "git-review-card-base".to_owned(),
            &r.base_branch,
            t.muted,
        ));
    if !r.updated_at.is_empty() {
        who = who.child(dot_sep(t)).child(
            text(r.updated_at.clone())
                .font(TextStyle::new(11.0, 450.0))
                .color(t.dim)
                .shrink_by(0.0)
                .nowrap(),
        );
    }
    let mut actions = row()
        .key("git-review-actions")
        .w_full()
        .wrap_for(&t.look(Part::Button, None))
        .gap(6.0)
        .center_y()
        .child(small_button(
            t,
            "git-review-approve".to_owned(),
            "Approve",
            Some("a"),
            ButtonTone::Success,
            git(GitWorkbenchCmd::ApproveReview(number)),
        ))
        .child(small_button(
            t,
            "git-review-review".to_owned(),
            "Review",
            Some("r"),
            ButtonTone::Quiet,
            git(GitWorkbenchCmd::OpenSubmitReview {
                number,
                verdict: GitSubmitReviewComposer::COMMENT.to_owned(),
            }),
        ))
        .child(small_button(
            t,
            "git-review-checkout".to_owned(),
            "Checkout",
            Some("o"),
            ButtonTone::Quiet,
            git(GitWorkbenchCmd::CheckoutReview(number)),
        ))
        .child(small_button(
            t,
            "git-review-merge".to_owned(),
            "Merge",
            Some("M"),
            ButtonTone::Accent,
            git(GitWorkbenchCmd::MergeReview {
                number,
                squash: false,
            }),
        ))
        .child(el().grow(1.0));
    if r.additions > 0 || r.deletions > 0 {
        actions = actions.children(line_counts(t, Some(r.additions), Some(r.deletions)));
    }
    let mut card = col()
        .key("git-review-card")
        .w_full()
        .radius(10.0)
        .padding(14.0)
        .gap(11.0)
        .fill(t.chrome)
        .border(1.0, t.hairline)
        .child(heading)
        .child(who)
        .child(actions);
    let mut checks = row()
        .key("git-review-checks")
        .w_full()
        .gap(5.0)
        .center_y()
        .flex_wrap();
    let mut any_check = false;
    match detail {
        Some(d) if !d.checks.is_empty() => {
            for (i, c) in d.checks.iter().take(MAX_CHECK_PILLS).enumerate() {
                checks = checks.child(check_pill(t, i, c));
            }
            if d.checks.len() > MAX_CHECK_PILLS {
                checks = checks.child(
                    text(format!("+{}", d.checks.len() - MAX_CHECK_PILLS))
                        .font(TextStyle::new(10.5, 600.0))
                        .color(t.dim),
                );
            }
            any_check = true;
        }
        _ => {
            if let Some((label, ci)) = ci_mark(t, r) {
                checks = checks.child(
                    el().px(7.0)
                        .h(20.0)
                        .radius(10.0)
                        .center()
                        .shrink_by(0.0)
                        .fill(ci.alpha(0.12))
                        .border(1.0, ci.alpha(0.32))
                        .child(text(label).font(TextStyle::new(10.5, 650.0)).color(ci)),
                );
                any_check = true;
            }
        }
    }
    if any_check {
        card = card.child(checks);
    }
    let Some(d) = detail else {
        return card.child(
            text("Loading description, checks, and comments…")
                .key("git-review-loading")
                .font(TextStyle::new(11.5, 450.0))
                .color(t.dim),
        );
    };
    let body = card_excerpt(&d.body, MAX_CARD_BODY_CHARS);
    card = card.child(
        text(if body.is_empty() {
            "No description provided.".to_owned()
        } else {
            body
        })
        .key("git-review-body")
        .font(TextStyle::new(12.5, 420.0))
        .color(if d.body.trim().is_empty() {
            t.dim
        } else {
            t.muted
        })
        .wrap()
        .max_lines(4)
        .w_full(),
    );
    if !d.comments.is_empty() {
        let skip = d.comments.len().saturating_sub(MAX_CARD_COMMENTS);
        let n = d.comments.len();
        let mut list = col().key("git-review-comments").w_full().gap(7.0).child(
            row()
                .gap(6.0)
                .center_y()
                .child(icons::glyph("message-square", 12.0, t.dim))
                .child(
                    text(if skip > 0 {
                        format!("LATEST COMMENTS · {n}")
                    } else if n == 1 {
                        "1 COMMENT".to_owned()
                    } else {
                        format!("{n} COMMENTS")
                    })
                    .font(TextStyle::new(10.5, 750.0))
                    .color(t.dim),
                ),
        );
        for (k, c) in d.comments.iter().enumerate().skip(skip) {
            list = list.child(comment_block(t, k, c));
        }
        card = card.child(list);
    }
    card
}

/// The Reviews tab's right column: the selected review's summary card over its
/// syntax-highlighted multi-file diff.
fn review_pane(t: &Theme, m: CodeMetrics, g: &GitWorkbenchView) -> El {
    let dm = DiffMetrics::new(m);
    let body = if !g.forge_ready {
        empty_state(
            t,
            "git-review-empty",
            "git-pull-request",
            "Reviews live on your forge",
            "Pull and merge requests show here once a forge CLI is installed and signed in.",
        )
    } else if let Some(r) = g.selected_review() {
        let detail = g.selected_review_detail();
        let mut content = col()
            .w_full()
            .padding(14.0)
            .gap(12.0)
            .child(review_card(t, r, detail));
        content = if g.diff_binary {
            content.child(empty_state(
                t,
                "git-diff-binary",
                "file",
                "Binary changes",
                "There is no text diff to show.",
            ))
        } else if g.diff_hunks.is_empty() {
            let (title, d) = if detail.is_none() || g.busy.is_some() {
                (
                    "Loading changes…",
                    "The diff shows as soon as the forge answers.",
                )
            } else {
                ("No changes", "This review changes no text.")
            };
            content.child(empty_state(t, "git-diff-empty", "git-commit", title, d))
        } else {
            content.child(hunk_cards(t, dm, g))
        };
        col()
            .key(DIFF_SCROLL)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(content)
    } else {
        let noun = g.review_noun_singular().to_lowercase();
        empty_state(
            t,
            "git-review-empty",
            "git-pull-request",
            &format!("Pick a {noun}"),
            "Its summary, checks, comments, and changes show here.",
        )
    };
    col()
        .key("git-diff")
        .grow(65.0)
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg)
        .child(diff_header(t, g))
        .child(body)
}

// ----- Buttons -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ButtonTone {
    Quiet,
    Accent,
    Success,
    Danger,
}

/// A 22pt chip: label and an optional keycap.
fn small_button(
    t: &Theme,
    key: String,
    label: &'static str,
    keys: Option<&'static str>,
    tone: ButtonTone,
    cmd: UiCommand,
) -> El {
    let (fill, border, fg) = match tone {
        ButtonTone::Quiet => (t.float, t.hairline_strong, t.text),
        ButtonTone::Accent => (t.accent_soft, t.accent.alpha(0.45), t.accent),
        ButtonTone::Success => (t.success.alpha(0.14), t.success.alpha(0.4), t.success),
        ButtonTone::Danger => (t.error.alpha(0.12), t.error.alpha(0.4), t.error),
    };
    let look = t.look(Part::Button, None);
    let mut e = row()
        .key(key)
        .tall(22.0, &look)
        .pl(8.0)
        .pr(if keys.is_some() { 4.0 } else { 8.0 })
        .gap(6.0)
        .radius(6.0)
        .center_y()
        .shrink_by(0.0)
        .fill(fill)
        .border(1.0, border)
        .hover_border(fg.alpha(0.7))
        .press_scale(0.96)
        .wear(&look)
        .label(label)
        .on_press(move |s: &mut UiState, tx: &mut Tx| {
            let cmd = cmd.clone();
            if cmd == git(GitWorkbenchCmd::ConfirmDiscard) {
                consent::click(s, tx, consent::Kind::Discard, move |s, _| {
                    s.host.command(cmd)
                });
            } else {
                s.host.command(cmd);
            }
        })
        .child(
            text(label)
                .font(look.font(TextStyle::new(11.5, 600.0)))
                .color(fg)
                .ink(&look)
                .nowrap(),
        );
    if let Some(k) = keys {
        e = e.help_keys([k]).child(keycap(t, k));
    }
    motion::quick(e)
}

/// A 22pt square icon button tinted `tone` on hover.
fn icon_button(
    t: &Theme,
    key: String,
    icon: &'static str,
    label: &'static str,
    tone: Color,
    cmd: UiCommand,
) -> El {
    let look = t.look(Part::Button, None).square();
    motion::quick(
        el().key(key)
            .size(22.0, 22.0)
            .radius(6.0)
            .center()
            .shrink_by(0.0)
            .hover_fill(tone.alpha(0.14))
            .press_scale(0.94)
            .wear(&look)
            .label(label)
            .help(label)
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(icons::glyph(icon, 13.0, tone).ink(&look)),
    )
}

// ----- Diff --------------------------------------------------------------------------------

/// Type sizes of the diff: one point under the code font, rows scaled to match.
#[derive(Debug, Clone, Copy)]
struct DiffMetrics {
    code: CodeMetrics,
    font: f32,
    row_h: f32,
}

impl DiffMetrics {
    fn new(code: CodeMetrics) -> Self {
        let font = (code.font - 1.0).max(10.0);
        let row_h = (code.line_h * font / code.font).round().max(font + 4.0);
        Self { code, font, row_h }
    }
}

fn diff_pane(t: &Theme, m: CodeMetrics, g: &GitWorkbenchView) -> El {
    let dm = DiffMetrics::new(m);
    let body: El = if g.diff_binary {
        empty_state(
            t,
            "git-diff-binary",
            "file",
            "Binary file",
            "There is no text diff to show.",
        )
    } else if g.diff_hunks.is_empty() {
        let (title, detail) = if g.diff_title.is_empty() {
            match g.tab {
                GitWorkbenchTab::Status => (
                    "Nothing selected",
                    "Pick a file to see its changes hunk by hunk.",
                ),
                GitWorkbenchTab::Log => ("Pick a commit", "Its changes show here."),
                _ => ("Nothing to show", "Select a row to see its changes."),
            }
        } else {
            ("No changes", "This selection has no textual changes.")
        };
        empty_state(t, "git-diff-empty", "git-commit", title, detail)
    } else {
        col()
            .key(DIFF_SCROLL)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(hunk_cards(t, dm, g).padding(14.0))
    };
    col()
        .key("git-diff")
        .grow(65.0)
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .fill(t.bg)
        .child(diff_header(t, g))
        .child(body)
}

/// Every hunk card in order, a file banner wherever the file changes, and a note for the
/// lines past [`MAX_DIFF_LINES`].
fn hunk_cards(t: &Theme, dm: DiffMetrics, g: &GitWorkbenchView) -> El {
    let mut budget = MAX_DIFF_LINES;
    let mut cards = col().w_full().gap(12.0);
    let mut hidden = 0usize;
    let mut last_file: Option<&str> = None;
    for (at, h) in g.diff_hunks.iter().enumerate() {
        if budget == 0 {
            hidden += h.lines.len();
            continue;
        }
        if let Some(path) = h.file_path.as_deref()
            && last_file != Some(path)
        {
            last_file = Some(path);
            cards = cards.child(file_banner(t, g, at, path));
        }
        cards = cards.child(hunk_card(t, dm, g, h, &mut budget));
    }
    if hidden > 0 {
        cards = cards.child(
            text(format!("{hidden} more lines not shown"))
                .key("git-diff-more")
                .font(TextStyle::new(11.5, 500.0))
                .color(t.dim),
        );
    }
    cards
}

/// The divider that opens a file's hunks in a multi-file diff: its icon, name, folder, and
/// the lines the run of hunks from `at` adds and removes.
fn file_banner(t: &Theme, g: &GitWorkbenchView, at: usize, path: &str) -> El {
    let (dir, name) = split_path(path);
    let icon_name = icons::file_icon(path);
    let (added, removed) = g.diff_hunks[at..]
        .iter()
        .take_while(|h| h.file_path.as_deref() == Some(path))
        .fold((0, 0), |(a, r), h| (a + h.added, r + h.removed));
    let hunks = g.diff_hunks[at..]
        .iter()
        .take_while(|h| h.file_path.as_deref() == Some(path))
        .count();
    row()
        .key(format!("git-file-banner-{at}"))
        .w_full()
        .h(30.0)
        .mt(if at == 0 { 0.0 } else { 6.0 })
        .px(10.0)
        .gap(8.0)
        .radius(8.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .label(path.to_owned())
        .help(path.to_owned())
        .child(icons::glyph(
            icon_name,
            13.0,
            icons::file_tone(t, icon_name),
        ))
        .child(
            text(name.to_owned())
                .key(format!("git-file-banner-name-{at}"))
                .font(TextStyle::new(12.5, 680.0))
                .color(t.text)
                .shrink_by(0.0)
                .max_w(320.0)
                .truncate_middle(),
        )
        .child(
            text(dir.to_owned())
                .font(TextStyle::new(11.5, 400.0))
                .color(t.dim)
                .grow(1.0)
                .min_w(0.0)
                .truncate_head(),
        )
        .children(line_counts(t, Some(added), Some(removed)))
        .child(
            text(format!("{hunks} hunk{}", if hunks == 1 { "" } else { "s" }))
                .font(TextStyle::new(10.5, 450.0))
                .color(t.dim)
                .nowrap(),
        )
}

/// The sticky header over the diff: what it shows, its totals, and file actions.
fn diff_header(t: &Theme, g: &GitWorkbenchView) -> El {
    let focused = g.focus == GitWorkbenchFocus::Diff;
    let icon_name = match g.tab {
        GitWorkbenchTab::Log => "git-commit",
        GitWorkbenchTab::Reviews => "git-pull-request",
        _ => icons::file_icon(&g.diff_title),
    };
    let added: usize = g.diff_hunks.iter().map(|h| h.added).sum();
    let removed: usize = g.diff_hunks.iter().map(|h| h.removed).sum();
    let mut r = row()
        .key("git-diff-header")
        .w_full()
        .min_h(34.0)
        .py(4.0)
        .shrink_by(0.0)
        .px(14.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(icons::glyph(
            icon_name,
            13.0,
            icons::file_tone(t, icon_name),
        ))
        .child(
            // A review's title is stale once no review is selected (or the forge left).
            text(
                if g.tab == GitWorkbenchTab::Reviews
                    && (g.diff_title.is_empty() || g.selected_review().is_none())
                {
                    "Files changed".to_owned()
                } else if !g.diff_title.is_empty() {
                    g.diff_title.clone()
                } else {
                    "Diff".to_owned()
                },
            )
            .key("git-diff-title")
            .font(TextStyle::new(12.5, 650.0))
            .color(if focused { t.text } else { t.muted })
            .min_w(0.0)
            .truncate_head(),
        );
    if g.tab == GitWorkbenchTab::Status && !g.diff_title.is_empty() {
        let (label, tone) = if g.diff_staged {
            ("STAGED", t.success)
        } else {
            ("WORKING TREE", t.warning)
        };
        r = r.child(
            el().px(6.0)
                .h(16.0)
                .radius(4.0)
                .center()
                .shrink_by(0.0)
                .fill(tone.alpha(0.13))
                .child(text(label).font(TextStyle::new(9.5, 750.0)).color(tone)),
        );
    }
    r = r.child(el().grow(1.0));
    if let Some(d) = g.selected_review_detail()
        && d.files_count > 0
    {
        r = r.child(
            text(format!(
                "{} file{}",
                d.files_count,
                if d.files_count == 1 { "" } else { "s" }
            ))
            .key("git-diff-files")
            .font(TextStyle::new(11.0, 550.0))
            .color(t.muted)
            .nowrap(),
        );
    }
    if !g.diff_hunks.is_empty() {
        r = r
            .children(line_counts(t, Some(added), Some(removed)))
            .child(
                text(format!(
                    "{} hunk{}",
                    g.diff_hunks.len(),
                    if g.diff_hunks.len() == 1 { "" } else { "s" }
                ))
                .font(TextStyle::new(11.0, 450.0))
                .color(t.dim)
                .nowrap(),
            );
    }
    if g.selected_status().is_some() {
        r = r.child(small_button(
            t,
            "git-open-file".to_owned(),
            "Open",
            Some("o"),
            ButtonTone::Quiet,
            git(GitWorkbenchCmd::OpenSelectedInEditor),
        ));
    }
    r
}

/// `@@ -1,4 +1,6 @@` and the function context after it.
fn split_hunk_header(header: &str) -> (&str, &str) {
    if let Some(rest) = header.strip_prefix("@@")
        && let Some(end) = rest.find("@@")
    {
        let cut = 2 + end + 2;
        return (header[..cut].trim(), header[cut..].trim());
    }
    (header.trim(), "")
}

fn hunk_card(
    t: &Theme,
    dm: DiffMetrics,
    g: &GitWorkbenchView,
    h: &GitDiffHunkView,
    budget: &mut usize,
) -> El {
    let index = h.index;
    let sel = index == g.selected_hunk;
    let focused = g.focus == GitWorkbenchFocus::Diff;
    let border = match (sel, focused) {
        (true, true) => t.caret.alpha(0.85),
        (true, false) => t.caret.alpha(0.4),
        _ => t.hairline,
    };
    let (range, context) = split_hunk_header(&h.header);
    let mut header = row()
        .key(format!("git-hunk-header-{index}"))
        .w_full()
        .min_h(32.0)
        .py(4.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .fill(if sel { t.raised } else { t.chrome })
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(
            text(range.to_owned())
                .font(TextStyle::new(11.5, 600.0).mono())
                .color(if sel { t.caret } else { t.info })
                .shrink_by(0.0)
                .nowrap(),
        )
        .child(
            crate::metrics::apply_code_ligatures(
                text(context.to_owned()).font(TextStyle::new(11.5, 450.0).mono()),
                context.len(),
                dm.code.ligatures,
            )
            .color(t.muted)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
        )
        .child(
            row()
                .key(format!("git-hunk-counts-{index}"))
                .h(18.0)
                .px(6.0)
                .gap(5.0)
                .radius(5.0)
                .center_y()
                .shrink_by(0.0)
                .fill(t.float)
                .child(
                    text(format!("+{}", h.added))
                        .font(TextStyle::new(10.5, 650.0).mono())
                        .color(t.success),
                )
                .child(
                    text(format!("−{}", h.removed))
                        .font(TextStyle::new(10.5, 650.0).mono())
                        .color(t.error),
                ),
        );
    if g.tab == GitWorkbenchTab::Status {
        if g.diff_staged {
            header = header.child(small_button(
                t,
                format!("git-unstage-hunk-{index}"),
                "Unstage hunk",
                Some("u"),
                ButtonTone::Quiet,
                git(GitWorkbenchCmd::UnstageHunk(index)),
            ));
        } else {
            header = header
                .child(small_button(
                    t,
                    format!("git-stage-hunk-{index}"),
                    "Stage hunk",
                    Some("s"),
                    ButtonTone::Success,
                    git(GitWorkbenchCmd::StageHunk(index)),
                ))
                .child(small_button(
                    t,
                    format!("git-discard-hunk-{index}"),
                    "Discard",
                    Some("x"),
                    ButtonTone::Danger,
                    git(GitWorkbenchCmd::RequestDiscardHunk(index)),
                ));
        }
    }
    let mut lines = col().w_full().py(4.0);
    let shown = h.lines.len().min(*budget);
    for line in &h.lines[..shown] {
        lines = lines.child(diff_line(t, dm, line));
    }
    *budget -= shown;
    if shown < h.lines.len() {
        lines = lines.child(
            row().w_full().h(dm.row_h).pl(96.0).center_y().child(
                text(format!("⋯ {} more lines", h.lines.len() - shown))
                    .font(TextStyle::new(11.0, 500.0))
                    .color(t.dim),
            ),
        );
    }
    let mut card = col()
        .key(hunk_key(index))
        .w_full()
        .radius(9.0)
        .fill(t.bg)
        .border(if sel { 1.5 } else { 1.0 }, border)
        .clip_rounded(9.0)
        .label(format!("Hunk {}", index + 1))
        .on_press(move |s: &mut UiState| {
            s.host.command(git(GitWorkbenchCmd::SelectHunk(index)));
            s.host
                .command(git(GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff)));
        })
        .child(header)
        .child(lines);
    if sel && focused {
        card = card.shadow(0.0, 16.0, t.caret.alpha(if t.dark { 0.16 } else { 0.12 }));
    }
    card
}

/// One diff line: old and new numbers, the `+`/`−` marker, and the code on a tinted wash.
fn diff_line(t: &Theme, dm: DiffMetrics, line: &GitDiffLine) -> El {
    let (wash, gutter, marker, marker_tone, fg) = match line.kind {
        GitDiffLineKind::Added => (t.diff_add_bg, t.success.alpha(0.14), "+", t.success, t.text),
        GitDiffLineKind::Removed => (t.diff_del_bg, t.error.alpha(0.14), "−", t.error, t.text),
        GitDiffLineKind::Header => (Color::TRANSPARENT, Color::TRANSPARENT, " ", t.dim, t.dim),
        GitDiffLineKind::Context => (Color::TRANSPARENT, Color::TRANSPARENT, " ", t.dim, t.muted),
    };
    let number = |n: Option<u32>| {
        row()
            .w(44.0)
            .h_full()
            .pr(8.0)
            .shrink_by(0.0)
            .center_y()
            .justify_end()
            .fill(gutter)
            .child(
                text(n.map(|n| n.to_string()).unwrap_or_default())
                    .font(TextStyle::new(dm.font - 1.0, 450.0).mono())
                    .color(t.dim)
                    .nowrap(),
            )
    };
    let code = if line.text.is_empty() {
        " ".to_owned()
    } else {
        line.text.replace('\t', TAB_SPACES)
    };
    row()
        .w_full()
        .h(dm.row_h)
        .center_y()
        .fill(wash)
        .clip_x()
        .child(number(line.old_line))
        .child(number(line.new_line))
        .child(
            text(marker)
                .font(TextStyle::new(dm.font, 700.0).mono())
                .color(marker_tone)
                .w(18.0)
                .shrink_by(0.0)
                .align(Align::Center),
        )
        .child(
            crate::metrics::apply_code_ligatures(
                text(code.clone())
                    .font(TextStyle::new(dm.font, 400.0).mono())
                    .spans(diff_line_spans(t, line, dm.font)),
                code.len(),
                dm.code.ligatures,
            )
            .color(if line.kind == GitDiffLineKind::Header {
                t.dim
            } else {
                fg
            })
            .shrink_by(0.0)
            .nowrap(),
        )
}

/// What a tab draws as in diff text.
const TAB_SPACES: &str = "    ";

/// `i` moved down to the nearest char boundary of `s`, and never past its end.
fn floor_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// `i` moved up to the nearest char boundary of `s`, and never past its end.
fn ceil_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// `r` clamped to char boundaries of `s` (start down, end up), or `None` when it is empty.
fn clamp_range(s: &str, r: &std::ops::Range<usize>) -> Option<(usize, usize)> {
    let start = floor_boundary(s, r.start);
    let end = ceil_boundary(s, r.end);
    (start < end).then_some((start, end))
}

/// A byte offset of a diff line's source text as an offset of its drawn text, where every
/// tab before it widened to [`TAB_SPACES`].
fn drawn_offset(tabs: &[usize], i: usize) -> usize {
    i + tabs.partition_point(|&t| t < i) * (TAB_SPACES.len() - 1)
}

/// The box behind a changed word: a brighter tint of the line's own green or red wash.
fn emphasis_bg(t: &Theme, kind: GitDiffLineKind) -> Option<Color> {
    match kind {
        GitDiffLineKind::Added => Some(t.success.alpha(if t.dark { 0.34 } else { 0.30 })),
        GitDiffLineKind::Removed => Some(t.error.alpha(if t.dark { 0.36 } else { 0.26 })),
        GitDiffLineKind::Context | GitDiffLineKind::Header => None,
    }
}

/// The spans of one diff line's drawn text: its syntax faces in the theme's colors, with the
/// changed words of an added or removed line boxed in a brighter tint of its wash. Spans never
/// overlap (each glyph run takes one), so the text is cut at every syntax and emphasis edge
/// and each piece carries both looks. Ranges are clamped to char boundaries first, so a
/// malformed range from the host can never panic; offsets follow tabs widened to spaces.
pub(crate) fn diff_line_spans(t: &Theme, line: &GitDiffLine, font: f32) -> Vec<Span> {
    let src = line.text.as_str();
    if line.kind == GitDiffLineKind::Header || src.is_empty() {
        return Vec::new();
    }
    let runs: Vec<(usize, usize, zeile_display::DisplayFace)> = line
        .runs
        .iter()
        .filter_map(|(r, face)| clamp_range(src, r).map(|(a, b)| (a, b, *face)))
        .collect();
    let bg = emphasis_bg(t, line.kind);
    let emphasis: Vec<(usize, usize)> = if bg.is_some() {
        line.emphasis
            .iter()
            .filter_map(|r| clamp_range(src, r))
            .collect()
    } else {
        Vec::new()
    };
    if runs.is_empty() && emphasis.is_empty() {
        return Vec::new();
    }
    let mut cuts: Vec<usize> = runs
        .iter()
        .flat_map(|&(a, b, _)| [a, b])
        .chain(emphasis.iter().flat_map(|&(a, b)| [a, b]))
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let tabs: Vec<usize> = src.match_indices('\t').map(|(i, _)| i).collect();
    let mut spans = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        // Every range edge is a cut, so a range covers this piece whole or not at all; the
        // later range wins where two overlap.
        let face = runs
            .iter()
            .rev()
            .find(|&&(start, end, _)| start <= a && b <= end)
            .map(|&(.., face)| face);
        let emphasized = emphasis.iter().any(|&(start, end)| start <= a && b <= end);
        let (da, db) = (drawn_offset(&tabs, a), drawn_offset(&tabs, b));
        let span = face.and_then(|f| t.face_span(f, da, db, font));
        let span = match (span, bg.filter(|_| emphasized)) {
            (Some(sp), Some(bg)) => Some(sp.bg(bg, EMPHASIS_PAD)),
            (None, Some(bg)) => Some(Span::new(da, db).color(t.text).bg(bg, EMPHASIS_PAD)),
            (sp, None) => sp,
        };
        spans.extend(span);
    }
    spans
}

// ----- Keybar and help ---------------------------------------------------------------------

/// The keys of the focused half, as `(keys, label)` pairs.
fn keybar_pairs(g: &GitWorkbenchView) -> Vec<(&'static str, &'static str)> {
    let diff = g.focus == GitWorkbenchFocus::Diff;
    let mut pairs: Vec<(&'static str, &'static str)> = match (g.tab, diff) {
        (GitWorkbenchTab::Status, false) => vec![
            ("j k", "move"),
            ("s", "stage"),
            ("u", "unstage"),
            ("S", "stage all"),
            ("x", "discard"),
            ("⏎", "open"),
            ("TAB", "hunks"),
            ("c", "commit"),
        ],
        (GitWorkbenchTab::Status, true) => {
            if g.diff_staged {
                vec![
                    ("j k", "hunk"),
                    ("u", "unstage hunk"),
                    ("TAB", "files"),
                    ("c", "commit"),
                ]
            } else {
                vec![
                    ("j k", "hunk"),
                    ("s", "stage hunk"),
                    ("x", "discard hunk"),
                    ("TAB", "files"),
                    ("c", "commit"),
                ]
            }
        }
        (GitWorkbenchTab::Log, _) => vec![("j k", "move"), ("TAB", "diff"), ("c", "commit")],
        (GitWorkbenchTab::Branches, _) => vec![
            ("j k", "move"),
            ("⏎", "checkout"),
            ("n", "new"),
            ("d", "delete"),
        ],
        (GitWorkbenchTab::Stashes, _) => vec![
            ("j k", "move"),
            ("a", "apply"),
            ("p", "pop"),
            ("d", "drop"),
            ("z", "stash"),
        ],
        (GitWorkbenchTab::Reviews, _) if !g.forge_ready => {
            vec![
                ("R", "refresh"),
                ("1 2 3 4", "other tabs"),
                ("?", "all keys"),
            ]
        }
        (GitWorkbenchTab::Reviews, false) => vec![
            ("j k", "move"),
            ("⏎", "diff"),
            ("a", "approve"),
            ("r", "review"),
            ("o", "checkout"),
            ("M", "merge"),
            ("n", "new"),
            ("[ ]", "filter"),
            ("R", "refresh"),
            ("?", "all keys"),
        ],
        (GitWorkbenchTab::Reviews, true) => vec![
            ("j k", "hunk"),
            ("TAB", "list"),
            ("a", "approve"),
            ("r", "review"),
            ("o", "checkout"),
            ("M", "merge"),
            ("?", "all keys"),
        ],
    };
    if g.tab == GitWorkbenchTab::Reviews {
        return pairs;
    }
    pairs.extend([
        ("f", "fetch"),
        ("F", "pull"),
        ("P", "push"),
        ("?", "all keys"),
    ]);
    pairs
}

fn keybar(t: &Theme, g: &GitWorkbenchView) -> El {
    let mut r = row()
        .key("git-keybar")
        .w_full()
        .h(KEYBAR_H)
        .shrink_by(0.0)
        .px(12.0)
        .gap(14.0)
        .center_y()
        .fill(t.chrome)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline)
        .clip_x()
        .clip_fade_x_edges(0.0, 24.0);
    for (i, (keys, label)) in keybar_pairs(g).into_iter().enumerate() {
        r = r.child(key_pair(t, keys, label, &format!("git-keybar-{i}")));
    }
    r.child(el().grow(1.0))
        .child(key_pair(t, "esc", "close", "git-keybar-close"))
}

/// A keycap group and what it does.
fn key_pair(t: &Theme, keys: &str, label: &str, key: &str) -> El {
    row()
        .gap(5.0)
        .center_y()
        .shrink_by(0.0)
        .child(keycaps(t, keys, key))
        .child(
            text(label.to_owned())
                .font(TextStyle::new(11.0, 450.0))
                .color(t.muted)
                .nowrap(),
        )
}

/// A titled group of `(keys, what they do)` on the keycap sheet.
type HelpGroup = (&'static str, &'static [(&'static str, &'static str)]);

/// Every key, grouped, as a frosted transient sheet.
const HELP_GROUPS: &[HelpGroup] = &[
    (
        "Navigate",
        &[
            ("j k", "next / previous"),
            ("g G", "first / last"),
            ("TAB", "list ⇄ hunks"),
            ("1 … 5", "switch tab"),
            ("⏎ o", "open or check out"),
            ("esc q", "close"),
        ],
    ),
    (
        "Stage",
        &[
            ("s", "stage file or hunk"),
            ("u", "unstage file or hunk"),
            ("space", "toggle staged"),
            ("S U", "stage / unstage all"),
            ("x", "discard file or hunk"),
        ],
    ),
    (
        "Commit & remote",
        &[
            ("c", "commit"),
            ("M-a", "amend (in composer)"),
            ("C-⏎", "commit (in composer)"),
            ("f", "fetch"),
            ("F", "pull"),
            ("P", "push"),
        ],
    ),
    (
        "Branches & stashes",
        &[
            ("n b", "new branch"),
            ("d", "delete branch / drop"),
            ("z", "stash changes"),
            ("a p", "apply / pop stash"),
            ("r", "refresh"),
            ("?", "this sheet"),
        ],
    ),
];

/// The keycap sheet on the Reviews tab: review actions and the composers' keys in place of
/// staging.
const REVIEW_HELP_GROUPS: &[HelpGroup] = &[
    (
        "Navigate",
        &[
            ("j k", "next / previous"),
            ("g G", "first / last"),
            ("TAB", "list ⇄ diff"),
            ("1 … 5", "switch tab"),
            ("⏎", "open the diff"),
            ("esc q", "close"),
        ],
    ),
    (
        "Reviews",
        &[
            ("a", "approve"),
            ("r", "review with a verdict"),
            ("o", "check out locally"),
            ("M", "merge"),
            ("n", "new pull / merge request"),
            ("R", "refresh"),
            ("[ ]", "previous / next filter"),
        ],
    ),
    (
        "Composers",
        &[
            ("C-⏎", "create / submit"),
            ("TAB", "next field / verdict"),
            ("M-d", "toggle draft"),
            ("M-a M-r M-c", "pick a verdict"),
            ("C-u", "clear the field"),
            ("esc", "cancel"),
        ],
    ),
    (
        "Commit & remote",
        &[
            ("c", "commit"),
            ("f", "fetch"),
            ("F", "pull"),
            ("P", "push"),
            ("?", "this sheet"),
        ],
    ),
];

fn help_sheet(t: &Theme, g: &GitWorkbenchView) -> El {
    let (groups, title) = if g.tab == GitWorkbenchTab::Reviews {
        (REVIEW_HELP_GROUPS, format!("{} keys", g.reviews_title()))
    } else {
        (HELP_GROUPS, "Git Workbench keys".to_owned())
    };
    let mut grid = row().w_full().gap(22.0).items_start();
    for (title, keys) in groups {
        let mut c = col().grow(1.0).w(0.0).min_w(0.0).gap(7.0).child(
            text(title.to_ascii_uppercase())
                .font(TextStyle::new(10.5, 750.0))
                .color(t.dim),
        );
        for (k, label) in *keys {
            let k = k
                .split(' ')
                .map(|k| k.strip_prefix("M-").map_or_else(|| k.to_owned(), meta))
                .collect::<Vec<_>>()
                .join(" ");
            c = c.child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(keycaps(t, &k, "git-help-keys"))
                    .child(
                        text(*label)
                            .font(TextStyle::new(11.5, 450.0))
                            .color(t.text)
                            .min_w(0.0)
                            .truncate(),
                    ),
            );
        }
        grid = grid.child(c);
    }
    let card = frosted_card(t, "git-help", 760.0)
        .padding(18.0)
        .gap(14.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icons::glyph("keyboard", 15.0, t.accent))
                .child(
                    text(title)
                        .key("git-help-title")
                        .font(TextStyle::new(14.0, 700.0))
                        .color(t.text),
                )
                .child(el().grow(1.0))
                .child(key_pair(t, "?", "close", "git-help-close-keys")),
        )
        .child(grid);
    modal_scrim(t, "git-help-scrim", Some(git(GitWorkbenchCmd::ToggleHelp)))
        .justify_end()
        .pb(KEYBAR_H + 14.0)
        .child(card)
}

// ----- Composer and prompts ----------------------------------------------------------------

/// The scrim of a workbench modal: it dims the workbench only, and a press on it sends
/// `dismiss`.
fn modal_scrim(t: &Theme, key: &str, dismiss: Option<UiCommand>) -> El {
    let mut s = col()
        .key(key.to_owned())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .items_center()
        .fill(t.scrim)
        .transition(Transition::opacity());
    if let Some(cmd) = dismiss {
        s = s.on_background_press(move |s: &mut UiState| s.host.command(cmd.clone()));
    }
    s
}

/// A frosted card: the workbench shows through, blurred.
fn frosted_card(t: &Theme, key: &str, width: f32) -> El {
    motion::morph_in(
        col()
            .key(key.to_owned())
            .w(width)
            .max_w(width)
            .radius(14.0)
            .fill(t.float.alpha(0.92))
            .backdrop_blur(24.0)
            .border(1.0, t.hairline_strong)
            .shadow(18.0, 44.0, t.shadow)
            .shadow(1.0, 3.0, t.shadow)
            .on_background_press(|_: &mut UiState| {}),
    )
}

/// The 1.5pt amber caret bar of a focused text field.
fn caret_bar(t: &Theme, h: f32) -> El {
    el().w(1.5)
        .h(h)
        .radius(0.75)
        .shrink_by(0.0)
        .fill(t.caret)
        .shadow(0.0, 6.0, t.caret.alpha(0.5))
}

/// A one-line text field: its text (or a placeholder) and the caret when focused.
fn line_field(
    t: &Theme,
    key: &str,
    value: &str,
    placeholder: &str,
    focused: bool,
    on_focus: Option<UiCommand>,
) -> El {
    let look = t.look(Part::Input, focused.then_some(PartState::Focused));
    let mut f = row()
        .key(key.to_owned())
        .w_full()
        .tall(34.0, &look)
        .px(11.0)
        .gap(0.0)
        .radius(8.0)
        .center_y()
        .fill(t.bg)
        .border(
            if focused { 1.5 } else { 1.0 },
            if focused {
                t.accent.alpha(0.75)
            } else {
                t.hairline_strong
            },
        )
        .wear(&look);
    if let Some(cmd) = on_focus {
        f = f.on_press(move |s: &mut UiState| s.host.command(cmd.clone()));
    }
    if value.is_empty() {
        if focused {
            f = f.child(caret_bar(t, 16.0));
        }
        f.child(
            text(placeholder.to_owned())
                .font(look.font(TextStyle::new(13.0, 400.0)))
                .color(t.dim)
                .pl(if focused { 2.0 } else { 0.0 })
                .nowrap(),
        )
    } else {
        f = f.child(
            text(value.to_owned())
                .font(look.font(TextStyle::new(13.0, 500.0)))
                .color(t.text)
                .ink(&look)
                .min_w(0.0)
                .truncate_head(),
        );
        if focused {
            f = f.child(caret_bar(t, 16.0));
        }
        f
    }
}

fn composer_modal(t: &Theme, c: &GitCommitComposer) -> El {
    let len = c.subject_len();
    let limit = GitCommitComposer::SUBJECT_LIMIT;
    let counter_tone = if len > limit {
        t.error
    } else if len > 50 {
        t.warning
    } else {
        t.dim
    };
    let title = if c.amend {
        "Amend last commit"
    } else {
        "Commit"
    };
    let header = row()
        .w_full()
        .gap(9.0)
        .center_y()
        .child(
            el().size(26.0, 26.0)
                .radius(7.0)
                .center()
                .fill(t.accent_soft)
                .child(icons::glyph("git-commit", 14.0, t.accent)),
        )
        .child(
            text(title)
                .key("git-composer-title")
                .font(TextStyle::new(15.0, 700.0))
                .color(t.text),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .key("git-composer-staged")
                .h(20.0)
                .px(8.0)
                .gap(5.0)
                .radius(10.0)
                .center_y()
                .fill(if c.staged_count > 0 {
                    t.success.alpha(0.14)
                } else {
                    t.warning.alpha(0.14)
                })
                .child(
                    text(if c.staged_count == 1 {
                        "1 file staged".to_owned()
                    } else {
                        format!("{} files staged", c.staged_count)
                    })
                    .font(TextStyle::new(11.0, 650.0))
                    .color(if c.staged_count > 0 {
                        t.success
                    } else {
                        t.warning
                    }),
                ),
        );
    let subject_label = row()
        .w_full()
        .center_y()
        .child(
            text("Subject")
                .font(TextStyle::new(11.0, 650.0))
                .color(t.muted),
        )
        .child(el().grow(1.0))
        .child(
            text(format!("{len}/{limit}"))
                .key("git-composer-counter")
                .font(TextStyle::new(10.5, 650.0).mono())
                .color(counter_tone),
        );
    let subject = line_field(
        t,
        "git-composer-subject",
        &c.subject,
        if c.amend {
            "Keep the previous message"
        } else {
            "Summarize the change in one line"
        },
        !c.focus_body,
        Some(git(GitWorkbenchCmd::ComposerFocusBody(false))),
    );
    let body = text_area(
        t,
        "git-composer-body",
        &c.body,
        "Why this change? (optional)",
        c.focus_body,
        110.0,
        Some(git(GitWorkbenchCmd::ComposerFocusBody(true))),
    );
    let amend = row()
        .key("git-composer-amend")
        .gap(8.0)
        .center_y()
        .press_scale(0.97)
        .label("Amend")
        .help("Amend the last commit")
        .help_keys([meta("a")])
        .on_press(|s: &mut UiState| s.host.command(git(GitWorkbenchCmd::ToggleAmend)))
        .child(toggle_switch(t, c.amend))
        .child(
            text("Amend")
                .font(TextStyle::new(12.0, 550.0))
                .color(t.text),
        );
    let can = c.can_submit();
    let look = t.look(Part::Button, None);
    let commit = row()
        .key("git-composer-commit")
        .tall(30.0, &look)
        .pl(12.0)
        .pr(6.0)
        .gap(8.0)
        .radius(8.0)
        .center_y()
        .fill(if can { t.accent } else { t.raised })
        .press_scale(0.96)
        .wear(&look)
        .label(title)
        .on_press(move |s: &mut UiState| {
            if can {
                s.host.command(git(GitWorkbenchCmd::CommitSubmit));
            }
        })
        .child(
            text(if c.amend { "Amend" } else { "Commit" })
                .font(look.font(TextStyle::new(12.5, 700.0)))
                .color(if can { t.on_accent } else { t.dim })
                .ink(&look),
        )
        .child(keycaps(t, "C-⏎", "git-composer-commit-keys"));
    let cancel = modal_cancel(t, "git-composer-cancel", git(GitWorkbenchCmd::CommitCancel));
    let card = frosted_card(t, "git-composer", 580.0)
        .padding(18.0)
        .gap(10.0)
        .child(header)
        .child(subject_label)
        .child(subject)
        .child(
            text("Body")
                .font(TextStyle::new(11.0, 650.0))
                .color(t.muted),
        )
        .child(body)
        .child(
            row()
                .w_full()
                .pt(4.0)
                .gap(10.0)
                .center_y()
                .child(amend)
                .child(el().grow(1.0))
                .child(cancel)
                .child(commit),
        );
    modal_scrim(t, "git-composer-scrim", None)
        .pt(90.0)
        .child(card)
}

/// A multi-line text field: its text in mono (or a placeholder) with an amber caret glyph at
/// the end while focused.
fn text_area(
    t: &Theme,
    key: &str,
    value: &str,
    placeholder: &str,
    focused: bool,
    min_h: f32,
    on_focus: Option<UiCommand>,
) -> El {
    let look = t.look(Part::Input, focused.then_some(PartState::Focused));
    let content = if value.is_empty() && !focused {
        text(placeholder.to_owned())
            .font(look.font(TextStyle::new(12.5, 400.0)))
            .color(t.dim)
    } else {
        let shown = if focused {
            format!("{value}▏")
        } else {
            value.to_owned()
        };
        let caret_at = value.len();
        let mut e = text(shown)
            .font(look.font(TextStyle::new(12.5, 450.0).mono()))
            .color(t.text)
            .ink(&look)
            .wrap()
            .w_full();
        if focused {
            e = e.spans(vec![
                Span::new(caret_at, caret_at + '▏'.len_utf8())
                    .color(t.caret)
                    .weight(800.0),
            ]);
        }
        e
    };
    let mut area = col()
        .key(key.to_owned())
        .w_full()
        .min_h(min_h)
        .padding(11.0)
        .radius(8.0)
        .fill(t.bg)
        .border(
            if focused { 1.5 } else { 1.0 },
            if focused {
                t.accent.alpha(0.75)
            } else {
                t.hairline_strong
            },
        )
        .wear(&look);
    if let Some(cmd) = on_focus {
        area = area.on_press(move |s: &mut UiState| s.host.command(cmd.clone()));
    }
    area.child(content)
}

/// How a composer's main action looks.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ActionLook {
    /// It may not run yet: raised and dim, presses do nothing.
    Disabled,
    /// Filled with the tone.
    Solid(Color),
    /// A tint of the tone, with the tone for its label.
    Tinted(Color),
}

impl ActionLook {
    /// `look` when `enabled`, [`Self::Disabled`] otherwise.
    fn when(enabled: bool, look: Self) -> Self {
        if enabled { look } else { Self::Disabled }
    }
}

/// A composer's main action: its label and keycaps, dimmed while it may not run.
fn modal_action(
    t: &Theme,
    key: &str,
    label: &str,
    keys: &str,
    look: ActionLook,
    cmd: UiCommand,
) -> El {
    let enabled = look != ActionLook::Disabled;
    let (fill, border, fg) = match look {
        ActionLook::Disabled => (t.raised, t.hairline_strong, t.dim),
        ActionLook::Solid(tone) => (tone, tone, t.on_accent),
        ActionLook::Tinted(tone) => (tone.alpha(0.18), tone.alpha(0.55), tone),
    };
    let wear = t.look(Part::Button, None);
    row()
        .key(key.to_owned())
        .tall(30.0, &wear)
        .pl(12.0)
        .pr(6.0)
        .gap(8.0)
        .radius(8.0)
        .center_y()
        .shrink_by(0.0)
        .fill(fill)
        .border(1.0, border)
        .press_scale(0.96)
        .wear(&wear)
        .label(label.to_owned())
        .on_press(move |s: &mut UiState| {
            if enabled {
                s.host.command(cmd.clone());
            }
        })
        .child(
            text(label.to_owned())
                .font(wear.font(TextStyle::new(12.5, 700.0)))
                .color(fg)
                .ink(&wear)
                .nowrap(),
        )
        .child(keycaps(t, keys, &format!("{key}-keys")))
}

/// A composer's Cancel button with its `esc` keycap.
fn modal_cancel(t: &Theme, key: &str, cmd: UiCommand) -> El {
    let look = t.look(Part::Button, None);
    row()
        .key(key.to_owned())
        .tall(30.0, &look)
        .pl(12.0)
        .pr(6.0)
        .gap(8.0)
        .radius(8.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.raised)
        .border(1.0, t.hairline_strong)
        .press_scale(0.96)
        .wear(&look)
        .label("Cancel")
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(
            text("Cancel")
                .font(look.font(TextStyle::new(12.5, 600.0)))
                .color(t.text)
                .ink(&look),
        )
        .child(keycap(t, "esc"))
}

/// A field label over a composer input, with an optional keycap hint at the right.
fn field_label(t: &Theme, label: &'static str, hint: Option<&'static str>) -> El {
    let mut r = row()
        .w_full()
        .center_y()
        .child(text(label).font(TextStyle::new(11.0, 650.0)).color(t.muted));
    if let Some(h) = hint {
        r = r
            .child(el().grow(1.0))
            .child(text(h).font(TextStyle::new(10.5, 500.0)).color(t.dim));
    }
    r
}

/// The new pull/merge request composer: title, base branch, description, draft toggle.
fn create_review_modal(t: &Theme, g: &GitWorkbenchView, c: &GitCreateReviewComposer) -> El {
    let field = c.focus_field.min(GitCreateReviewComposer::FIELDS - 1);
    let head = if g.branch.is_empty() {
        "HEAD".to_owned()
    } else {
        g.branch.clone()
    };
    let base_shown = if c.base.trim().is_empty() {
        "default branch".to_owned()
    } else {
        c.base.trim().to_owned()
    };
    let header = row()
        .w_full()
        .gap(9.0)
        .center_y()
        .child(
            el().size(26.0, 26.0)
                .radius(7.0)
                .center()
                .shrink_by(0.0)
                .fill(t.accent_soft)
                .child(icons::glyph("git-pull-request", 14.0, t.accent)),
        )
        .child(
            text(format!("New {}", g.review_noun_singular()))
                .key("git-create-review-heading")
                .font(TextStyle::new(15.0, 700.0))
                .color(t.text)
                .shrink_by(0.0)
                .nowrap(),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .key("git-create-review-flow")
                .gap(5.0)
                .center_y()
                .min_w(0.0)
                .child(branch_chip(
                    t,
                    "git-create-review-head".to_owned(),
                    &head,
                    t.accent,
                ))
                .child(
                    text("→")
                        .font(TextStyle::new(12.0, 600.0))
                        .color(t.dim)
                        .shrink_by(0.0),
                )
                .child(branch_chip(
                    t,
                    "git-create-review-into".to_owned(),
                    &base_shown,
                    t.muted,
                )),
        );
    let focus = |f: u8| Some(git(GitWorkbenchCmd::CreateReviewFocus(f)));
    let title = line_field(
        t,
        "git-create-review-title",
        &c.title,
        "Summarize the change in one line",
        field == GitCreateReviewComposer::FIELD_TITLE,
        focus(GitCreateReviewComposer::FIELD_TITLE),
    );
    let base = line_field(
        t,
        "git-create-review-base",
        &c.base,
        "main (empty uses the forge's default)",
        field == GitCreateReviewComposer::FIELD_BASE,
        focus(GitCreateReviewComposer::FIELD_BASE),
    );
    let body = text_area(
        t,
        "git-create-review-body",
        &c.body,
        "What changes, and why? (optional)",
        field == GitCreateReviewComposer::FIELD_BODY,
        120.0,
        focus(GitCreateReviewComposer::FIELD_BODY),
    );
    let draft = row()
        .key("git-create-review-draft")
        .gap(8.0)
        .center_y()
        .press_scale(0.97)
        .label("Draft")
        .help("Open it as a draft")
        .help_keys([meta("d")])
        .on_press(|s: &mut UiState| {
            s.host
                .command(git(GitWorkbenchCmd::CreateReviewToggleDraft))
        })
        .child(toggle_switch(t, c.draft))
        .child(
            text("Draft")
                .font(TextStyle::new(12.0, 550.0))
                .color(t.text),
        );
    let create = modal_action(
        t,
        "git-create-review-submit",
        if c.draft { "Create draft" } else { "Create" },
        "C-⏎",
        ActionLook::when(c.can_submit(), ActionLook::Solid(t.accent)),
        git(GitWorkbenchCmd::CreateReviewSubmit),
    );
    let card = frosted_card(t, "git-create-review", 600.0)
        .padding(18.0)
        .gap(10.0)
        .child(header)
        .child(field_label(t, "Title", Some("TAB next field")))
        .child(title)
        .child(field_label(t, "Base branch", None))
        .child(base)
        .child(field_label(t, "Description", None))
        .child(body)
        .child(
            row()
                .w_full()
                .pt(4.0)
                .gap(10.0)
                .center_y()
                .child(draft)
                .child(el().grow(1.0))
                .child(modal_cancel(
                    t,
                    "git-create-review-cancel",
                    git(GitWorkbenchCmd::CreateReviewCancel),
                ))
                .child(create),
        );
    modal_scrim(t, "git-create-review-scrim", None)
        .pt(80.0)
        .child(card)
}

/// The verdict composer: a segmented Approve / Request changes / Comment control over the
/// review's body.
fn submit_review_modal(t: &Theme, g: &GitWorkbenchView, c: &GitSubmitReviewComposer) -> El {
    let number = c.number;
    let tone = verdict_tone(t, &c.verdict);
    let title = g
        .reviews
        .iter()
        .find(|r| r.number == number)
        .map(|r| r.title.clone())
        .unwrap_or_default();
    let header = row()
        .w_full()
        .gap(9.0)
        .center_y()
        .child(
            el().size(26.0, 26.0)
                .radius(7.0)
                .center()
                .shrink_by(0.0)
                .fill(tone.alpha(0.16))
                .child(icons::glyph("pencil", 14.0, tone)),
        )
        .child(
            text(format!("Review #{number}"))
                .key("git-submit-review-heading")
                .font(TextStyle::new(15.0, 700.0))
                .color(t.text)
                .shrink_by(0.0)
                .nowrap(),
        )
        .child(
            text(title)
                .font(TextStyle::new(12.5, 450.0))
                .color(t.muted)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    let mut verdicts = row()
        .key("git-verdicts")
        .w_full()
        .gap(2.0)
        .padding(2.0)
        .radius(9.0)
        .fill(t.raised);
    for (v, label) in GitSubmitReviewComposer::VERDICTS {
        let on = c.verdict == v;
        let vt = verdict_tone(t, v);
        let (icon, keys) = match v {
            GitSubmitReviewComposer::APPROVE => ("check", "a"),
            GitSubmitReviewComposer::REQUEST_CHANGES => ("alert", "r"),
            _ => ("message-square", "c"),
        };
        verdicts = verdicts.child(motion::quick(
            row()
                .key(format!("git-verdict-{}", v.replace('_', "-")))
                .grow(1.0)
                .w(0.0)
                .h(30.0)
                .gap(6.0)
                .radius(7.0)
                .center()
                .fill(if on {
                    vt.alpha(0.16)
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    1.0,
                    if on {
                        vt.alpha(0.5)
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .hover_fill(if on { vt.alpha(0.16) } else { t.float })
                .press_scale(0.97)
                .label(label)
                .help(label)
                .help_keys([meta(keys)])
                .on_press(move |s: &mut UiState| {
                    s.host
                        .command(git(GitWorkbenchCmd::SubmitReviewVerdict(v.to_owned())));
                })
                .child(icons::glyph(icon, 13.0, if on { vt } else { t.dim }))
                .child(
                    text(label)
                        .font(TextStyle::new(12.0, if on { 650.0 } else { 520.0 }))
                        .color(if on { vt } else { t.muted })
                        .nowrap(),
                ),
        ));
    }
    let placeholder = match c.verdict.as_str() {
        GitSubmitReviewComposer::APPROVE => "Looks good to me (optional)",
        GitSubmitReviewComposer::REQUEST_CHANGES => "What needs to change?",
        _ => "Leave a comment",
    };
    let body = text_area(
        t,
        "git-submit-review-body",
        &c.body,
        placeholder,
        true,
        120.0,
        None,
    );
    let submit = modal_action(
        t,
        "git-submit-review-submit",
        c.verdict_label(),
        "C-⏎",
        ActionLook::when(c.can_submit(), ActionLook::Tinted(tone)),
        git(GitWorkbenchCmd::SubmitReviewSubmit),
    );
    let card = frosted_card(t, "git-submit-review", 580.0)
        .padding(18.0)
        .gap(10.0)
        .border(1.0, tone.alpha(0.45))
        .child(header)
        .child(verdicts)
        .child(field_label(
            t,
            if c.verdict == GitSubmitReviewComposer::APPROVE {
                "Comment (optional)"
            } else {
                "Comment"
            },
            None,
        ))
        .child(body)
        .child(
            row()
                .w_full()
                .pt(4.0)
                .gap(10.0)
                .center_y()
                .child(key_pair(t, "TAB", "verdict", "git-submit-review-tab"))
                .child(el().grow(1.0))
                .child(modal_cancel(
                    t,
                    "git-submit-review-cancel",
                    git(GitWorkbenchCmd::SubmitReviewCancel),
                ))
                .child(submit),
        );
    modal_scrim(t, "git-submit-review-scrim", None)
        .pt(100.0)
        .child(card)
}

/// A pill switch.
pub(crate) fn toggle_switch(t: &Theme, on: bool) -> El {
    let knob = el()
        .size(14.0, 14.0)
        .radius(7.0)
        .fill(if on { t.on_accent } else { t.muted })
        .shadow(0.0, 2.0, t.shadow);
    let track = row()
        .w(30.0)
        .h(18.0)
        .px(2.0)
        .radius(9.0)
        .center_y()
        .shrink_by(0.0)
        .fill(if on { t.accent } else { t.float })
        .border(1.0, if on { t.accent } else { t.hairline_strong });
    motion::quick(if on {
        track.justify_end().child(knob)
    } else {
        track.child(knob)
    })
}

/// The least room the question before a discard takes.
const DISCARD_ROOM: (f32, f32) = (524.0, 380.0);
const DISCARD_W: f32 = 500.0;
/// How far below the top of the workbench it hangs.
const DISCARD_TOP: f32 = 120.0;
/// Where its text scrolls when it is long, and all of that text.
pub(crate) const DISCARD_LINES: &str = "git-prompt-lines";
pub(crate) const DISCARD_TEXT: &str = "git-prompt-text";

/// The question before a discard. It lies over the window and its notices, because Enter says
/// yes to it. It hangs in the workbench, `room`, where that is large enough.
pub(crate) fn discard_question(
    s: &UiState,
    room: Option<[f32; 4]>,
    window: (f32, f32),
) -> Option<El> {
    let prompt = s.host.git_workbench()?.prompt.as_ref();
    let p = prompt.filter(|p| is_discard(p))?;
    let t = &s.plain_theme();
    let more = consent::has_more(s, consent::Kind::Discard);
    let roomy = room.filter(|[_, y, w, h]| {
        *w >= DISCARD_ROOM.0 && *h >= DISCARD_ROOM.1 && y + h <= window.1 + 0.5
    });
    if let Some([x, y, w, h]) = roomy {
        let size = (DISCARD_W, h - DISCARD_TOP - 12.0);
        let card = discard_card(t, p, size, more);
        let scrim = discard_scrim(t).absolute(x, y).w(w).h(h);
        return Some(scrim.pt(DISCARD_TOP).child(card));
    }
    let size = ((window.0 - 24.0).min(DISCARD_W), window.1 - 24.0);
    let card = discard_card(t, p, size, more).mt(12.0);
    Some(discard_scrim(t).child(card))
}

const fn is_discard(p: &GitPromptState) -> bool {
    matches!(p.kind, GitPromptKind::ConfirmDiscard { .. })
}

fn discard_scrim(t: &Theme) -> El {
    let cancel = Some(git(GitWorkbenchCmd::PromptCancel));
    modal_scrim(t, "git-prompt-scrim", cancel)
}

/// Asks before changes are lost. `t` is the plain theme, so no style hides the choices.
fn discard_card(t: &Theme, p: &GitPromptState, (width, height): (f32, f32), more: bool) -> El {
    let what = match &p.kind {
        GitPromptKind::ConfirmDiscard {
            label,
            is_hunk: true,
        } => format!("Discard this hunk of {}?", consent::spelled_name(label)),
        GitPromptKind::ConfirmDiscard { label, .. } => {
            format!("Discard all changes to {}?", consent::spelled_name(label))
        }
        _ => String::new(),
    };
    let title = text(what)
        .key("git-prompt-title")
        .font(TextStyle::new(14.5, 700.0))
        .color(t.text)
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .wrap_anywhere();
    let title = row()
        .w_full()
        .min_w(0.0)
        .gap(9.0)
        .center_y()
        .child(icons::glyph("undo", 16.0, t.error))
        .child(title);
    let words = text("The working tree copy is lost. This cannot be undone.")
        .font(TextStyle::new(12.0, 400.0))
        .color(t.muted)
        .wrap();
    let says = col()
        .key(DISCARD_TEXT)
        .w_full()
        .min_w(0.0)
        .shrink_by(0.0)
        .gap(10.0)
        .child(title)
        .child(words);
    let card = frosted_card(t, "git-prompt", width)
        .max_h(height.max(0.0))
        .padding(18.0)
        .gap(10.0)
        .border(1.0, t.error.alpha(0.55))
        .child(crate::overlay::reading(0.0).key(DISCARD_LINES).child(says))
        .children(crate::overlay::read_on(t, more, "discard"));
    card.child(
        row()
            .w_full()
            .shrink_by(0.0)
            .pt(4.0)
            .gap(10.0)
            .justify_end()
            .child(small_button(
                t,
                "git-prompt-cancel".to_owned(),
                "Keep",
                Some("n"),
                ButtonTone::Quiet,
                git(GitWorkbenchCmd::PromptCancel),
            ))
            .child(small_button(
                t,
                "git-prompt-confirm".to_owned(),
                "Discard",
                Some("y"),
                ButtonTone::Danger,
                git(GitWorkbenchCmd::ConfirmDiscard),
            )),
    )
}

fn prompt_modal(t: &Theme, p: &GitPromptState) -> El {
    let (icon, title, placeholder, action) = match p.kind {
        GitPromptKind::NewBranch => (
            "git-branch",
            "New branch",
            "feature/name",
            "Create & check out",
        ),
        _ => ("archive", "Stash changes", "Message (optional)", "Stash"),
    };
    let card = frosted_card(t, "git-prompt", 500.0)
        .padding(18.0)
        .gap(10.0)
        .child(
            row()
                .gap(9.0)
                .center_y()
                .child(icons::glyph(icon, 15.0, t.accent))
                .child(
                    text(title)
                        .key("git-prompt-title")
                        .font(TextStyle::new(14.5, 700.0))
                        .color(t.text),
                ),
        )
        .child(line_field(
            t,
            "git-prompt-input",
            &p.input,
            placeholder,
            true,
            None,
        ))
        .child(
            row()
                .w_full()
                .pt(4.0)
                .gap(10.0)
                .justify_end()
                .child(small_button(
                    t,
                    "git-prompt-cancel".to_owned(),
                    "Cancel",
                    Some("esc"),
                    ButtonTone::Quiet,
                    git(GitWorkbenchCmd::PromptCancel),
                ))
                .child(small_button(
                    t,
                    "git-prompt-confirm".to_owned(),
                    action,
                    Some("⏎"),
                    ButtonTone::Accent,
                    git(GitWorkbenchCmd::PromptSubmit),
                )),
        );
    modal_scrim(
        t,
        "git-prompt-scrim",
        Some(git(GitWorkbenchCmd::PromptCancel)),
    )
    .pt(120.0)
    .child(card)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: char) -> KeyInput {
        KeyInput::char(c)
    }

    fn view() -> GitWorkbenchView {
        GitWorkbenchView {
            status_items: vec![
                GitStatusItem {
                    path: "src/lib.rs".into(),
                    status: "M".into(),
                    section: GitSectionKind::Staged,
                    ..GitStatusItem::default()
                },
                GitStatusItem {
                    path: "README.md".into(),
                    status: "M".into(),
                    section: GitSectionKind::Unstaged,
                    ..GitStatusItem::default()
                },
            ],
            diff_hunks: vec![
                GitDiffHunkView {
                    index: 0,
                    ..GitDiffHunkView::default()
                },
                GitDiffHunkView {
                    index: 1,
                    ..GitDiffHunkView::default()
                },
            ],
            branches: vec![
                GitBranchView {
                    name: "main".into(),
                    is_current: true,
                    ..GitBranchView::default()
                },
                GitBranchView {
                    name: "feature".into(),
                    ..GitBranchView::default()
                },
            ],
            ..GitWorkbenchView::default()
        }
    }

    fn cmd(g: &GitWorkbenchView, k: KeyInput) -> Option<GitWorkbenchCmd> {
        match git_key(g, k) {
            Some(UiCommand::Git(c)) => Some(c),
            _ => None,
        }
    }

    #[test]
    fn list_keys_stage_move_and_switch_tabs() {
        let g = view();
        assert_eq!(cmd(&g, key('j')), Some(GitWorkbenchCmd::Move(1)));
        assert_eq!(cmd(&g, key('k')), Some(GitWorkbenchCmd::Move(-1)));
        assert_eq!(cmd(&g, key('s')), Some(GitWorkbenchCmd::StageSelected));
        assert_eq!(cmd(&g, key('u')), Some(GitWorkbenchCmd::UnstageSelected));
        assert_eq!(cmd(&g, key('S')), Some(GitWorkbenchCmd::StageAll));
        assert_eq!(cmd(&g, key('x')), Some(GitWorkbenchCmd::RequestDiscard));
        assert_eq!(cmd(&g, key('G')), Some(GitWorkbenchCmd::SelectIndex(1)));
        // The selected file is staged: space unstages it.
        assert_eq!(cmd(&g, key(' ')), Some(GitWorkbenchCmd::UnstageSelected));
        assert_eq!(
            cmd(&g, key('3')),
            Some(GitWorkbenchCmd::SwitchTab(GitWorkbenchTab::Branches))
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Tab)),
            Some(GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff))
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Escape)),
            Some(GitWorkbenchCmd::Close)
        );
        assert_eq!(cmd(&g, key('P')), Some(GitWorkbenchCmd::Push));
        assert_eq!(cmd(&g, key('F')), Some(GitWorkbenchCmd::Pull));
        assert_eq!(cmd(&g, key('f')), Some(GitWorkbenchCmd::Fetch));
        assert_eq!(cmd(&g, key('Q')), None, "unbound keys are not claimed");
        assert_eq!(cmd(&g, KeyInput::ctrl('s')), None, "chords pass through");
    }

    #[test]
    fn diff_focus_moves_and_stages_hunks() {
        let mut g = view();
        g.focus = GitWorkbenchFocus::Diff;
        assert_eq!(cmd(&g, key('j')), Some(GitWorkbenchCmd::SelectHunk(1)));
        g.selected_hunk = 1;
        assert_eq!(cmd(&g, key('j')), Some(GitWorkbenchCmd::SelectHunk(1)));
        assert_eq!(cmd(&g, key('k')), Some(GitWorkbenchCmd::SelectHunk(0)));
        assert_eq!(cmd(&g, key('s')), Some(GitWorkbenchCmd::StageHunk(1)));
        assert_eq!(
            cmd(&g, key('x')),
            Some(GitWorkbenchCmd::RequestDiscardHunk(1))
        );
        assert_eq!(cmd(&g, key('u')), None, "a working-tree hunk is not staged");
        g.diff_staged = true;
        assert_eq!(cmd(&g, key('u')), Some(GitWorkbenchCmd::UnstageHunk(1)));
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Escape)),
            Some(GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::List)),
            "escape steps back to the list before closing"
        );
    }

    #[test]
    fn branch_and_stash_keys_name_the_selection() {
        let mut g = view();
        g.tab = GitWorkbenchTab::Branches;
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Enter)),
            None,
            "already current"
        );
        g.selected_index = 1;
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Enter)),
            Some(GitWorkbenchCmd::CheckoutBranch("feature".into()))
        );
        assert_eq!(
            cmd(&g, key('d')),
            Some(GitWorkbenchCmd::DeleteBranch("feature".into()))
        );
        g.tab = GitWorkbenchTab::Stashes;
        g.selected_index = 0;
        assert_eq!(cmd(&g, key('a')), None, "no stash to apply");
        g.stashes = vec![GitStashView {
            index: 0,
            selector: "stash@{0}".into(),
            ..GitStashView::default()
        }];
        assert_eq!(cmd(&g, key('a')), Some(GitWorkbenchCmd::StashApply(0)));
        assert_eq!(cmd(&g, key('p')), Some(GitWorkbenchCmd::StashPop(0)));
        assert_eq!(cmd(&g, key('d')), Some(GitWorkbenchCmd::StashDrop(0)));
    }

    #[test]
    fn composer_and_prompts_take_typing() {
        let mut g = view();
        g.composer = Some(GitCommitComposer {
            subject: "Fix".into(),
            ..GitCommitComposer::default()
        });
        assert_eq!(
            cmd(&g, key('s')),
            Some(GitWorkbenchCmd::ComposerSubject("Fixs".into())),
            "letters type instead of staging"
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Backspace)),
            Some(GitWorkbenchCmd::ComposerSubject("Fi".into()))
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Enter)),
            Some(GitWorkbenchCmd::ComposerFocusBody(true))
        );
        let mut ctrl_enter = KeyInput::new(LogicalKey::Enter);
        ctrl_enter.ctrl = true;
        assert_eq!(cmd(&g, ctrl_enter), Some(GitWorkbenchCmd::CommitSubmit));
        let mut amend = key('a');
        amend.alt = true;
        assert_eq!(cmd(&g, amend), Some(GitWorkbenchCmd::ToggleAmend));
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Escape)),
            Some(GitWorkbenchCmd::CommitCancel)
        );
        if let Some(c) = &mut g.composer {
            c.focus_body = true;
            c.body = "line".into();
        }
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Enter)),
            Some(GitWorkbenchCmd::ComposerBody("line\n".into()))
        );

        g.composer = None;
        g.prompt = Some(GitPromptState {
            kind: GitPromptKind::NewBranch,
            input: "my".into(),
        });
        assert_eq!(
            cmd(&g, key(' ')),
            Some(GitWorkbenchCmd::PromptInput("my-".into())),
            "branch names never hold spaces"
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Enter)),
            Some(GitWorkbenchCmd::PromptSubmit)
        );
        g.prompt = Some(GitPromptState {
            kind: GitPromptKind::ConfirmDiscard {
                label: "a.rs".into(),
                is_hunk: false,
            },
            input: String::new(),
        });
        assert_eq!(cmd(&g, key('y')), Some(GitWorkbenchCmd::ConfirmDiscard));
        assert_eq!(cmd(&g, key('n')), Some(GitWorkbenchCmd::PromptCancel));
        assert_eq!(cmd(&g, key('s')), None);
    }

    fn dark() -> Theme {
        Theme::from_palette(&crate::theme::ThemePalette::dark())
    }

    fn diff_line(kind: GitDiffLineKind, text: &str) -> GitDiffLine {
        GitDiffLine {
            kind,
            text: text.to_owned(),
            ..GitDiffLine::default()
        }
    }

    fn ranges(spans: &[Span]) -> Vec<(u32, u32)> {
        spans.iter().map(|s| (s.start, s.end)).collect()
    }

    #[test]
    // One changed word is a one-range list, not a range to expand.
    #[allow(clippy::single_range_in_vec_init)]
    fn diff_line_spans_layer_syntax_colors_under_changed_word_boxes() {
        use zeile_display::DisplayFace;
        let t = dark();
        let mut line = diff_line(GitDiffLineKind::Added, "let total = 42;");
        line.runs = vec![(0..3, DisplayFace::Keyword), (12..14, DisplayFace::Number)];
        // `total = 4`: plain text, then half of the number, boxed.
        line.emphasis = vec![4..13];
        let spans = diff_line_spans(&t, &line, 13.0);
        assert_eq!(
            ranges(&spans),
            vec![(0, 3), (4, 12), (12, 13), (13, 14)],
            "cut at every syntax and emphasis edge, never overlapping"
        );
        assert_eq!(spans[0].color, Some(t.keyword));
        assert_eq!(
            spans[0].bg, None,
            "unchanged tokens keep a clean background"
        );
        let boxed = emphasis_bg(&t, GitDiffLineKind::Added);
        assert_eq!(spans[1].bg, boxed, "changed plain text is boxed");
        assert_eq!(spans[1].color, Some(t.text));
        assert_eq!(
            (spans[2].color, spans[2].bg),
            (Some(t.number), boxed),
            "a changed token keeps its syntax color on the box"
        );
        assert_eq!((spans[3].color, spans[3].bg), (Some(t.number), None));

        let mut removed = diff_line(GitDiffLineKind::Removed, "old");
        removed.emphasis = vec![0..3];
        let spans = diff_line_spans(&t, &removed, 13.0);
        assert_eq!(spans[0].bg, emphasis_bg(&t, GitDiffLineKind::Removed));
        assert_ne!(
            spans[0].bg, boxed,
            "removed words box in red, added in green"
        );

        // Context lines keep syntax colors but never box words; header notes stay plain.
        let mut context = diff_line(GitDiffLineKind::Context, "fn main()");
        context.runs = vec![(0..2, DisplayFace::Keyword)];
        context.emphasis = vec![0..9];
        let spans = diff_line_spans(&t, &context, 13.0);
        assert_eq!(ranges(&spans), vec![(0, 2)]);
        assert_eq!(spans[0].bg, None);
        let mut header = diff_line(GitDiffLineKind::Header, "\\ No newline at end of file");
        header.runs = vec![(0..4, DisplayFace::Keyword)];
        assert!(diff_line_spans(&t, &header, 13.0).is_empty());
    }

    #[test]
    // One changed word is a one-range list, not a range to expand.
    #[allow(clippy::single_range_in_vec_init)]
    fn diff_line_spans_clamp_malformed_ranges_and_follow_tabs() {
        use zeile_display::DisplayFace;
        let t = dark();
        // `é` is bytes 1..3 and `→` is bytes 7..10: ranges inside them widen to the char.
        let mut line = diff_line(GitDiffLineKind::Added, "héllo\t→x");
        let inverted = std::ops::Range { start: 6, end: 2 };
        line.runs = vec![
            (2..3, DisplayFace::String),
            (inverted, DisplayFace::Keyword),
            (100..200, DisplayFace::Number),
            (8..9, DisplayFace::Operator),
        ];
        line.emphasis = vec![0..1000];
        let spans = diff_line_spans(&t, &line, 13.0);
        let drawn = line.text.replace('\t', TAB_SPACES);
        for s in &spans {
            assert!(s.start < s.end, "{s:?}");
            assert!(drawn.is_char_boundary(s.start as usize), "{s:?}");
            assert!(drawn.is_char_boundary(s.end as usize), "{s:?}");
            assert!(s.end as usize <= drawn.len(), "{s:?}");
        }
        assert!(
            spans
                .iter()
                .any(|s| s.color == Some(t.string) && (s.start, s.end) == (1, 3)),
            "a range inside `é` covers the whole char: {spans:?}"
        );
        // The tab at byte 6 draws as four spaces, so `→` (7..10) draws at 10..13.
        assert!(
            spans
                .iter()
                .any(|s| s.color == Some(t.operator) && (s.start, s.end) == (10, 13)),
            "offsets after a tab shift by three: {spans:?}"
        );
        assert_eq!(spans.last().map(|s| s.end as usize), Some(drawn.len()));
        assert!(
            spans.iter().all(|s| s.bg.is_some()),
            "the whole line changed"
        );

        assert!(diff_line_spans(&t, &diff_line(GitDiffLineKind::Added, ""), 13.0).is_empty());
        assert_eq!(drawn_offset(&[0, 5], 0), 0);
        assert_eq!(drawn_offset(&[0, 5], 1), 4);
        assert_eq!(drawn_offset(&[0, 5], 6), 12);
    }

    fn review(number: u64, title: &str) -> GitReviewSummaryView {
        GitReviewSummaryView {
            number,
            title: title.to_owned(),
            author: "ada".into(),
            head_branch: format!("feature-{number}"),
            base_branch: "main".into(),
            ..GitReviewSummaryView::default()
        }
    }

    fn reviews_view() -> GitWorkbenchView {
        GitWorkbenchView {
            tab: GitWorkbenchTab::Reviews,
            forge_ready: true,
            forge_label: "GitHub (gh)".into(),
            forge_review_noun: "Pull Requests".into(),
            reviews: vec![
                GitReviewSummaryView {
                    checks: "fail".into(),
                    review_requested: true,
                    ..review(7, "Fix the parser")
                },
                GitReviewSummaryView {
                    is_mine: true,
                    checks: "pass".into(),
                    review_decision: "approved".into(),
                    ..review(42, "Add the Reviews tab")
                },
            ],
            ..GitWorkbenchView::default()
        }
    }

    #[test]
    fn review_filters_select_from_the_filtered_list() {
        let mut g = reviews_view();
        assert_eq!(g.list_len(), 2);
        assert_eq!(g.selected_review().map(|r| r.number), Some(7));
        g.review_filter = GitReviewFilter::Mine;
        assert_eq!(g.list_len(), 1);
        assert_eq!(
            g.selected_review().map(|r| r.number),
            Some(42),
            "row 0 of the filtered list"
        );
        g.review_filter = GitReviewFilter::CiFailed;
        assert_eq!(g.selected_review().map(|r| r.number), Some(7));
        g.review_filter = GitReviewFilter::ToReview;
        assert_eq!(g.list_len(), 1);
        assert_eq!(GitReviewFilter::All.cycle(-1), GitReviewFilter::CiFailed);
        assert_eq!(GitReviewFilter::CiFailed.cycle(1), GitReviewFilter::All);
        assert_eq!(g.review_noun_singular(), "Pull Request");
        g.forge_review_noun = String::new();
        assert_eq!(g.reviews_title(), "Reviews");
        assert_eq!(g.review_noun_singular(), "Review");
        g.tab = GitWorkbenchTab::Log;
        assert_eq!(
            g.selected_review(),
            None,
            "only the Reviews tab selects reviews"
        );
    }

    #[test]
    fn review_keys_act_on_the_selected_review() {
        let mut g = reviews_view();
        g.selected_index = 1;
        assert_eq!(cmd(&g, key('a')), Some(GitWorkbenchCmd::ApproveReview(42)));
        assert_eq!(cmd(&g, key('o')), Some(GitWorkbenchCmd::CheckoutReview(42)));
        assert_eq!(
            cmd(&g, key('M')),
            Some(GitWorkbenchCmd::MergeReview {
                number: 42,
                squash: false
            })
        );
        assert_eq!(
            cmd(&g, key('r')),
            Some(GitWorkbenchCmd::OpenSubmitReview {
                number: 42,
                verdict: "comment".into()
            })
        );
        assert_eq!(cmd(&g, key('n')), Some(GitWorkbenchCmd::OpenCreateReview));
        assert_eq!(cmd(&g, key('R')), Some(GitWorkbenchCmd::RefreshReviews));
        assert_eq!(
            cmd(&g, key(']')),
            Some(GitWorkbenchCmd::SetReviewFilter(GitReviewFilter::Mine))
        );
        assert_eq!(
            cmd(&g, key('[')),
            Some(GitWorkbenchCmd::SetReviewFilter(GitReviewFilter::CiFailed))
        );
        assert_eq!(cmd(&g, key('j')), Some(GitWorkbenchCmd::Move(1)));
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Enter)),
            Some(GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff))
        );
        assert_eq!(
            cmd(&g, key('s')),
            None,
            "nothing to stage on the Reviews tab"
        );

        g.forge_ready = false;
        assert_eq!(cmd(&g, key('n')), None, "no forge, no new review");
        g.reviews.clear();
        g.selected_index = 0;
        assert_eq!(cmd(&g, key('a')), None, "no review selected");
        assert_eq!(cmd(&g, key('R')), Some(GitWorkbenchCmd::RefreshReviews));

        let status = view();
        assert_eq!(
            cmd(&status, key('5')),
            Some(GitWorkbenchCmd::SwitchTab(GitWorkbenchTab::Reviews))
        );
        assert_eq!(
            cmd(&status, key('r')),
            Some(GitWorkbenchCmd::Refresh),
            "other tabs keep r for refresh"
        );
    }

    #[test]
    fn review_composers_own_typing_and_ime() {
        let mut g = reviews_view();
        g.create_review = Some(GitCreateReviewComposer {
            title: "Fix".into(),
            ..GitCreateReviewComposer::default()
        });
        assert_eq!(
            cmd(&g, key('a')),
            Some(GitWorkbenchCmd::CreateReviewTitle("Fixa".into())),
            "letters type instead of approving"
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Tab)),
            Some(GitWorkbenchCmd::CreateReviewFocus(1))
        );
        let mut back_tab = KeyInput::new(LogicalKey::Tab);
        back_tab.shift = true;
        assert_eq!(
            cmd(&g, back_tab),
            Some(GitWorkbenchCmd::CreateReviewFocus(2)),
            "shift-tab wraps back to the body"
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Enter)),
            Some(GitWorkbenchCmd::CreateReviewFocus(1)),
            "enter in the title moves on"
        );
        let mut draft = key('d');
        draft.alt = true;
        assert_eq!(
            cmd(&g, draft),
            Some(GitWorkbenchCmd::CreateReviewToggleDraft)
        );
        let mut ctrl_enter = KeyInput::new(LogicalKey::Enter);
        ctrl_enter.ctrl = true;
        assert_eq!(
            cmd(&g, ctrl_enter),
            Some(GitWorkbenchCmd::CreateReviewSubmit)
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Escape)),
            Some(GitWorkbenchCmd::CreateReviewCancel)
        );
        assert_eq!(
            text_cmd(&g, "é\nx"),
            Some(GitWorkbenchCmd::CreateReviewTitle("Fixé x".into())),
            "the title stays one line"
        );
        if let Some(c) = &mut g.create_review {
            c.focus_field = GitCreateReviewComposer::FIELD_BASE;
            c.base = "rel".into();
        }
        assert_eq!(
            cmd(&g, key(' ')),
            Some(GitWorkbenchCmd::CreateReviewBase("rel-".into())),
            "branch names never hold spaces"
        );
        assert_eq!(
            text_cmd(&g, "ease 1"),
            Some(GitWorkbenchCmd::CreateReviewBase("release-1".into()))
        );
        if let Some(c) = &mut g.create_review {
            c.focus_field = GitCreateReviewComposer::FIELD_BODY;
            c.body = "Why".into();
        }
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Enter)),
            Some(GitWorkbenchCmd::CreateReviewBody("Why\n".into()))
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Backspace)),
            Some(GitWorkbenchCmd::CreateReviewBody("Wh".into()))
        );

        g.create_review = None;
        g.submit_review = Some(GitSubmitReviewComposer {
            number: 42,
            verdict: "approve".into(),
            body: "LGT".into(),
        });
        assert_eq!(
            cmd(&g, key('M')),
            Some(GitWorkbenchCmd::SubmitReviewBody("LGTM".into())),
            "letters type instead of merging"
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Tab)),
            Some(GitWorkbenchCmd::SubmitReviewVerdict(
                "request_changes".into()
            ))
        );
        let mut changes = key('r');
        changes.alt = true;
        assert_eq!(
            cmd(&g, changes),
            Some(GitWorkbenchCmd::SubmitReviewVerdict(
                "request_changes".into()
            ))
        );
        assert_eq!(
            cmd(&g, ctrl_enter),
            Some(GitWorkbenchCmd::SubmitReviewSubmit)
        );
        assert_eq!(
            cmd(&g, KeyInput::new(LogicalKey::Escape)),
            Some(GitWorkbenchCmd::SubmitReviewCancel)
        );
        assert_eq!(
            text_cmd(&g, "!\n"),
            Some(GitWorkbenchCmd::SubmitReviewBody("LGT!\n".into())),
            "the body keeps line breaks"
        );
        g.submit_review = None;
        assert_eq!(
            text_cmd(&g, "x"),
            None,
            "no field open: IME text is dropped"
        );
    }

    fn text_cmd(g: &GitWorkbenchView, text: &str) -> Option<GitWorkbenchCmd> {
        match git_text(g, text) {
            Some(UiCommand::Git(c)) => Some(c),
            _ => None,
        }
    }

    #[test]
    fn verdicts_and_checks_read_their_state() {
        let mut c = GitSubmitReviewComposer {
            number: 1,
            verdict: GitSubmitReviewComposer::APPROVE.into(),
            body: String::new(),
        };
        assert!(c.can_submit(), "approving needs no words");
        assert_eq!(c.cycle_verdict(-1), GitSubmitReviewComposer::COMMENT);
        c.verdict = GitSubmitReviewComposer::REQUEST_CHANGES.into();
        assert!(!c.can_submit(), "asking for changes needs a reason");
        assert_eq!(c.verdict_label(), "Request changes");
        let check = |conclusion: &str| GitReviewCheckView {
            name: "tests".into(),
            status: "completed".into(),
            conclusion: conclusion.into(),
        };
        assert_eq!(check("success").outcome(), GitCheckOutcome::Passed);
        assert_eq!(check("timed_out").outcome(), GitCheckOutcome::Failed);
        assert_eq!(check("skipped").outcome(), GitCheckOutcome::Skipped);
        assert_eq!(check("").outcome(), GitCheckOutcome::Running);
        assert!(!GitCreateReviewComposer::default().can_submit());
        assert_eq!(
            card_excerpt("  First\n\n\n\nSecond  \n", 100),
            "First\n\nSecond"
        );
        assert_eq!(card_excerpt("abcdef", 3), "abc…");
    }

    #[test]
    fn hunk_headers_split_their_range_from_the_context() {
        assert_eq!(
            split_hunk_header("@@ -1,4 +1,6 @@ fn main() {"),
            ("@@ -1,4 +1,6 @@", "fn main() {")
        );
        assert_eq!(split_hunk_header("@@ -1 +1 @@"), ("@@ -1 +1 @@", ""));
        assert_eq!(split_hunk_header("plain"), ("plain", ""));
        assert_eq!(split_path("src/app/main.rs"), ("src/app/", "main.rs"));
        assert_eq!(split_path("README.md"), ("", "README.md"));
    }

    fn rich_toolbar_view(noun: &str, branch: &str, busy: Option<&str>) -> GitWorkbenchView {
        let mut g = view();
        g.branch = branch.to_owned();
        g.upstream = Some("origin/main".to_owned());
        g.ahead = 3;
        g.behind = 1;
        g.head_short = "a1b2c3d".to_owned();
        g.head_subject = "feat(git): responsive top strip".to_owned();
        g.busy = busy.map(str::to_owned);
        g.forge_ready = true;
        g.forge_label = "GitHub (gh)".to_owned();
        g.forge_review_noun = noun.to_owned();
        g.stashes = vec![GitStashView {
            index: 0,
            selector: "stash@{0}".into(),
            ..GitStashView::default()
        }];
        g.reviews = vec![
            review(7, "Fix the parser"),
            review(42, "Add the Reviews tab"),
            review(99, "Polish toolbar layout"),
        ];
        g
    }

    fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
        let eps = 0.5;
        a[0] + a[2] > b[0] + eps
            && b[0] + b[2] > a[0] + eps
            && a[1] + a[3] > b[1] + eps
            && b[1] + b[3] > a[1] + eps
    }

    fn rect_of(rt: &rune::Runtime<UiState>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .map(|e| e.rect)
            .unwrap_or_else(|| panic!("missing laid-out element {key:?}"))
    }

    fn workbench_runtime(g: GitWorkbenchView, size: (f32, f32)) -> rune::Runtime<UiState> {
        let mut ws = zeile_core::Workspace::new();
        ws.open_document(zeile_core::TextDocument::new(
            zeile_core::DocumentText::from("fn main() {}\n"),
        ));
        let mut host = crate::SimpleHost::new(ws);
        host.set_branch(&g.branch, false);
        host.set_git_workbench(Some(g));
        let mut rt = crate::build_app(Box::new(host), crate::LaunchSpec::default())
            .headless_runtime(size, rune::Env::new(true, 2.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    fn assert_toolbar_clean(rt: &rune::Runtime<UiState>, width: f32, context: &str) {
        let top = rect_of(rt, "git-top");
        assert!(
            (top[2] - width).abs() < 1.0,
            "{context}: git-top width {top:?} should match window {width}"
        );
        let tab_keys = [
            "git-tab-status",
            "git-tab-log",
            "git-tab-branches",
            "git-tab-stashes",
            "git-tab-reviews",
        ];
        let action_keys = [
            "git-fetch",
            "git-pull",
            "git-push",
            "git-commit",
            "git-help-button",
            "git-close",
        ];
        let head = rect_of(rt, "git-head");
        let tabs = rect_of(rt, "git-tabs");
        let actions = rect_of(rt, "git-actions");
        assert!(
            !rects_overlap(head, tabs),
            "{context}: git-head {head:?} overlaps git-tabs {tabs:?}"
        );
        assert!(
            !rects_overlap(head, actions),
            "{context}: git-head {head:?} overlaps git-actions {actions:?}"
        );
        assert!(
            !rects_overlap(tabs, actions),
            "{context}: git-tabs {tabs:?} overlaps git-actions {actions:?}"
        );
        // Branch text and badges inside `git-head` must remain visible and unclipped.
        let branch_r = rect_of(rt, "git-branch-name");
        assert!(
            branch_r[2] >= 28.0 && branch_r[0] + branch_r[2] <= head[0] + head[2] + 0.5,
            "{context}: git-branch-name {branch_r:?} squeezed or clipped in git-head {head:?}"
        );
        let ab_r = rect_of(rt, "git-ahead-behind");
        assert!(
            ab_r[0] + ab_r[2] <= head[0] + head[2] + 0.5,
            "{context}: git-ahead-behind {ab_r:?} clipped by git-head {head:?}"
        );
        if rt.find("git-head-pill").is_some() {
            let pill_r = rect_of(rt, "git-head-pill");
            assert!(
                pill_r[0] + pill_r[2] <= head[0] + head[2] + 0.5,
                "{context}: git-head-pill {pill_r:?} clipped by git-head {head:?}"
            );
        }

        let mut all_controls: Vec<(&str, [f32; 4])> = Vec::new();
        for key in tab_keys.into_iter().chain(action_keys) {
            let r = rect_of(rt, key);
            assert!(
                r[2] >= 20.0 && r[3] >= 20.0,
                "{context}: {key} too small: {r:?}"
            );
            assert!(
                r[0] >= top[0] - 0.5 && r[0] + r[2] <= top[0] + top[2] + 0.5,
                "{context}: {key} {r:?} escapes git-top horizontally {top:?}"
            );
            assert!(
                r[1] >= top[1] - 0.5 && r[1] + r[3] <= top[1] + top[3] + 0.5,
                "{context}: {key} {r:?} escapes git-top vertically {top:?}"
            );
            assert!(
                !rects_overlap(head, r),
                "{context}: git-head {head:?} overlaps {key} {r:?}"
            );
            for &(other_key, other_rect) in &all_controls {
                assert!(
                    !rects_overlap(other_rect, r),
                    "{context}: {other_key} {other_rect:?} overlaps {key} {r:?}"
                );
            }
            all_controls.push((key, r));
        }
    }

    #[test]
    fn top_strip_layout_steps_across_breakpoints() {
        let wide = TopStripLayout::for_width(1280.0, false);
        assert!(!wide.stacked);
        assert!(!wide.compact_tabs);
        assert!(!wide.compact_remote_actions);
        assert!(!wide.compact_commit_action);
        assert!(wide.show_head_pill);

        let compact = TopStripLayout::for_width(1050.0, false);
        assert!(!compact.stacked);
        assert!(compact.compact_tabs);
        assert!(compact.compact_remote_actions);
        assert!(!compact.compact_commit_action);
        assert!(compact.show_head_pill);

        let compact_busy = TopStripLayout::for_width(1050.0, true);
        assert!(
            !compact_busy.stacked,
            "busy state must not cause row-count jitter"
        );
        assert!(!compact_busy.show_head_pill);

        let stacked_800 = TopStripLayout::for_width(800.0, false);
        assert!(stacked_800.stacked);
        assert!(!stacked_800.compact_remote_actions);
        assert!(!stacked_800.compact_commit_action);
        assert!(stacked_800.show_head_pill);

        let stacked_600 = TopStripLayout::for_width(600.0, false);
        assert!(stacked_600.stacked);
        assert!(stacked_600.compact_remote_actions);
        assert!(!stacked_600.compact_commit_action);
        assert!(!stacked_600.show_head_pill);

        let ultra_narrow = TopStripLayout::for_width(480.0, false);
        assert!(ultra_narrow.stacked);
        assert!(ultra_narrow.compact_tabs);
        assert!(ultra_narrow.compact_remote_actions);
        assert!(ultra_narrow.compact_commit_action);

        assert_eq!(
            TopStripLayout::for_width(f32::NAN, false),
            TopStripLayout::for_width(DEFAULT_STRIP_W, false)
        );
        assert_eq!(
            TopStripLayout::for_width(0.0, false),
            TopStripLayout::for_width(DEFAULT_STRIP_W, false)
        );
    }

    #[test]
    fn top_strip_never_overlaps_across_laptop_and_wide_widths() {
        let scenarios = [
            ("reviews", "Reviews", "main", None),
            (
                "pull-requests-long-branch",
                "Pull Requests",
                "feat/responsive-git-workbench-toolbar",
                None,
            ),
            (
                "merge-requests-busy",
                "Merge Requests",
                "feat/responsive-git-workbench-toolbar",
                Some("Fetching origin…"),
            ),
        ];
        for width in [
            600.0, 800.0, 960.0, 1000.0, 1050.0, 1180.0, 1220.0, 1280.0, 1440.0,
        ] {
            for (name, noun, branch, busy) in scenarios {
                let label = format!("{name}@{width}");
                let g = rich_toolbar_view(noun, branch, busy);
                let rt = workbench_runtime(g, (width, 640.0));
                assert_toolbar_clean(&rt, width, &label);
            }
        }
    }

    #[test]
    fn top_strip_preserves_single_row_at_1050_and_1280_and_stacks_at_800() {
        // 1280x800: single 44pt strip with full action labels, HEAD pill, and centered tabs.
        let rt_1280 = workbench_runtime(
            rich_toolbar_view("Pull Requests", "main", None),
            (1280.0, 800.0),
        );
        let top_1280 = rect_of(&rt_1280, "git-top");
        assert!(
            (top_1280[3] - STRIP_H).abs() < 0.5,
            "1280 strip is 44pt: {top_1280:?}"
        );
        assert!(rt_1280.find("git-head-pill").is_some());
        assert!(
            rect_of(&rt_1280, "git-fetch")[2] > 40.0,
            "1280 keeps labeled Fetch button"
        );
        let tabs_1280 = rect_of(&rt_1280, "git-tabs");
        let tabs_center_1280 = tabs_1280[0] + tabs_1280[2] * 0.5;
        assert!(
            (tabs_center_1280 - 640.0).abs() < 8.0,
            "1280 keeps tabs visually centered: {tabs_1280:?}"
        );

        // Ultra-narrow 480x640: tabs scroll horizontally without pushing the first tab off the left.
        let rt_480 = workbench_runtime(
            rich_toolbar_view("Pull Requests", "main", None),
            (480.0, 640.0),
        );
        let scroll_480 = rect_of(&rt_480, "git-tabs-scroll");
        let first_tab_480 = rect_of(&rt_480, "git-tab-status");
        assert!(
            first_tab_480[0] >= scroll_480[0] - 0.5,
            "first tab must remain reachable at scroll offset 0: {first_tab_480:?} in {scroll_480:?}"
        );
        assert!(
            !rects_overlap(
                rect_of(&rt_480, "git-head"),
                rect_of(&rt_480, "git-actions")
            ),
            "480 primary row stays overlap-free"
        );

        // 1050x640: single 44pt strip; Reviews tab stays strictly left of Fetch and both click.
        let mut rt_1050 = workbench_runtime(
            rich_toolbar_view("Pull Requests", "feat/responsive-toolbar", None),
            (1050.0, 640.0),
        );
        let top_1050 = rect_of(&rt_1050, "git-top");
        assert!(
            (top_1050[3] - STRIP_H).abs() < 0.5,
            "1050 strip stays 44pt: {top_1050:?}"
        );
        let reviews_1050 = rect_of(&rt_1050, "git-tab-reviews");
        let fetch_1050 = rect_of(&rt_1050, "git-fetch");
        assert!(
            reviews_1050[0] + reviews_1050[2] < fetch_1050[0],
            "Reviews {reviews_1050:?} must stay strictly left of Fetch {fetch_1050:?}"
        );
        assert!(
            fetch_1050[2] <= 30.0,
            "1050 compacts Fetch to icon button: {fetch_1050:?}"
        );
        assert!(
            rect_of(&rt_1050, "git-commit")[2] > 50.0,
            "1050 keeps labeled primary Commit button"
        );
        rt_1050.click("git-tab-reviews");
        rt_1050.click("git-fetch");
        rt_1050.frame(1.0 / 60.0);
        let cmds_1050 = rt_1050
            .state
            .host_as::<crate::SimpleHost>()
            .expect("simple host")
            .commands();
        assert!(cmds_1050.contains(&git(GitWorkbenchCmd::SwitchTab(GitWorkbenchTab::Reviews))));
        assert!(cmds_1050.contains(&git(GitWorkbenchCmd::Fetch)));

        // 800x640: clean two-row toolbar with Close pinned top-right and tabs centered below.
        let mut rt_800 = workbench_runtime(
            rich_toolbar_view("Pull Requests", "feat/responsive-toolbar", None),
            (800.0, 640.0),
        );
        let primary = rect_of(&rt_800, "git-top-primary");
        let tab_row = rect_of(&rt_800, "git-top-tabs");
        let close = rect_of(&rt_800, "git-close");
        let reviews_800 = rect_of(&rt_800, "git-tab-reviews");
        assert!(
            tab_row[1] >= primary[1] + primary[3] - 0.5,
            "tabs row sits below primary row: {primary:?} vs {tab_row:?}"
        );
        assert!(
            close[1] >= primary[1] && close[1] + close[3] <= primary[1] + primary[3] + 0.5,
            "close stays in the top-right row: {close:?} vs {primary:?}"
        );
        assert!(
            reviews_800[1] >= tab_row[1] - 0.5,
            "Reviews tab sits in the tab row: {reviews_800:?} vs {tab_row:?}"
        );
        rt_800.click("git-tab-reviews");
        rt_800.click("git-fetch");
        rt_800.frame(1.0 / 60.0);
        let cmds_800 = rt_800
            .state
            .host_as::<crate::SimpleHost>()
            .expect("simple host")
            .commands();
        assert!(cmds_800.contains(&git(GitWorkbenchCmd::SwitchTab(GitWorkbenchTab::Reviews))));
        assert!(cmds_800.contains(&git(GitWorkbenchCmd::Fetch)));
    }
}
