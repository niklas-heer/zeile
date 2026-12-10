//! The full-canvas Git Workbench: a keyboard-first status, log, branch, and stash view with a
//! structured, hunk-by-hunk diff.
//!
//! Top to bottom: a 44pt strip (branch, ahead/behind, `HEAD`, the four tabs, remote
//! actions), the list (35%) beside the diff (65%) behind a 1pt hairline, and a 30pt keybar
//! naming the keys of whatever has focus. The commit composer, prompts, and the keycap sheet
//! float over it, frosted. [`git_key`] turns keys into [`GitWorkbenchCmd`]s; the host runs Git
//! and hands back a fresh [`GitWorkbenchView`].

use rune::tok::TextStyle;
use rune::{Align, Color, El, ScrollSpec, Span, Transition, Tx, col, el, row, text};
use zeile_core::{KeyInput, LogicalKey};

use crate::chrome::{keycap, keycaps};
use crate::host::{
    GitBranchView, GitCommitComposer, GitDiffHunkView, GitDiffLine, GitDiffLineKind, GitLogView,
    GitPromptKind, GitPromptState, GitSectionKind, GitStashView, GitStatusItem, GitWorkbenchCmd,
    GitWorkbenchFocus, GitWorkbenchTab, GitWorkbenchView, UiCommand,
};
use crate::icons;
use crate::metrics::CodeMetrics;
use crate::motion;
use crate::state::UiState;
use crate::theme::Theme;

/// Height of the top strip.
pub(crate) const STRIP_H: f32 = 44.0;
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
/// all, `x` discards, `c` commits, `f` fetches, `F` pulls, `P` pushes, `1`-`4` switch tabs,
/// `?` shows every key. While the composer or a prompt is open, keys type into it.
#[must_use]
pub fn git_key(g: &GitWorkbenchView, key: KeyInput) -> Option<UiCommand> {
    if let Some(p) = &g.prompt {
        return prompt_key(p, key);
    }
    if let Some(c) = &g.composer {
        return composer_key(c, key);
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
    let cmd = match key.key {
        LogicalKey::Escape if g.focus == GitWorkbenchFocus::Diff => {
            GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::List)
        }
        LogicalKey::Escape | LogicalKey::Char('q') => GitWorkbenchCmd::Close,
        LogicalKey::Char(c @ '1'..='4') => {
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

/// Committed IME text (dead keys, compose sequences, input methods) for the open composer or
/// prompt. `None` when no text field is open: the caller drops the text so it never reaches
/// the buffer underneath.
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
    let c = g.composer.as_ref()?;
    Some(git(if c.focus_body {
        GitWorkbenchCmd::ComposerBody(format!("{}{text}", c.body))
    } else {
        GitWorkbenchCmd::ComposerSubject(format!("{}{}", c.subject, text.replace('\n', " ")))
    }))
}

// ----- The canvas --------------------------------------------------------------------------

/// The workbench, filling the body of the window.
pub(crate) fn git_workbench(s: &UiState, t: &Theme, g: &GitWorkbenchView) -> El {
    let m = s.metrics();
    let mut root = col()
        .key("git-workbench")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.bg)
        .transition(Transition::opacity())
        .child(top_strip(t, g))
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
                .child(diff_pane(t, m, g)),
        )
        .child(keybar(t, g));
    if g.show_help {
        root = root.child(help_sheet(t));
    }
    if let Some(c) = &g.composer {
        root = root.child(composer_modal(t, c));
    } else if let Some(p) = &g.prompt {
        root = root.child(prompt_modal(t, p));
    }
    root
}

// ----- Top strip ---------------------------------------------------------------------------

