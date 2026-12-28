//! Which part of the look an element is, so the style inspector knows what it points at.
//!
//! A view tags an element with [`PartTag::part_tag`]. A control that wears the
//! [`Look`](crate::style::Look) of a part, a popup's card and its rows are tagged by that. Containers whose layout key already says
//! what they are need no tag: [`part_of_key`] reads it. A hit belongs to the nearest element
//! around it that has either.

use std::cell::Cell;

use rune::{El, Picked};
use zeile_core::Mode;
use zeile_display::{DiagSeverity, DisplayFace, GutterMark};
use zeile_protocol::{NodeKind, Part, PartState};

thread_local! {
    /// Whether anyone looks for parts. A tag allocates, and a window has hundreds of them.
    static WANTED: Cell<bool> = const { Cell::new(false) };
}

/// Turns the tags of the next frame on or off.
pub(crate) fn want_tags(on: bool) {
    WANTED.set(on);
}

/// The part an element draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PartMark {
    pub part: Part,
    /// The state it is drawn in.
    pub state: Option<PartState>,
}

pub(crate) trait PartTag {
    /// Tags the element while the Style view is on. `None` leaves it to the elements around it.
    fn part_tag(self, part: impl Into<Option<Part>>, state: Option<PartState>) -> Self;
}

impl PartTag for El {
    fn part_tag(self, part: impl Into<Option<Part>>, state: Option<PartState>) -> Self {
        match part.into().filter(|_| WANTED.get()) {
            Some(part) => self.data(PartMark { part, state }),
            None => self,
        }
    }
}

/// The letters of a label that a part of their own colours, as byte ranges of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LetterMark {
    pub mark: PartMark,
    pub ranges: Vec<(usize, usize)>,
}

pub(crate) trait LetterTag {
    /// Tags the letters `ranges` of a label as `part` while the Style view is on.
    fn letter_tag(self, part: Part, state: Option<PartState>, ranges: &[(usize, usize)]) -> Self;
}

impl LetterTag for El {
    fn letter_tag(self, part: Part, state: Option<PartState>, ranges: &[(usize, usize)]) -> Self {
        if ranges.is_empty() || !WANTED.get() {
            return self;
        }
        self.data(LetterMark {
            mark: PartMark { part, state },
            ranges: ranges.to_vec(),
        })
    }
}

/// One part under the pointer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Spot {
    pub mark: PartMark,
    /// The layout key it can be found by again, if it has one.
    pub key: Option<String>,
    /// `[x, y, w, h]` in window points.
    pub rect: [f32; 4],
}

/// The parts along `chain`, an element and those around it, innermost first.
pub(crate) fn spots(chain: &[&Picked]) -> Vec<Spot> {
    let mut found: Vec<Spot> = Vec::new();
    for (i, picked) in chain.iter().enumerate() {
        // An element without a tag reports the one of the next element around it.
        let outer = chain.get(i + 1).and_then(|p| p.data::<PartMark>());
        let tag = picked
            .data::<PartMark>()
            .filter(|tag| !outer.is_some_and(|outer| std::ptr::eq(*tag, outer)));
        let key = picked.key();
        let named = || {
            key.and_then(part_of_key)
                .map(|part| PartMark { part, state: None })
        };
        let Some(mark) = tag.copied().or_else(named) else {
            continue;
        };
        if found.last().is_none_or(|last| last.mark.part != mark.part) {
            found.push(Spot {
                mark,
                key: key.map(str::to_owned),
                rect: picked.rect(),
            });
        }
    }
    found
}

/// The part that a layout key names.
pub(crate) fn part_of_key(key: &str) -> Option<Part> {
    Some(match key {
        "top-bar" => Part::Toolbar,
        "status-bar" => Part::Status,
        "mode-pill" => Part::StatusMode,
        "command-line" => Part::CommandLine,
        "terminal-drawer" => Part::Terminal,
        "sidebar" | "sidebar-tabs" | "sidebar-scroll" => Part::Sidebar,
        "picker-card" | "search-card" | "keymap-picker-card" | "overlay-theme-picker" => {
            Part::Palette
        }
        "hover-card" => Part::Hover,
        "completion-card" => Part::Completion,
        "prompt-card" => Part::Prompt,
        "surface-context-menu" => Part::ContextMenu,
        "pending-infobox" => Part::WhichKey,
        _ => return numbered(key),
    })
}

