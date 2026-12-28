//! The named colours in the style card. A colour that the theme and many rules use is changed
//! here once, and everything that says `$accent` follows.

use std::collections::BTreeSet;
use std::rc::Rc;

use rune::{El, Tx, col, row, text};
use zeile_protocol::{Rgba, StyleSheet, THEME_BASE_TOKENS, THEME_TOKENS, TokenTable};

use super::{
    FIELD, Gone, Slot, change, clear_button, color_editor, colours, keep_and_undo, list,
    owner_words, paused, paused_note, remove_link, small, source_line, swatch, take_back,
    toggle_editor,
};
use crate::host::StyleOwner;
use crate::state::UiState;
use crate::theme::Theme;

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Line {
    Token(Rc<str>),
    /// Offers to make a colour with the name in the field.
    New(Rc<str>),
}

/// The names that layers gave to colours of their own, in alphabetical order.
pub(super) fn added(s: &UiState) -> Vec<String> {
    let layers = s.host.style().layers.iter();
    let names: BTreeSet<&String> = layers.flat_map(|l| l.sheet.tokens.keys()).collect();
    let own = names.into_iter();
    own.filter(|name| !THEME_TOKENS.contains(&name.as_str()))
        .cloned()
        .collect()
}

/// The person's own sheet, with a preview if one is up.
fn own_sheet(s: &UiState) -> StyleSheet {
    let mut layers = s.host.style().layers.iter();
    let own = layers.find(|l| l.owner.is_person());
    own.map(|l| StyleSheet::clone(&l.sheet)).unwrap_or_default()
}

/// Whether the colour `name` can have `value`: it must not lead back to itself.
pub(super) fn fits(s: &UiState, name: &str, value: &str) -> bool {
    let mut own = own_sheet(s);
    own.tokens.insert(name.to_owned(), value.to_owned());
    if own.validate().is_err() {
        return false;
    }
    let below = s.host.style().layers.iter();
    let below = below.filter(|l| !l.owner.is_person()).map(|l| &*l.sheet);
    let sheets: Vec<&StyleSheet> = below.chain([&own]).collect();
    let theme = s.host.theme();
    let original = |name: &str| theme.token(name).map(Rgba::from_rgb);
    TokenTable::resolve(&sheets, &original)
        .0
        .get(name)
        .is_some()
}

/// The colour `name` as it was written, and finished.
pub(super) fn now(s: &UiState, name: &str) -> (String, Option<Rgba>) {
    let color = colours(s).get(name);
    let mut layers = s.host.style().layers.iter().rev();
    let written = layers.find_map(|l| l.sheet.tokens.get(name)).cloned();
    let written = written.or_else(|| color.map(|c| c.to_string()));
    (written.unwrap_or_default(), color)
}

/// The colours the field finds, by their name or their value.
pub(super) fn rows(s: &UiState) -> Vec<Line> {
    let typed = s.inspect.style.search.text.trim().to_lowercase();
    let name = typed.strip_prefix('$').unwrap_or(&typed);
    let mut names: Vec<Rc<str>> = THEME_TOKENS.iter().map(|name| Rc::from(*name)).collect();
    names.extend(added(s).iter().map(|name| Rc::from(name.as_str())));
    // One that was just taken back stays while its editor is open.
    let open = match &*s.inspect.style.open.borrow() {
        Some(Slot::Token(open)) => Some(open.clone()),
        _ => None,
    };
    if let Some(open) = &open
        && !names.contains(open)
    {
        names.push(open.clone());
    }
    let known = names.iter().any(|known| **known == *name);
    let colours = colours(s);
    names.retain(|known| {
        let value = colours.get(known).map(|c| c.to_string());
        known.contains(name)
            // One found by its value stays while its editor changes that value.
            || open.as_ref() == Some(known)
            || value.is_some_and(|value| value.contains(name))
    });
    let mut rows: Vec<Line> = names.into_iter().map(Line::Token).collect();
    let good = |name: &str| {
        let tokens = [(name.to_owned(), "#000000".to_owned())].into();
        let sheet = StyleSheet {
            tokens,
            ..StyleSheet::default()
        };
        sheet.validate().is_ok()
    };
    if !known && good(name) {
        rows.push(Line::New(Rc::from(name)));
    }
    rows
}

/// Closes the open colour when what the field says now does not find it.
pub(super) fn searched(s: &mut UiState) {
    let Some(open) = s.inspect.style.open.take() else {
        return;
    };
    let found = rows(s)
        .iter()
        .any(|line| matches!((line, &open), (Line::Token(a), Slot::Token(b)) if a == b));
    if found {
        s.inspect.style.open.replace(Some(open));
    } else {
        take_back(s);
    }
}

