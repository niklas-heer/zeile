//! Option on a Mac. It is the `Alt` of Zeile's shortcuts, and it is also how macOS types
//! characters: on a German keyboard `⌥L` is `@` and `⌥5` is `[`.
//!
//! Where text is typed, a character that people write wins over the shortcut. A symbol such
//! as `µ` or `∑` gives way if the key has a shortcut there. `⌥⌘` and the same key is always
//! the shortcut, so nothing is out of reach on any keyboard layout.

use rune::{Key, KeyEvent};
use zeile_core::KeyInput;

const MAC: bool = cfg!(target_os = "macos");

/// What Mac keyboard layouts put on Option and hardly anybody writes. Everything else, such
/// as `@`, `€` or `ß`, wins over a shortcut.
const SYMBOLS: &str = "µπƒ®©™†‡∂∑∏≈≠≤≥∞¬∆◊˚˙ªº÷√∫Ω¶§¢¯˘˛";

/// Letters that type one of the [`SYMBOLS`] on the U.S. and the German layout, so that `⌥`
/// alone is enough for their shortcut.
const FREE_LETTERS: &str = "bdfjkmprvwx";

/// A key pressed with Option on a Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OptionKey {
    /// What macOS types, if Option changes what the key types.
    pub typed: Option<char>,
    /// The key as an `Alt` shortcut, unless the layout keeps it to itself.
    pub shortcut: Option<KeyInput>,
}

impl OptionKey {
    /// `base` is what the key types without modifiers (`Tx::key_base`). `None` for keys that
    /// type nothing, such as arrows, and with Ctrl: those arrive as they are.
    pub(crate) fn read(ev: &KeyEvent, base: Option<char>) -> Option<Self> {
        let m = ev.mods;
        if !m.alt || m.ctrl {
            return None;
        }
        match &ev.key {
            Key::Command(c) => Some(Self {
                typed: None,
                shortcut: Some(KeyInput::alt(if m.shift {
                    c.to_ascii_uppercase()
                } else {
                    *c
                })),
            }),
            Key::Text(text) if !m.cmd && !m.logo => {
                let mut chars = text.chars();
                let (Some(typed), None) = (chars.next(), chars.next()) else {
                    return None;
                };
                let base = base.unwrap_or(typed);
                Some(Self {
                    // A no-break space in code is a mistake nobody can see.
                    typed: (typed != base).then_some(if typed == '\u{a0}' { ' ' } else { typed }),
                    shortcut: if m.shift && typed != base {
                        shifted(base, typed)
                    } else {
                        Some(base)
                    }
                    .map(KeyInput::alt),
                })
            }
            _ => None,
        }
    }

    /// The key to act on. `typing` says that text goes in where the key was pressed, and
    /// `claimed` that the shortcut does something there.
    pub(crate) fn resolve(self, typing: bool, claimed: bool) -> Option<KeyInput> {
        let shortcut = self.shortcut.filter(|_| claimed);
        let wanted = |c: char| {
            if typing {
                !SYMBOLS.contains(c)
            } else {
                // Keys such as `[` and `~` are commands of their own.
                c.is_ascii()
            }
        };
        match self.typed {
            Some(c) if shortcut.is_none() || wanted(c) => Some(KeyInput::char(c)),
            _ => shortcut,
        }
    }
}

/// What the key of `base` types with Shift. Only the character with Option as well is known,
/// so apart from letters this recognises the keys Zeile has shortcuts on: `<` and `>` on the
/// U.S. layout, `;` and `>` on the German one.
fn shifted(base: char, typed: char) -> Option<char> {
    match (base, typed) {
        (',', '¯') => Some('<'),
        ('.', '˘') | ('<', '≥') => Some('>'),
        (',', '˛') => Some(';'),
        _ => Some(base.to_ascii_uppercase()).filter(char::is_ascii_alphabetic),
    }
}

// ----- labels --------------------------------------------------------------------------

/// The modifiers of the shortcut on `key`, in the order macOS writes them.
fn modifiers(key: &str, mac: bool) -> &'static [&'static str] {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        _ if !mac => &["Alt"],
        (Some(c), None) if c.is_ascii() && !FREE_LETTERS.contains(c.to_ascii_lowercase()) => {
            &["⌥", "⌘"]
        }
        _ => &["⌥"],
    }
}

/// `Alt+N`, or `⌥⌘N` on a Mac.
pub(crate) fn alt(key: &str) -> String {
    alt_on(key, MAC)
}

