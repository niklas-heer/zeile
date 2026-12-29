//! The top command strip (34pt in full chrome, 26pt in compact chrome): the `z` mark and
//! project selector on the left, the palette launcher in the middle, quiet icon buttons
//! (including the compact-chrome toggle) on the right.

use rune::tok::TextStyle;
use rune::{Color, El, el, row, text};
use zeile_core::{CommandId, KeyAction, KeyInput, KeyTrie, KeymapPreset, Workspace};
use zeile_protocol::{Part, PartState};

use crate::host::{ChromeInfo, UiCommand, UiOverlay};
use crate::icons;
use crate::metrics::Bars;
use crate::motion;
use crate::state::UiState;
use crate::style::{Look, Wear};
use crate::theme::Theme;

/// How the strip shares the width of its window.
pub(crate) struct StripRoom {
    /// The project and the branch are gone.
    tight: bool,
    /// The words in the search field are gone too.
    tiny: bool,
    pad: f32,
    gap: f32,
    /// The sides of a button and its icon as built.
    built: f32,
    icon: f32,
    /// The most a button may take so that all of them stay in the window.
    most: f32,
}

impl StripRoom {
    /// How many buttons the strip has, and the narrowest search field, with words and without.
    const BUTTONS: f32 = 10.0;
    const FIELD_W: f32 = 80.0;
    const FIELD_ICON_W: f32 = 30.0;
    /// The brand mark alone.
    const MARK_W: f32 = 18.0;

    /// `names` is the room for the mark, the project and the branch.
    fn of(t: &Theme, compact: bool, width: f32, names: f32) -> Self {
        let bar = t.part(Part::Toolbar);
        let frame = |tiny: bool| {
            let (pad, gap) = match (tiny, compact) {
                (true, _) => (6.0, 4.0),
                (_, true) => (8.0, 8.0),
                (_, false) => (10.0, 12.0),
            };
            (
                bar.pad_x.map_or(pad, f32::from),
                bar.gap.map_or(gap, f32::from),
            )
        };
        let around = |(pad, gap): (f32, f32)| 2.0 * (pad + gap);
        let (built, icon) = if compact { (22.0, 13.5) } else { (26.0, 15.0) };
        let between = Self::between(compact);
        let side = t.look(Part::Button, None).side(built, icon);
        let side = side.max(t.look_on(Part::Button, true).side(built, icon));
        let buttons = Self::BUTTONS * (side + between);
        let left = width - around(frame(false)) - buttons - Self::FIELD_W;
        let tight = width < 600.0 || left < names;
        let tiny = width < 460.0 || left < Self::MARK_W;
        let (pad, gap) = frame(tiny);
        let room = width - around((pad, gap)) - Self::MARK_W - Self::FIELD_ICON_W;
        Self {
            tight,
            tiny,
            pad,
            gap,
            built,
            icon,
            most: (room / Self::BUTTONS - between).floor().max(1.0),
        }
    }

    /// The space between two buttons.
    const fn between(compact: bool) -> f32 {
        if compact { 1.0 } else { 2.0 }
    }

    /// How wide and tall a button with `look` is, and that look with sizes that fit it.
    pub(crate) fn button(&self, look: Look) -> (f32, Look) {
        let look = look.square();
        let side = look.side(self.built, self.icon).min(self.most);
        let now = look.now();
        if now.height.is_none() && now.border_width.is_none() {
            (side, look)
        } else {
            (side, look.tile(side, self.icon))
        }
    }
}

