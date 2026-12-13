# Structural Editing

A [Zeile](https://zeile.nheer.com/) plugin that adds a key layer for moving, selecting and reshaping every selection at once. It is written in Morrow, Zeile's plugin language, and uses no editor command: each key reads the selections, plans the result and writes it in one step.

Run `:plugin-mode structural_editing` to enter the layer. The status line shows `Structural · Esc`. Keys the layer does not bind keep their normal meaning, so `d`, `c`, `y`, `p`, `u` and `i` still work on what you selected. Press `Esc` to leave.

## Keys

Type a number before a command to repeat it. `3w` moves three words, `2X` selects two lines and `5#` numbers the selections from 5. Press `v` to make motions extend the selections, and `v` again to move the cursors. The status line shows what is pending, for example `extend · 3×`.

| Key | Move every cursor |
| --- | --- |
| `h` `l` | One character left or right. An accented letter, an emoji or a flag is one character. |
| `j` `k` | One line down or up, keeping the column |
| `w` `b` `e` | Next word start, previous word start, next word end. Punctuation is a word of its own. |
| `W` `B` `E` | The same for words separated by whitespace only |
| `H` | First non-blank character, then the line start |
| `L` | Last character of the line |
| `}` `{` | First line of the next paragraph, or of this one |

| Key | Select around every selection |
| --- | --- |
| `s` | The word under the cursor |
| `q` | The inside of the string on this line, then the string with its quotes |
| `(` | The inside of the nearest `()`, `[]` or `{}`, then the pair, then the next pair out |
| `X` | Whole lines, then one more line |
| `Alt-p` | The paragraph |
| `+` | The next larger piece: word, string, brackets, line, paragraph |
| `-` | Back to the selections before the last `+` |

| Key | Change the set of selections |
| --- | --- |
| `n` | Select the word under the cursor, then add the next occurrence of the selected text |
| `*` | Select every occurrence of the selected text or of the word under the cursor |
| `;` | Collapse each selection to its cursor |
| `,` | Keep only the primary selection |
| `o` | Move each cursor to the other end of its selection |
| `_` | Trim whitespace from both ends |
| `\|` | Split selections that span lines into one selection per line |
| `)` | Make the next selection the primary one |

| Key | Edit |
| --- | --- |
| `Alt-j` `Alt-k` | Move the selected lines one line down or up |
| `R` | Hand each selection's text to the next selection |
| `#` | Replace each selection with a running number |

Try `R` with two function arguments selected to swap them. Try `*` on a variable name, then `c` to rename every use at once.

Every command also has a palette entry such as `structural_editing · Grow to the next structure`. Run `:panel structural_editing` for the full list.

## Install

Use Zeile 0.10.0 or later. Run this from the extracted archive or the repository root.

```sh
zeile plugin install ./examples/structural_editing
```

Add `"structural_editing"` to `plugins` in `~/.config/zeile/config.mr` and review the permissions when Zeile prompts you. The plugin asks to read the buffer, set selections, edit text and show status messages. To enter the layer with a shortcut, add a binding to the same file.

```morrow
keybindings: [
    "space i s": "plugin_mode:structural_editing",
    "A-o": "plugin_command:structural_editing:select.grow",
    "A-i": "plugin_command:structural_editing:select.shrink",
],
```

## Limits

- Words follow Unicode categories. Letters, digits and `_` form words. Punctuation, symbols and emoji form runs of their own. The scanner treats unspaced text between punctuation marks as one word.
- Words outside ASCII cost more to find. One motion takes about 320 word steps forwards, 225 to a word end or 150 backwards in such text. Beyond that it changes nothing and asks for a smaller count or fewer selections.
- A stretch of more than about 1,600 bytes outside ASCII with no space in it is one word, as are the 700 bytes before a cursor that moves backwards.
- When selecting or growing multiple words, the plugin checks the combined scan cost first. If it asks for fewer selections, it leaves every selection in place.
- Brackets are matched by counting. A bracket inside a string or a comment counts like any other, and unbalanced brackets select nothing.
- `q` looks at one line. Strings that span lines are not found.
- `j` and `k` count code points, not screen columns, so tabs, wide characters and combining accents shift the column. The cursor still lands on a whole character.
- A command handles up to 128 selections, and the selecting keys (`s` to `-` above) up to 64. A motion takes up to 320 steps, counted as the count times the number of selections.
- All selections of one command share its reading budget: 200 lines to match brackets and 4,000 lines to find paragraph ends. With many selections, a far bracket or a long paragraph is out of reach and that selection stays as it is. `n` and `*` search the first 2,000 lines.
- `Alt-j` and `Alt-k` move by one line and ignore the count.
- A command that cannot finish changes nothing and says why in the status line. Each edit is one undo step.

## Develop

Run both checks from this directory.

```sh
zeile plugin check src/structural_editing.mr
zeile plugin test src/structural_editing.mr
```

The tests replace every editor call with a mock. They cover each motion, text object and edit down to its byte range, including combining accents, emoji, punctuation outside ASCII, the last line of a buffer and refused writes. Six tests run the largest commands the plugin accepts on text outside ASCII, so they fail when a change makes a command too costly for Zeile's budget. The [motions guide](../../docs/motions.md) explains the functions the plugin is built from.
