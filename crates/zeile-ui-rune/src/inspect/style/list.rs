//! The list of every part in the style card, for what is not on screen: a popup that is closed,
//! a state nobody can hold still, or the part that several others start from.
//!
//! The field above the list has the keyboard. The arrow keys move through the rows, `Enter`
//! opens the card for one, and `button:hover` finds a state.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use rune::{Color, Cx, El, ScrollSpec, Tx, col, edit_access, el, row, text, text_input};
use zeile_core::{KeyInput, LogicalKey};
use zeile_protocol::{Part, PartState, StyleRule};

use super::{CARD, Page, Pinned, close_editor, owner_words, small, take_back, tokens};
use crate::host::StyleLayer;
use crate::parts::{PartMark, Spot, part_of_key};
use crate::state::UiState;
use crate::theme::Theme;

/// The field that filters the list.
pub(super) const SEARCH: &str = "inspect-style-search";
const LIST: &str = "inspect-style-list";
/// Rows that `PageUp` and `PageDown` skip.
const LEAP: usize = 10;

/// One line of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Row {
    part: Part,
    state: Option<PartState>,
    /// How many parts it lies in or starts from.
    depth: u8,
}

/// The part that `part` stands under in the list: the one its name starts with, or else the one
/// its look starts from.
fn above(part: Part) -> Option<Part> {
    let within = part.id().rsplit_once('.');
    within
        .and_then(|(outer, _)| Part::from_id(outer))
        .or_else(|| part.parent())
}

/// Every part, each under the one it belongs to.
fn tree() -> &'static [Row] {
    static TREE: OnceLock<Vec<Row>> = OnceLock::new();
    fn under(outer: Option<Part>, depth: u8, rows: &mut Vec<Row>) {
        for part in Part::ALL.iter().copied().filter(|p| above(*p) == outer) {
            rows.push(Row {
                part,
                state: None,
                depth,
            });
            under(Some(part), depth + 1, rows);
        }
    }
    TREE.get_or_init(|| {
        let mut rows = Vec::with_capacity(Part::ALL.len());
        under(None, 0, &mut rows);
        rows
    })
}

/// What `query` finds: every word in the name or the description of a part, and after a `:`
/// how one of its states starts. Parts with the words in their name come first.
fn rows(query: &str) -> Vec<Row> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return tree().to_vec();
    }
    let (name, state) = match query.split_once(':') {
        Some((name, state)) => (name, Some(state.trim())),
        None => (query.as_str(), None),
    };
    let words: Vec<&str> = name.split_whitespace().collect();
    let named = |part: Part| words.iter().all(|word| part.id().contains(word));
    let meant = |part: Part| {
        let doc = part.doc().to_lowercase();
        let mut words = words.iter();
        words.all(|word| part.id().contains(word) || doc.contains(word))
    };
    let mut found: Vec<Part> = tree().iter().map(|row| row.part).collect();
    found.retain(|part| meant(*part));
    found.sort_by_key(|part| !named(*part));
    let row = |part, state| Row {
        part,
        state,
        depth: 0,
    };
    match state {
        None => found.into_iter().map(|part| row(part, None)).collect(),
        Some(start) => found
            .into_iter()
            .flat_map(|part| part.states().iter().map(move |state| (part, *state)))
            .filter(|(_, state)| state.id().starts_with(start))
            .map(|(part, state)| row(part, Some(state)))
            .collect(),
    }
}

/// The line of the list for the part in the card, to start from there.
pub(super) fn line_of(part: Part) -> usize {
    tree().iter().position(|row| row.part == part).unwrap_or(0)
}

fn row_key(i: usize) -> String {
    format!("{LIST}-{i}")
}

/// How many rows the open list has.
fn len(s: &UiState) -> usize {
    match s.inspect.style.page.get() {
        Page::Part => 0,
        Page::Parts => rows(&s.inspect.style.search.text).len(),
        Page::Colours => tokens::rows(s).len(),
    }
}

/// The keys of an open list: the arrows, `Enter`, and typing that filters it. `true` when it
/// took the key.
pub(in crate::inspect) fn on_key(s: &mut UiState, k: KeyInput, tx: &mut Tx) -> bool {
    if s.inspect.style.page.get() == Page::Part || k.ctrl || k.alt || k.super_key {
        return false;
    }
    let typing = tx.focus_within(SEARCH);
    if !typing && tx.focus_within(CARD) {
        // Another control of the card has the keyboard.
        return false;
    }
    let last = len(s).saturating_sub(1);
    let at = s.inspect.style.pick.get().min(last);
    let next = match k.key {
        LogicalKey::Down => at + 1,
        LogicalKey::Up => at.saturating_sub(1),
        LogicalKey::PageDown => at + LEAP,
        LogicalKey::PageUp => at.saturating_sub(LEAP),
        LogicalKey::Enter => {
            press(s, at, tx);
            return true;
        }
        LogicalKey::Char(c) if !typing => {
            s.inspect.style.search.insert(c.encode_utf8(&mut [0; 4]));
            tokens::searched(s);
            s.inspect.style.pick.set(0);
            tx.focus(SEARCH, false);
            return true;
        }
        _ => return false,
    };
    go_to(s, next.min(last), tx);
    true
}

