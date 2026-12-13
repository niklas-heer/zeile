# Write motions and text objects in Morrow

You can write your own motions, text objects and multi-selection commands as a Zeile plugin. Morrow is Zeile's plugin language. The [editor interface](../plugins/editor.mr) has a set of functions for this work, called the editing primitives. This guide shows what they do and how to combine them.

These functions require Zeile 0.10.0 or later. They add no host call, so a plugin that uses them asks for the same permissions as one that calls the host directly. The [Structural Editing example](../examples/structural_editing/) is a full key layer built from them. Read the [programming guide](programming.md) first if you have not written a plugin yet.

## How selections work

Every position is a UTF-8 byte offset into the buffer. A selection has an `anchor`, which stays put, and a `head`, which moves. `start` and `end` are the same two offsets in order.

In Normal mode a cursor is a selection one character wide. `SelectionInfo.cursor` is the byte the block cursor sits on. For a forward selection that is the last selected character, not `head`. Start every motion from `cursor`.

To write a cursor, send an empty selection with `editor.caret(at)`. Zeile widens it to one character when it applies the write.

## A motion, a text object and an edit

This plugin adds two commands. **Extend to line end** is a motion. **Mark words as code** selects the word under each cursor and puts backticks around it.

```morrow
import editor

pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(commands: ["end": "Extend to line end", "code": "Mark words as code"])
}

pub pure fn init() -> editor.StateEnvelope {
    editor.StateEnvelope()
}

/// A motion answers where the cursor of `sel` goes.
fn line_end(sel: editor.SelectionInfo) -> Int uses [
    editor.line_count, editor.line_start_byte, editor.line_text,
] {
    let Some(line) = editor.text_line_at(sel.cursor) else {
        return sel.cursor
    }
    let bytes = line.text.bytes()
    line.start + editor.char_start(bytes, bytes.len())
}

/// A text object answers the bytes to select around `sel`.
fn word(sel: editor.SelectionInfo) -> Option<editor.ByteRange> uses [
    editor.line_count, editor.line_start_byte, editor.line_text,
] {
    let line = editor.text_line_at(sel.cursor)?
    let found = editor.word_at(line.text.bytes(), sel.cursor - line.start, false)
    Some(editor.ByteRange(start: line.start + found.start, end: line.start + found.end))
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
    editor.apply_edits, editor.line_count, editor.line_start_byte, editor.line_text,
    editor.selections_json, editor.set_selections,
] {
    let editor.Event::Action(a) = ev else {
        return state
    }
    let Ok(info) = editor.selections() else {
        return state
    }
    if a.name == "end" {
        let moved = info.ranges.map(|r| editor.put_cursor(r, line_end(r), true))
        let _ = editor.commit_selections(info, moved, info.primary)
    } else if a.name == "code" {
        let mut edits: List<editor.TextEdit> = []
        let mut words: List<editor.ByteRange> = []
        for r in info.ranges {
            if let Some(w) = word(r) {
                if !words.contains(w) {
                    edits = editor.push_edit(edits, editor.insertion(w.start, "`"))
                    edits = editor.push_edit(edits, editor.insertion(w.end, "`"))
                    words.push(w)
                }
            }
        }
        let after = words.map(|w| editor.forward(
            editor.map_offset(edits, w.start, false),
            editor.map_offset(edits, w.end, true),
        ))
        if !edits.is_empty() && editor.batch_refusal(edits).is_empty() {
            let _ = editor.commit_edits(info, edits, after, 0)
        }
    }
    state
}

pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "Words")
}
```

Keep these three rules in mind when writing a command.

- **Read once, write once.** `editor.selections()` returns every selection with the buffer revision. `commit_selections` and `commit_edits` send one write that is pinned to that revision. Zeile applies the whole write or none of it.
- **Edits use old offsets, selections use new ones.** Each `TextEdit` refers to the text you read. The selections you pass to `commit_edits` refer to the text after the edit. `map_offset` converts an old offset to a new one.
- **Keep edits in ascending order.** `push_edit` appends an edit and joins it to the previous one when the two touch. Zeile refuses a batch with overlapping edits.

## Selections and edits

These functions are pure. They build values and call nothing.

| Function | Result |
| --- | --- |
| `caret(at)` | A cursor on the character at `at` |
| `forward(start, end)`, `backward(start, end)` | A selection over `[start, end)` with the cursor at its end or at its start |
| `spec_of(sel)` | `sel` unchanged, as a write payload |
| `redirected(sel, start, end)` | A new range that keeps the direction of `sel` |
| `flipped(sel)` | `sel` with the cursor at the other end |
| `is_caret(sel)` | True for a cursor, false for a longer selection |
| `extend_to(pivot, target)` | A selection from the anchor character `pivot` to the character `target` |
| `merge_selections(buffer_id, ranges, primary)` | The ranges sorted, with overlapping ones merged, as a `SelectionChange` |
| `insertion(at, text)`, `deletion(start, end)`, `replacement(start, end, text)` | One `TextEdit` |
| `push_edit(edits, e)` | `edits` with `e` appended or joined to the last edit |
| `edit_growth(e)` | Bytes the text grows by when `e` applies |
| `map_offset(edits, at, after)` | Where old offset `at` sits after `edits`. `after` puts it behind text inserted at `at`. |
| `batch_refusal(edits)` | Why Zeile would refuse the batch, or `""` |

Zeile accepts 64 edits and 256 selections in one write. The constants `MAX_BATCH_EDITS`, `MAX_EDIT_INSERT_BYTES`, `MAX_BATCH_INSERT_BYTES` and `MAX_SELECTIONS` hold the limits.

## Scanners

A scanner looks at the bytes of one line. Get them with `line.text.bytes()` and reuse the list for every scan of that line. Scanner offsets count from the start of the line, so add `line.start` to get a buffer offset.

| Function | Result |
| --- | --- |
| `byte_kind(b)`, `kind_at(bytes, at, big)` | `CharKind::Space`, `Word` or `Punct` |
| `char_end(bytes, at)`, `char_start(bytes, at)` | End of the character at `at`, or start of the character before `at` |
| `next_word_start(bytes, at, big)` | Start of the next word, or the line length |
| `next_word_end(bytes, at, big)` | End of the next word, or `-1` |
| `prev_word_start(bytes, at, big)` | Start of the word before `at`, or `-1` |
| `word_at(bytes, at, big)` | The word, punctuation run or space run around `at` |
| `first_non_blank(bytes)` | Offset of the first character after the indent |
| `trim_range(bytes, start, end)` | The range without spaces at either end |
| `find_byte(bytes, from, b)`, `rfind_byte(bytes, before, b)` | Offset of byte `b`, or `-1` |
| `enclosing_quote(bytes, start, end, quote)` | The string around the range, with its quotes |

Pass `big: true` to treat punctuation as part of a word. That gives the whitespace-separated words of `W`, `B` and `E`.

A result of `-1` or the line length means the line has no such place. Continue on the next or previous line, as `word_forward` does in the [example](../examples/structural_editing/src/structural_editing.mr).

Scanners know ASCII only. Letters, digits and `_` are word bytes, and so is every byte of a multi-byte character. A scanner therefore never stops inside a code point, but it treats `é`, `…` and `「` alike. The next section shows how to handle text outside ASCII.

## Words and characters outside ASCII

Morrow's `std.unicode` module knows Unicode 18.0. It finds extended grapheme clusters, the characters a reader sees. Examples include `é` written as `e` and a combining accent, an emoji with a skin tone, or a flag. Its word functions put letters and digits of any script in words and put punctuation, symbols and emoji in runs of their own.

```morrow
import std.text as stdtext
import std.unicode as unicode
```

| Function | Result |
| --- | --- |
| `unicode.next_grapheme(s, at)`, `unicode.prev_grapheme(s, at)` | The next or previous character boundary, or an end of the string |
| `unicode.is_grapheme_boundary(s, at)` | True when a character starts at `at` |
| `unicode.kind_at(s, at)` | `WordKind::Space`, `Word` or `Punct` for the code point at `at` |
| `unicode.next_word_start(s, at, big)` | Start of the next word, or the string length |
| `unicode.next_word_end(s, at, big)` | End of the next word, or `-1` |
| `unicode.prev_word_start(s, at, big)` | Start of the word before `at`, or `-1` |
| `unicode.word_at(s, at, big)` | The run around `at`, as a `Range` with `start` and `end` |

These functions take the line as a string and use the same byte offsets and the same `-1` results as the scanners, so one can replace the other. Pass the whole line, not a slice of it. A character can depend on text before it: two flags side by side split differently when the slice starts in the middle of the first one.

`editor.char_after`, `editor.char_before` and `editor.put_cursor` step by code point. To step by character, call `unicode.next_grapheme` on the line, as `char_after` and `put_cursor` do in the [example](../examples/structural_editing/src/structural_editing.mr).

The Unicode rules cost far more than the scanners. Measured with the Morrow 1.2.0 release, one letter outside ASCII costs about 760 fuel when a function scans forwards and about 2,300 when it scans backwards. A scanner costs about 95 fuel for each byte. Zeile gives one run 2,000,000 fuel. The example keeps its commands inside that amount with four habits.

- **Run the scanner first.** Keep its answer when every byte it crossed is ASCII, and the code point on each side too. Both sets of rules then agree. `text.slice(start, end)` with `part.byte_len() == part.char_len()` checks this for a few fuel.
- **Walk forwards to go backwards.** `prev_word_start` with `big: true` on the bytes finds the last ASCII space before the cursor. From there, call `unicode.next_word_start` until it passes the cursor. This costs a third of `unicode.prev_word_start`.
- **Count what you spend.** Each scan in the example returns its cost with its answer. A motion that spends too much stops and tells the user, instead of running out of fuel without a message.
- **Skip very long runs.** When the scanner crosses more than about 1,600 bytes outside ASCII, the example keeps the scanner's answer.

A long run of flags is the costly exception for characters. `unicode.prev_grapheme` reads back to the start of the run to pair them up.

## Lines and commits

These functions call the host. Copy the names in each `uses` list into the `uses` list of your own function, and mock those names in tests.

| Function | Result | Host calls |
| --- | --- | --- |
| `text_line(index)` | A `TextLine` with `index`, `start`, `end` and `text`, or `None` | `line_start_byte`, `line_text` |
| `line_index_at(at)` | The line that holds byte `at` | `line_count`, `line_start_byte` |
| `text_line_at(at)` | The `TextLine` that holds byte `at` | all three |
| `selected_lines(sel)` | The whole lines a selection touches, as a `LineRange` | `line_count`, `line_start_byte` |
| `line_break(line)` | The exact line break after a line, or an error | `line_ending`, `line_start_byte` |
| `char_after(at)`, `char_before(at)` | The next or previous character boundary in the buffer | all three |
| `put_cursor(sel, at, extend)` | `sel` with its cursor on the character at `at` | all three |
| `enclosing_pair(start, end, max_lines)` | The nearest `()`, `[]` or `{}` around the range, with both brackets | all three |
| `commit_selections(info, ranges, primary)` | True when Zeile accepted the selections | `set_selections` |
| `commit_edits(info, edits, selections, primary)` | True when Zeile accepted the batch | `apply_edits` |

`put_cursor` is the last step of every motion. Without `extend` it returns a cursor. With `extend` it keeps the anchor character selected and flips the selection when the cursor crosses the anchor, like Helix's select mode.

`enclosing_pair` finds the pair whose opening bracket is before `start` and whose closing bracket is at or after `end`. Pass its result back in to reach the next pair out. It counts brackets and does not parse the language, so a bracket inside a string counts too. `max_lines` bounds how far it reads. Matching looks at every byte of a line that has a bracket, so it costs far more than the other reads.

Use `line_break` when you copy or move a line. It returns `\r\n` for a CRLF file and an error when the host's answer does not match the byte offsets.

## Test a motion

Mock the three line reads with a small buffer and call your function directly.

```morrow
pure fn doc() -> List<String> {
    ["let name = other", "  done"]
}

