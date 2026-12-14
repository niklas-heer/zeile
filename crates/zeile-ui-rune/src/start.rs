//! The start page: a first-minute invitation to change the editor itself in Morrow,
//! alongside Live Notes, everyday file actions, six keymap homes, three signature themes,
//! and recent projects.

use rune::tok::TextStyle;
use rune::{Color, Cursor, El, ScrollSpec, Span, col, el, row, text};

use crate::host::{StartPage, UiCommand};
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::theme::{Theme, ThemePalette};

/// One keymap home on the start page.
struct Home {
    id: &'static str,
    name: &'static str,
    badge: &'static str,
    /// One line on how it feels, for people deciding where they come from.
    tagline: &'static str,
    chords: [&'static str; 3],
}

/// The six keymap homes in a 3×2 grid: modal homes on top, modeless below.
const KEYMAPS: [Home; 6] = [
    Home {
        id: "helix",
        name: "Helix",
        badge: "HX",
        tagline: "Modal · select first, then act",
        chords: ["space f", "x", "g d"],
    },
    Home {
        id: "neovim",
        name: "Neovim",
        badge: "NV",
        tagline: "Modal · verb-first Vim motions",
        chords: ["C-p", "dd", "g d"],
    },
    Home {
        id: "doom",
        name: "Doom",
        badge: "DM",
        tagline: "Modal · Evil with a Space leader",
        chords: ["SPC f f", "SPC :", "g d"],
    },
    Home {
        id: "emacs",
        name: "Emacs",
        badge: "EM",
        tagline: "Modeless · C-x C-f, M-x",
        chords: ["C-x C-f", "M-x", "C-s"],
    },
    Home {
        id: "vscode",
        name: "VS Code",
        badge: "VS",
        tagline: "Modeless · Ctrl/Cmd+P, Ctrl/Cmd+S",
        chords: ["Ctrl+P", "Ctrl+Shift+P", "Ctrl+S"],
    },
    Home {
        id: "zed",
        name: "Zed",
        badge: "ZD",
        tagline: "Modeless · Ctrl/Cmd+P, Ctrl/Cmd+J",
        chords: ["Ctrl+P", "Ctrl+J", "Ctrl+Shift+A"],
    },
];

/// The theme chips: id and name.
const THEMES: [(&str, &str); 3] = [
    ("zeile-dark", "Zeile Dark"),
    ("zeile-light", "Zeile Light"),
    ("tokyo-night", "Tokyo Night"),
];

/// The hero headline: an immediate invitation to customize the editor itself.
const HERO_HEADLINE: &str = "Change the editor itself in one line.";

/// The concrete promise under the headline: what happens when the person clicks.
const HERO_SUBTITLE: &str = "Show only unsaved files in the buffer switcher. Try it on four sample files, then keep your version if you like.";

/// The single Morrow line highlighted in the preview card.
const WORKSHOP_FILTER_LINE: &str = "const ONLY_UNSAVED = true";

/// Tooltip for the primary CTA.
const WORKSHOP_HELP: &str = "Edit a copy of the Morrow buffer switcher and try it on sample files.";

/// Tooltip for the Live Notes action.
const TOUR_HELP: &str =
    "Edit a Rust function and watch it update in a Markdown note. Both files stay in memory.";

/// The three stages of the first-minute customization flow.
const WORKSHOP_STEPS: [(&str, &str); 3] = [
    ("1", "Live draft"),
    ("2", "Sandbox preview"),
    ("3", "Install copy"),
];

/// Horizontal padding of the centered start page column: fits 1050×640 cleanly and keeps
/// generous room on narrow/mobile windows.
const PAGE_PAD_X: f32 = 24.0;

/// The page: a calm wordmark header, the first-minute invitation to change Zeile in Morrow
/// with Live Notes and file actions beside it, then keymaps, themes, and recent projects.
/// Everything that acts sits in the first screenful of a 1050×640 window; the rest reflows
/// gracefully down to mobile widths and scrolls.
pub(crate) fn start_page(t: &Theme, page: &StartPage) -> El {
    let column = col()
        .key("start-page")
        .role("region")
        .label("Zeile start page")
        .w_full()
        .max_w(860.0)
        .min_w(0.0)
        .px(PAGE_PAD_X)
        .pt(16.0)
        .pb(24.0)
        .gap(15.0)
        .child(wordmark(t))
        .child(hero(t))
        .child(section(
            t,
            "Keymap",
            "Switch anytime",
            keymaps(t, &page.keymap),
        ))
        .child(section(t, "Theme", "Live preview", themes(t, &page.theme)))
        .child(section(t, "Recent projects", "", recents(t, page)));
    row()
        .key("start")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.bg)
        .radial_gradient(
            [0.5, 0.0],
            [780.0, 300.0],
            [
                (0.0, t.caret.alpha(if t.dark { 0.13 } else { 0.08 })),
                (0.55, t.accent_glow.alpha(if t.dark { 0.07 } else { 0.04 })),
                (1.0, Color::TRANSPARENT),
            ],
        )
        .scroll(ScrollSpec::default())
        .justify_center()
        .child(column)
}

