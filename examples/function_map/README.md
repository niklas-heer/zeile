# Function Map

A [Zeile](https://zeile.nheer.com/) plugin that shows the shape of the open file and its longest functions in the sidebar. It is written in Morrow, Zeile's plugin language. `zeile --scene live` shows the same source as a panel that an agent added to a running window.

The drawing has one bar per line, as tall as the line is indented, so deeply nested code stands out. The bars of the function under the cursor use the accent color. The list below it sorts the functions by length. Click a bar or a name to go there.

## Install

Run this from the extracted archive or the repository root.

```sh
zeile plugin install ./examples/function_map
```

Add `"function_map"` to `plugins` in `~/.config/zeile/config.mr` and review the permissions when Zeile prompts you. The plugin asks to read the open file and its symbols, and to move the cursor. It never edits text.

To hide the drawing, open the source in Zeile, press `Space h m` with Helix keys and turn off **Show the shape**. This sets `SHAPE` to `false`.

## Limits

- It reads the first 1,500 lines of a file and lists the ten longest functions.
- In a file with more than 100 lines, one bar stands for several lines and shows the deepest of them.
- It finds functions through Zeile's symbols. A file without symbols shows "No functions in this file".
- A function ends at the last line that is indented deeper than its first line, or at the closing brace after it.

## Develop

Run both checks from this directory.

```sh
zeile plugin check src/function_map.mr
zeile plugin test src/function_map.mr
```
