//! The start page: a first-minute invitation to change the editor itself in Morrow,
//! alongside Live Notes, everyday file actions, six keymap homes, three signature themes,
//! and recent projects.

use rune::tok::TextStyle;
use rune::{Color, Cursor, El, ScrollSpec, Span, col, el, row, text};
use zeile_core::CommandId;

use crate::host::{StartPage, UiCommand};
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::style::Wear;
use crate::theme::{Theme, ThemePalette};
use zeile_protocol::{NodeKind, Part, UiDocument, UiNode};

/// Public roles are data, never arbitrary command names. No plugin dispatch
/// or synthesized keyboard event can invoke this table.
fn shortcut(name: &str) -> Option<(&'static str, UiCommand)> {
    Some(match name {
        "workshop" => ("start-make-yours", UiCommand::MakeZeileYours),
        "ask" => ("start-ask", UiCommand::RunCommand(CommandId::ChangeZeile)),
        "tour" => ("start-tour", UiCommand::StartTour),
        "open" => ("start-open", UiCommand::OpenFilePicker),
        "folder" => ("start-folder", UiCommand::OpenFolder),
        "note" => ("start-note", UiCommand::NewNote),
        "environments" => ("start-environments", UiCommand::OpenEnvironments),
        "themes" => ("start-choose-theme", UiCommand::OpenThemePicker),
        "keymaps" => ("start-choose-keymap", UiCommand::OpenKeymapPicker),
        "buffers" => ("start-buffers", UiCommand::OpenBufferPicker),
        _ => return None,
    })
}

impl StartPage {
    /// Translate stable Rune keys back to the IDs of the nodes that drew them.
    pub(crate) fn source_node(&self, key: &str) -> Option<&str> {
        let doc = self.design.as_ref()?;
        for n in &doc.nodes {
            if let Some(action) = &n.action {
                let found = match action.name.as_str() {
                    "theme" => key.strip_prefix("start-theme-") == Some(action.text_arg.as_str()),
                    "keymap" => {
                        key.trim_end_matches("-tagline")
                            .strip_prefix("start-keymap-")
                            == Some(action.text_arg.as_str())
                    }
                    name => shortcut(name).is_some_and(|(k, _)| k == key),
                };
                if found {
                    return Some(&n.id);
                }
            }
        }
        match key {
            "start-hero" | "start-pitch" | "start-subtitle" | "start-actions" => Some("welcome"),
            "start-keymaps" => Some("keymaps"),
            "start-themes" => Some("themes"),
            k if k.starts_with("start-recent") => Some("recent"),
            _ => None,
        }
    }

    /// A valid design has unique, known roles and IDs. Never partially
    /// apply a malformed replacement or make duplicate Rune keys.
    pub fn accepts(doc: &UiDocument) -> bool {
        let mut sections = std::collections::BTreeSet::new();
        doc.layout == "canvas"
            && !doc.roots.is_empty()
            && doc.roots.iter().all(|&i| {
                let Some(root) = doc.nodes.get(i) else {
                    return false;
                };
                if !sections.insert(&root.id) || root.text.trim().is_empty() {
                    return false;
                }
                match root.id.as_str() {
                    "welcome" if root.kind == NodeKind::Header => (),
                    "keymaps" | "themes" if root.kind == NodeKind::Section => (),
                    "recent" => return root.kind == NodeKind::Section && root.children.is_empty(),
                    _ => return false,
                }
                let mut used = std::collections::BTreeSet::new();
                root.children.iter().all(|&j| {
                    let Some(n) = doc.nodes.get(j) else {
                        return false;
                    };
                    let Some(a) = &n.action else { return false };
                    if n.text.trim().is_empty() || n.text.chars().count() > 80 {
                        return false;
                    }
                    match root.id.as_str() {
                        "welcome" => {
                            n.kind == NodeKind::Button
                                && shortcut(&a.name).is_some()
                                && used.insert(&a.name)
                        }
                        "keymaps" => {
                            n.kind == NodeKind::ListItem
                                && a.name == "keymap"
                                && KEYMAPS.iter().any(|h| h.id == a.text_arg)
                                && used.insert(&a.text_arg)
                        }
                        "themes" => {
                            n.kind == NodeKind::ListItem
                                && a.name == "theme"
                                && !a.text_arg.is_empty()
                                && used.insert(&a.text_arg)
                        }
                        _ => false,
                    }
                })
            })
    }
}