/// Shared keyboard-focus, pointer, and ARIA defaults for interactive controls on the start page.
fn interactive(e: El, t: &Theme, role: &'static str) -> El {
    e.role(role)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .focus_ring(1.5, 1.0, t.accent)
}

fn wordmark(t: &Theme) -> El {
    row()
        .key("start-wordmark")
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .center_y()
        .child(
            el().size(30.0, 30.0)
                .radius(8.0)
                .fill(t.caret)
                .center()
                .shrink_by(0.0)
                .shadow(6.0, 18.0, t.caret.alpha(0.3))
                .child(
                    text("z")
                        .font(TextStyle::new(19.0, 850.0))
                        .color(t.on_caret),
                ),
        )
        .child(
            text("zeile")
                .font(TextStyle::new(22.0, 760.0))
                .color(t.text)
                .nowrap(),
        )
        .child(el().grow(1.0).min_w(0.0))
        .child(interactive(
            el().key("start-close")
                .size(28.0, 28.0)
                .radius(7.0)
                .center()
                .shrink_by(0.0)
                .hover_fill(t.raised)
                .label("Close start page")
                .help("Close")
                .on_press(|s: &mut UiState| s.host.command(UiCommand::CloseStartPage))
                .child(icons::glyph("x", 15.0, t.dim)),
            t,
            "button",
        ))
}

/// The first-minute invitation: a clear headline and concrete promise, a live Morrow preview
/// of the one-line buffer-switcher filter and sandbox/install flow, the amber "Make Zeile
/// yours" primary CTA, and Live Notes plus file actions right beside it.
fn hero(t: &Theme) -> El {
    let buttons = row()
        .key("start-actions")
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(8.0, 8.0)
        .center_y()
        .child(primary_action(t))
        .child(live_notes_action(t))
        .child(quiet_action(
            t,
            "start-open",
            "file",
            "Open File",
            "Open a file from this workspace",
            UiCommand::OpenFilePicker,
        ))
        .child(quiet_action(
            t,
            "start-note",
            "file-plus",
            "New Note",
            "Create a new Markdown note",
            UiCommand::NewNote,
        ))
        .child(quiet_action(
            t,
            "start-environments",
            "layers",
            "Environments",
            "Preview and launch preset or saved environments in an isolated window",
            UiCommand::OpenEnvironments,
        ));
    col()
        .key("start-hero")
        .role("region")
        .label("Make Zeile yours")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .gap(8.0)
        .radius(14.0)
        .fill(t.raised)
        .radial_gradient(
            [0.08, 0.0],
            [420.0, 200.0],
            [
                (0.0, t.caret.alpha(if t.dark { 0.09 } else { 0.07 })),
                (1.0, Color::TRANSPARENT),
            ],
        )
        .border(1.0, t.caret.alpha(if t.dark { 0.30 } else { 0.38 }))
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(HERO_HEADLINE)
                        .key("start-pitch")
                        .font(TextStyle::new(19.0, 720.0))
                        .color(t.heading)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    text(HERO_SUBTITLE)
                        .key("start-subtitle")
                        .font(TextStyle::new(12.5, 450.0))
                        .color(t.muted)
                        .min_w(0.0)
                        .wrap(),
                ),
        )
        .child(draft_preview(t))
        .child(buttons)
}

