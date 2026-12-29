//! What a screen reader gets to read.
//!
//! Rows are drawn one by one, with the caret and the selection painted into them. A reader
//! wants one text with a caret in it, so while one is listening every pane also holds an
//! invisible text field with the source, the caret, and the selection. It takes no keys and
//! no pointer: the editor stays in charge, and what the reader asks for goes to the host.

use std::cell::Cell;
use std::ops::Range;

use rune::a11y::Action;
use rune::tok::TextStyle;
use rune::{A11yTextAction, Color, El, LiveRegion, TextEdit, Tx, text_input};
use zeile_core::{BufferKind, ByteOffset, DocumentText, Mode, PaneId, SelectionRange};

use crate::host::UiCommand;
use crate::state::UiState;

/// Text up to this size goes to the reader whole. Longer text goes one page at a time: every
/// edit lays the field out again.
const PAGE: usize = 64 * 1024;
/// How far a page reaches to begin or end at a line break.
const LINE_SLACK: usize = 4 * 1024;

#[derive(Debug, Default)]
pub(crate) struct Reader {
    /// An assistive tool reads the window.
    on: Cell<bool>,
    /// Typing goes to the text, not to a panel, an overlay, or a prompt.
    in_text: Cell<bool>,
    /// Where the caret was drawn, in the pane's body.
    caret: Cell<[f32; 2]>,
    mode: Cell<Option<Mode>>,
}

impl Reader {
    pub(crate) fn on(&self) -> bool {
        self.on.get()
    }
}

/// Follows whether a reader listens and what has the focus, and says a new mode aloud.
/// Returns whether the view has to be built again.
pub(crate) fn poll(s: &UiState, tx: &mut Tx) -> bool {
    let r = &s.reader;
    let on = tx.assistive_technology();
    let mut changed = r.on.replace(on) != on;
    if !on {
        r.mode.set(None);
        return changed;
    }
    let ws = s.host.workspace();
    let mode = ws.mode();
    let in_text = tx.focused().is_none()
        && s.host.overlay().is_none()
        && !s.trusted_prompt()
        && mode != Mode::CommandLine
        && s.host.terminal_drawer().is_none_or(|d| !d.focused);
    changed |= r.in_text.replace(in_text) != in_text;
    // A modal editor is unusable without knowing the mode. The prompt has its own field.
    let said = r.mode.replace(Some(mode));
    if in_text && said.is_some_and(|m| m != mode) {
        let name = match mode {
            Mode::Normal => "Normal mode",
            Mode::Insert => "Insert mode",
            Mode::Select => "Select mode",
            Mode::CommandLine => return changed,
        };
        // Coming back from the `:` line is no news.
        if said != Some(Mode::CommandLine) {
            tx.announce(name, LiveRegion::Polite);
        }
    }
    let (caret, body) = (s.caret_at.get(), s.body_at.get());
    let at = [caret[0] - body[0], caret[1] - body[1]];
    changed | (r.caret.replace(at) != at)
}

/// The invisible field that holds the text of `pane` for a reader.
pub(crate) fn document(s: &UiState, pane: PaneId) -> Option<El> {
    if !s.reader.on() {
        return None;
    }
    let ws = s.host.workspace();
    let buffer = ws.buffer(ws.pane(pane)?.buffer_id)?;
    let text = buffer.text()?;
    let selected = selection(s, pane)?;
    let page = page(text, selected.head.0);
    let shown = text.slice_str(ByteOffset(page.start), ByteOffset(page.end));
    let mut edit = TextEdit::new(one_byte_breaks(&shown));
    let inside = |at: ByteOffset| at.0.clamp(page.start, page.end) - page.start;
    edit.anchor = inside(selected.anchor);
    edit.focus = inside(selected.head);

    let m = s.metrics();
    let active = pane == ws.active_pane_id();
    // The caret of the field lies on the drawn one, for a magnifier that follows it.
    let (line, col) = text.line_col_bytes(selected.head);
    let above = line.0 - text.byte_to_line(ByteOffset(page.start)).0;
    let before = text.slice_str(ByteOffset(selected.head.0 - col), selected.head);
    let [x, y] = s.reader.caret.get();
    let at = if active {
        [
            x - before.chars().count() as f32 * m.char_w,
            y - above as f32 * m.line_h,
        ]
    } else {
        [0.0, 0.0]
    };
    let editable = matches!(buffer, BufferKind::Text(_));
    let start = page.start;
    let mut field = silent(
        &edit,
        TextStyle::new(m.font, 400.0)
            .mono()
            .lh(m.line_h)
            .tracking(m.letter_spacing),
    )
    .key(field_key(pane))
    .label(buffer.title())
    .absolute(at[0], at[1])
    .read_only(!editable)
    .a11y_text_actions(&[Action::SetTextSelection, Action::ReplaceSelectedText])
    .on_a11y_text_action(move |s: &mut UiState, action, _: &mut Tx| act(s, pane, start, action));
    if active && s.reader.in_text.get() {
        field = field.a11y_focused();
    }
    Some(field)
}

