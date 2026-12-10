//! The start page: the wordmark, six keymap homes, three signature themes, recent
//! projects, and quick actions.

use rune::tok::TextStyle;
use rune::{Color, El, ScrollSpec, col, el, row, text};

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

/// The page.
pub(crate) fn start_page(t: &Theme, page: &StartPage) -> El {
    let column = col()
        .key("start-page")
        .w_full()
        .max_w(820.0)
        .min_w(0.0)
        .px(40.0)
        .py(48.0)
        .gap(30.0)
        .child(wordmark(t))
        .child(section(t, "Pick a keymap home", keymaps(t, &page.keymap)))
        .child(section(t, "Pick a look", themes(t, &page.theme)))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(28.0)
                .items_start()
                .child(col().grow(1.0).min_w(0.0).child(section(
                    t,
                    "Recent projects",
                    recents(t, page),
                )))
                .child(col().w(240.0).child(section(t, "Start", actions(t)))),
        );
    row()
        .key("start")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.bg)
        .radial_gradient(
            [0.5, 0.0],
            [760.0, 360.0],
            [
                (0.0, t.accent_glow.alpha(if t.dark { 0.2 } else { 0.12 })),
                (1.0, Color::TRANSPARENT),
            ],
        )
        .scroll(ScrollSpec::default())
        .justify_center()
        .child(column)
}

fn wordmark(t: &Theme) -> El {
    row()
        .key("start-wordmark")
        .w_full()
        .gap(14.0)
        .center_y()
        .child(
            el().size(44.0, 44.0)
                .radius(12.0)
                .fill(t.caret)
                .center()
                .shadow(8.0, 24.0, t.caret.alpha(0.35))
                .child(
                    text("z")
                        .font(TextStyle::new(28.0, 850.0))
                        .color(t.on_caret),
                ),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("zeile")
                        .font(TextStyle::new(34.0, 760.0))
                        .color(t.text),
                )
                .child(
                    text("A programmable editor. Choose how it feels, then open something.")
                        .font(TextStyle::new(13.0, 450.0))
                        .color(t.muted)
                        .min_w(0.0)
                        .wrap(),
                ),
        )
        .child(
            el().key("start-close")
                .size(28.0, 28.0)
                .radius(7.0)
                .center()
                .hover_fill(t.raised)
                .label("Close start page")
                .help("Close")
                .on_press(|s: &mut UiState| s.host.command(UiCommand::CloseStartPage))
                .child(icons::glyph("x", 15.0, t.dim)),
        )
}

fn section(t: &Theme, title: &str, body: El) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(
            text(title.to_owned())
                .font(TextStyle::new(12.0, 600.0))
                .color(t.muted),
        )
        .child(body)
}

fn keymaps(t: &Theme, active: &str) -> El {
    let mut grid = col().key("start-keymaps").w_full().min_w(0.0).gap(10.0);
    for (r, homes) in KEYMAPS.chunks(3).enumerate() {
        let mut line = row()
            .key(format!("start-keymap-row-{r}"))
            .w_full()
            .min_w(0.0)
            .gap(10.0);
        for home in homes {
            line = line.child(home_card(t, home, active));
        }
        grid = grid.child(line);
    }
    grid
}

fn home_card(t: &Theme, home: &Home, active: &str) -> El {
    let Home {
        id,
        name,
        badge,
        tagline,
        chords,
    } = *home;
    let on = active.eq_ignore_ascii_case(id);
    let mut chips = row().gap(4.0).flex_wrap().gaps(4.0, 4.0);
    for c in chords {
        chips = chips.child(
            el().px(5.0)
                .h(17.0)
                .radius(4.0)
                .center()
                .fill(t.float)
                .border(1.0, t.hairline_strong)
                .child(
                    text(c)
                        .font(TextStyle::new(10.0, 600.0).mono())
                        .color(t.muted)
                        .nowrap(),
                ),
        );
    }
    motion::quick(
        col()
            .key(format!("start-keymap-{id}"))
            .grow(1.0)
            .w(0.0)
            .min_w(0.0)
            .px(14.0)
            .py(12.0)
            .gap(7.0)
            .radius(12.0)
            .fill(if on { t.accent_soft } else { t.raised })
            .border(1.0, if on { t.accent } else { t.hairline })
            .hover_border(if on { t.accent } else { t.hairline_strong })
            .press_scale(0.98)
            .label(format!("Use the {name} keymap"))
            .help(tagline)
            .on_press(move |s: &mut UiState| {
                s.host.command(UiCommand::SelectKeymap(id.to_owned()));
            })
            .child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(
                        el().px(5.0)
                            .h(18.0)
                            .radius(4.0)
                            .center()
                            .border(1.0, t.hairline_strong)
                            .child(
                                text(badge)
                                    .font(TextStyle::new(10.0, 750.0).mono())
                                    .color(if on { t.accent } else { t.muted }),
                            ),
                    )
                    .child(text(name).font(TextStyle::new(14.0, 650.0)).color(t.text)),
            )
            .child(
                text(tagline)
                    .key(format!("start-keymap-{id}-tagline"))
                    .font(TextStyle::new(11.5, 450.0))
                    .color(t.muted)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(chips),
    )
}