fn alt_on(key: &str, mac: bool) -> String {
    format!(
        "{}{}{key}",
        modifiers(key, mac).concat(),
        if mac { "" } else { "+" }
    )
}

/// The keycaps of the shortcut on `key` for a tooltip.
pub(crate) fn alt_keys(key: &str) -> Vec<String> {
    modifiers(key, MAC)
        .iter()
        .map(|m| m.to_lowercase())
        .chain([key.to_owned()])
        .collect()
}

/// `M-a`, or `⌥⌘A` on a Mac, in views that otherwise write keys the Emacs way.
pub(crate) fn meta(key: &str) -> String {
    if MAC {
        alt(&key.to_uppercase())
    } else {
        format!("M-{key}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;

    /// `⌥` and the key that types `base` alone and `typed` with it.
    fn option(base: char, typed: char, shift: bool) -> OptionKey {
        let mods = Mods {
            alt: true,
            shift,
            ..Mods::default()
        };
        let key = Key::Text(typed.to_string());
        OptionKey::read(&KeyEvent { key, mods }, Some(base)).unwrap()
    }

    #[test]
    fn characters_people_write_win_where_text_goes() {
        let german = [('l', '@'), ('5', '['), ('6', ']'), ('7', '|'), ('8', '{')];
        let more = [('9', '}'), ('e', '€'), ('a', 'å'), ('s', 'ß'), ('c', 'ç')];
        for (base, typed) in german.into_iter().chain(more) {
            let key = option(base, typed, false);
            assert_eq!(key.resolve(true, true), Some(KeyInput::char(typed)));
        }
        let backslash = option('7', '\\', true);
        assert_eq!(backslash.resolve(true, true), Some(KeyInput::char('\\')));
    }

    #[test]
    fn symbols_give_way_to_a_shortcut_and_only_then() {
        for (base, typed) in [
            ('m', 'µ'),
            ('p', 'π'),
            ('r', '®'),
            ('f', 'ƒ'),
            ('x', '≈'),
            ('w', '∑'),
            ('d', '∂'),
            ('l', '¬'),
        ] {
            let key = option(base, typed, false);
            assert_eq!(key.resolve(true, true), Some(KeyInput::alt(base)));
            assert_eq!(key.resolve(true, false), Some(KeyInput::char(typed)));
        }
    }

    #[test]
    fn without_a_text_field_only_ascii_wins() {
        let c = option('c', 'ç', false);
        assert_eq!(c.resolve(false, true), Some(KeyInput::alt('c')));
        let bracket = option('5', '[', false);
        assert_eq!(bracket.resolve(false, true), Some(KeyInput::char('[')));
    }

    #[test]
    fn shift_gives_the_shortcut_the_character_the_layout_has_there() {
        for (base, typed, meant) in [
            ('c', 'Ç', 'C'),
            (',', '¯', '<'),
            ('.', '˘', '>'),
            ('<', '≥', '>'),
            (',', '˛', ';'),
        ] {
            let key = option(base, typed, true);
            assert_eq!(key.shortcut, Some(KeyInput::alt(meant)));
            assert_eq!(key.resolve(false, true), Some(KeyInput::alt(meant)));
        }
        // Not known, so it is no shortcut rather than the wrong one.
        assert_eq!(option('.', '÷', true).shortcut, None);
    }

    #[test]
    fn command_makes_it_a_shortcut_on_every_layout() {
        for (c, shift, meant) in [('l', false, 'l'), ('/', true, '/'), ('c', true, 'C')] {
            let mods = Mods {
                alt: true,
                cmd: true,
                logo: true,
                shift,
                ..Mods::default()
            };
            let key = Key::Command(c);
            let key = OptionKey::read(&KeyEvent { key, mods }, Some('7')).unwrap();
            assert_eq!(key.resolve(true, true), Some(KeyInput::alt(meant)));
            assert_eq!(key.resolve(true, false), None);
        }
    }

    #[test]
    fn a_no_break_space_is_a_space() {
        let key = option(' ', '\u{a0}', false);
        assert_eq!(key.resolve(true, false), Some(KeyInput::char(' ')));
    }

    #[test]
    fn labels_name_a_key_that_works_while_typing() {
        assert_eq!(alt_on("M", true), "⌥M");
        assert_eq!(alt_on("E", true), "⌥⌘E");
        assert_eq!(alt_on("/", true), "⌥⌘/");
        assert_eq!(alt_on("↑ / ↓", true), "⌥↑ / ↓");
        assert_eq!(alt_on("Enter", true), "⌥Enter");
        assert_eq!(alt_on("E", false), "Alt+E");
    }
}
