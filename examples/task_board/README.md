# Task Board

A [Zeile](https://zeile.nheer.com/) plugin that turns the checkbox tasks of the open Markdown document into a project board. Every change edits the Markdown file. The board keeps no separate copy.

```markdown
## Docs
- [x] Write the guide #docs
- [ ] Record the demo #video

## Core
- [/] Port the parser #core
```

`[ ]` is to do, `[/]` is in progress, and `[x]` is done. The nearest heading above a task is its section, and `#words` are tags.

## What you get

- **A board on the canvas.** Three columns, a summary, progress per section, and a chart of the done count at each save. Press a card to jump to its line.
- **Native controls.** Switches filter to the section under the cursor and hide done tasks. A text field adds a task below the cursor when you press `Enter`.
- **Marks in the document.** A status item shows `2/5 tasks`. Each heading gets a `1/2 done` chip. Each task gets a gutter mark, and a press on it moves the task to the next status.
- **Palette commands.** They appear as `task_board · Mark task done or reopen it`, `task_board · Add task below`, and so on.
- **A task mode.** Run `task_board · Toggle task mode` to work through tasks from the source text. `Escape` leaves it.

| Key in task mode | Action |
| --- | --- |
| `x` | Mark the task done, or reopen it |
| `s` | Start or pause the task |
| `c` | Move the task to the next status |
| `o` | Add a task below |
| `n` / `N` | Go to the next or previous open task |
| `f` / `t` / `h` | Filter by section, by tag, or hide done tasks |

In the board's own buffer, `Enter` jumps to a task, `x` and `s` change it, and `f`, `t`, `h`, `c` set or clear the filters.

## Install

Use Zeile 0.10.0 or later. The [programming guide](../../docs/programming.md) shows how to try the board in memory with `zeile --scene board`. To use it with your own notes, run this from the repository root.

```sh
zeile plugin install ./examples/task_board
```

Add `"task_board"` to `plugins` in `~/.config/zeile/config.mr`. Review the permissions when Zeile prompts you. Open a Markdown note and run `:panel task_board`. You can also bind shortcuts in the same config file.

```morrow
keybindings: [
    "space i b": "open_plugin_panel:task_board",
    "space i k": "plugin_mode:task_board",
    "space i x": "plugin_command:task_board:task.toggle",
],
```

## Safety and limits

- Opening the board never changes the document. `view` only reads, and the hooks (`enter`, `save`) only change plugin state.
- A status change replaces exactly the three marker bytes. Before it edits, the plugin checks that the buffer is Markdown and that the line still holds a task.
- One run reads the first 1,000 lines and keeps 200 tasks. Later tasks in that range are counted but get no card, and the board says when it stopped early. In the tests, drawing a 50,000-line document uses about a third of the fuel budget (the amount of work Zeile allows one run).
- The plugin sends at most 119 items to the status line, gutter, headings, and context menu. Zeile accepts 128 per plugin.

## Develop

Run both checks from this directory.

```sh
zeile plugin check src/task_board.mr
zeile plugin test src/task_board.mr
```

The tests replace every editor call with a mock. They cover parsing, each edit down to its byte range, the filters, the hooks, and the limits on a large document.
