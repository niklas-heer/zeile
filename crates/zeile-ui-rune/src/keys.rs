//! Rune key events to `zeile-core` keys.

use rune::{Key, KeyEvent, Mods};
use zeile_core::{KeyInput, KeymapPreset, LogicalKey};

/// Letters and punctuation whose `Cmd` chords a Mac VS Code or Zed user expects to work
/// like the `Ctrl` chords these homes bind: Quick Open, the palette, save, the sidebar,
/// close, undo/redo, find, settings, the dock, Git, reviews, the agent, the `Cmd+K`
/// prefix, and the clipboard.
const MAC_COMMAND_CHORDS: &[char] = &[
    'p', 's', 'b', 'w', 'z', 'y', 'f', ',', 'j', 'g', 'r', 'a', 'k', 'c', 'v', 'x', '`', '\\', 'o',
    't', 'e', 'l', 'n',
];

/// On macOS the VS Code and Zed homes answer `Cmd` chords like their `Ctrl` twins
/// (`Cmd+P` is Quick Open, `Cmd+Shift+P` the palette), so muscle memory from those editors
/// works out of the box. `mac` is `cfg!(target_os = "macos")` in the app; tests pass it.
#[must_use]
pub fn mac_command_as_ctrl(key: KeyInput, preset: KeymapPreset, mac: bool) -> KeyInput {
    if !mac
        || !key.super_key
        || key.ctrl
        || !matches!(preset, KeymapPreset::VsCode | KeymapPreset::Zed)
    {
        return key;
    }
    let LogicalKey::Char(c) = key.key else {
        return key;
    };
    if !MAC_COMMAND_CHORDS.contains(&c.to_ascii_lowercase()) {
        return key;
    }
    KeyInput {
        ctrl: true,
        super_key: false,
        ..key
    }
}

fn with_mods(key: LogicalKey, mods: Mods) -> KeyInput {
    let mut k = KeyInput::new(key);
    k.ctrl = mods.ctrl;
    k.alt = mods.alt;
    k.shift = mods.shift;
    k.super_key = mods.logo && !mods.ctrl;
    k
}

/// The editor keys for one Rune key event. Typed text becomes one key per character;
/// keys the editor has no name for yield nothing.
#[must_use]
pub fn key_inputs(ev: &KeyEvent) -> Vec<KeyInput> {
    let m = ev.mods;
    let named = |key: LogicalKey| vec![with_mods(key, m)];
    match &ev.key {
        Key::Text(t) => {
            let mut chars = t.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => {
                    let mut k = KeyInput::char(c);
                    // AltGr arrives as Ctrl+Alt and types a character: keep it plain.
                    let altgr = m.ctrl && m.alt;
                    k.ctrl = m.ctrl && !altgr;
                    k.alt = m.alt && !altgr;
                    k.super_key = m.logo && !m.ctrl;
                    vec![k]
                }
                _ => t.chars().map(KeyInput::char).collect(),
            }
        }
        Key::Command(c) => {
            let mut k = KeyInput::char(if m.shift { c.to_ascii_uppercase() } else { *c });
            k.alt = m.alt;
            k.shift = m.shift;
            if m.logo && !m.ctrl {
                k.super_key = true;
            } else {
                k.ctrl = true;
            }
            vec![k]
        }
        Key::Enter => named(LogicalKey::Enter),
        Key::Escape => named(LogicalKey::Escape),
        Key::Backspace => named(LogicalKey::Backspace),
        Key::Delete => named(LogicalKey::Delete),
        Key::Tab => named(LogicalKey::Tab),
        Key::Left => named(LogicalKey::Left),
        Key::Right => named(LogicalKey::Right),
        Key::Up => named(LogicalKey::Up),
        Key::Down => named(LogicalKey::Down),
        Key::Home => named(LogicalKey::Home),
        Key::End => named(LogicalKey::End),
        Key::PageUp => named(LogicalKey::PageUp),
        Key::PageDown => named(LogicalKey::PageDown),
        Key::Function(n) => named(LogicalKey::F(*n)),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_cmd_chords_become_ctrl_only_for_vscode_and_zed() {
        let cmd = |c: char, shift: bool| KeyInput {
            shift,
            super_key: true,
            ..KeyInput::char(c)
        };
        let ctrl = |c: char, shift: bool| KeyInput {
            shift,
            ctrl: true,
            ..KeyInput::char(c)
        };
        for p in [KeymapPreset::VsCode, KeymapPreset::Zed] {
            assert_eq!(
                mac_command_as_ctrl(cmd('p', false), p, true),
                ctrl('p', false)
            );
            assert_eq!(
                mac_command_as_ctrl(cmd('P', true), p, true),
                ctrl('P', true)
            );
            assert_eq!(
                mac_command_as_ctrl(cmd(',', false), p, true),
                ctrl(',', false)
            );
            assert_eq!(
                mac_command_as_ctrl(cmd('G', true), p, true),
                ctrl('G', true)
            );
            // Off macOS, and for chords Zeile does not mirror, nothing changes.
            assert_eq!(
                mac_command_as_ctrl(cmd('p', false), p, false),
                cmd('p', false)
            );
            assert_eq!(
                mac_command_as_ctrl(cmd('q', false), p, true),
                cmd('q', false)
            );
        }
        for p in [
            KeymapPreset::Helix,
            KeymapPreset::Neovim,
            KeymapPreset::Emacs,
            KeymapPreset::Doom,
        ] {
            assert_eq!(
                mac_command_as_ctrl(cmd('s', false), p, true),
                cmd('s', false)
            );
        }
    }

    fn ev(key: Key, mods: Mods) -> KeyEvent {
        KeyEvent { key, mods }
    }

    #[test]
    fn text_and_commands_map_to_chars() {
        let plain = key_inputs(&ev(Key::Text("x".into()), Mods::default()));
        assert_eq!(plain, vec![KeyInput::char('x')]);
        let ctrl = Mods {
            ctrl: true,
            cmd: true,
            ..Mods::default()
        };
        assert_eq!(
            key_inputs(&ev(Key::Command('s'), ctrl)),
            vec![KeyInput::ctrl('s')]
        );
        let multi = key_inputs(&ev(Key::Text("ab".into()), Mods::default()));
        assert_eq!(multi.len(), 2);
        let shift_tab = key_inputs(&ev(
            Key::Tab,
            Mods {
                shift: true,
                ..Mods::default()
            },
        ));
        assert!(shift_tab[0].shift);
        assert!(key_inputs(&ev(Key::Insert, Mods::default())).is_empty());
    }
}
