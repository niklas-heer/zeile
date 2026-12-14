# Seek & Surround

A [Zeile](https://zeile.nheer.com/) plugin that adds a key layer for jumping to a character and for adding, changing and deleting the pair around every selection. It is written in Morrow, Zeile's plugin language. The layer captures every key it does not bind, so commands can ask for a character: `f )` jumps to the next `)`, and `m s "` puts quotes around each selection.

Run `:plugin-mode modal_layer` to enter the layer. The status line shows `Seek & Surround mode · Esc to leave`. While a command waits for its character, the status bar shows what it waits for, such as `Surround with which pair?`, and `Backspace` cancels it. `Esc` leaves the layer and drops a waiting command.

## Keys

| Key | Seek on the cursor line |
| --- | --- |
| `f` then a character | Move every cursor to the next match of that character |
| `F` then a character | Move every cursor back to the previous match |
| `;` | Repeat the last seek |
| `,` | Repeat the last seek in the other direction |
| `v` | Make seeks extend the selections, and `v` again to move the cursors |
| `Enter` | Collapse each selection to its cursor |

| Key | Pairs around every selection |
| --- | --- |
| `m s` then a character | Surround each selection with that pair |
| `m d` then a character | Delete the nearest pair of that kind |
| `m r`, the old character, the new one | Change the nearest pair, for example `m r " '` |
| `m i` then a character | Select inside the nearest pair |
| `m a` then a character | Select the nearest pair with its delimiters |

`(`, `[`, `{` and `<` pair with their closing bracket, and you can type either side. Any other character pairs with itself, so `m s *` turns `word` into `*word*`. Brackets are matched by counting, so `m d (` inside `call(name, [a, b])` deletes the parentheses of `call` and keeps the brackets.

A key the layer does not bind does nothing and says so in the status line. Ctrl and Super shortcuts still reach the editor, and so does `:` for the command line.

Every command also has a palette entry such as `modal_layer · Surround with a typed pair`. Run `:panel modal_layer` for the full list.

## Install

Use Zeile 1.2 or later. Run this from the extracted archive or the repository root.

```sh
zeile plugin install ./examples/modal_layer
```

Add `"modal_layer"` to `plugins` in `~/.config/zeile/config.mr` and review the permissions when Zeile prompts you. The plugin asks to read the buffer, set selections, edit text and show status messages. To enter the layer with a shortcut, add a binding to the same file.

```morrow
keybindings: [
    "space i m": "plugin_mode:modal_layer",
],
```

## Limits

- Seeks and pairs look at the cursor's line only. A pair whose brackets sit on different lines is not found.
- Pair commands need a one-byte character such as `(`, `"` or `*`. `m s` accepts any character.
- A bracket inside a string or a comment counts like any other bracket.
- Quotes pair with the nearest quote on each side of the cursor, so put the cursor inside the quoted text.
- A command handles up to 128 selections, and the pair commands up to 32. A pair search reads the first 400 bytes of a line.
- A command that cannot finish changes nothing and says why in the status line. Each edit is one undo step.

## Develop

Run both checks from this directory.

```sh
zeile plugin check src/modal_layer.mr
zeile plugin test src/modal_layer.mr
```

The tests replace every editor call with a mock. They cover each command down to its byte range, a cancelled command, the exit action that runs when you leave the layer, and the largest pair command the plugin accepts. The [editing layers guide](../../docs/editing-layers.md) explains how the layer is declared.