fn top_strip(t: &Theme, g: &GitWorkbenchView) -> El {
    let branch = if g.branch.is_empty() {
        "detached HEAD".to_owned()
    } else {
        g.branch.clone()
    };
    let mut left = row()
        .key("git-head")
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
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
                .shrink_by(0.0)
                .max_w(220.0)
                .truncate(),
        );
    if g.upstream.is_some() || g.ahead > 0 || g.behind > 0 {
        left = left.child(ahead_behind(t, g));
    }
    if !g.head_short.is_empty() {
        left = left.child(
            row()
                .key("git-head-pill")
                .h(22.0)
                .px(8.0)
                .gap(7.0)
                .radius(6.0)
                .center_y()
                .min_w(0.0)
                .fill(t.raised)
                .border(1.0, t.hairline)
                .help(format!("HEAD {} {}", g.head_short, g.head_subject))
                .child(
                    text(g.head_short.clone())
                        .font(TextStyle::new(11.0, 650.0).mono())
                        .color(t.caret)
                        .shrink_by(0.0)
                        .nowrap(),
                )
                .child(
                    text(g.head_subject.clone())
                        .font(TextStyle::new(11.5, 450.0))
                        .color(t.muted)
                        .min_w(0.0)
                        .max_w(260.0)
                        .truncate(),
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
        tabs = tabs.child(tab_segment(t, g, tab));
    }
    let mut right = row()
        .key("git-actions")
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .gap(3.0)
        .center_y()
        .justify_end();
    if let Some(busy) = &g.busy {
        right = right.child(busy_pill(t, busy));
    }
    right = right
        .child(strip_button(
            t,
            StripButton::new(
                "git-fetch",
                "refresh-cw",
                "Fetch",
                "f",
                GitWorkbenchCmd::Fetch,
            ),
        ))
        .child(strip_button(
            t,
            StripButton::new("git-pull", "download", "Pull", "F", GitWorkbenchCmd::Pull),
        ))
        .child(strip_button(
            t,
            StripButton::new("git-push", "upload", "Push", "P", GitWorkbenchCmd::Push),
        ))
        .child(strip_button(
            t,
            StripButton {
                primary: true,
                ..StripButton::new(
                    "git-commit",
                    "git-commit",
                    "Commit",
                    "c",
                    GitWorkbenchCmd::OpenCommitComposer,
                )
            },
        ))
        .child(el().w(6.0).shrink_by(0.0))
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
    row()
        .key("git-top")
        .w_full()
        .h(STRIP_H)
        .shrink_by(0.0)
        .px(14.0)
        .gap(12.0)
        .center_y()
        .fill(t.chrome)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(left)
        .child(tabs)
        .child(right)
}

/// `↑2 ↓1 origin/main`.
fn ahead_behind(t: &Theme, g: &GitWorkbenchView) -> El {
    let tone = |n: u32, c: Color| if n > 0 { c } else { t.dim };
    let upstream = g.upstream.clone().unwrap_or_default();
    let mut r = row()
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
        );
    if !upstream.is_empty() {
        r = r.child(
            text(upstream)
                .font(TextStyle::new(11.0, 450.0))
                .color(t.dim)
                .max_w(140.0)
                .truncate(),
        );
    }
    r
}

/// One tab of the segmented control: its digit key, its title, and a count.
fn tab_segment(t: &Theme, g: &GitWorkbenchView, tab: GitWorkbenchTab) -> El {
    let on = g.tab == tab;
    let count = match tab {
        GitWorkbenchTab::Status => g.status_items.len(),
        GitWorkbenchTab::Log => 0,
        GitWorkbenchTab::Branches => g.branches.iter().filter(|b| !b.is_remote).count(),
        GitWorkbenchTab::Stashes => g.stashes.len(),
    };
    let mut seg = row()
        .key(format!("git-tab-{}", tab.label().to_ascii_lowercase()))
        .h(24.0)
        .px(9.0)
        .gap(6.0)
        .radius(6.0)
        .center_y()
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
        .label(tab.label())
        .help(tab.label())
        .help_keys([tab.key().to_string()])
        .on_press(move |s: &mut UiState| s.host.command(git(GitWorkbenchCmd::SwitchTab(tab))))
        .child(
            text(tab.key().to_string())
                .font(TextStyle::new(10.5, 700.0).mono())
                .color(if on { t.accent } else { t.dim }),
        )
        .child(
            text(tab.label())
                .font(TextStyle::new(12.0, if on { 650.0 } else { 500.0 }))
                .color(if on { t.text } else { t.muted }),
        );
    if count > 0 {
        seg = seg.child(
            el().px(5.0)
                .h(15.0)
                .radius(7.5)
                .center()
                .fill(if on { t.accent_soft } else { t.float })
                .child(
                    text(count.to_string())
                        .font(TextStyle::new(10.0, 650.0))
                        .color(if on { t.accent } else { t.dim }),
                ),
        );
    }
    motion::quick(seg)
}