/// Compact live-draft preview inside the hero: names the Morrow buffer switcher, shows the
/// exact one-line filter for unsaved files, and lays out the three-step sandbox-to-install
/// flow so the person knows what happens before they click.
fn draft_preview(t: &Theme) -> El {
    let file_badge = row()
        .min_w(0.0)
        .gap(5.0)
        .center_y()
        .child(icons::glyph("file-code", 12.5, t.keyword))
        .child(
            text("my_buffers.mr")
                .font(TextStyle::new(11.0, 650.0).mono())
                .color(t.text)
                .nowrap(),
        )
        .child(
            text("· unsaved files only")
                .font(TextStyle::new(11.0, 450.0))
                .color(t.muted)
                .nowrap(),
        );

    let mut flow = row()
        .key("start-flow")
        .min_w(0.0)
        .flex_wrap()
        .gaps(5.0, 4.0)
        .center_y();
    for (idx, (num, label)) in WORKSHOP_STEPS.iter().enumerate() {
        if idx > 0 {
            flow = flow.child(icons::glyph("chevron-right", 10.5, t.dim));
        }
        flow = flow.child(
            row()
                .gap(4.0)
                .center_y()
                .child(
                    el().size(15.0, 15.0)
                        .radius(4.0)
                        .center()
                        .shrink_by(0.0)
                        .fill(if idx == 0 {
                            t.caret.alpha(if t.dark { 0.22 } else { 0.18 })
                        } else {
                            t.raised
                        })
                        .border(
                            1.0,
                            if idx == 0 {
                                t.caret.alpha(0.45)
                            } else {
                                t.hairline_strong
                            },
                        )
                        .child(
                            text(*num)
                                .font(TextStyle::new(9.5, 700.0).mono())
                                .color(if idx == 0 { t.text } else { t.muted }),
                        ),
                )
                .child(
                    text(*label)
                        .font(TextStyle::new(11.0, 500.0))
                        .color(t.muted)
                        .nowrap(),
                ),
        );
    }

    let header = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(10.0, 5.0)
        .center_y()
        .child(file_badge)
        .child(el().grow(1.0).min_w(0.0))
        .child(flow);

    let diff_line = row()
        .key("start-draft-line")
        .w_full()
        .min_w(0.0)
        .px(9.0)
        .py(4.0)
        .gap(8.0)
        .radius(6.0)
        .center_y()
        .fill(t.diff_add_bg)
        .border(1.0, t.success.alpha(if t.dark { 0.25 } else { 0.32 }))
        .child(
            text("+")
                .font(TextStyle::new(11.5, 750.0).mono())
                .color(t.success)
                .shrink_by(0.0)
                .nowrap(),
        )
        .child(
            text(WORKSHOP_FILTER_LINE)
                .font(TextStyle::new(11.5, 500.0).mono())
                .color(t.text)
                .spans(draft_line_spans(t, WORKSHOP_FILTER_LINE))
                .min_w(0.0)
                .wrap(),
        );

    col()
        .key("start-draft-preview")
        .w_full()
        .min_w(0.0)
        .px(11.0)
        .py(8.0)
        .gap(6.0)
        .radius(10.0)
        .fill(t.code_bg)
        .border(1.0, t.hairline)
        .child(header)
        .child(diff_line)
}

/// Morrow syntax spans for the one-line filter preview, by byte range.
fn draft_line_spans(t: &Theme, line: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let end = line[i..]
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .map_or(line.len(), |offset| i + offset);
            let word = &line[i..end];
            let preceded_by_dot = i > 0 && bytes[i - 1] == b'.';
            let tone = match word {
                "const" | "true" | "if" | "else" | "continue" | "return" | "let" | "for" | "in" => {
                    Some(t.keyword)
                }
                _ if preceded_by_dot => Some(t.attribute),
                _ => None,
            };
            if let Some(color) = tone {
                spans.push(Span::new(i, end).color(color));
            }
            i = end;
        } else if matches!(b, b'!' | b'{' | b'}' | b'.') {
            spans.push(Span::new(i, i + 1).color(t.operator));
            i += 1;
        } else {
            i += 1;
        }
    }
    spans
}