/// The strip.
///
/// In a window of phone width the project and branch go first, then the words in the search
/// field, and so they do when a rule makes the buttons large. The buttons and the way to the
/// palette stay: when there is no more room, the buttons get smaller.
pub(crate) fn command_strip(s: &UiState, t: &Theme, chrome: &ChromeInfo, width: f32) -> El {
    let bar = *t.part(Part::Toolbar);
    let outside = t;
    let t = &*t.inside(&bar);
    let ws = s.host.workspace();
    let compact = chrome.compact_chrome;
    let open = |name: &str| chrome.open_plugins.iter().any(|p| p == name);
    let sidebar_open = !s.host.sidebar().is_empty();
    let plugin_items = crate::surface::toolbar_items(s, t, compact, None);
    // Both sides are equally wide, which centres the search field. In a narrow window the
    // names and buttons keep their room and the field gives way.
    let names = match (plugin_items.is_some(), compact) {
        (true, _) => 60.0,
        (false, true) => 130.0,
        (false, false) => 156.0,
    };
    let room = StripRoom::of(t, compact, width, names);
    let StripRoom { tight, tiny, .. } = room;
    let names = if tight { StripRoom::MARK_W } else { names };
    let left = row()
        .key("strip-left")
        .grow(1.0)
        .w(0.0)
        .min_w(names)
        .clip_x()
        .gap(if compact { 5.0 } else { 8.0 })
        .center_y()
        .child(brand_mark(t, compact))
        .children((!tight).then(|| project_selector(t, chrome, open("projects"), compact)))
        .children(
            branch_badge(t, ws, chrome, s.host.git_workbench().is_some(), compact)
                .filter(|_| !tight),
        );
    let palette_open = matches!(s.host.overlay(), Some(UiOverlay::Picker(_)));
    let center = palette_launcher(t, ws, palette_open, compact, tiny);
    let agent_live = chrome.agent_running || chrome.agent_following;
    let side = |on| room.button(t.look_on(Part::Button, on)).0;
    let button = side(false).max(side(true)) + StripRoom::between(compact);
    // What plugins add gets its room after the buttons.
    let field = if tiny {
        StripRoom::FIELD_ICON_W
    } else {
        StripRoom::FIELD_W
    };
    let free = width - 2.0 * (room.pad + room.gap) - names - field - StripRoom::BUTTONS * button;
    let extra = if plugin_items.is_some() {
        free.clamp(0.0, 60.0)
    } else {
        0.0
    };
    let right = row()
        .key("strip-right")
        .grow(1.0)
        .w(0.0)
        .min_w(StripRoom::BUTTONS * button + extra)
        .gap(StripRoom::between(compact))
        .center_y()
        .justify_end()
        .children(plugin_items)
        .child(crate::shortcuts::button(s, &room))
        .child(crate::inspect::toolbar_toggle(s, t, compact, &room))
        .child(icon_button(
            t,
            ws,
            compact,
            &room,
            IconButton {
                key: "btn-split",
                icon: "split",
                label: "Split",
                help: "Split",
                active: ws.layout().panes().len() > 1,
                command: Some(CommandId::SplitVertical),
                cmd: UiCommand::RunCommand(CommandId::SplitVertical),
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            compact,
            &room,
            IconButton {
                key: "btn-terminal",
                icon: "terminal",
                label: "Terminal",
                help: "Terminal",
                active: chrome.terminal_visible,
                command: Some(CommandId::ToggleTerminal),
                cmd: UiCommand::ToggleTerminal,
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            compact,
            &room,
            IconButton {
                key: "btn-git",
                icon: "git-branch",
                label: "Git",
                help: "Git",
                active: s.host.git_workbench().is_some(),
                command: Some(CommandId::OpenGitWorkbench),
                cmd: UiCommand::RunCommand(CommandId::OpenGitWorkbench),
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            compact,
            &room,
            IconButton {
                key: "btn-agent",
                icon: "bot",
                label: "Agent",
                help: "Agent",
                active: s.host.agent_studio().is_some()
                    || open("agent_studio")
                    || chrome.agent_following,
                command: Some(CommandId::ToggleAgentMode),
                cmd: UiCommand::ToggleAgentMode,
                dot: agent_live.then_some(t.agent),
            },
        ))
        .child(icon_button(
            t,
            ws,
            compact,
            &room,
            IconButton {
                key: "btn-compact",
                icon: "layers",
                label: "Compact chrome",
                help: if compact {
                    "Compact chrome (on) — click for full"
                } else {
                    "Compact chrome"
                },
                active: compact,
                command: None,
                cmd: UiCommand::ToggleCompactChrome,
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            compact,
            &room,
            IconButton {
                key: "btn-zen",
                icon: "zen",
                label: "Zen",
                help: "Zen",
                active: chrome.zen_mode,
                command: Some(CommandId::ToggleZenMode),
                cmd: UiCommand::ToggleZen,
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            compact,
            &room,
            IconButton {
                key: "btn-sidebar",
                icon: "panel-right",
                label: "Sidebar",
                help: "Sidebar",
                active: sidebar_open,
                command: Some(CommandId::ToggleSidebar),
                cmd: UiCommand::RunCommand(CommandId::ToggleSidebar),
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            compact,
            &room,
            IconButton {
                key: "btn-settings",
                icon: "sliders",
                label: "Settings",
                help: "Settings",
                active: s.host.settings_view().is_some(),
                command: Some(CommandId::OpenSettings),
                cmd: UiCommand::RunCommand(CommandId::OpenSettings),
                dot: None,
            },
        ));
    // A replacement plugin fills the place of the project selector, branch badge and icon
    // buttons. The brand mark, the palette launcher, the inspect toggle and a restore
    // button stay with the host.
    let (left, right) = match chrome.toolbar_replacement.as_deref().and_then(|plugin| {
        let h = if compact { 22.0 } else { 26.0 };
        let size = if compact { 11.0 } else { 12.0 };
        crate::surface::replacement_items(s, t, crate::host::SurfaceItem::TOOLBAR, plugin, size, h)
            .map(|items| (plugin, items, h))
    }) {
        Some((plugin, items, h)) => (
            row()
                .key("strip-left")
                .grow(1.0)
                .w(0.0)
                .min_w(0.0)
                .gap(if compact { 5.0 } else { 8.0 })
                .center_y()
                .child(brand_mark(t, compact))
                .child(items),
            row()
                .key("strip-right")
                .shrink_by(0.0)
                .gap(if compact { 1.0 } else { 2.0 })
                .center_y()
                .justify_end()
                .children(crate::surface::toolbar_items(s, t, compact, Some(plugin)))
                .child(crate::shortcuts::button(s, &room))
                .child(crate::inspect::toolbar_toggle(s, t, compact, &room))
                .child(crate::surface::restore_default(t, "toolbar", h, plugin)),
        ),
        None => (left, right),
    };
    row()
        .key("top-bar")
        .w_full()
        .h(Bars::of(t, compact).strip)
        .shrink_by(0.0)
        .px(room.pad)
        .gap(room.gap)
        .center_y()
        .fill(t.chrome)
        // The hairline faces the panes, whichever edge the layout docks the strip to.
        .wear_bar(
            &bar,
            if chrome.layout.toolbar.is_bottom() {
                [1.0, 0.0, 0.0, 0.0]
            } else {
                [0.0, 0.0, 1.0, 0.0]
            },
            outside.hairline,
        )
        .child(left)
        .child(center)
        .child(right)
}

/// The `z` mark, in the caret's amber.
fn brand_mark(t: &Theme, compact: bool) -> El {
    let size = if compact { 16.0 } else { 18.0 };
    el().key("brand-mark")
        .size(size, size)
        .radius(if compact { 4.0 } else { 5.0 })
        .fill(t.caret)
        .center()
        .shrink_by(0.0)
        .child(
            text("z")
                .font(TextStyle::new(if compact { 11.0 } else { 12.0 }, 850.0))
                .color(t.on_caret),
        )
}

/// `zeile ▾`: opens the Projects picker.
fn project_selector(t: &Theme, chrome: &ChromeInfo, open: bool, compact: bool) -> El {
    let name = crate::view::project_label(&chrome.project).unwrap_or("zeile");
    let look = t.look_on(Part::Button, open).within(t.part(Part::Toolbar));
    let r = row()
        .key("project-selector")
        .tall(if compact { 20.0 } else { 24.0 }, &look)
        .px(if compact { 6.0 } else { 8.0 })
        .gap(if compact { 4.0 } else { 6.0 })
        .radius(if compact { 5.0 } else { 6.0 })
        .center_y()
        .min_w(0.0)
        .shrink()
        .fill(if open { t.raised } else { Color::TRANSPARENT })
        .hover_fill(t.raised)
        .wear(&look)
        .label(format!("Project {name}"))
        .help("Switch project")
        .on_press(|s: &mut UiState| s.host.command(UiCommand::OpenProjects))
        .child(
            text(name.to_owned())
                .font(look.font(TextStyle::new(if compact { 11.5 } else { 12.5 }, 600.0)))
                .color(t.text)
                .ink(&look)
                .min_w(0.0)
                .truncate(),
        );
    motion::quick(
        r.child(icons::glyph("chevron-down", if compact { 11.0 } else { 12.0 }, t.dim).ink(&look)),
    )
}

/// `⎇ main`: the current branch; opens the Git Workbench.
fn branch_badge(
    t: &Theme,
    ws: &Workspace,
    chrome: &ChromeInfo,
    open: bool,
    compact: bool,
) -> Option<El> {
    if chrome.branch.is_empty() {
        return None;
    }
    let look = t.look_on(Part::Button, open).within(t.part(Part::Toolbar));
    let mut b = row()
        .key("project-branch-button")
        .tall(if compact { 20.0 } else { 24.0 }, &look)
        .px(if compact { 5.0 } else { 7.0 })
        .gap(if compact { 4.0 } else { 5.0 })
        .radius(if compact { 5.0 } else { 6.0 })
        .center_y()
        .min_w(0.0)
        .shrink()
        .fill(if open { t.raised } else { Color::TRANSPARENT })
        .hover_fill(t.raised)
        .wear(&look)
        .label(format!("Git branch {}", chrome.branch))
        .help("Git Workbench");
    if let Some(k) = hint_keys(ws, CommandId::OpenGitWorkbench) {
        b = b.help_keys(k.split(' ').map(str::to_owned).collect::<Vec<_>>());
    }
    Some(motion::quick(
        b.on_press(|s: &mut UiState| {
            s.host
                .command(UiCommand::RunCommand(CommandId::OpenGitWorkbench));
        })
        .child(
            icons::glyph(
                "git-branch",
                if compact { 11.0 } else { 12.0 },
                if open { t.accent } else { t.muted },
            )
            .ink(&look),
        )
        .child(
            text(chrome.branch.clone())
                .key("project-branch")
                .font(look.font(TextStyle::new(if compact { 11.5 } else { 12.0 }, 500.0)))
                .color(t.muted)
                .ink(&look)
                .min_w(0.0)
                .truncate(),
        ),
    ))
}

/// The capsule that opens the command palette.
fn palette_launcher(t: &Theme, ws: &Workspace, open: bool, compact: bool, icon: bool) -> El {
    let keys = hint_keys(ws, CommandId::OpenCommandPalette);
    // It opens the palette, but people see the field they are about to type in.
    let look = t
        .look(Part::Input, open.then_some(PartState::Focused))
        .within(t.part(Part::Toolbar));
    let mut r = row()
        .key("palette-launcher")
        .w(match (icon, compact) {
            (true, _) => StripRoom::FIELD_ICON_W,
            (_, true) => 360.0,
            (_, false) => 440.0,
        })
        .min_w(if icon {
            StripRoom::FIELD_ICON_W
        } else {
            StripRoom::FIELD_W
        })
        .shrink()
        .tall(if compact { 20.0 } else { 24.0 }, &look)
        .pl(if compact { 7.0 } else { 9.0 })
        .pr(if compact { 3.0 } else { 4.0 })
        .gap(if compact { 5.0 } else { 7.0 })
        .radius(if compact { 5.0 } else { 7.0 })
        .center_y()
        .fill(if open { t.float } else { t.raised })
        .border(1.0, if open { t.hairline_strong } else { t.hairline })
        .hover_border(t.hairline_strong)
        .wear(&look)
        .label("Search files, commands, symbols")
        .on_press(|s: &mut UiState| s.host.command(UiCommand::OpenCommandPalette))
        .child(icons::glyph("search", if compact { 12.0 } else { 13.0 }, t.dim).ink(&look));
    if icon {
        if !look.is_plain() {
            // Whatever a rule sets beside the words, the icon alone sits in the middle.
            r = r.px(0.0).justify_center();
        }
        return motion::quick(r.help("Search"));
    }
    r = r.child(
        text("Search files, commands, symbols…")
            .font(look.font(TextStyle::new(if compact { 11.5 } else { 12.0 }, 450.0)))
            .color(t.dim)
            .ink(&look)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );
    if let Some(k) = keys {
        r = r.child(if compact {
            compact_keycaps(t, &k, "palette-keys")
        } else {
            keycaps(t, &k, "palette-keys")
        });
    }
    motion::quick(r)
}

/// `space p` as quiet keycaps.
pub(crate) fn keycaps(t: &Theme, keys: &str, key: &str) -> El {
    let mut r = row().key(key.to_owned()).gap(3.0).center_y().shrink_by(0.0);
    for k in keys.split(' ').filter(|k| !k.is_empty()) {
        r = r.child(keycap(t, k));
    }
    r
}

/// Smaller keycaps for the 20pt compact palette launcher.
fn compact_keycaps(t: &Theme, keys: &str, key: &str) -> El {
    let look = t.look(Part::Key, None);
    let mut r = row().key(key.to_owned()).gap(2.0).center_y().shrink_by(0.0);
    for k in keys.split(' ').filter(|k| !k.is_empty()) {
        r = r.child(
            el().px(4.0)
                .tall(15.0, &look)
                .min_w(15.0)
                .radius(3.5)
                .center()
                .fill(t.float)
                .border(1.0, t.hairline_strong)
                .wear(&look)
                .child(
                    text(k.to_owned())
                        .font(look.font(TextStyle::new(9.5, 600.0).mono()))
                        .color(t.muted)
                        .ink(&look)
                        .nowrap(),
                ),
        );
    }
    r
}

/// One keycap: mono label on the raised fill with a stronger hairline under it.
pub(crate) fn keycap(t: &Theme, k: &str) -> El {
    let look = t.look(Part::Key, None);
    el().px(5.0)
        .tall(17.0, &look)
        .min_w(17.0)
        .radius(4.0)
        .center()
        .fill(t.float)
        .border(1.0, t.hairline_strong)
        .wear(&look)
        .child(
            text(k.to_owned())
                .font(look.font(TextStyle::new(10.5, 600.0).mono()))
                .color(t.muted)
                .ink(&look)
                .nowrap(),
        )
}

/// One strip icon button.
struct IconButton {
    key: &'static str,
    icon: &'static str,
    label: &'static str,
    help: &'static str,
    active: bool,
    /// The command whose key hint the tooltip shows, when bound.
    command: Option<CommandId>,
    cmd: UiCommand,
    /// A live dot in this colour at the top-right corner.
    dot: Option<Color>,
}

fn icon_button(t: &Theme, ws: &Workspace, compact: bool, room: &StripRoom, b: IconButton) -> El {
    let IconButton {
        key,
        icon,
        label,
        help,
        active,
        command,
        cmd,
        dot,
    } = b;
    let (size, look) = room.button(t.look_on(Part::Button, active));
    let mut e = el()
        .key(key)
        .size(size, size)
        .radius(if compact { 5.0 } else { 6.0 })
        .center()
        .fill(if active { t.raised } else { Color::TRANSPARENT })
        .hover_fill(t.raised)
        .press_scale(0.94)
        .wear(&look)
        .label(label)
        .help(help);
    if let Some(command) = command
        && let Some(k) = hint_keys(ws, command)
    {
        e = e.help_keys(k.split(' ').map(str::to_owned).collect::<Vec<_>>());
    }
    e = e
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(
            icons::glyph(
                icon,
                if compact { 13.5 } else { 15.0 },
                if active { t.text } else { t.muted },
            )
            .ink(&look),
        );
    if let Some(c) = dot {
        let (dx, dy, ds) = if compact {
            (14.0, 3.0, 5.0)
        } else {
            (17.0, 4.0, 6.0)
        };
        e = e.child(
            el().key(format!("{key}-live"))
                .absolute(dx, dy)
                .size(ds, ds)
                .radius(ds * 0.5)
                .fill(c)
                .border(1.0, t.chrome)
                .shadow(0.0, 6.0, c.alpha(0.7)),
        );
    }
    motion::quick(e)
}

/// The live chord for `cmd` in the active keymap home's resting mode, as the home writes
/// it (`space f`, `C-x C-f`, `SPC f f`). Doom prefers its leader tree over `M-x` shortcuts,
/// and plain letter chords win over punctuation or shifted ones.
pub fn hint_keys(ws: &Workspace, cmd: CommandId) -> Option<String> {
    let km = ws.keymap();
    let preset = km.preset();
    // VS Code and Zed people read `Ctrl+Shift+P` (or `⇧⌘P`), not `C-S-p`.
    if let Some(familiar) = familiar_hint(preset, &cmd, cfg!(target_os = "macos"))
        && still_bound(ws, &cmd)
    {
        return Some(familiar.to_owned());
    }
    let action = KeyAction::Command(cmd);
    let prefer_leader = preset == KeymapPreset::Doom;
    let keys = km
        .bindings(ws.resting_mode())
        .into_iter()
        .filter(|(_, a)| *a == action)
        .map(|(keys, _)| {
            let text = km.format_keys(&keys);
            let leader = text == "space" || text.starts_with("space ");
            // `SPC f f` teaches more than `SPC .`: prefer chords of letters and digits.
            let mnemonic = text.split(' ').enumerate().all(|(i, k)| {
                if k == "space" {
                    i == 0
                } else {
                    // Shifted chords (`C-S-p`) are harder to read and type than a leader.
                    !k.contains("S-") && k.chars().last().is_some_and(char::is_alphanumeric)
                }
            });
            (
                prefer_leader && !leader,
                !mnemonic,
                keys.len(),
                text.len(),
                text,
            )
        })
        .min()
        .map(|(.., text)| text)?;
    Some(if preset.uses_meta_notation() {
        keys.split(' ')
            .map(|k| if k == "space" { "SPC" } else { k })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        keys
    })
}

/// Whether the chord of [`familiar_hint`] still runs `cmd`. A config, a plugin or a live
/// session may have given it another meaning.
fn still_bound(ws: &Workspace, cmd: &CommandId) -> bool {
    let km = ws.keymap();
    let Some(chord) = familiar_hint(km.preset(), cmd, false) else {
        return false;
    };
    // `Ctrl+Shift+P` is `C-S-p` in the notation of keymaps.
    let chord = chord.to_lowercase();
    let chord = chord.replace("ctrl+", "C-").replace("shift+", "S-");
    let Ok(key) = KeyInput::parse(&chord) else {
        return false;
    };
    matches!(
        km.lookup(ws.resting_mode(), &[key.normalized()]),
        Some(KeyTrie::Leaf(KeyAction::Command(bound))) if bound == cmd
    )
}

/// The shortcut a VS Code or Zed user already knows for `cmd`, written the way those
/// editors print it: `Ctrl+Shift+P` elsewhere, `⇧⌘P` on macOS (where Zeile answers the
/// `Cmd` chords of these homes like their `Ctrl` twins). `None` for other homes and
/// commands, which fall back to the keymap's own notation.
pub(crate) fn familiar_hint(
    preset: KeymapPreset,
    cmd: &CommandId,
    mac: bool,
) -> Option<&'static str> {
    if !matches!(preset, KeymapPreset::VsCode | KeymapPreset::Zed) {
        return None;
    }
    let zed = preset == KeymapPreset::Zed;
    Some(match (cmd, mac) {
        (CommandId::OpenFilePicker, false) => "Ctrl+P",
        (CommandId::OpenFilePicker, true) => "⌘P",
        (CommandId::OpenCommandPalette, false) => "Ctrl+Shift+P",
        (CommandId::OpenCommandPalette, true) => "⇧⌘P",
        (CommandId::OpenGitWorkbench, false) => "Ctrl+Shift+G",
        (CommandId::OpenGitWorkbench, true) => "⇧⌘G",
        (CommandId::OpenSettings, false) => "Ctrl+,",
        (CommandId::OpenSettings, true) => "⌘,",
        (CommandId::ToggleAgentMode, false) => "Ctrl+Shift+A",
        (CommandId::ToggleAgentMode, true) => "⇧⌘A",
        (CommandId::ToggleSidebar, false) => "Ctrl+B",
        (CommandId::ToggleSidebar, true) => "⌘B",
        (CommandId::OpenGlobalSearch, false) => "Ctrl+Shift+F",
        (CommandId::OpenGlobalSearch, true) => "⇧⌘F",
        (CommandId::OpenReviews, false) => "Ctrl+Shift+R",
        (CommandId::OpenReviews, true) => "⇧⌘R",
        (CommandId::ToggleTerminal, false) if zed => "Ctrl+J",
        (CommandId::ToggleTerminal, true) if zed => "⌘J",
        (CommandId::ToggleTerminal, false) => "Ctrl+`",
        (CommandId::ToggleTerminal, true) => "⌃`",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use zeile_core::{CommandId, Keymap, KeymapPreset, Workspace};

    #[test]
    fn vscode_and_zed_hints_read_like_their_own_editors() {
        let hint = |p| super::hint_keys(&ws_with(p), CommandId::OpenCommandPalette);
        let mac = cfg!(target_os = "macos");
        let palette = if mac { "⇧⌘P" } else { "Ctrl+Shift+P" };
        assert_eq!(hint(KeymapPreset::VsCode).as_deref(), Some(palette));
        assert_eq!(hint(KeymapPreset::Zed).as_deref(), Some(palette));
        // Every one of them is what the home really binds, until someone takes it.
        for preset in [KeymapPreset::VsCode, KeymapPreset::Zed] {
            let mut ws = ws_with(preset);
            for cmd in CommandId::all() {
                assert_eq!(
                    super::familiar_hint(preset, cmd, false).is_some(),
                    super::still_bound(&ws, cmd),
                    "{preset:?} {cmd:?}"
                );
            }
            let taken = [("insert:C-p".to_owned(), "toggle_terminal".to_owned())];
            let mut keymap = ws.keymap().clone();
            keymap.apply_config(&taken.into()).unwrap();
            ws.set_keymap(keymap);
            let files = super::hint_keys(&ws, CommandId::OpenFilePicker);
            assert!(
                !matches!(files.as_deref(), Some("Ctrl+P" | "⌘P")),
                "{files:?}"
            );
        }
        let f = super::familiar_hint;
        assert_eq!(
            f(KeymapPreset::Zed, &CommandId::OpenFilePicker, true),
            Some("⌘P")
        );
        assert_eq!(
            f(KeymapPreset::VsCode, &CommandId::OpenFilePicker, false),
            Some("Ctrl+P")
        );
        assert_eq!(
            f(KeymapPreset::VsCode, &CommandId::OpenSettings, false),
            Some("Ctrl+,")
        );
        assert_eq!(
            f(KeymapPreset::Zed, &CommandId::OpenGitWorkbench, false),
            Some("Ctrl+Shift+G")
        );
        assert_eq!(
            f(KeymapPreset::Zed, &CommandId::ToggleTerminal, true),
            Some("⌘J")
        );
        assert_eq!(
            f(KeymapPreset::Helix, &CommandId::OpenFilePicker, false),
            None
        );
        assert_eq!(
            f(KeymapPreset::Emacs, &CommandId::OpenFilePicker, true),
            None
        );
        // Every familiar hint names a chord the home really binds.
        for p in [KeymapPreset::VsCode, KeymapPreset::Zed] {
            let ws = ws_with(p);
            for cmd in [
                CommandId::OpenFilePicker,
                CommandId::OpenCommandPalette,
                CommandId::OpenGitWorkbench,
                CommandId::OpenSettings,
                CommandId::ToggleAgentMode,
                CommandId::ToggleSidebar,
                CommandId::OpenGlobalSearch,
                CommandId::OpenReviews,
                CommandId::ToggleTerminal,
            ] {
                let action = zeile_core::KeyAction::Command(cmd.clone());
                assert!(
                    ws.keymap()
                        .bindings(ws.resting_mode())
                        .into_iter()
                        .any(|(_, a)| a == action),
                    "{p:?} binds {cmd:?}"
                );
            }
        }
    }

    fn ws_with(preset: KeymapPreset) -> Workspace {
        let mut ws = Workspace::new();
        ws.set_keymap(Keymap::for_preset(preset));
        ws
    }

    #[test]
    fn key_hints_follow_the_keymap_home() {
        let hint = |p, c| super::hint_keys(&ws_with(p), c);
        assert_eq!(
            hint(KeymapPreset::Emacs, CommandId::OpenFilePicker).as_deref(),
            Some("C-x C-f")
        );
        assert_eq!(
            hint(KeymapPreset::Doom, CommandId::OpenCommandPalette).as_deref(),
            Some("SPC :")
        );
        assert_eq!(
            hint(KeymapPreset::Neovim, CommandId::OpenFilePicker).as_deref(),
            Some("C-p")
        );
        assert_eq!(
            hint(KeymapPreset::Helix, CommandId::OpenCommandPalette).as_deref(),
            Some("space p")
        );
        assert_eq!(
            hint(KeymapPreset::Helix, CommandId::OpenThemePicker).as_deref(),
            Some("space t t")
        );
    }
}