/// Opens the editor of the colour in line `i`, or closes it.
pub(super) fn press(s: &mut UiState, i: usize, tx: &mut Tx) {
    if paused(s) {
        return;
    }
    let slot = match rows(s).into_iter().nth(i) {
        Some(Line::Token(name)) => Slot::Token(name),
        Some(Line::New(name)) => {
            let slot = Slot::Token(name);
            // It starts as a colour that is easy to see.
            let start = colours(s).get("accent").map(|c| c.to_string());
            change(s, &slot, start.as_deref(), true);
            slot
        }
        None => return,
    };
    if toggle_editor(s, &slot) {
        tx.focus_when_shown(FIELD, false);
    } else {
        tx.focus_when_shown(list::SEARCH, false);
    }
}

/// Everything that sets the colour `name`, the winner first: its value and who it is from.
fn sources(s: &UiState, name: &str) -> Vec<(String, String)> {
    let layers = s.host.style().layers.iter().rev();
    let mut found: Vec<(String, String)> = layers
        .filter_map(|l| {
            let value = l.sheet.tokens.get(name)?;
            Some((value.clone(), owner_words(s, &l.owner)))
        })
        .collect();
    let theme = s.host.theme();
    if let Some(value) = theme.token(name) {
        let place = THEME_TOKENS.iter().position(|known| *known == name);
        let theme = if place.is_some_and(|i| i < THEME_BASE_TOKENS) {
            "theme"
        } else {
            // Worked out from the theme's other colours.
            "derived"
        };
        found.push((Rgba::from_rgb(value).to_string(), theme.to_owned()));
    }
    found
}

/// Whether `config.mr` gives the colour `name` a value.
fn in_config(s: &UiState, name: &str) -> bool {
    let mut layers = s.host.style().layers.iter();
    layers.any(|l| l.owner == StyleOwner::Config && l.sheet.tokens.contains_key(name))
}

/// The page with every named colour.
pub(super) fn page(s: &UiState, t: &Theme) -> Vec<El> {
    let rows = rows(s);
    let pick = s.inspect.style.pick.get().min(rows.len().saturating_sub(1));
    let locked = paused(s);
    let field = list::search_field(
        s,
        t,
        "Find a colour",
        "Find a colour, or name a new one",
        rows.len(),
    );
    let own = own_sheet(s);
    let colours = colours(s);
    let lines = rows.iter().enumerate().map(|(i, r)| {
        let name = match r {
            Line::Token(name) => name,
            Line::New(name) => {
                return list::line(t, i, i == pick, format!("New colour ${name}")).child(
                    text(format!("New colour ${name}"))
                        .font(small(11.5, 600.0))
                        .color(t.accent)
                        .nowrap(),
                );
            }
        };
        let slot = Slot::Token(name.clone());
        let open = s.inspect.style.open.borrow().as_ref() == Some(&slot);
        let color = colours.get(name);
        let sources = sources(s, name);
        let (value, from) = sources.first().cloned().unwrap_or_default();
        // A plain colour shows itself. A name says more.
        let value = Some(value).filter(|value| value.starts_with('$'));
        let line = list::line(t, i, i == pick, format!("${name}, {from}"))
            .child(swatch(t, color, 14.0))
            .child(
                text(format!("${name}"))
                    .font(small(11.5, 550.0).mono())
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .children(value.map(|value| {
                text(value)
                    .font(small(10.5, 500.0).mono())
                    .color(t.muted)
                    .nowrap()
            }))
            .child(list::who(t, from).key(format!("inspect-style-from-${name}")))
            .children(
                (own.tokens.contains_key(&**name) && !locked)
                    .then(|| clear_button(t, &format!("${name}"), slot.clone())),
            );
        let covered = sources
            .iter()
            .skip(1)
            .enumerate()
            .map(|(n, (value, from))| {
                let key = format!("inspect-style-over-${name}-{n}");
                source_line(t, key, Some(value), from).pl(28.0)
            });
        col()
            .key(format!("inspect-style-colour-{name}"))
            .w_full()
            .shrink_by(0.0)
            .child(line)
            .children(covered)
            .children(open.then(|| color_editor(s, t, &slot, color).px(7.0).pb(8.0)))
            .children((open && in_config(s, name) && !locked).then(|| {
                let gone = StyleSheet {
                    tokens: [(name.to_string(), String::new())].into(),
                    ..StyleSheet::default()
                };
                let label = "Remove from config.mr";
                row()
                    .px(3.0)
                    .pb(8.0)
                    .child(remove_link(t, &format!("${name}"), label, Gone(gone)))
            }))
    });
    let hint = if rows.is_empty() {
        "No colour has that name or value."
    } else {
        "Change a colour once, and everything that uses it follows."
    };
    let mut content = vec![field];
    content.extend(locked.then(|| paused_note(t)));
    content.push(list::frame(lines));
    content.push(list::note(t, "inspect-style-about", hint.to_owned()));
    content.push(
        row()
            .key("inspect-style-actions")
            .w_full()
            .gap(6.0)
            .shrink_by(0.0)
            .children(keep_and_undo(s, t, locked)),
    );
    content
}