fn sandbox_action(sandbox: bool, name: &str, cmd: UiCommand) -> UiCommand {
    if sandbox {
        UiCommand::PreviewStartAction(name.to_owned())
    } else {
        cmd
    }
}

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

/// Tooltip for the Ask field.
const ASK_HELP: &str =
    "Say what should change in Zeile. A coding agent builds it while you keep working.";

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
/// `asks` says whether there is an Ask field to open.
pub(crate) fn start_page(t: &Theme, page: &StartPage, asks: bool) -> El {
    let mut column = col()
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
        .child(wordmark(t));
    if page.sandbox {
        column = column.child(text("Sandbox · Esc returns to your draft").color(t.accent));
    }
    if let Some(doc) = &page.design {
        for root in doc.roots.iter().filter_map(|&i| doc.nodes.get(i)) {
            let children: Vec<_> = root
                .children
                .iter()
                .filter_map(|&i| doc.nodes.get(i))
                .collect();
            let body = match root.id.as_str() {
                "welcome" => {
                    column = column.child(hero(t, Some((root, &children)), page, asks));
                    continue;
                }
                "keymaps" => keymaps(t, &page.keymap, Some(&children), page.sandbox),
                "themes" => themes(t, page, Some(&children)),
                "recent" => recents(t, page),
                _ => continue,
            };
            column = column.child(section(t, &root.text, &root.detail, body));
        }
    } else {
        column = column
            .child(hero(t, None, page, asks))
            .child(section(
                t,
                "Keymap",
                "Switch anytime",
                keymaps(t, &page.keymap, None, false),
            ))
            .child(section(t, "Theme", "Live preview", themes(t, page, None)))
            .child(section(t, "Recent projects", "", recents(t, page)));
    }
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

/// The button for a window without a folder: action, label, icon, and help.
const FOLDER: (&str, &str, &str, &str) = (
    "folder",
    "Open Folder",
    "folder",
    "Choose a folder to work in",
);

/// The first-minute invitation: a clear headline and concrete promise, a live Morrow preview
/// of the one-line buffer-switcher filter and sandbox/install flow, the amber "Make Zeile
/// yours" primary CTA, and Live Notes plus file actions right beside it.
fn hero(t: &Theme, design: Option<(&UiNode, &[&UiNode])>, page: &StartPage, asks: bool) -> El {
    let sandbox = page.sandbox;
    let (headline, subtitle) = design.map_or((HERO_HEADLINE, HERO_SUBTITLE), |(n, _)| {
        (n.text.as_str(), n.detail.as_str())
    });
    let mut buttons = row()
        .key("start-actions")
        .w_full()
        .min_w(0.)
        .flex_wrap()
        .gaps(8., 8.)
        .center_y();
    let mut workshop = false;
    let mut add = |name: &str, label: &str, icon: &str, help: &str, idx: usize| {
        if name == "ask" && !asks {
            return None;
        }
        let (key, cmd) = shortcut(name)?;
        workshop |= name == "workshop";
        let cmd = sandbox_action(sandbox, label, cmd);
        let mut button = shortcut_button(t, key, icon, label, help, cmd, idx == 0);
        if idx == 0 {
            button = button.fill(t.caret).shadow(4., 16., t.caret.alpha(0.35));
        } else if name == "tour" {
            button = button.fill(t.accent_soft).border(1., t.accent);
        }
        button = button.wear(&t.look(Part::Button, None));
        if name == "ask" {
            button = button
                .help_keys(crate::live::ASK_KEYS.iter().copied())
                .child(
                    text(crate::live::LIVE_ASK_KEYS)
                        .key("start-ask-keys")
                        .font(TextStyle::new(10.5, 500.0).mono())
                        .color(if idx == 0 { t.on_caret } else { t.dim })
                        .nowrap(),
                );
        }
        Some(button)
    };
    if let Some((_, children)) = design {
        for (i, n) in children.iter().enumerate() {
            if let Some(a) = &n.action
                && let Some(b) = add(&a.name, &n.text, &n.icon, &n.detail, i)
            {
                buttons = buttons.child(b);
            }
        }
        // The design does not know whether a folder is open.
        let offered = |n: &&UiNode| n.action.as_ref().is_some_and(|a| a.name == FOLDER.0);
        if page.no_folder && !children.iter().any(offered) {
            let (name, label, icon, help) = FOLDER;
            buttons = buttons.children(add(name, label, icon, help, children.len().max(1)));
        }
    } else {
        for (i, (name, label, icon, help)) in [
            ("workshop", "Make Zeile yours", "sparkles", WORKSHOP_HELP),
            ("ask", "Ask for a change", "bot", ASK_HELP),
            ("tour", "Live Notes", "book-open", TOUR_HELP),
            (
                "open",
                "Open File",
                "file",
                if page.no_folder {
                    "Choose a file on this computer"
                } else {
                    "Open a file from this workspace"
                },
            ),
            FOLDER,
            (
                "note",
                "New Note",
                "file-plus",
                "Create a new Markdown note",
            ),
            (
                "environments",
                "Environments",
                "layers",
                "Preview and launch preset or saved environments in an isolated window",
            ),
        ]
        .into_iter()
        .filter(|(name, ..)| page.no_folder || *name != FOLDER.0)
        .enumerate()
        {
            if let Some(b) = add(name, label, icon, help, i) {
                buttons = buttons.child(b);
            }
        }
    }
    let panel = t.look(Part::Panel, None);
    let style = *panel.now();
    let look = panel.frame();
    let inner = &*t.inside(look.now());
    let mut hero = col()
        .key("start-hero")
        .role("region")
        .label("Make Zeile yours")
        .w_full()
        .min_w(0.0)
        .px(style.pad_x.map_or(18.0, f32::from))
        .py(style.pad_y.map_or(15.0, f32::from))
        .gap(style.gap.map_or(8.0, f32::from))
        .radius(14.0)
        .fill(t.raised)
        .border(1.0, t.caret.alpha(if t.dark { 0.30 } else { 0.38 }));
    if style.bg.is_none() {
        hero = hero.radial_gradient(
            [0.08, 0.0],
            [420.0, 200.0],
            [
                (0.0, t.caret.alpha(if t.dark { 0.09 } else { 0.07 })),
                (1.0, Color::TRANSPARENT),
            ],
        );
    }
    let heading = if style.fg.is_some() {
        inner.text
    } else {
        look.sign(inner, t.heading)
    };
    hero.wear(&look)
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(headline.to_owned())
                        .key("start-pitch")
                        .font(TextStyle::new(19.0, 720.0))
                        .color(heading)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    text(subtitle.to_owned())
                        .key("start-subtitle")
                        .font(TextStyle::new(12.5, 450.0))
                        .color(inner.muted)
                        .min_w(0.0)
                        .wrap(),
                ),
        )
        .children(workshop.then(|| draft_preview(t)))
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