/// The amber primary call to action: opens the live Morrow buffer switcher draft.
fn primary_action(t: &Theme) -> El {
    motion::quick(interactive(
        row()
            .key("start-make-yours")
            .h(36.0)
            .px(15.0)
            .gap(8.0)
            .radius(10.0)
            .center_y()
            .fill(t.caret)
            .shadow(4.0, 16.0, t.caret.alpha(0.35))
            .press_scale(0.97)
            .label("Make Zeile yours")
            .help(WORKSHOP_HELP)
            .on_press(|s: &mut UiState| s.host.command(UiCommand::MakeZeileYours))
            .child(icons::glyph("sparkles", 15.0, t.on_caret))
            .child(
                text("Make Zeile yours")
                    .font(TextStyle::new(13.0, 700.0))
                    .color(t.on_caret)
                    .nowrap(),
            )
            .child(icons::glyph("chevron-right", 14.0, t.on_caret)),
        t,
        "button",
    ))
}

/// Secondary featured tour action: keeps Live Notes immediately reachable beside the hero CTA.
fn live_notes_action(t: &Theme) -> El {
    motion::quick(interactive(
        row()
            .key("start-tour")
            .h(36.0)
            .px(13.0)
            .gap(7.0)
            .radius(10.0)
            .center_y()
            .fill(t.accent_soft)
            .border(1.0, t.accent.alpha(if t.dark { 0.45 } else { 0.5 }))
            .hover_border(t.accent)
            .press_scale(0.97)
            .label("Try Live Notes")
            .help(TOUR_HELP)
            .on_press(|s: &mut UiState| s.host.command(UiCommand::StartTour))
            .child(icons::glyph("book-open", 14.0, t.accent))
            .child(
                text("Live Notes")
                    .font(TextStyle::new(12.5, 650.0))
                    .color(t.text)
                    .nowrap(),
            ),
        t,
        "button",
    ))
}

fn quiet_action(
    t: &Theme,
    key: &str,
    icon_name: &str,
    label: &str,
    help: &str,
    cmd: UiCommand,
) -> El {
    motion::quick(interactive(
        row()
            .key(key.to_owned())
            .h(36.0)
            .px(13.0)
            .gap(7.0)
            .radius(10.0)
            .center_y()
            .fill(t.float)
            .border(1.0, t.hairline_strong)
            .hover_border(t.dim)
            .press_scale(0.97)
            .label(label.to_owned())
            .help(help.to_owned())
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(icons::glyph(icon_name, 14.0, t.muted))
            .child(
                text(label.to_owned())
                    .font(TextStyle::new(12.5, 600.0))
                    .color(t.text)
                    .nowrap(),
            ),
        t,
        "button",
    ))
}

fn section(t: &Theme, title: &str, note: &str, body: El) -> El {
    let mut head = row().w_full().min_w(0.0).gap(8.0).center_y().child(
        text(title.to_owned())
            .font(TextStyle::new(12.0, 650.0))
            .color(t.muted)
            .nowrap(),
    );
    if !note.is_empty() {
        head = head.child(el().grow(1.0).min_w(0.0)).child(
            text(note.to_owned())
                .font(TextStyle::new(11.0, 450.0))
                .color(t.dim)
                .nowrap(),
        );
    }
    col().w_full().min_w(0.0).gap(7.0).child(head).child(body)
}

/// The six homes as compact cards, three to a row while they fit and fewer as the window
/// narrows. Each card's chords live in its tooltip, so the grid stays two short rows.
fn keymaps(t: &Theme, active: &str) -> El {
    let mut grid = el()
        .key("start-keymaps")
        .role("radiogroup")
        .label("Keymap")
        .w_full()
        .min_w(0.0)
        .auto_fit_columns(KEYMAP_MIN_W)
        .gap(8.0);
    for home in &KEYMAPS {
        grid = grid.child(home_card(t, home, active));
    }
    grid
}

/// A keymap card's narrowest width: below three of these the grid drops a column.
const KEYMAP_MIN_W: f32 = 200.0;

