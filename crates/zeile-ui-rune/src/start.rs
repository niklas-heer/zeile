//! The start page: the live-notes invitation with every action up top, then six keymap
//! homes, three signature themes, and recent projects.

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

/// The one line that says what the tour shows, so the first click is an informed one.
const TOUR_PITCH: &str = "Edit a Rust function and watch it update in a Markdown note.";

/// The reassurance under the pitch: the tour needs nothing from the person.
const TOUR_NOTE: &str = "Try it offline in a minute. Both files stay in memory.";

/// The page: a short header, the live-notes invitation with every action beside it, then
/// keymap, theme, and recent projects. Everything that acts sits in the first screenful of a
/// 1050×640 window; the rest reflows to one column and scrolls on narrower ones.
pub(crate) fn start_page(t: &Theme, page: &StartPage) -> El {
    let column = col()
        .key("start-page")
        .w_full()
        .max_w(860.0)
        .min_w(0.0)
        .px(32.0)
        .py(28.0)
        .gap(22.0)
        .child(wordmark(t))
        .child(hero(t))
        .child(section(t, "Keymap", keymaps(t, &page.keymap)))
        .child(section(t, "Theme", themes(t, &page.theme)))
        .child(section(t, "Recent projects", recents(t, page)));
    row()
        .key("start")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.bg)
        .radial_gradient(
            [0.5, 0.0],
            [760.0, 320.0],
            [
                (0.0, t.accent_glow.alpha(if t.dark { 0.18 } else { 0.1 })),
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
        .min_w(0.0)
        .gap(10.0)
        .center_y()
        .child(
            el().size(30.0, 30.0)
                .radius(8.0)
                .fill(t.caret)
                .center()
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
                .color(t.text),
        )
        .child(el().grow(1.0).min_w(0.0))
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

/// The invitation: the pitch, the reassurance, the amber "Try live notes" button, and the two
/// everyday actions beside it so nothing that acts ever sits below the fold.
fn hero(t: &Theme) -> El {
    let buttons = row()
        .key("start-actions")
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(8.0, 8.0)
        .center_y()
        .child(primary_action(t))
        .child(quiet_action(
            t,
            "start-open",
            "file",
            "Open File",
            UiCommand::OpenFilePicker,
        ))
        .child(quiet_action(
            t,
            "start-note",
            "file-plus",
            "New Note",
            UiCommand::NewNote,
        ));
    col()
        .key("start-hero")
        .w_full()
        .min_w(0.0)
        .px(20.0)
        .py(18.0)
        .gap(6.0)
        .radius(14.0)
        .fill(t.raised)
        .border(1.0, t.caret.alpha(if t.dark { 0.28 } else { 0.35 }))
        .child(
            text(TOUR_PITCH)
                .key("start-pitch")
                .font(TextStyle::new(19.0, 680.0))
                .color(t.text)
                .min_w(0.0)
                .wrap(),
        )
        .child(
            text(TOUR_NOTE)
                .font(TextStyle::new(12.5, 450.0))
                .color(t.muted)
                .min_w(0.0)
                .wrap(),
        )
        .child(el().h(8.0))
        .child(buttons)
}

/// The amber call to action: the brand color, its own glyph color, a soft glow.
fn primary_action(t: &Theme) -> El {
    motion::quick(
        row()
            .key("start-tour")
            .h(38.0)
            .px(16.0)
            .gap(8.0)
            .radius(10.0)
            .center_y()
            .fill(t.caret)
            .shadow(4.0, 16.0, t.caret.alpha(0.35))
            .press_scale(0.97)
            .label("Try live notes")
            .help(TOUR_PITCH)
            .on_press(|s: &mut UiState| s.host.command(UiCommand::StartTour))
            .child(icons::glyph("sparkles", 15.0, t.on_caret))
            .child(
                text("Try live notes")
                    .font(TextStyle::new(13.5, 700.0))
                    .color(t.on_caret)
                    .nowrap(),
            )
            .child(icons::glyph("chevron-right", 14.0, t.on_caret)),
    )
}

fn quiet_action(t: &Theme, key: &str, icon_name: &str, label: &str, cmd: UiCommand) -> El {
    motion::quick(
        row()
            .key(key.to_owned())
            .h(38.0)
            .px(14.0)
            .gap(8.0)
            .radius(10.0)
            .center_y()
            .fill(t.float)
            .border(1.0, t.hairline_strong)
            .hover_border(t.dim)
            .press_scale(0.97)
            .label(label.to_owned())
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(icons::glyph(icon_name, 14.0, t.muted))
            .child(
                text(label.to_owned())
                    .font(TextStyle::new(12.5, 600.0))
                    .color(t.text)
                    .nowrap(),
            ),
    )
}

fn section(t: &Theme, title: &str, body: El) -> El {
    let head = row().w_full().min_w(0.0).gap(8.0).center_y().child(
        text(title.to_owned())
            .font(TextStyle::new(12.0, 600.0))
            .color(t.muted),
    );
    col().w_full().min_w(0.0).gap(8.0).child(head).child(body)
}

/// The six homes as compact cards, three to a row while they fit and fewer as the window
/// narrows. Each card's chords live in its tooltip, so the grid stays two short rows.
fn keymaps(t: &Theme, active: &str) -> El {
    let mut grid = el()
        .key("start-keymaps")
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
    motion::quick(
        row()
            .key(format!("start-keymap-{id}"))
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(9.0)
            .gap(10.0)
            .radius(10.0)
            .center_y()
            .fill(if on { t.accent_soft } else { t.raised })
            .border(1.0, if on { t.accent } else { t.hairline })
            .hover_border(if on { t.accent } else { t.hairline_strong })
            .press_scale(0.98)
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
            .py(10.0)
            .gap(8.0)
            .radius(10.0)
            .center_y()
            .border(1.0, t.hairline)
            .child(icons::glyph("folder", 14.0, t.dim))
            .child(
                text("No recent projects yet.")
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
    for (i, p) in page.recent.iter().enumerate() {
        let path = p.path.clone();
        c = c.child(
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

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime};
    use zeile_core::Workspace;

    use crate::host::{LaunchSpec, RecentProject, StartPage, UiCommand};
    use crate::simple::SimpleHost;
    use crate::state::UiState;

    const KEYS: [&str; 9] = [
        "start-tour",
        "start-open",
        "start-note",
        "start-keymap-helix",
        "start-keymap-neovim",
        "start-keymap-doom",
        "start-keymap-emacs",
        "start-keymap-vscode",
        "start-keymap-zed",
    ];

    fn runtime(size: (f32, f32), recent: usize) -> Runtime<UiState> {
        let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
        host.set_start_page(Some(StartPage {
            recent: (0..recent)
                .map(|i| RecentProject {
                    name: format!("project-{i}"),
                    path: format!("/src/project-{i}"),
                    when: "today".into(),
                })
                .collect(),
            keymap: "helix".into(),
            theme: "zeile-dark".into(),
        }));
        let mut rt = crate::build_app(Box::new(host), LaunchSpec::default())
            .headless_runtime(size, Env::new(true, 2.0));
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    fn rect(rt: &Runtime<UiState>, key: &str) -> [f32; 4] {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .map(|e| e.rect)
            .unwrap_or_else(|| panic!("{key} is laid out"))
    }

    fn inside(r: [f32; 4], size: (f32, f32)) -> bool {
        let [x, y, w, h] = r;
        x >= 0.0 && y >= 0.0 && x + w <= size.0 + 0.5 && y + h <= size.1 + 0.5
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
        for key in KEYS
            .into_iter()
            .chain(["start-theme-zeile-dark", "start-theme-tokyo-night"])
        {
            assert!(
                inside(rect(&rt, key), size),
                "{key} is on screen: {:?}",
                rect(&rt, key)
            );
        }
        // "Try live notes" leads: it is the first action, above everything else that acts.
        let tour = rect(&rt, "start-tour");
        assert!(tour[0] < rect(&rt, "start-open")[0], "the tour comes first");
        assert!(
            tour[1] < rect(&rt, "start-keymap-helix")[1],
            "the tour sits above the keymaps"
        );
        // All previous projects remain reachable by scrolling.
        assert!(rt.find("start-recent-7").is_some());
    }

    #[test]
    fn a_narrow_window_reflows_instead_of_overflowing() {
        let size = (560.0, 640.0);
        let rt = runtime(size, 1);
        for key in KEYS {
            let [x, _, w, _] = rect(&rt, key);
            assert!(
                x >= 0.0 && x + w <= size.0 + 0.5,
                "{key} fits across: {x}+{w}"
            );
        }
        assert!(
            inside(rect(&rt, "start-tour"), size),
            "the tour stays on screen"
        );
        // Fewer than three homes per row once three no longer fit.
        let helix = rect(&rt, "start-keymap-helix")[1].round();
        assert!(
            rect(&rt, "start-keymap-doom")[1].round() > helix,
            "the grid drops a column"
        );
    }

    #[test]
    fn try_live_notes_starts_the_tour() {
        let mut rt = runtime((1050.0, 640.0), 0);
        rt.click("start-tour");
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(
            commands(&rt).contains(&UiCommand::StartTour),
            "{:?}",
            commands(&rt)
        );
    }
}
