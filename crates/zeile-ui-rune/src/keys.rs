//! Rune key events to `zeile-core` keys.

use rune::{Key, KeyEvent, Mods};
use zeile_core::{KeyInput, LogicalKey};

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
