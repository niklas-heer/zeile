# Resizable split layouts in Morrow plugins

[Resize the ticket desk and add a note in the film (3:36)](https://zeile.nheer.com/watch/?t=216)

A plugin panel can divide its space into panes that the user resizes. `NodeKind::Split` lays 2 to 8 panes side by side or stacked, with a gutter between each pair. Each pane holds any panel widget, including another split, so you can build a file list next to a preview above a log, or any other nested layout.

Splits work in a sidebar panel, on a full canvas, and in a detached panel window. Zeile keeps the live pane sizes while the panel is open. When a resize ends, Zeile tells the plugin the new sizes so it can store them.

## Quick example

This pure plugin shows a list next to a stacked preview and log, and remembers the sizes.

```morrow
import editor

record Layout {
    outer: List<Int> = [300, 700],
    inner: List<Int> = [600, 400],
}

pub pure fn init() -> editor.StateEnvelope {
    editor.StateEnvelope(version: 1, json: Layout().to_json())
}

pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let parsed: Result<Layout, String> = state.json.parse_json()
    let s = match parsed { Ok(s) => s, Err(_) => Layout() }
    if let editor.Event::Action(a) = ev {
        let w = editor.parse_split_weights(a.text_arg)
        if a.name == "outer.resize" && w.len() == 2 {
            return editor.StateEnvelope(version: 1, json: Layout(..s, outer: w).to_json())
        }
        if a.name == "inner.resize" && w.len() == 2 {
            return editor.StateEnvelope(version: 1, json: Layout(..s, inner: w).to_json())
        }
    }
    state
}

pure fn text(id: String, body: String) -> editor.Component {
    editor.leaf(editor.UiNode(id, kind: editor.NodeKind::Text, text: body))
}

pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let parsed: Result<Layout, String> = state.json.parse_json()
    let s = match parsed { Ok(s) => s, Err(_) => Layout() }
    let right = editor.split_on_resize(
        editor.split_weights(
            editor.split_column("right", [text("preview", "Preview"), text("log", "Log")]),
            s.inner,
        ),
        editor.Action(name: "inner.resize"),
    )
    let outer = editor.split_on_resize(
        editor.split_weights(
            editor.split_row("outer", [text("files", "Files"), right]),
            s.outer,
        ),
        editor.Action(name: "outer.resize"),
    )
    editor.PluginView(title: "Workspace", panel: editor.panel("canvas", [outer]))
}
```

For a complete plugin that combines lists, badges, a meter, a text input and a table in three resizable panes, see [examples/split_app](../examples/split_app/src/split_app.mr).

## Fields

A split is a `UiNode` with `kind: NodeKind::Split`. It reuses existing fields:

| Field | Meaning |
| --- | --- |
| `children` | The panes, 2 to 8 of them. Any widget except a drawing primitive. |
| `value` | The axis. `0` puts panes side by side, left to right. `1` stacks them top to bottom. |
| `values` | Optional pane weights, one per pane, each `1..=10000`. Zeile draws them as proportions, so `[1, 3]` and `[250, 750]` look the same. Empty means equal panes. |
| `max` | Smallest pane size in points along the axis. Zeile clamps it to `16..=480`. `0` uses 48. |
| `indent` | Fixed height in points, clamped to `80..=2000`. `0` lets Zeile choose (see below). |
| `text` | Accessible label. Screen readers announce each gutter as "Resize" plus this label. |
| `action` | Optional. Sent when the user finishes a resize. |

Zeile rejects a panel when a split has fewer than 2 or more than 8 panes, a `value` other than `0` or `1`, or `values` that are not empty and do not hold one weight in range per pane.

### Height

- With `indent` set, the split has that height.
- Without it, a side-by-side split is as tall as its tallest pane, and a stacked split is 360 points tall in a sidebar or 520 points on a canvas.
- A split that is the direct child of another split's pane fills that pane.

When the height is fixed, each pane scrolls on its own, so a long list in one pane does not push the others away.

## Morrow helpers

`plugins/editor.mr` adds these pure helpers:

- `split_row(id, children)` and `split_column(id, children)` build a split from components.
- `split_weights(comp, weights)` sets `values` on the split at the root of `comp`.
- `split_size(comp, height, min_pane)` sets `indent` and `max`. Pass `0` to keep a default.
- `split_on_resize(comp, action)` sets the resize action.
- `parse_split_weights(raw)` turns an action's `text_arg` into weights. It returns an empty list for malformed text.

You can also build the node yourself with `editor.group(editor.UiNode(id: "desk", kind: editor.NodeKind::Split, value: 0, values: [1, 2]), panes)`.

## How users resize

- **Pointer:** drag a gutter. Press Escape during the drag to put it back. Double-click a gutter to return to the plugin's sizes.
- **Keyboard:** press Tab until a gutter has focus. Left and Right move a gutter between side-by-side panes; Up and Down move one between stacked panes. Each press moves 16 points, or 64 with Shift. Home returns to the plugin's sizes.

A gutter only moves the two panes next to it. The other panes keep their size, and neither neighbour shrinks below the minimum pane size.

## Keeping the sizes

Zeile keeps the live sizes for each split, by panel and node id, while the split is on screen. The sidebar, the canvas and each detached window keep their own copy. When the plugin sends different `values`, Zeile switches to them.

When a resize ends, Zeile sends the split's `action` with two fields filled in:

- `int_arg` is the gutter that moved: `0` for the gutter after the first pane, `1` after the second, and so on. A reset sends `-1`.
- `text_arg` holds the new weights in per-mille, for example `"300,700"`. They always add up to 1000.

Zeile sends nothing while a drag is still moving, so a plugin gets one update per drag. To keep the sizes across reloads, store the weights in plugin state and send them back in `values`, as the example above does. A plugin that ignores the action still gets working, resizable panes for as long as the panel is open.

## Testing

Test the layout as data in Morrow. Call `view`, find the split by id, and check `kind`, `value`, `values` and `children`. Feed `update` an action with a `text_arg` such as `"350,650"` to test how the plugin stores a resize:

```morrow
test "a finished resize is stored" {
    let s = update(init(), editor.Event::Action(editor.Action(name: "outer.resize", text_arg: "350,650")))
    for n in view(s).panel.nodes {
        if n.id == "outer" { assert_eq(n.values, [350, 650]) }
    }
}
```

Run the tests with `zeile plugin test path/to/plugin.mr`.