/// The part of a key that ends in a number or a name.
fn numbered(key: &str) -> Option<Part> {
    const STARTS: &[(&str, Part)] = &[
        ("tabs-", Part::Tabs),
        ("compact-crumb-", Part::Breadcrumb),
        ("crumb-", Part::Breadcrumb),
        ("pane-scroll-", Part::Editor),
        ("divider-", Part::Divider),
        ("ruler-", Part::Ruler),
        ("caret-", Part::Caret),
        ("picker-row-", Part::PaletteRow),
        ("search-row-", Part::PaletteRow),
        ("keymap-row-", Part::PaletteRow),
        ("theme-row-", Part::PaletteRow),
        ("completion-row-", Part::CompletionRow),
        ("sidebar-", Part::Panel),
        ("canvas-", Part::Panel),
    ];
    let numbers = |rest: &str| rest.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    if let Some((_, part)) = STARTS.iter().find(|(start, _)| key.starts_with(start)) {
        return Some(*part);
    }
    [
        ("tab-", Part::Tab),
        ("toast-", Part::Toast),
        ("pane-", Part::Pane),
    ]
    .into_iter()
    .find(|(start, _)| key.strip_prefix(start).is_some_and(numbers))
    .map(|(_, part)| part)
}

/// The part whose text colour a problem of this severity has.
pub(crate) const fn severity_part(severity: DiagSeverity) -> Part {
    match severity {
        DiagSeverity::Error => Part::Error,
        DiagSeverity::Warning => Part::Warning,
        DiagSeverity::Info => Part::Info,
        DiagSeverity::Hint => Part::Hint,
    }
}

/// The part that colours the mark of a changed line.
pub(crate) const fn change_part(mark: GutterMark) -> Option<Part> {
    match mark {
        GutterMark::None => None,
        GutterMark::Added => Some(Part::DiffAdded),
        GutterMark::Modified => Some(Part::DiffChanged),
        GutterMark::Deleted => Some(Part::DiffRemoved),
    }
}

/// The state of parts that look different in each mode.
pub(crate) const fn mode_state(mode: Mode) -> Option<PartState> {
    match mode {
        Mode::Normal => Some(PartState::Normal),
        Mode::Insert => Some(PartState::Insert),
        Mode::Select => Some(PartState::Select),
        Mode::CommandLine => None,
    }
}

/// The part a node of a plugin draws, if it is one that rules know.
pub(crate) fn node_part(kind: NodeKind) -> Option<Part> {
    Some(match kind {
        NodeKind::Button => Part::Button,
        NodeKind::TextInput => Part::Input,
        NodeKind::Badge => Part::Badge,
        NodeKind::ListItem | NodeKind::TableRow | NodeKind::StatLine => Part::PanelRow,
        NodeKind::Header => Part::PanelTitle,
        _ => return None,
    })
}

/// The part that restyles text with this face. Plain text belongs to the row.
pub(crate) fn face_part(face: DisplayFace) -> Option<Part> {
    Some(match face {
        DisplayFace::Keyword => Part::SyntaxKeyword,
        DisplayFace::Type => Part::SyntaxType,
        DisplayFace::Function => Part::SyntaxFunction,
        DisplayFace::String => Part::SyntaxString,
        DisplayFace::Comment => Part::SyntaxComment,
        DisplayFace::Number => Part::SyntaxNumber,
        DisplayFace::Macro => Part::SyntaxMacro,
        DisplayFace::Attribute => Part::SyntaxAttribute,
        DisplayFace::Operator => Part::SyntaxOperator,
        DisplayFace::Heading1 => Part::Heading1,
        DisplayFace::Heading2 => Part::Heading2,
        DisplayFace::Heading3 => Part::Heading3,
        DisplayFace::Heading4 => Part::Heading4,
        DisplayFace::Bold => Part::Bold,
        DisplayFace::Italic => Part::Italic,
        DisplayFace::InlineCode => Part::InlineCode,
        DisplayFace::Quote => Part::Quote,
        DisplayFace::Link | DisplayFace::WikiLink => Part::Link,
        DisplayFace::Tag => Part::Tag,
        DisplayFace::SyntaxDim => Part::MarkupDim,
        DisplayFace::DiffAdd => Part::DiffAdded,
        DisplayFace::DiffDel => Part::DiffRemoved,
        DisplayFace::DiffMod => Part::DiffChanged,
        DisplayFace::Error => Part::Error,
        DisplayFace::Warning => Part::Warning,
        DisplayFace::Info => Part::Info,
        DisplayFace::Hint => Part::Hint,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_name_their_part_and_nothing_else() {
        for (key, part) in [
            ("status-bar", Some(Part::Status)),
            ("tab-1-4", Some(Part::Tab)),
            ("tab-close-1-4", None),
            ("tabs-1", Some(Part::Tabs)),
            ("pane-1", Some(Part::Pane)),
            ("pane-scroll-1", Some(Part::Editor)),
            ("pane-header-1", None),
            ("sidebar-tabs", Some(Part::Sidebar)),
            ("sidebar-files", Some(Part::Panel)),
            ("toast-0", Some(Part::Toast)),
            ("toast-0-close", None),
            ("pending-infobox", Some(Part::WhichKey)),
            ("pending-anchor", None),
            ("completion-row-3", Some(Part::CompletionRow)),
            ("row-txt-1-4", None),
        ] {
            assert_eq!(part_of_key(key), part, "{key}");
        }
    }
}
