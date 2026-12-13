# Syntax Select

A [Zeile](https://zeile.nheer.com/) plugin that moves selections along the syntax tree. Grow a selection to the expression around it, step to the next argument, or jump out to the whole function. It is written in Morrow, Zeile's plugin language, and asks Zeile's syntax tree through `editor.syntax_query`. The [syntax queries guide](../../docs/syntax-queries.md) explains the calls.

## Commands

Every command acts on every selection at once, up to 16, and sets the new selections in one step. The status line names the node it selected, such as `call_expression · value`.

| Command | Panel key | Selects |
| --- | --- | --- |
| Grow to the enclosing node | `A-o` | The smallest node larger than the selection |
| Shrink to the first child | `A-i` | The first named child of the selected node |
| Select the next sibling | `A-n` | The next named node at the same level |
| Select the previous sibling | `A-p` | The previous named node at the same level |
| Select the enclosing function | `A-f` | The function, method or closure around the selection |

Each command has a palette entry such as `syntax_select · Grow to the enclosing node`. Run `:panel syntax_select` for the list. To bind the commands in every file, add keybindings to `~/.config/zeile/config.mr`:

```morrow
keybindings: [
    "A-o": "plugin_command:syntax_select:node.grow",
    "A-i": "plugin_command:syntax_select:node.shrink",
],
```

## Install

Run this from the extracted archive or the repository root.

```sh
zeile plugin install ./examples/syntax_select
```

Add `"syntax_select"` to `plugins` in `~/.config/zeile/config.mr` and review the permissions when Zeile prompts you. The plugin asks to read the open file and its syntax tree, set selections and show status messages. It never edits text.

## Limits

- It works in files Zeile parses with Tree-sitter: Rust, Python, JavaScript, Go, C, Bash, JSON and TOML. Elsewhere it says the file has no syntax tree.
- Right after an edit the tree may trail the text for a moment. The command then changes nothing and asks you to try again.
- A selection with no node in that direction stays where it is. If no selection moves, the status line says why.
- Steps skip punctuation and keywords, so "next sibling" moves from one argument to the next, not to the comma.

## Develop

Run both checks from this directory.

```sh
zeile plugin check src/syntax_select.mr
zeile plugin test src/syntax_select.mr
```

The tests mock every editor call with answers shaped like Zeile's.