test "the motion stops on the last character of the line" {
    mock editor.line_count = || doc().len()
    mock editor.line_text = |i| doc().get(i)
    mock editor.line_start_byte = |i| if i == 0 { 0 } else if i == 1 { 17 } else { -1 }
    let cursor = editor.SelectionInfo(anchor: 4, head: 5, start: 4, end: 5, cursor: 4)
    assert_eq(line_end(cursor), 15)
    assert_eq(editor.put_cursor(cursor, line_end(cursor), true), editor.forward(4, 16))
}
```

To test a command, mock `editor.selections_json` with `editor.SelectionsInfo(...).to_json()`. Mock `editor.set_selections` or `editor.apply_edits` with a function that decodes the JSON and asserts on it. Declare every `mock` before the first statement of the test.

## Budget your reads

Zeile gives each run a fixed amount of work and stops a run that exceeds it. A stopped run changes nothing. These habits help keep a command inside the budget.

- Convert a line to bytes once and scan the list several times.
- Ask `std.unicode` only about text that is not ASCII. See [Words and characters outside ASCII](#words-and-characters-outside-ascii).
- Limit how many selections one command handles and how many lines it reads. The example stops at 128 selections and shares 200 lines of bracket matching between them.
- Check `batch_refusal` before you write, and tell the user what to select instead.

## Bind keys

Declare a mode in `extensions()` to give your commands single keys. Each key maps to one action. Keys use Helix notation, such as `w`, `W`, `A-j` or `C-s`. Zeile reserves `Esc` to leave the mode, and unbound keys fall through to the user's keymap.

```morrow
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        commands: ["end": "Extend to line end", "code": "Mark words as code"],
        mode: "Words",
        mode_keys: ["L": "end", "`": "code"],
    )
}
```

A mode key carries no argument. To support counts or a sticky extend switch, bind the digits and a toggle key to actions that change your plugin's state, and read that state in the next command. The example does this with `count.0` to `count.9` and `extend.toggle`.
