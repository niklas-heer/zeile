# Lay out a plugin in resizable panes

This example is a small triage desk. It shows a ticket list, the selected ticket above your notes, and an optional activity table, each in its own pane. Drag the gutters between panes to resize them. The plugin remembers the sizes.

- **Tickets** lists four sample tickets. Click one to select it.
- **Work** stacks the ticket details (badges, a progress meter, a summary) above a notes pane with a text field.
- **Activity pane** in the toolbar adds a third pane with a table of notes per ticket. **Reset layout** puts every gutter back.

To resize with the keyboard, press Tab until a gutter has focus, then use the arrow keys. Shift moves further and Home resets. Press `a` to toggle the activity pane and `r` to reset the layout.

The layout uses two nested splits. `desk` puts the panes side by side and `work` stacks two panes inside it. When you finish a resize, Zeile sends the new sizes to the plugin, which stores them and sends them back with the next view.

## Install

From the repository root or the extracted command-line package, install the example with the CLI.

```sh
zeile plugin install ./examples/split_app
```

Add `"split_app"` to `plugins` in `~/.config/zeile/config.mr`. Review it when Zeile asks for approval. It calls no host functions. Open the panel with `:panel split_app`. It also works in the sidebar and in a detached panel window.

## Develop and test

```sh
zeile plugin check examples/split_app/src/split_app.mr
zeile plugin test examples/split_app/src/split_app.mr
```

See [docs/split-apps.md](../../docs/split-apps.md) for the `NodeKind::Split` fields, the Morrow helpers, and how to keep sizes across reloads.