fn themes(t: &Theme, active: &str) -> El {
    let mut r = row().w_full().gap(10.0).flex_wrap().gaps(10.0, 10.0);
    for (id, name) in THEMES {
        let p = Theme::from_palette(&ThemePalette::named(id));
        let on = active.eq_ignore_ascii_case(id);
        r = r.child(motion::quick(
            row()
                .key(format!("start-theme-{id}"))
                .px(10.0)
                .py(8.0)
                .gap(10.0)
                .radius(10.0)
                .center_y()
                .fill(p.bg)
                .border(
                    if on { 1.5 } else { 1.0 },
                    if on { t.accent } else { t.hairline_strong },
                )
                .press_scale(0.98)
                .label(format!("Use {name}"))
                .on_press(move |s: &mut UiState| {
                    s.host.command(UiCommand::SelectTheme(id.to_owned()));
                })
                .child(
                    row()
                        .gap(3.0)
                        .child(el().size(10.0, 10.0).radius(5.0).fill(p.caret))
                        .child(el().size(10.0, 10.0).radius(5.0).fill(p.keyword))
                        .child(el().size(10.0, 10.0).radius(5.0).fill(p.string))
                        .child(el().size(10.0, 10.0).radius(5.0).fill(p.function)),
                )
                .child(text(name).font(TextStyle::new(12.5, 600.0)).color(p.text)),
        ));
    }
    r
}

fn recents(t: &Theme, page: &StartPage) -> El {
    if page.recent.is_empty() {
        return row()
            .w_full()
            .px(12.0)
            .py(14.0)
            .gap(8.0)
            .radius(10.0)
            .center_y()
            .fill(t.raised)
            .child(icons::glyph("folder", 14.0, t.dim))
            .child(
                text("No recent projects yet")
                    .font(TextStyle::new(12.0, 450.0))
                    .color(t.muted),
            );
    }
    let mut c = col()
        .w_full()
        .min_w(0.0)
        .radius(10.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .clip_rounded(10.0);
    for (i, p) in page.recent.iter().take(8).enumerate() {
        let path = p.path.clone();
        c = c.child(
            row()
                .key(format!("start-recent-{i}"))
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(8.0)
                .gap(10.0)
                .center_y()
                .hover_fill(t.float)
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
                        .nowrap(),
                ),
        );
    }
    c
}

fn actions(t: &Theme) -> El {
    let action = |key: &str, icon_name: &str, label: &str, cmd: UiCommand| {
        row()
            .key(key.to_owned())
            .w_full()
            .px(12.0)
            .py(9.0)
            .gap(10.0)
            .radius(9.0)
            .center_y()
            .fill(t.raised)
            .border(1.0, t.hairline)
            .hover_border(t.hairline_strong)
            .press_scale(0.98)
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(icons::glyph(icon_name, 14.0, t.muted))
            .child(
                text(label.to_owned())
                    .font(TextStyle::new(12.5, 600.0))
                    .color(t.text),
            )
    };
    col()
        .w_full()
        .gap(8.0)
        .child(action(
            "start-open",
            "file",
            "Open File",
            UiCommand::OpenFilePicker,
        ))
        .child(action(
            "start-note",
            "file-plus",
            "New Note",
            UiCommand::NewNote,
        ))
        .child(action(
            "start-tour",
            "compass",
            "60-second tour",
            UiCommand::StartTour,
        ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn six_homes_in_a_three_by_two_grid() {
        let ids: Vec<&str> = super::KEYMAPS.iter().map(|h| h.id).collect();
        assert_eq!(ids.len(), 6);
        for preset in zeile_core::KeymapPreset::ALL {
            assert!(ids.contains(&preset.id()), "{preset:?} has a card");
        }
        assert_eq!(super::KEYMAPS.chunks(3).count(), 2);
        let vscode = super::KEYMAPS.iter().find(|h| h.id == "vscode").unwrap();
        assert_eq!(vscode.tagline, "Modeless · Ctrl/Cmd+P, Ctrl/Cmd+S");
        let zed = super::KEYMAPS.iter().find(|h| h.id == "zed").unwrap();
        assert_eq!(zed.tagline, "Modeless · Ctrl/Cmd+P, Ctrl/Cmd+J");
    }
}