fn home_card(t: &Theme, home: &Home, active: &str) -> El {
    let Home {
        id,
        name,
        badge,
        tagline,
        chords,
    } = *home;
    let on = active.eq_ignore_ascii_case(id);
    motion::quick(interactive(
        row()
            .key(format!("start-keymap-{id}"))
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(8.0)
            .gap(10.0)
            .radius(10.0)
            .center_y()
            .fill(if on { t.accent_soft } else { t.raised })
            .border(1.0, if on { t.accent } else { t.hairline })
            .hover_border(if on { t.accent } else { t.hairline_strong })
            .press_scale(0.98)
            .checked(on)
            .label(format!("Use the {name} keymap"))
            .help(format!("{tagline}. Try {}", chords.join(", ")))
            .on_press(move |s: &mut UiState| {
                s.host.command(UiCommand::SelectKeymap(id.to_owned()));
            })
            .child(
                el().w(26.0)
                    .h(20.0)
                    .radius(5.0)
                    .center()
                    .shrink_by(0.0)
                    .fill(if on { t.accent } else { Color::TRANSPARENT })
                    .border(1.0, if on { t.accent } else { t.hairline_strong })
                    .child(
                        text(badge)
                            .font(TextStyle::new(10.0, 750.0).mono())
                            .color(if on { t.on_accent } else { t.muted }),
                    ),
            )
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(1.0)
                    .child(
                        text(name)
                            .font(TextStyle::new(13.5, 650.0))
                            .color(t.text)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        text(tagline)
                            .key(format!("start-keymap-{id}-tagline"))
                            .font(TextStyle::new(11.0, 450.0))
                            .color(t.muted)
                            .min_w(0.0)
                            .truncate(),
                    ),
            )
            .child(if on {
                icons::glyph("check", 14.0, t.accent)
            } else {
                el()
            }),
        t,
        "radio",
    ))
}

fn themes(t: &Theme, active: &str) -> El {
    let mut r = row()
        .key("start-themes")
        .role("radiogroup")
        .label("Theme")
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(8.0, 8.0);
    for (id, name) in THEMES {
        let p = Theme::from_palette(&ThemePalette::named(id));
        let on = active.eq_ignore_ascii_case(id);
        r = r.child(motion::quick(interactive(
            row()
                .key(format!("start-theme-{id}"))
                .px(10.0)
                .py(7.0)
                .gap(9.0)
                .radius(10.0)
                .center_y()
                .fill(p.bg)
                .border(
                    if on { 1.5 } else { 1.0 },
                    if on { t.accent } else { t.hairline_strong },
                )
                .hover_border(t.accent)
                .press_scale(0.98)
                .checked(on)
                .label(format!("Use {name}"))
                .help(if on {
                    format!("{name} (active theme)")
                } else {
                    format!("Switch to {name}")
                })
                .on_press(move |s: &mut UiState| {
                    s.host.command(UiCommand::SelectTheme(id.to_owned()));
                })
                .child(
                    row()
                        .gap(3.0)
                        .shrink_by(0.0)
                        .child(el().size(10.0, 10.0).radius(5.0).fill(p.caret))
                        .child(el().size(10.0, 10.0).radius(5.0).fill(p.keyword))
                        .child(el().size(10.0, 10.0).radius(5.0).fill(p.string))
                        .child(el().size(10.0, 10.0).radius(5.0).fill(p.function)),
                )
                .child(
                    text(name)
                        .font(TextStyle::new(12.5, 600.0))
                        .color(p.text)
                        .nowrap(),
                )
                .children(on.then(|| icons::glyph("check", 12.5, p.accent))),
            t,
            "radio",
        )));
    }
    r
}

