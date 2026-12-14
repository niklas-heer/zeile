# Replace the status line, toolbar, tabs or breadcrumb

Inspect any of the four bars. Choose **Try in place** in the Morrow tab to see your draft where it will run. Click Split to see a proposed split in the Inspector. The sandbox leaves your panes and config alone. Use **Stop preview** or Escape to return.

For the active pane, set `"tabs": "my_tabs"` or `"breadcrumb": "my_breadcrumb"` in `replacements`. Use the `tab` slot for tabs and `breadcrumb` for the breadcrumb. Other panes keep their navigation. A hidden bar stays hidden during a preview.

A Morrow plugin can draw the status line or the toolbar in place of the built-in one. Its items sit where the built-in sections were, and clicking one runs the plugin's action. Zeile keeps the parts you need to stay in control, and one click puts the default back.

## Try it

1. Turn on inspect mode (`Ctrl+Shift+I`, `Cmd+Shift+I` on macOS) and click the status line or the toolbar.
2. Zeile opens `my_status_line.mr` or `my_toolbar.mr` as a scratch draft. It is a working plugin: it shows the file, the caret line, and a Split button.
3. Edit it. The Morrow tab of the Inspector previews the draft and runs its tests.
4. Install the copy. Zeile asks you to approve its capabilities like any other plugin.
5. Choose it for **Status line** or **Toolbar** under **Customize tools** in the Inspector's Config tab.

If you already replaced one, inspecting it opens the replacement's own source instead of a new template.

## How a replacement draws

A replacement uses the plugin API you already know. Every `editor.Surface` in the plugin's `view` with slot `"status"` (for the status line) or `"toolbar"` (for the toolbar) becomes one item. The item draws its `UiNode`: `text`, `icon`, `face`, and `action`. A click sends the action to `update`, and a right-click inspects the node.

```morrow
editor.Surface(slot: "status", node: editor.UiNode(
    id: "position", kind: editor.NodeKind::Button,
    text: "Ln 5 of 42", action: Some(editor.Action(name: "top")),
))
```

The plugin needs `live: true` in its `extensions()` so Zeile refreshes its items as you edit.

In `config.mr` the choice is a normal replacement:

```morrow
editor.EditorConfig(replacements: ["status_line": "my_status_line", "toolbar": "my_toolbar"])
```

## What always stays

- **Status line:** the mode pill, the `:` prompt, and status messages stay in the middle of the line. Other plugins' status items still show.
- **Toolbar:** the `z` mark, the command palette launcher, and the inspect toggle stay. Other plugins' toolbar items still show.
- **Default button:** a host-owned **Default** button sits at the end of a replaced bar. It restores the built-in bar and removes the replacement from `config.mr`. The plugin cannot hide or restyle it. **Use default** in **Customize tools** does the same.

## When the built-in comes back

Zeile draws the built-in bar whenever the replacement cannot stand in:

- the plugin is not loaded, failed to load, or waits for capability approval,
- the plugin has no drawable item in its slot, or its view fails,
- a trusted prompt is on screen: the capability approval or the unsaved-changes quit confirmation.

## Limits

- A replacement draws at most 12 items. Each label is one line, cut to 80 characters, and drawn at most 160 points wide.
- The replacement's items share the room the built-in sections leave. They never shrink below 48 points, so a crowded bar cuts them off with a fade instead of hiding them.
- A replaced handwritten `config.mr` is never rewritten. Zeile shows the line to add or remove instead.

## Tests

- `crates/zeile-ui-rune/tests/surfaces.rs` renders replaced bars headlessly, checks their bounds, and clicks plugin items and the Default buttons.
- `crates/zeile-app/src/replacements.rs` loads both templates as plugins, runs an action, inspects the replaced line, restores the defaults, and checks the fallbacks.
- `crates/zeile-app/src/templates.rs` compiles both templates and runs their Morrow tests.