/// A running Git operation: a live dot and its label.
fn busy_pill(t: &Theme, busy: &str) -> El {
    row()
        .key("git-busy")
        .h(22.0)
        .px(8.0)
        .gap(6.0)
        .mr(6.0)
        .radius(11.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.accent_soft)
        .child(
            el().size(6.0, 6.0)
                .radius(3.0)
                .fill(t.accent)
                .shadow(0.0, 6.0, t.accent.alpha(0.6)),
        )
        .child(
            text(busy.to_owned())
                .font(TextStyle::new(11.5, 550.0))
                .color(t.accent)
                .nowrap(),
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
    let mut e = row()
        .key(key)
        .h(26.0)
        .px(if icon_only { 6.0 } else { 9.0 })
        .gap(6.0)
        .radius(7.0)
        .center_y()
        .shrink_by(0.0)
        .fill(fill)
        .hover_fill(if primary { t.accent } else { t.raised })
        .press_scale(0.96)
        .label(label)
        .help(label)
        .help_keys([keys])
        .on_press(move |s: &mut UiState| s.host.command(git(cmd.clone())))
        .child(icons::glyph(icon, 14.0, fg));
    if !icon_only {
        e = e.child(
            text(label)
                .font(TextStyle::new(12.0, 600.0))
                .color(if primary { t.on_accent } else { t.text })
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
    };
    col()
        .key("git-list")
        .grow(35.0)
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .fill(t.chrome)
        .child(list_header(t, g))
        .child(
            col()
                .key(LIST_SCROLL)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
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
    };
    let focused = g.focus == GitWorkbenchFocus::List;
    let mut r = row()
        .key("git-list-header")
        .w_full()
        .h(34.0)
        .shrink_by(0.0)
        .pl(14.0)
        .pr(8.0)
        .gap(8.0)
        .center_y()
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
    let mut r = row()
        .key(row_key(tab, i))
        .w_full()
        .h(h)
        .pl(14.0)
        .pr(8.0)
        .gap(8.0)
        .center_y()
        .fill(fill)
        .hover_fill(if sel { fill } else { t.raised })
        .on_hover_change(move |s: &mut UiState, on: bool, _tx: &mut Tx| {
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
                .absolute(0.0, 4.0)
                .size(2.5, (h - 8.0).max(4.0))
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
    let mut r = list_row(t, g, i, 27.0)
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
                .font(TextStyle::new(12.5, if sel { 620.0 } else { 500.0 }))
                .color(t.text)
                .shrink_by(0.0)
                .max_w(240.0)
                .truncate_middle(),
        )
        .child(
            text(dir.to_owned())
                .font(TextStyle::new(11.5, 400.0))
                .color(t.dim)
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
        r = r.child(motion::pop_in(
            row()
                .key(key)
                .h(19.0)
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
                .label(label)
                .on_press(move |s: &mut UiState| {
                    s.host.command(git(GitWorkbenchCmd::SelectIndex(i)));
                    s.host.command(git(cmd.clone()));
                })
                .child(
                    text(label)
                        .font(TextStyle::new(10.5, 650.0))
                        .color(if staged { t.muted } else { t.success }),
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
fn graph_text(t: &Theme, graph: &str) -> Option<El> {
    let graph = graph.trim_end();
    if graph.is_empty() {
        return None;
    }
    let colors = rail_colors(t);
    let spans: Vec<Span> = graph
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace())
        .map(|(b, c)| {
            let col = graph[..b].chars().count();
            let end = b + c.len_utf8();
            if c == '*' || c == '●' || c == 'o' {
                Span::new(b, end).color(t.caret).weight(800.0)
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
    let mut r = row()
        .h(17.0)
        .px(6.0)
        .gap(4.0)
        .radius(5.0)
        .center_y()
        .shrink_by(0.0)
        .fill(tone.alpha(0.13))
        .border(1.0, tone.alpha(0.32));
    if let Some(i) = icon {
        r = r.child(icons::glyph(i, 10.0, tone));
    }
    r.child(
        text(label.to_owned())
            .font(TextStyle::new(10.5, 650.0))
            .color(tone)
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
    let mut r = row()
        .key(row_key(GitWorkbenchTab::Log, i))
        .w_full()
        .h(28.0)
        .pl(12.0)
        .pr(10.0)
        .gap(8.0)
        .center_y()
        .fill(fill)
        .hover_fill(if sel { fill } else { t.raised })
        .label(format!("{} {}", commit.short_sha, commit.subject))
        .on_press(move |s: &mut UiState| {
            s.host.command(git(GitWorkbenchCmd::SelectIndex(i)));
            s.host
                .command(git(GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::List)));
        });
    if sel {
        r = r.child(
            el().key(format!("git-indicator-{i}"))
                .absolute(0.0, 4.0)
                .size(2.5, 20.0)
                .radius(1.25)
                .fill(if focused {
                    t.caret
                } else {
                    t.caret.alpha(0.45)
                }),
        );
    }
    r = r.children(graph_text(t, &commit.graph)).child(
        text(commit.short_sha.clone())
            .font(TextStyle::new(11.5, 650.0).mono())
            .color(t.caret)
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
            .font(TextStyle::new(12.5, if sel { 600.0 } else { 450.0 }))
            .color(t.text)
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
    let mut r = list_row(t, g, i, 30.0)
        .label(format!("Branch {}", b.name))
        .child(dot)
        .child(icons::glyph(
            "git-branch",
            13.0,
            if b.is_remote { t.dim } else { t.muted },
        ))
        .child(
            text(b.name.clone())
                .font(TextStyle::new(
                    12.5,
                    if b.is_current { 700.0 } else { 550.0 },
                ))
                .color(if b.is_remote { t.muted } else { t.text })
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
    let mut r = list_row(t, g, i, 30.0)
        .label(format!("{} {}", st.selector, st.message))
        .child(icons::glyph("archive", 13.0, t.muted))
        .child(
            text(st.selector.clone())
                .font(TextStyle::new(11.5, 650.0).mono())
                .color(t.caret)
                .shrink_by(0.0)
                .nowrap(),
        );
    if !st.branch.is_empty() {
        r = r.child(ref_badge(t, &st.branch));
    }
    r = r.child(
        text(st.message.clone())
            .font(TextStyle::new(12.0, 450.0))
            .color(t.text)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );
    if hovered(s, g, i) {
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
            .child(icon_button(
                format!("git-stash-drop-{i}"),
                "trash",
                "Drop stash",
                t.error,
                git(GitWorkbenchCmd::StashDrop(index)),
            ));
    }
    r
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
    let mut e = row()
        .key(key)
        .h(22.0)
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
        .label(label)
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(
            text(label)
                .font(TextStyle::new(11.5, 600.0))
                .color(fg)
                .nowrap(),
        );
    if let Some(k) = keys {
        e = e.help_keys([k]).child(keycap(t, k));
    }
    motion::quick(e)
}

/// A 22pt square icon button tinted `tone` on hover.
fn icon_button(
    key: String,
    icon: &'static str,
    label: &'static str,
    tone: Color,
    cmd: UiCommand,
) -> El {
    motion::quick(
        el().key(key)
            .size(22.0, 22.0)
            .radius(6.0)
            .center()
            .shrink_by(0.0)
            .hover_fill(tone.alpha(0.14))
            .press_scale(0.94)
            .label(label)
            .help(label)
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(icons::glyph(icon, 13.0, tone)),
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
        let mut budget = MAX_DIFF_LINES;
        let mut cards = col().w_full().padding(14.0).gap(12.0);
        let mut hidden = 0usize;
        for h in &g.diff_hunks {
            if budget == 0 {
                hidden += h.lines.len();
                continue;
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
        col()
            .key(DIFF_SCROLL)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(cards)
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

/// The sticky header over the diff: what it shows, its totals, and file actions.
fn diff_header(t: &Theme, g: &GitWorkbenchView) -> El {
    let focused = g.focus == GitWorkbenchFocus::Diff;
    let icon_name = match g.tab {
        GitWorkbenchTab::Log => "git-commit",
        _ => icons::file_icon(&g.diff_title),
    };
    let added: usize = g.diff_hunks.iter().map(|h| h.added).sum();
    let removed: usize = g.diff_hunks.iter().map(|h| h.removed).sum();
    let mut r = row()
        .key("git-diff-header")
        .w_full()
        .h(34.0)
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
            text(if g.diff_title.is_empty() {
                "Diff".to_owned()
            } else {
                g.diff_title.clone()
            })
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
        .h(32.0)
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
        line.text.replace('\t', "    ")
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
                text(code.clone()).font(TextStyle::new(dm.font, 400.0).mono()),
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
    };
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

/// Every key, grouped, as a frosted transient sheet.
const HELP_GROUPS: &[(&str, &[(&str, &str)])] = &[
    (
        "Navigate",
        &[
            ("j k", "next / previous"),
            ("g G", "first / last"),
            ("TAB", "list ⇄ hunks"),
            ("1 2 3 4", "status, log, branches, stashes"),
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

fn help_sheet(t: &Theme) -> El {
    let mut grid = row().w_full().gap(22.0).items_start();
    for (title, keys) in HELP_GROUPS {
        let mut c = col().grow(1.0).w(0.0).min_w(0.0).gap(7.0).child(
            text(title.to_ascii_uppercase())
                .font(TextStyle::new(10.5, 750.0))
                .color(t.dim),
        );
        for (k, label) in *keys {
            c = c.child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(keycaps(t, k, "git-help-keys"))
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
                    text("Git Workbench keys")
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
    let mut f = row()
        .key(key.to_owned())
        .w_full()
        .h(34.0)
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
        );
    if let Some(cmd) = on_focus {
        f = f.on_press(move |s: &mut UiState| s.host.command(cmd.clone()));
    }
    if value.is_empty() {
        if focused {
            f = f.child(caret_bar(t, 16.0));
        }
        f.child(
            text(placeholder.to_owned())
                .font(TextStyle::new(13.0, 400.0))
                .color(t.dim)
                .pl(if focused { 2.0 } else { 0.0 })
                .nowrap(),
        )
    } else {
        f = f.child(
            text(value.to_owned())
                .font(TextStyle::new(13.0, 500.0))
                .color(t.text)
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
    let body_text = if c.body.is_empty() && !c.focus_body {
        text("Why this change? (optional)")
            .font(TextStyle::new(12.5, 400.0))
            .color(t.dim)
    } else {
        let shown = if c.focus_body {
            format!("{}▏", c.body)
        } else {
            c.body.clone()
        };
        let caret_at = c.body.len();
        let mut e = text(shown)
            .font(TextStyle::new(12.5, 450.0).mono())
            .color(t.text)
            .wrap()
            .w_full();
        if c.focus_body {
            e = e.spans(vec![
                Span::new(caret_at, caret_at + '▏'.len_utf8())
                    .color(t.caret)
                    .weight(800.0),
            ]);
        }
        e
    };
    let body = col()
        .key("git-composer-body")
        .w_full()
        .min_h(110.0)
        .padding(11.0)
        .radius(8.0)
        .fill(t.bg)
        .border(
            if c.focus_body { 1.5 } else { 1.0 },
            if c.focus_body {
                t.accent.alpha(0.75)
            } else {
                t.hairline_strong
            },
        )
        .on_press(|s: &mut UiState| {
            s.host
                .command(git(GitWorkbenchCmd::ComposerFocusBody(true)))
        })
        .child(body_text);
    let amend = row()
        .key("git-composer-amend")
        .gap(8.0)
        .center_y()
        .press_scale(0.97)
        .label("Amend")
        .help("Amend the last commit")
        .help_keys(["M-a"])
        .on_press(|s: &mut UiState| s.host.command(git(GitWorkbenchCmd::ToggleAmend)))
        .child(toggle_switch(t, c.amend))
        .child(
            text("Amend")
                .font(TextStyle::new(12.0, 550.0))
                .color(t.text),
        );
    let can = c.can_submit();
    let commit = row()
        .key("git-composer-commit")
        .h(30.0)
        .pl(12.0)
        .pr(6.0)
        .gap(8.0)
        .radius(8.0)
        .center_y()
        .fill(if can { t.accent } else { t.raised })
        .press_scale(0.96)
        .label(title)
        .on_press(move |s: &mut UiState| {
            if can {
                s.host.command(git(GitWorkbenchCmd::CommitSubmit));
            }
        })
        .child(
            text(if c.amend { "Amend" } else { "Commit" })
                .font(TextStyle::new(12.5, 700.0))
                .color(if can { t.on_accent } else { t.dim }),
        )
        .child(keycaps(t, "C-⏎", "git-composer-commit-keys"));
    let cancel = row()
        .key("git-composer-cancel")
        .h(30.0)
        .pl(12.0)
        .pr(6.0)
        .gap(8.0)
        .radius(8.0)
        .center_y()
        .fill(t.raised)
        .border(1.0, t.hairline_strong)
        .press_scale(0.96)
        .label("Cancel")
        .on_press(|s: &mut UiState| s.host.command(git(GitWorkbenchCmd::CommitCancel)))
        .child(
            text("Cancel")
                .font(TextStyle::new(12.5, 600.0))
                .color(t.text),
        )
        .child(keycap(t, "esc"));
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

fn prompt_modal(t: &Theme, p: &GitPromptState) -> El {
    let card = match &p.kind {
        GitPromptKind::ConfirmDiscard { label, is_hunk } => {
            let what = if *is_hunk {
                format!("Discard this hunk of {label}?")
            } else {
                format!("Discard all changes to {label}?")
            };
            frosted_card(t, "git-prompt", 500.0)
                .padding(18.0)
                .gap(10.0)
                .border(1.0, t.error.alpha(0.55))
                .child(
                    row()
                        .gap(9.0)
                        .center_y()
                        .child(icons::glyph("undo", 16.0, t.error))
                        .child(
                            text(what)
                                .key("git-prompt-title")
                                .font(TextStyle::new(14.5, 700.0))
                                .color(t.text)
                                .min_w(0.0)
                                .wrap(),
                        ),
                )
                .child(
                    text("The working tree copy is lost. This cannot be undone.")
                        .font(TextStyle::new(12.0, 400.0))
                        .color(t.muted)
                        .wrap(),
                )
                .child(
                    row()
                        .w_full()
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
        kind => {
            let (icon, title, placeholder, action) = match kind {
                GitPromptKind::NewBranch => (
                    "git-branch",
                    "New branch",
                    "feature/name",
                    "Create & check out",
                ),
                _ => ("archive", "Stash changes", "Message (optional)", "Stash"),
            };
            frosted_card(t, "git-prompt", 500.0)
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
                )
        }
    };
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
}