fn recents(t: &Theme, page: &StartPage) -> El {
    if page.recent.is_empty() {
        return row()
            .key("start-recents-empty")
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(10.0)
            .gap(8.0)
            .radius(10.0)
            .center_y()
            .border(1.0, t.hairline)
            .child(icons::glyph("folder", 14.0, t.dim))
            .child(
                text("No recent projects yet.")
                    .font(TextStyle::new(12.0, 450.0))
                    .color(t.muted)
                    .min_w(0.0)
                    .wrap(),
            );
    }
    let mut c = col()
        .key("start-recents")
        .w_full()
        .min_w(0.0)
        .radius(10.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .clip_rounded(10.0);
    for (i, p) in page.recent.iter().enumerate() {
        if i > 0 {
            c = c.child(el().w_full().h(1.0).fill(t.hairline));
        }
        let path = p.path.clone();
        c = c.child(interactive(
            row()
                .key(format!("start-recent-{i}"))
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(6.0)
                .gap(10.0)
                .center_y()
                .hover_fill(t.float)
                .label(format!("Open {}", p.name))
                .help(p.path.clone())
                .on_press(move |s: &mut UiState| {
                    s.host.command(UiCommand::OpenRecentProject(path.clone()));
                })
                .child(icons::glyph("folder", 14.0, t.accent))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            text(p.name.clone())
                                .font(TextStyle::new(12.5, 600.0))
                                .color(t.text)
                                .min_w(0.0)
                                .truncate(),
                        )
                        .child(
                            text(p.path.clone())
                                .font(TextStyle::new(11.0, 450.0))
                                .color(t.dim)
                                .min_w(0.0)
                                .truncate_head(),
                        ),
                )
                .child(
                    text(p.when.clone())
                        .font(TextStyle::new(11.0, 450.0))
                        .color(t.dim)
                        .shrink_by(0.0)
                        .nowrap(),
                ),
            t,
            "button",
        ));
    }
    c
}

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime};
    use zeile_core::Workspace;

    use crate::host::{LaunchSpec, RecentProject, StartPage, UiCommand};
    use crate::metrics::STATUS_H;
    use crate::simple::SimpleHost;
    use crate::state::UiState;
    use crate::theme::{Theme, ThemePalette};

    const ACTION_KEYS: [&str; 5] = [
        "start-make-yours",
        "start-tour",
        "start-open",
        "start-note",
        "start-environments",
    ];

    const KEYMAP_KEYS: [&str; 6] = [
        "start-keymap-helix",
        "start-keymap-neovim",
        "start-keymap-doom",
        "start-keymap-emacs",
        "start-keymap-vscode",
        "start-keymap-zed",
    ];

    const THEME_KEYS: [&str; 3] = [
        "start-theme-zeile-dark",
        "start-theme-zeile-light",
        "start-theme-tokyo-night",
    ];

    fn runtime_with_theme(size: (f32, f32), recent: usize, theme: &str) -> Runtime<UiState> {
        let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
        host.set_theme(ThemePalette::named(theme), theme);
        host.set_start_page(Some(StartPage {
            recent: (0..recent)
                .map(|i| RecentProject {
                    name: format!("project-{i}"),
                    path: format!("/Users/dev/workspaces/long-path/project-{i}"),
                    when: "today".into(),
                })
                .collect(),
            keymap: "helix".into(),
            theme: theme.into(),
        }));
        let mut rt = crate::build_app(Box::new(host), LaunchSpec::default())
            .headless_runtime(size, Env::new(true, 2.0));
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    fn runtime(size: (f32, f32), recent: usize) -> Runtime<UiState> {
        runtime_with_theme(size, recent, "zeile-dark")
    }

    fn rect(rt: &Runtime<UiState>, key: &str) -> [f32; 4] {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .map(|e| e.rect)
            .unwrap_or_else(|| panic!("{key} is laid out"))
    }

    fn texts(rt: &Runtime<UiState>) -> Vec<String> {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| e.text)
            .collect()
    }

    fn inside(r: [f32; 4], size: (f32, f32)) -> bool {
        let [x, y, w, h] = r;
        x >= 0.0 && y >= 0.0 && w > 0.0 && h > 0.0 && x + w <= size.0 + 0.5 && y + h <= size.1 + 0.5
    }

    fn inside_canvas(r: [f32; 4], size: (f32, f32)) -> bool {
        inside(r, (size.0, size.1 - STATUS_H))
    }

    fn disjoint(a: [f32; 4], b: [f32; 4]) -> bool {
        a[0] + a[2] <= b[0] + 0.5
            || b[0] + b[2] <= a[0] + 0.5
            || a[1] + a[3] <= b[1] + 0.5
            || b[1] + b[3] <= a[1] + 0.5
    }

    fn commands(rt: &Runtime<UiState>) -> Vec<UiCommand> {
        rt.state
            .host_as::<SimpleHost>()
            .expect("a simple host")
            .commands()
            .to_vec()
    }

    #[test]
    fn six_homes_in_a_three_by_two_grid() {
        let ids: Vec<&str> = super::KEYMAPS.iter().map(|h| h.id).collect();
        assert_eq!(ids.len(), 6);
        for preset in zeile_core::KeymapPreset::ALL {
            assert!(ids.contains(&preset.id()), "{preset:?} has a card");
        }
        let vscode = super::KEYMAPS.iter().find(|h| h.id == "vscode").unwrap();
        assert_eq!(vscode.tagline, "Modeless · Ctrl/Cmd+P, Ctrl/Cmd+S");
        let zed = super::KEYMAPS.iter().find(|h| h.id == "zed").unwrap();
        assert_eq!(zed.tagline, "Modeless · Ctrl/Cmd+P, Ctrl/Cmd+J");

        // On a laptop window the homes sit three to a row, modal homes on top.
        let rt = runtime((1050.0, 640.0), 0);
        let row_of = |id: &str| rect(&rt, &format!("start-keymap-{id}"))[1].round();
        let (top, bottom) = (row_of("helix"), row_of("emacs"));
        assert!(bottom > top, "two rows: {top} then {bottom}");
        for id in ["neovim", "doom"] {
            assert_eq!(row_of(id), top, "{id} shares the modal row");
        }
        for id in ["vscode", "zed"] {
            assert_eq!(row_of(id), bottom, "{id} shares the modeless row");
        }
    }

    #[test]
    fn a_laptop_window_shows_every_action_and_choice_without_scrolling() {
        let size = (1050.0, 640.0);
        let rt = runtime(size, 8);
        for key in [
            "start-wordmark",
            "start-hero",
            "start-pitch",
            "start-draft-preview",
            "start-draft-line",
            "start-flow",
        ]
        .into_iter()
        .chain(ACTION_KEYS)
        .chain(KEYMAP_KEYS)
        .chain(THEME_KEYS)
        {
            assert!(
                inside_canvas(rect(&rt, key), size),
                "{key} sits cleanly above the status line on 1050×640: {:?}",
                rect(&rt, key)
            );
        }

        // "Make Zeile yours" leads: first action, left of Live Notes and Open File, above keymaps.
        let hero_cta = rect(&rt, "start-make-yours");
        let tour = rect(&rt, "start-tour");
        let open = rect(&rt, "start-open");
        assert!(hero_cta[0] < tour[0], "Make Zeile yours leads Live Notes");
        assert!(tour[0] < open[0], "Live Notes sits beside Open File");
        assert!(
            hero_cta[1] < rect(&rt, "start-keymap-helix")[1],
            "the primary CTA sits above the keymaps"
        );
        let hero_rect = rect(&rt, "start-hero");
        let keymaps_rect = rect(&rt, "start-keymaps");
        let themes_rect = rect(&rt, "start-themes");
        assert!(
            hero_rect[1] + hero_rect[3] <= keymaps_rect[1] + 0.5,
            "hero sits cleanly above keymaps"
        );
        assert!(
            keymaps_rect[1] + keymaps_rect[3] <= themes_rect[1] + 0.5,
            "keymaps sit cleanly above themes"
        );
        for (i, a) in ACTION_KEYS.iter().enumerate() {
            for b in &ACTION_KEYS[i + 1..] {
                assert!(
                    disjoint(rect(&rt, a), rect(&rt, b)),
                    "{a} and {b} do not overlap"
                );
            }
        }

        // The hero copy clearly invites editing the Morrow buffer switcher and installing a copy.
        let shown = texts(&rt);
        assert!(
            shown.iter().any(|s| s == "Make Zeile yours"),
            "primary button label is rendered: {shown:?}"
        );
        assert!(
            shown.iter().any(|s| s == "Live Notes"),
            "Live Notes button stays visible: {shown:?}"
        );
        assert!(
            shown.iter().any(|s| s == "my_buffers.mr"),
            "buffer switcher draft filename is shown: {shown:?}"
        );
        assert!(
            shown.iter().any(|s| s == super::WORKSHOP_FILTER_LINE),
            "one-line unsaved filter is previewed: {shown:?}"
        );
        assert!(
            shown.iter().any(|s| s == "Sandbox preview")
                && shown.iter().any(|s| s == "Install copy"),
            "sandbox preview and install copy flow is visible: {shown:?}"
        );

        // All previous projects remain reachable by scrolling.
        assert!(rt.find("start-recent-7").is_some());
    }

    #[test]
    fn narrow_and_mobile_windows_reflow_instead_of_overflowing() {
        for size in [(560.0, 640.0), (390.0, 640.0), (360.0, 640.0)] {
            let rt = runtime(size, 2);
            for key in [
                "start-wordmark",
                "start-close",
                "start-hero",
                "start-pitch",
                "start-subtitle",
                "start-draft-preview",
                "start-draft-line",
                "start-flow",
                "start-recent-0",
            ]
            .into_iter()
            .chain(ACTION_KEYS)
            .chain(KEYMAP_KEYS)
            .chain(THEME_KEYS)
            {
                let [x, _, w, h] = rect(&rt, key);
                assert!(
                    x >= 0.0 && w > 0.0 && h > 0.0 && x + w <= size.0 + 0.5,
                    "{key} fits across {size:?}: x={x}, w={w}, h={h}"
                );
            }
            assert!(
                inside_canvas(rect(&rt, "start-make-yours"), size),
                "Make Zeile yours stays on screen at {size:?}"
            );
            assert!(
                inside_canvas(rect(&rt, "start-tour"), size),
                "Live Notes stays on screen at {size:?}"
            );
            for (i, a) in ACTION_KEYS.iter().enumerate() {
                for b in &ACTION_KEYS[i + 1..] {
                    assert!(
                        disjoint(rect(&rt, a), rect(&rt, b)),
                        "{a} and {b} do not overlap at {size:?}"
                    );
                }
            }
        }

        // At 560px the keymap grid drops from three columns to two.
        let rt_560 = runtime((560.0, 640.0), 1);
        let helix_560 = rect(&rt_560, "start-keymap-helix")[1].round();
        assert!(
            rect(&rt_560, "start-keymap-doom")[1].round() > helix_560,
            "560px drops below three columns"
        );

        // At 360px mobile width the keymap grid stacks to a single column.
        let rt_360 = runtime((360.0, 640.0), 1);
        let helix_360 = rect(&rt_360, "start-keymap-helix")[1].round();
        assert!(
            rect(&rt_360, "start-keymap-neovim")[1].round() > helix_360,
            "360px mobile stacks keymaps to one column"
        );
    }

    #[test]
    fn make_zeile_yours_and_live_notes_dispatch_their_commands() {
        let mut rt = runtime((1050.0, 640.0), 0);
        rt.click("start-make-yours");
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            commands(&rt).contains(&UiCommand::MakeZeileYours),
            "{:?}",
            commands(&rt)
        );

        rt.click("start-tour");
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            commands(&rt).contains(&UiCommand::StartTour),
            "{:?}",
            commands(&rt)
        );

        rt.click("start-open");
        rt.frame(1.0 / 60.0);
        rt.click("start-environments");
        rt.frame(1.0 / 60.0);
        rt.click("start-note");
        rt.frame(1.0 / 60.0);
        let cmds = commands(&rt);
        assert!(cmds.contains(&UiCommand::OpenFilePicker), "{cmds:?}");
        assert!(cmds.contains(&UiCommand::OpenEnvironments), "{cmds:?}");
        assert!(cmds.contains(&UiCommand::NewNote), "{cmds:?}");
    }

    #[test]
    fn interactive_controls_expose_accessibility_roles_in_dark_and_light_themes() {
        for theme in ["zeile-dark", "zeile-light"] {
            let rt = runtime_with_theme((1050.0, 640.0), 1, theme);
            let elems = rt.elements();
            let role_of = |key: &str| {
                elems
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .map(|e| e.role)
            };

            assert_eq!(role_of("start-page"), Some("region"), "{theme}");
            assert_eq!(role_of("start-hero"), Some("region"), "{theme}");
            assert_eq!(role_of("start-keymaps"), Some("radiogroup"), "{theme}");
            assert_eq!(role_of("start-themes"), Some("radiogroup"), "{theme}");

            for key in ACTION_KEYS
                .into_iter()
                .chain(["start-close", "start-recent-0"])
            {
                assert_eq!(role_of(key), Some("button"), "{key} in {theme}");
            }
            for key in KEYMAP_KEYS.into_iter().chain(THEME_KEYS) {
                assert_eq!(role_of(key), Some("radio"), "{key} in {theme}");
            }
        }
    }

    #[test]
    fn draft_line_spans_are_valid_and_sorted() {
        let t = Theme::from_palette(&ThemePalette::dark());
        let spans = super::draft_line_spans(&t, super::WORKSHOP_FILTER_LINE);
        assert!(!spans.is_empty());
        let mut prev_end = 0;
        for span in spans {
            let start = span.start as usize;
            let end = span.end as usize;
            assert!(start >= prev_end, "non-overlapping sorted spans");
            assert!(start < end);
            assert!(end <= super::WORKSHOP_FILTER_LINE.len());
            assert!(super::WORKSHOP_FILTER_LINE.is_char_boundary(start));
            assert!(super::WORKSHOP_FILTER_LINE.is_char_boundary(end));
            prev_end = end;
        }
    }
}