pub(super) fn go_to(s: &UiState, i: usize, tx: &mut Tx) {
    s.inspect.style.pick.set(i);
    tx.scroll_into_view_in(LIST, row_key(i));
}

/// Does what a click on row `i` does.
fn press(s: &mut UiState, i: usize, tx: &mut Tx) {
    if s.inspect.style.page.get() == Page::Colours {
        tokens::press(s, i, tx);
    } else if let Some(row) = rows(&s.inspect.style.search.text).get(i) {
        choose(s, row.part, row.state, tx);
    }
}

/// Opens the card for `part`, wherever it is.
fn choose(s: &mut UiState, part: Part, state: Option<PartState>, tx: &mut Tx) {
    take_back(s);
    close_editor(s);
    let mut pinned = Pinned::new(vec![unseen(part)], 0);
    pinned.state = state;
    s.inspect.style.pinned.replace(Some(pinned));
    s.inspect.style.page.set(Page::Part);
    tx.focus_when_shown(CARD, false);
}

/// A part that nobody pointed at.
pub(super) fn unseen(part: Part) -> Spot {
    Spot {
        mark: PartMark { part, state: None },
        key: None,
        rect: [0.0; 4],
    }
}

/// Where `part` is on screen, for the parts whose layout key says so.
pub(super) fn place(s: &UiState, cx: &Cx<UiState>, part: Part) -> Option<[f32; 4]> {
    const FIXED: [(&str, Part); 9] = [
        ("btn-inspect", Part::Button),
        ("palette-launcher", Part::Input),
        ("status-position", Part::StatusItem),
        ("picker-row-0", Part::PaletteRow),
        ("search-row-0", Part::PaletteRow),
        ("keymap-row-0", Part::PaletteRow),
        ("theme-row-0", Part::PaletteRow),
        ("completion-row-0", Part::CompletionRow),
        ("toast-0", Part::Toast),
    ];
    const NAMED: [&str; 12] = [
        "mode-pill",
        "command-line",
        "sidebar",
        "terminal-drawer",
        "picker-card",
        "search-card",
        "keymap-picker-card",
        "overlay-theme-picker",
        "hover-card",
        "completion-card",
        "prompt-card",
        "pending-infobox",
    ];
    let shown = |key: &str| {
        let rect = cx.window_layout(key)?;
        (rect[2] > 0.0 && rect[3] > 0.0).then_some(rect)
    };
    let active = s.host.workspace().active_pane_id().0;
    let own = ["tabs", "crumb", "pane-scroll", "pane", "ruler", "caret"];
    let own = own.map(|start| format!("{start}-{active}"));
    let regions = super::super::region_keys(s);
    let fixed = FIXED
        .iter()
        .filter(|(_, p)| *p == part)
        .map(|(key, _)| *key);
    let keys = own.iter().map(String::as_str);
    let keys = keys
        .chain(NAMED)
        .chain(["surface-context-menu"])
        .chain(regions.iter().map(|(key, _)| key.as_str()));
    fixed
        .chain(keys.filter(|key| part_of_key(key) == Some(part)))
        .find_map(shown)
}

/// The part to outline in the window while the list is open.
pub(super) fn pointed_at(s: &UiState) -> Option<Part> {
    let rows = rows(&s.inspect.style.search.text);
    rows.get(s.inspect.style.pick.get()).map(|row| row.part)
}

/// The last layer that restyles each part, and each part in one state.
fn restyled(layers: &[StyleLayer]) -> BTreeMap<(&str, Option<&str>), usize> {
    let mut last = BTreeMap::new();
    for (i, layer) in layers.iter().enumerate() {
        for StyleRule { part, state, .. } in &layer.sheet.rules {
            last.insert((part.as_str(), None), i);
            last.insert((part.as_str(), Some(state.as_str())), i);
        }
    }
    last
}

/// The field with the keyboard.
pub(super) fn search_field(s: &UiState, t: &Theme, label: &str, hint: &str, rows: usize) -> El {
    let view = &s.inspect.style;
    let chosen = (rows > 0).then(|| row_key(view.pick.get().min(rows - 1)));
    let field = text_input(&view.search, small(12.0, 500.0))
        .key(SEARCH)
        .single_line()
        .w_full()
        .min_w(0.0)
        .color(t.text)
        .caret(t.accent, t.selection)
        .placeholder(hint.to_owned(), t.dim)
        .label(label.to_owned())
        .active_descendant(chosen.unwrap_or_default())
        .max_len(64)
        .no_focus_ring()
        .on_edit(edit_access(|s: &mut UiState| &mut s.inspect.style.search))
        .on_input_change(|s: &mut UiState, tx: &mut Tx| {
            tokens::searched(s);
            go_to(s, 0, tx);
        });
    row()
        .w_full()
        .h(28.0)
        .px(9.0)
        .radius(6.0)
        .center_y()
        .shrink_by(0.0)
        .fill(t.surface_alt)
        .border(1.0, t.hairline_strong)
        .child(el().grow(1.0).min_w(0.0).child(field))
}

