//! The 34pt command strip: the `z` mark and project selector on the left, the palette
//! launcher in the middle, five quiet icon buttons on the right.

use rune::tok::TextStyle;
use rune::{Color, El, el, row, text};
use zeile_core::{CommandId, KeyAction, KeymapPreset, Workspace};

use crate::host::{ChromeInfo, UiCommand, UiOverlay};
use crate::icons;
use crate::metrics::STRIP_H;
use crate::motion;
use crate::state::UiState;
use crate::theme::Theme;

/// The strip.
pub(crate) fn command_strip(s: &UiState, t: &Theme, chrome: &ChromeInfo) -> El {
    let ws = s.host.workspace();
    let open = |name: &str| chrome.open_plugins.iter().any(|p| p == name);
    let sidebar_open = !s.host.sidebar().is_empty();
    let left = row()
        .key("strip-left")
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(brand_mark(t))
        .child(project_selector(t, chrome, open("projects")))
        .children(branch_badge(
            t,
            ws,
            chrome,
            s.host.git_workbench().is_some(),
        ));
    let palette_open = matches!(s.host.overlay(), Some(UiOverlay::Picker(_)));
    let center = palette_launcher(t, ws, palette_open);
    let agent_live = chrome.agent_running || chrome.agent_following;
    let right = row()
        .key("strip-right")
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .gap(2.0)
        .center_y()
        .justify_end()
        .child(icon_button(
            t,
            ws,
            IconButton {
                key: "btn-split",
                icon: "split",
                label: "Split",
                active: ws.layout().panes().len() > 1,
                command: CommandId::SplitVertical,
                cmd: UiCommand::RunCommand(CommandId::SplitVertical),
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            IconButton {
                key: "btn-terminal",
                icon: "terminal",
                label: "Terminal",
                active: chrome.terminal_visible,
                command: CommandId::ToggleTerminal,
                cmd: UiCommand::ToggleTerminal,
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            IconButton {
                key: "btn-git",
                icon: "git-branch",
                label: "Git",
                active: s.host.git_workbench().is_some(),
                command: CommandId::OpenGitWorkbench,
                cmd: UiCommand::RunCommand(CommandId::OpenGitWorkbench),
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            IconButton {
                key: "btn-agent",
                icon: "bot",
                label: "Agent",
                active: s.host.agent_studio().is_some()
                    || open("agent_studio")
                    || chrome.agent_following,
                command: CommandId::ToggleAgentMode,
                cmd: UiCommand::ToggleAgentMode,
                dot: agent_live.then_some(t.agent),
            },
        ))
        .child(icon_button(
            t,
            ws,
            IconButton {
                key: "btn-zen",
                icon: "zen",
                label: "Zen",
                active: chrome.zen_mode,
                command: CommandId::ToggleZenMode,
                cmd: UiCommand::ToggleZen,
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            IconButton {
                key: "btn-sidebar",
                icon: "panel-right",
                label: "Sidebar",
                active: sidebar_open,
                command: CommandId::ToggleSidebar,
                cmd: UiCommand::RunCommand(CommandId::ToggleSidebar),
                dot: None,
            },
        ))
        .child(icon_button(
            t,
            ws,
            IconButton {
                key: "btn-settings",
                icon: "sliders",
                label: "Settings",
                active: s.host.settings_view().is_some(),
                command: CommandId::OpenSettings,
                cmd: UiCommand::RunCommand(CommandId::OpenSettings),
                dot: None,
            },
        ));
    row()
        .key("top-bar")
        .w_full()
        .h(STRIP_H)
        .shrink_by(0.0)
        .px(10.0)
        .gap(12.0)
        .center_y()
        .fill(t.chrome)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline)
        .child(left)
        .child(center)
        .child(right)
}

/// The `z` mark, in the caret's amber.
fn brand_mark(t: &Theme) -> El {
    el().key("brand-mark")
        .size(18.0, 18.0)
        .radius(5.0)
        .fill(t.caret)
        .center()
        .shrink_by(0.0)
        .child(
            text("z")
                .font(TextStyle::new(12.0, 850.0))
                .color(t.on_caret),
        )
}

/// `zeile ▾`: opens the Projects picker.
fn project_selector(t: &Theme, chrome: &ChromeInfo, open: bool) -> El {
    let name = crate::view::project_label(&chrome.project).unwrap_or("zeile");
    let r = row()
        .key("project-selector")
        .h(24.0)
        .px(8.0)
        .gap(6.0)
        .radius(6.0)
        .center_y()
        .min_w(0.0)
        .fill(if open { t.raised } else { Color::TRANSPARENT })
        .hover_fill(t.raised)
        .label(format!("Project {name}"))
        .help("Switch project")
        .on_press(|s: &mut UiState| s.host.command(UiCommand::OpenProjects))
        .child(
            text(name.to_owned())
                .font(TextStyle::new(12.5, 600.0))
                .color(t.text)
                .min_w(0.0)
                .truncate(),
        );
    motion::quick(r.child(icons::glyph("chevron-down", 12.0, t.dim)))
}

/// `⎇ main`: the current branch; opens the Git Workbench.
fn branch_badge(t: &Theme, ws: &Workspace, chrome: &ChromeInfo, open: bool) -> Option<El> {
    if chrome.branch.is_empty() {
        return None;
    }
    let mut b = row()
        .key("project-branch-button")
        .h(24.0)
        .px(7.0)
        .gap(5.0)
        .radius(6.0)
        .center_y()
        .min_w(0.0)
        .shrink()
        .fill(if open { t.raised } else { Color::TRANSPARENT })
        .hover_fill(t.raised)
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
        .child(icons::glyph(
            "git-branch",
            12.0,
            if open { t.accent } else { t.muted },
        ))
        .child(
            text(chrome.branch.clone())
                .key("project-branch")
                .font(TextStyle::new(12.0, 500.0))
                .color(t.muted)
                .min_w(0.0)
                .truncate(),
        ),
    ))
}

/// The capsule that opens the command palette.
fn palette_launcher(t: &Theme, ws: &Workspace, open: bool) -> El {
    let keys = hint_keys(ws, CommandId::OpenCommandPalette);
    let mut r = row()
        .key("palette-launcher")
        .w(440.0)
        .min_w(180.0)
        .shrink()
        .h(24.0)
        .pl(9.0)
        .pr(4.0)
        .gap(7.0)
        .radius(7.0)
        .center_y()
        .fill(if open { t.float } else { t.raised })
        .border(1.0, if open { t.hairline_strong } else { t.hairline })
        .hover_border(t.hairline_strong)
        .label("Search files, commands, symbols")
        .on_press(|s: &mut UiState| s.host.command(UiCommand::OpenCommandPalette))
        .child(icons::glyph("search", 13.0, t.dim))
        .child(
            text("Search files, commands, symbols…")
                .font(TextStyle::new(12.0, 450.0))
                .color(t.dim)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    if let Some(k) = keys {
        r = r.child(keycaps(t, &k, "palette-keys"));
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

/// One keycap: mono label on the raised fill with a stronger hairline under it.
pub(crate) fn keycap(t: &Theme, k: &str) -> El {
    el().px(5.0)
        .h(17.0)
        .min_w(17.0)
        .radius(4.0)
        .center()
        .fill(t.float)
        .border(1.0, t.hairline_strong)
        .child(
            text(k.to_owned())
                .font(TextStyle::new(10.5, 600.0).mono())
                .color(t.muted)
                .nowrap(),
        )
}

/// One strip icon button.
struct IconButton {
    key: &'static str,
    icon: &'static str,
    label: &'static str,
    active: bool,
    /// The command whose key hint the tooltip shows.
    command: CommandId,
    cmd: UiCommand,
    /// A live dot in this colour at the top-right corner.
    dot: Option<Color>,
}

fn icon_button(t: &Theme, ws: &Workspace, b: IconButton) -> El {
    let IconButton {
        key,
        icon,
        label,
        active,
        command,
        cmd,
        dot,
    } = b;
    let mut e = el()
        .key(key)
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .fill(if active { t.raised } else { Color::TRANSPARENT })
        .hover_fill(t.raised)
        .press_scale(0.94)
        .label(label)
        .help(label);
    if let Some(k) = hint_keys(ws, command) {
        e = e.help_keys(k.split(' ').map(str::to_owned).collect::<Vec<_>>());
    }
    e = e
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(icons::glyph(
            icon,
            15.0,
            if active { t.text } else { t.muted },
        ));
    if let Some(c) = dot {
        e = e.child(
            el().key(format!("{key}-live"))
                .absolute(17.0, 4.0)
                .size(6.0, 6.0)
                .radius(3.0)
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
pub(crate) fn hint_keys(ws: &Workspace, cmd: CommandId) -> Option<String> {
    let km = ws.keymap();
    let preset = km.preset();
    // VS Code and Zed people read `Ctrl+Shift+P` (or `⇧⌘P`), not `C-S-p`.
    if let Some(familiar) = familiar_hint(preset, &cmd, cfg!(target_os = "macos")) {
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