fn shortcut_button(
    t: &Theme,
    key: &str,
    icon_name: &str,
    label: &str,
    help: &str,
    cmd: UiCommand,
    primary: bool,
) -> El {
    let look = t.look(Part::Button, None);
    motion::quick(interactive(
        row()
            .key(key.to_owned())
            .tall(36.0, &look)
            .px(11.0)
            .gap(7.0)
            .radius(10.0)
            .center_y()
            .fill(t.float)
            .border(1.0, t.hairline_strong)
            .hover_border(t.dim)
            .press_scale(0.97)
            .wear(&look)
            .label(label.to_owned())
            .help(help.to_owned())
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(
                icons::glyph(icon_name, 14.0, if primary { t.on_caret } else { t.muted })
                    .ink(&look),
            )
            .child(
                text(label.to_owned())
                    .font(look.font(TextStyle::new(12.5, 600.0)))
                    .color(if primary { t.on_caret } else { t.text })
                    .ink(&look)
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
fn keymaps(t: &Theme, active: &str, nodes: Option<&[&UiNode]>, sandbox: bool) -> El {
    let mut grid = el()
        .key("start-keymaps")
        .role("radiogroup")
        .label("Keymap")
        .w_full()
        .min_w(0.0)
        .auto_fit_columns(KEYMAP_MIN_W)
        .gap(8.0);
    if let Some(nodes) = nodes {
        for n in nodes {
            if let Some(a) = &n.action
                && let Some(home) = KEYMAPS.iter().find(|h| h.id == a.text_arg)
            {
                grid = grid.child(home_card(t, home, active, Some(n), sandbox));
            }
        }
    } else {
        for home in &KEYMAPS {
            grid = grid.child(home_card(t, home, active, None, false));
        }
    }
    grid
}

/// A keymap card's narrowest width: below three of these the grid drops a column.
const KEYMAP_MIN_W: f32 = 200.0;

fn home_card(t: &Theme, home: &Home, active: &str, node: Option<&UiNode>, sandbox: bool) -> El {
    let Home {
        id,
        name,
        badge,
        tagline,
        chords,
    } = *home;
    let name = node.map_or(name, |n| n.text.as_str()).to_owned();
    let tagline = node.map_or(tagline, |n| n.detail.as_str()).to_owned();
    let on = active.eq_ignore_ascii_case(id);
    let look = t.look(Part::Panel, None).frame();
    let mark = t.look(Part::Badge, None);
    let outside = t;
    let t = &*t.inside(look.now());
    let mut card = row()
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
        .wear(&look)
        .checked(on)
        .label(format!("Use the {name} keymap"))
        .help(format!("{tagline}. Try {}", chords.join(", ")))
        .on_press(move |s: &mut UiState| {
            s.host.command(sandbox_action(
                sandbox,
                id,
                UiCommand::SelectKeymap(id.to_owned()),
            ));
        })
        .child(
            el().min_w(26.0)
                .px(3.0)
                .tall(20.0, &mark)
                .radius(5.0)
                .center()
                .shrink_by(0.0)
                .fill(if on { t.accent } else { Color::TRANSPARENT })
                .border(1.0, if on { t.accent } else { t.hairline_strong })
                .wear(&mark)
                .child(
                    text(badge)
                        .font(mark.font(TextStyle::new(10.0, 750.0).mono()))
                        .color(if on { t.on_accent } else { t.muted })
                        .ink(&mark)
                        .nowrap(),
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
        });
    if on && !look.is_plain() {
        // The chosen card keeps its sign, whatever border every panel has.
        let width = look.now().border_width.map_or(1.0, f32::from).max(1.5);
        card = card.border(width, t.accent);
    }
    motion::quick(interactive(card, outside, "radio"))
}

fn themes(t: &Theme, page: &StartPage, nodes: Option<&[&UiNode]>) -> El {
    let mut r = row()
        .key("start-themes")
        .role("radiogroup")
        .label("Theme")
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(8.0, 8.0);
    // Its colours show the theme, so a rule for buttons only gives the shape.
    let look = t.look(Part::Button, None).shape_only();
    let choices: Vec<_> = match nodes {
        Some(nodes) => nodes
            .iter()
            .filter_map(|n| Some((n.action.as_ref()?.text_arg.as_str(), n.text.as_str())))
            .collect(),
        None => THEMES.to_vec(),
    };
    for (id, name) in choices {
        let cmd = sandbox_action(page.sandbox, id, UiCommand::SelectTheme(id.to_owned()));
        let name = name.to_owned();
        let p = Theme::from_palette(
            &page
                .palettes
                .get(id)
                .copied()
                .unwrap_or_else(|| ThemePalette::named(id)),
        );
        let on = page.theme.eq_ignore_ascii_case(id);
        let chosen = look.now().border_width.map_or(1.5, f32::from).max(1.5);
        r = r.child(motion::quick(interactive(
            row()
                .key(format!("start-theme-{id}"))
                .px(10.0)
                .py(7.0)
                .gap(9.0)
                .radius(10.0)
                .center_y()
                .fill(p.bg)
                .border(1.0, t.hairline_strong)
                .wear(&look)
                .worn_border(on.then_some((chosen, t.accent)))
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
                    s.host.command(cmd.clone());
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
                        .font(look.font(TextStyle::new(12.5, 600.0)))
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
    let panel = t.look(Part::Panel, None).frame();
    let outside = t;
    let t = &*t.inside(panel.now());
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
            .wear(&panel)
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
        .wear(&panel)
        .clip_rounded(panel.now().radius.map_or(10.0, f32::from));
    for (i, p) in page.recent.iter().enumerate() {
        if i > 0 {
            c = c.child(el().w_full().h(1.0).fill(t.hairline));
        }
        let path = p.path.clone();
        let look = outside.row_look(false);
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
                .wear(&look)
                .label(format!("Open {}", p.name))
                .help(p.path.clone())
                .on_press(move |s: &mut UiState| {
                    s.host.command(UiCommand::OpenRecentProject(path.clone()));
                })
                .child(icons::glyph("folder", 14.0, t.accent).ink(&look))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            text(p.name.clone())
                                .font(look.font(TextStyle::new(12.5, 600.0)))
                                .color(t.text)
                                .ink(&look)
                                .min_w(0.0)
                                .truncate(),
                        )
                        .child(
                            text(p.path.clone())
                                .font(TextStyle::new(11.0, 450.0))
                                .color(t.dim)
                                .ink(&look)
                                .min_w(0.0)
                                .truncate_head(),
                        ),
                )
                .child(
                    text(p.when.clone())
                        .font(TextStyle::new(11.0, 450.0))
                        .color(t.dim)
                        .ink(&look)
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

    const ACTION_KEYS: [&str; 6] = [
        "start-make-yours",
        "start-ask",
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
        host.set_live(Some(Default::default()));
        runtime_of(host, size, recent, theme)
    }

    fn runtime_of(
        mut host: SimpleHost,
        size: (f32, f32),
        recent: usize,
        theme: &str,
    ) -> Runtime<UiState> {
        host.set_theme(ThemePalette::named(theme), theme);
        host.set_start_page(Some(StartPage {
            no_folder: false,
            palettes: Default::default(),
            design: None,
            sandbox: false,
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
    fn the_way_to_the_ask_field_names_its_keys_and_is_there_only_with_one() {
        let rt = runtime((1050.0, 640.0), 0);
        let keys = crate::LIVE_ASK_KEYS;
        assert!(texts(&rt).iter().any(|s| s == keys), "{keys}");
        let host = SimpleHost::new(Workspace::with_text(""));
        let rt = runtime_of(host, (1050.0, 640.0), 0, "zeile-dark");
        let shown = texts(&rt);
        assert!(!shown.iter().any(|s| s == "Ask for a change"), "{shown:?}");
        assert!(shown.iter().any(|s| s == "Live Notes"));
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
    fn only_a_page_without_a_folder_offers_to_open_one() {
        let mut rt = runtime((1050.0, 640.0), 0);
        let has = |rt: &Runtime<UiState>| {
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("start-folder"))
        };
        assert!(!has(&rt));
        let host = rt.state.host_as_mut::<SimpleHost>().expect("a host");
        let mut page = crate::EditorHost::start_page(host).cloned().expect("open");
        page.no_folder = true;
        host.set_start_page(Some(page));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(has(&rt));
        let canvas = (1050.0, 640.0);
        assert!(inside_canvas(rect(&rt, "start-folder"), canvas));
        rt.click("start-folder");
        rt.frame(1.0 / 60.0);
        assert!(commands(&rt).contains(&UiCommand::OpenFolder));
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
    fn designed_start_actions_stay_in_the_sandbox_until_installed() {
        use zeile_protocol::{Action, NodeKind, UiDocument, UiNode};
        let mut header = UiNode::new("welcome", NodeKind::Header);
        header.text = "My workspace".into();
        header.children = vec![1];
        let mut button = UiNode::new("launch", NodeKind::Button).with_action(Action::new("open"));
        button.text = "Find a file".into();
        let doc = UiDocument {
            roots: vec![0],
            nodes: vec![header, button],
            layout: "canvas".into(),
            ..Default::default()
        };
        assert!(StartPage::accepts(&doc));
        for sandbox in [true, false] {
            let mut host = SimpleHost::new(Workspace::with_text("sample"));
            let page = StartPage {
                design: Some(doc.clone()),
                sandbox,
                ..Default::default()
            };
            assert_eq!(page.source_node("start-open"), Some("launch"));
            host.set_start_page(Some(page));
            let mut rt = crate::build_app(Box::new(host), LaunchSpec::default())
                .headless_runtime((860., 640.), Env::new(true, 2.0));
            for _ in 0..10 {
                rt.frame(1.0 / 60.0);
            }
            assert!(rt.find("start-tour").is_none());
            rt.click("start-open");
            rt.frame(1.0 / 60.0);
            let cmds = commands(&rt);
            assert_eq!(cmds.contains(&UiCommand::OpenFilePicker), !sandbox);
            assert_eq!(
                cmds.contains(&UiCommand::PreviewStartAction("Find a file".into())),
                sandbox
            );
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
