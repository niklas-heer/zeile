//! The start page: the wordmark, four keymap homes, three signature themes, recent
//! projects, and quick actions.

use rune::tok::TextStyle;
use rune::{Color, El, ScrollSpec, col, el, row, text};

use crate::host::{StartPage, UiCommand};
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::theme::{Theme, ThemePalette};

/// The keymap homes: preset id, name, badge, and three signature chords.
const KEYMAPS: [(&str, &str, &str, [&str; 3]); 4] = [
    ("helix", "Helix", "HX", ["space f", "x", "g d"]),
    ("neovim", "Neovim", "NV", ["C-p", "dd", "g d"]),
    ("emacs", "Emacs", "EM", ["C-x C-f", "M-x", "C-s"]),
    ("doom", "Doom", "DM", ["SPC f f", "SPC :", "g d"]),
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
    let mut r = row().w_full().min_w(0.0).gap(10.0);
    for (id, name, badge, chords) in KEYMAPS {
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
        r = r.child(motion::quick(
            col()
                .key(format!("start-keymap-{id}"))
                .grow(1.0)
                .w(0.0)
                .min_w(0.0)
                .px(14.0)
                .py(12.0)
                .gap(8.0)
                .radius(12.0)
                .fill(if on { t.accent_soft } else { t.raised })
                .border(1.0, if on { t.accent } else { t.hairline })
                .hover_border(if on { t.accent } else { t.hairline_strong })
                .press_scale(0.98)
                .label(format!("Use the {name} keymap"))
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
                .child(chips),
        ));
    }
    r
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