pub(crate) fn field_key(pane: PaneId) -> String {
    format!("reader-text-{}", pane.0)
}

/// The invisible field of a one-line prompt: it holds what was typed, has the focus, and names
/// the row of the list below that Enter would take.
pub(crate) fn prompt(label: &str, input: &str, chosen: Option<String>) -> El {
    let mut edit = TextEdit::new(input);
    edit.anchor = input.len();
    edit.focus = input.len();
    silent(&edit, TextStyle::new(13.5, 450.0))
        .key("reader-prompt")
        .label(label.to_owned())
        .absolute(0.0, 0.0)
        // Declared so that the field takes no clicks. It moves its caret for nobody.
        .a11y_text_actions(&[Action::SetTextSelection])
        .on_a11y_text_action(|_: &mut UiState, _, _: &mut Tx| false)
        .a11y_focused()
        .active_descendant(chosen.unwrap_or_default())
}

/// A field that shows nothing.
fn silent(edit: &TextEdit, style: TextStyle) -> El {
    text_input(edit, style)
        .color(Color::TRANSPARENT)
        .selection_color(Color::TRANSPARENT)
        .nowrap()
        .focusable(false)
}

/// The caret, or the selection when there is one someone would call that: the block cursor of
/// Normal mode covers a character without selecting it.
fn selection(s: &UiState, pane: PaneId) -> Option<SelectionRange> {
    let ws = s.host.workspace();
    let pane = ws.pane(pane)?;
    let text = ws.buffer(pane.buffer_id)?.text()?;
    let r = pane.selections.primary();
    let cursor = if ws.mode() == Mode::Insert {
        r.head
    } else {
        r.cursor(text)
    };
    let one = r.end() <= text.next_grapheme(r.start());
    Some(if one && ws.mode() != Mode::Select {
        SelectionRange::point(cursor)
    } else {
        r
    })
}

/// The part of `text` around `caret` that the field holds.
fn page(text: &DocumentText, caret: usize) -> Range<usize> {
    let len = text.len_bytes();
    if len <= PAGE {
        return 0..len;
    }
    let size = PAGE / 2;
    // The end of the text belongs to the last page, not to an empty one behind it.
    let first = caret.min(len - 1) / size * size;
    let start = text.line_start_byte(text.byte_to_line(ByteOffset(first))).0;
    let start = if first - start > LINE_SLACK {
        text.snap(ByteOffset(first)).0
    } else {
        start
    };
    let last = (first + size).min(len);
    let end = text
        .line_end_byte_with_newline(text.byte_to_line(ByteOffset(last)))
        .0;
    let end = if end - last > LINE_SLACK {
        text.next_char(text.snap(ByteOffset(last))).0
    } else {
        end
    };
    start..end
}

/// Every `\r` as another blank, so offsets stay the same and a reader hears one line break.
fn one_byte_breaks(text: &str) -> String {
    text.replace("\r\n", " \n").replace('\r', "\n")
}

fn act(s: &mut UiState, pane: PaneId, start: usize, action: A11yTextAction) -> bool {
    match action {
        A11yTextAction::SetTextSelection { anchor, focus } => {
            let range = SelectionRange::new(ByteOffset(start + anchor), ByteOffset(start + focus));
            s.host.command(UiCommand::SelectRange { pane, range });
            true
        }
        A11yTextAction::ReplaceSelectedText { text } => {
            let Some(range) = selection(s, pane) else {
                return false;
            };
            s.host
                .command(UiCommand::ReplaceRange { pane, range, text });
            true
        }
        A11yTextAction::SetValue { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_holds_the_caret_and_whole_lines() {
        let line = "a line with some words in it\n";
        let text = DocumentText::from(line.repeat(10_000).as_str());
        let len = text.len_bytes();
        for caret in (0..=len).step_by(997).chain([len]) {
            let p = page(&text, caret);
            assert!((p.start..=p.end).contains(&caret), "{caret} in {p:?}");
            assert!(p.len() <= PAGE, "{p:?}");
            assert!(p.start.is_multiple_of(line.len()));
            assert!(p.end == len || p.end.is_multiple_of(line.len()));
        }
        let short = DocumentText::from("short");
        assert_eq!(page(&short, 2), 0..5);
        // One endless line is cut between characters.
        let long = DocumentText::from("ä".repeat(100_000).as_str());
        for caret in [0, 2, 65_536, 131_072, 200_000] {
            let p = page(&long, caret);
            assert!((p.start..=p.end).contains(&caret), "{caret} in {p:?}");
            assert!(p.len() <= PAGE);
            assert!(p.start.is_multiple_of(2) && p.end.is_multiple_of(2));
        }
    }

    #[test]
    fn line_breaks_keep_every_offset() {
        assert_eq!(one_byte_breaks("a\r\nb\rc\n"), "a \nb\nc\n");
    }
}