/// The scrolling frame both lists share.
pub(super) fn frame(rows: impl IntoIterator<Item = El>) -> El {
    col()
        .key(LIST)
        .w_full()
        .min_h(0.0)
        .shrink()
        .gap(1.0)
        .role("listbox")
        .scroll(ScrollSpec::default())
        .children(rows)
}

/// The box of row `i`, which a press chooses. The keyboard gets there with the arrow keys.
pub(super) fn line(t: &Theme, i: usize, on: bool, label: String) -> El {
    row()
        .key(row_key(i))
        .w_full()
        .h(24.0)
        .px(7.0)
        .gap(7.0)
        .radius(5.0)
        .center_y()
        .shrink_by(0.0)
        .fill(if on {
            t.accent_soft
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if on { t.accent_soft } else { t.raised })
        .role("option")
        .a11y_selected(on)
        .label(label)
        .on_pointer_move_local(move |s: &mut UiState, _, _: &mut Tx| {
            s.inspect.style.pick.set(i);
        })
        .on_press(move |s: &mut UiState, tx: &mut Tx| {
            s.inspect.style.pick.set(i);
            press(s, i, tx);
        })
}

/// The quiet word at the end of a row that says who decided.
pub(super) fn who(t: &Theme, words: String) -> El {
    text(words)
        .font(small(10.5, 500.0))
        .color(t.muted)
        .max_w(130.0)
        .shrink_by(0.0)
        .truncate()
}

/// A line under a list that has something to say.
pub(super) fn note(t: &Theme, key: &'static str, words: String) -> El {
    text(words)
        .key(key)
        .font(small(11.0, 450.0))
        .color(t.muted)
        // Two lines, so that the list keeps its height from row to row.
        .min_h(30.0)
        .shrink_by(0.0)
        .wrap()
}

/// The page with every part.
pub(super) fn page(s: &UiState, t: &Theme) -> Vec<El> {
    let rows = rows(&s.inspect.style.search.text);
    let layers = s.host.style().layers;
    let restyled = restyled(layers);
    let pick = s.inspect.style.pick.get().min(rows.len().saturating_sub(1));
    let field = search_field(
        s,
        t,
        "Find a part",
        "Find a part, or button:hover for a state",
        rows.len(),
    );
    let lines = rows.iter().enumerate().map(|(i, r)| {
        let mut name = r.part.id().to_owned();
        if let Some(state) = r.state {
            name = format!("{name}:{}", state.id());
        }
        let by = restyled.get(&(r.part.id(), r.state.map(PartState::id)));
        let by = by.map(|layer| who(t, owner_words(s, &layers[*layer].owner)));
        line(t, i, i == pick, name.clone())
            .child(
                text(name)
                    .font(small(11.5, if r.depth == 0 { 600.0 } else { 500.0 }).mono())
                    .color(t.text)
                    .pl(12.0 * f32::from(r.depth))
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .children(by)
    });
    let about = rows.get(pick).map_or_else(
        || "No part has that name or state.".to_owned(),
        |row| {
            let doc = row.part.doc();
            let states: Vec<&str> = row.part.states().iter().map(|s| s.id()).collect();
            match row.state {
                Some(state) => format!("{doc} {}", state.doc()),
                None if states.is_empty() => doc.to_owned(),
                None => format!("{doc} States: {}.", states.join(", ")),
            }
        },
    );
    vec![field, frame(lines), note(t, "inspect-style-about", about)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(query: &str) -> Vec<String> {
        let name = |r: &Row| match r.state {
            Some(state) => format!("{}:{}", r.part.id(), state.id()),
            None => r.part.id().to_owned(),
        };
        rows(query).iter().map(name).collect()
    }

    #[test]
    fn every_part_is_in_the_list_once_under_what_it_belongs_to() {
        let mut all: Vec<Part> = tree().iter().map(|row| row.part).collect();
        let depth = |part: Part| tree()[line_of(part)].depth;
        assert_eq!(depth(Part::Popup), 0);
        assert_eq!(depth(Part::Completion), 1);
        assert_eq!(depth(Part::CompletionRow), 2);
        assert!(line_of(Part::Prompt) < line_of(Part::Toast));
        assert_eq!(depth(Part::SyntaxKeyword), 0);
        all.sort();
        assert_eq!(all, Part::ALL);
    }

    #[test]
    fn a_name_comes_before_a_description_and_a_colon_asks_for_states() {
        assert_eq!(names("which")[..2], ["which_key", "which_key.row"]);
        assert_eq!(names("menu row"), ["context_menu.row"]);
        assert_eq!(names("button:h"), ["button:hover"]);
        assert_eq!(
            names("Button:"),
            ["button:hover", "button:pressed", "button:selected"]
        );
        // The description counts too, after the names.
        let caret = names("caret");
        assert_eq!(caret[0], "editor.caret");
        assert!(caret.contains(&"editor.current_line".to_owned()));
        assert!(names("nothing like it").is_empty());
        assert_eq!(names("").len(), Part::ALL.len());
    }
}
