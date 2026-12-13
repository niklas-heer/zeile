# Vector graphics in Morrow plugins

Zeile plugins can paint interactive vector charts, diagrams, and custom visuals inside any sidebar or canvas panel using `NodeKind::Drawing`. Plugins describe bounded shapes as plain `UiNode` data in Morrow, and Zeile paints them natively through Rune's GPU vector renderer (`Shape` and `Path`).

Because drawings reuse existing `UiNode` fields and `editor.Face` values, they need no extra permissions. They also follow dark, light, Omarchy, and custom themes automatically and publish keyboard-focusable controls for screen readers.

## Quick example

This pure plugin renders a clickable bar chart with a dashed baseline and an SVG quadratic curve.

```morrow
import editor

pub pure fn init() -> editor.StateEnvelope {
    editor.StateEnvelope(version: 1, json: "0")
}

pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    if let editor.Event::Action(a) = ev {
        if a.name == "select" {
            return editor.StateEnvelope(version: 1, json: a.int_arg.to_string())
        }
    }
    state
}

pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let sel = match state.json.parse_int() { Some(n) => n, None => 0 }
    let bar0 = editor.draw_interactive(
        editor.draw_rect("b0", 30, 60, 56, 80, 6, editor.Face::Accent, if sel == 0 { 90 } else { 45 }, 1),
        "Parse: 42 us",
        editor.Action(name: "select", int_arg: 0),
        sel == 0,
    )
    let bar1 = editor.draw_interactive(
        editor.draw_rect("b1", 114, 34, 56, 106, 6, editor.Face::Warning, if sel == 1 { 90 } else { 45 }, 1),
        "Layout: 68 us",
        editor.Action(name: "select", int_arg: 1),
        sel == 1,
    )
    let chart = editor.drawing("stages", 240, 160, "Frame Stages", [
        editor.draw_dashed(editor.draw_line("axis", [16, 140, 224, 140], editor.Face::Muted, 1), 4),
        bar0,
        bar1,
        editor.draw_path("trend", "M 58 60 Q 100 18 142 34", "Trend curve", editor.Face::Success, -1, 2),
        editor.draw_text("t0", 58, 152, "Parse", editor.Face::Muted, 10, 1),
        editor.draw_text("t1", 142, 152, "Layout", editor.Face::Muted, 10, 1),
    ])
    editor.PluginView(title: "Stages", panel: editor.panel("sidebar", [chart]))
}
```

For a complete three-scene plugin (bar chart, architecture diagram, and click-to-plot sketch pad), see [examples/drawing](../examples/drawing/src/drawing.mr).

## Container and primitive nodes

A `NodeKind::Drawing` container holds up to 256 primitive leaf children painted in list order (back to front). Zeile scales the `value × max` viewBox uniformly to fit the panel width, so circles and text never stretch.

Every primitive reuses existing `UiNode` fields. No new fields were added to `UiNode`.

| `NodeKind` | Role | Geometry (`values` / `detail`) | Style (`value`, `max`, `indent`, `face`, `active`) |
| --- | --- | --- | --- |
| `Drawing` | Container | `value` viewBox width (default 320), `max` viewBox height (default 180) | `indent` explicit height in points (32..=1200), `text` title and accessible name, `detail` right header and description, `active` emphasizes frame in `face`, `action` background click / keyboard action |
| `DrawRect` | Leaf | `values` `[x, y, w, h]` or `[x, y, w, h, radius]` (`w > 0, h > 0, radius >= 0`) | `value` stroke width (0..=64), `max` fill opacity %, `indent` dash length (1..=32), `active` selection halo |
| `DrawCircle` | Leaf | `values` `[cx, cy, r]` (circle) or `[cx, cy, rx, ry]` (ellipse), positive radii | Same stroke, fill opacity, dash, and `active` rules as `DrawRect` |
| `DrawLine` | Leaf | `values` `[x1, y1, x2, y2, ...]` (even count, at least 4, at least 6 when filled) | `value` stroke width (0 defaults to 2 when unfilled), `max > 0` closes and fills polygon at `max%`, `max < 0` closed outline, `max == 0` open polyline, `indent` dash length |
| `DrawPath` | Leaf | `detail` SVG 2 path data (`M/L/H/V/C/S/Q/T/A/Z`), `values` optional `[fill_rule, line_cap, line_join]` | `text` accessible label, `value` stroke width, `max` fill opacity %, `indent` dash length, `active` highlight |
| `DrawText` | Leaf | `values` `[x, y]` or `[x, y, align]` (`0` left, `1` center, `2` right) | `text` single-line label, `value` font size (8..=48, default 11), `max` font weight (100..=900), `indent > 0` monospace, `active` bold/tinted highlight |

### Fill and stroke rules

`DrawRect`, `DrawCircle`, and `DrawPath` use `max` for fill opacity and `value` for stroke width.

- `max` in `1..=100`: fills the shape at `max%` opacity. Combine with `value > 0` for a tinted fill plus crisp border.
- `max < 0`: disables fill (outline only).
- `max == 0`: fills at 100% when `value <= 0`, or draws an outline only when `value > 0`.

Set path options in the `values` list of a `DrawPath`.

- `values[0]` (fill rule): `0` for `NonZero` (default), `1` for `EvenOdd` (useful for rings and cutouts).
- `values[1]` (line cap): `0` for `Round` (default), `1` for `Butt`, `2` for `Square`.
- `values[2]` (line join): `0` for `Round` (default), `1` for `Miter`, `2` for `Bevel`.

## Morrow helper functions

Use these pure helpers from `plugins/editor.mr` to build `editor.Component` values.

- `editor.drawing(id, width, height, title, children)` creates a `NodeKind::Drawing` container.
- `editor.draw_rect(id, x, y, w, h, radius, face, fill_pct, stroke)` creates a rectangle or rounded rectangle.
- `editor.draw_circle(id, cx, cy, r, face, fill_pct, stroke)` creates a circle.
- `editor.draw_ellipse(id, cx, cy, rx, ry, face, fill_pct, stroke)` creates an ellipse.
- `editor.draw_line(id, points, face, stroke)` creates an open line or polyline.
- `editor.draw_polygon(id, points, face, fill_pct, stroke)` creates a closed polygon (pass `fill_pct <= 0` for a closed outline).
- `editor.draw_path(id, d, label, face, fill_pct, stroke)` creates an SVG 2 vector path.
- `editor.draw_text(id, x, y, label, face, size, align)` creates a positioned text label.
- `editor.draw_interactive(comp, label, action, active)` attaches an accessible label (keeping existing text if `label == ""`), click/keyboard `action`, and `active` highlight to any primitive or `Drawing` container.
- `editor.draw_dashed(comp, dash)` enables a dashed stroke (`1..=32`) on a primitive.
- `editor.draw_height(comp, height_px)` overrides a `Drawing` container's display height (`32..=1200` logical points).
- `editor.draw_detail(comp, detail)` sets the subtitle and accessible description on a `Drawing` or non-path primitive.
- `editor.draw_draggable(comp)` enables opt-in 2D pointer dragging and keyboard arrow nudging on an interactive `Drawing` or primitive (sets `icon` to `"drag"`).
- `editor.draw_draggable_axis(comp, axis)` enables opt-in dragging restricted to `"x"` (horizontal, `icon: "drag-x"`), `"y"` (vertical, `icon: "drag-y"`), or `"xy"` (free 2D, `icon: "drag"`).
- `editor.draw_gesture(raw)` parses a drawing action's `text_arg` into `Option<editor.DrawGesture>`, handling both `"x,y"` clicks and `"<phase>,<x>,<y>,<start_x>,<start_y>"` drag or keyboard steps.

## Theme faces

Every primitive chooses colors through `editor.Face` instead of hard-coded hex values. Zeile looks up each face in the active theme.

- `Default` maps to primary text ink.
- `Muted` maps to secondary/gridline ink.
- `Accent` maps to the theme accent.
- `Success` and `DiffAdd` map to theme green.
- `Warning` maps to theme yellow/amber.
- `Error` and `DiffDel` map to theme red.
- `Keyword` maps to syntax keyword hue.
- `Heading` maps to heading ink.
- `Code` maps to theme info/code hue.

When the user switches themes (dark, light, Omarchy, or custom `ThemeDef`), every drawing repaints in the new palette automatically.

## Interaction and action dispatch

You can attach click actions or opt-in drag gestures to individual shapes or to the `Drawing` container itself.

1. **Interactive primitives**: set `action: Some(...)` on any `DrawRect`, `DrawCircle`, `DrawLine`, `DrawPath`, or `DrawText`. Clicking the shape, or focusing it with `Tab` and pressing `Enter` or `Space`, dispatches that exact `editor.Action` (`name`, `int_arg`, and `text_arg`) to `update`. Overlapping shapes hit-test in reverse paint order (topmost wins). `DrawRect` checks rounded corners, `EvenOdd` path holes let clicks and drags pass through, and shapes outside the viewport clip do not receive pointer clicks.
2. **Canvas background action**: set `action: Some(...)` on the `Drawing` container itself. When a pointer click misses all interactive primitives, Zeile dispatches the container's action. If `action.text_arg` is empty, Zeile populates it with `"<x>,<y>"` in integer viewBox coordinates clamped to `0..=width` and `0..=height`. If `action.text_arg` is already set (or the user activates the canvas with `Enter` or `Space`), Zeile dispatches the action unchanged.
3. **Opt-in dragging**: wrap any interactive `Drawing` or primitive in `editor.draw_draggable(comp)` (2D) or `editor.draw_draggable_axis(comp, "x" | "y")`. This reuses `UiNode.icon` (`"drag"`, `"drag-x"`, or `"drag-y"`) with no protocol changes. Leave `action.text_arg` empty and identify the item with `action.name` and `action.int_arg`.
   - **Short click** (pointer travel below 4 points): dispatches once on release with `"<x>,<y>"`, which `editor.draw_gesture` decodes as `phase: "click"`.
   - **Drag lifecycle** (pointer travel of at least 4 points): dispatches `"start,<x>,<y>,<start_x>,<start_y>"`, deduplicated `"move,<x>,<y>,<start_x>,<start_y>"` only when the rounded viewBox position changes, and `"end,<x>,<y>,<start_x>,<start_y>"` on release.
   - **Cancellation** (`Escape` or pointer loss during an active drag): dispatches `"cancel,<start_x>,<start_y>,<start_x>,<start_y>"` so your plugin can restore the pre-drag position.
   - **Axis locking**: `"drag-x"` locks `y` to `start_y` (`dy == 0`) and `"drag-y"` locks `x` to `start_x` (`dx == 0`).
   - **Decoding in Morrow**: call `editor.draw_gesture(a.text_arg)` to get a `DrawGesture` record with `phase`, `x`, `y`, `start_x`, `start_y`, `dx`, and `dy`.

## Accessibility and fallback

Keyboard users can focus, activate, and move interactive shapes.

- The outer card publishes role `"figure"` with `text` as its label.
- The painted surface publishes role `"img"` with `detail` as its description. When `detail` is empty, Zeile generates a fallback summary listing the viewBox size, shape count, interactive count, drag support, and primitive labels.
- Every visible primitive with an `action` gets a keyboard-focusable `"button"` target clipped to the viewport. It carries `text` as its label, optional `detail` (or a drag-key hint) as its description, and a visible focus ring.
- Focused interactive targets activate with `Enter` or `Space`. Focused draggable targets also accept arrow keys (4 viewBox units per step), `Shift+Arrow` and `PageUp`/`PageDown` (16 units), and `Home`/`End` (axis bounds). Each move dispatches `"step,<x>,<y>,<start_x>,<start_y>"` from the target's anchor point, and stops dispatching once clamped at the edge.
- `DrawText` nodes render as real Rune text elements so labels remain crisp at any DPI and readable in the accessibility tree.
- Populate `PluginView.lines` with a text version of your panel. For example, bind a key to `open_plugin_buffer:drawing` to open the chart as text.

## Validation bounds

Zeile validates the structure and geometry of every drawing before rendering.

- At most 256 primitive children per `Drawing` (and 4096 total nodes per `UiDocument`).
- `Drawing` may only contain `DrawRect`, `DrawCircle`, `DrawLine`, `DrawPath`, or `DrawText` children.
- Drawing primitives are leaf nodes (cannot have children) and must sit directly inside a `Drawing`.
- ViewBox dimensions clamp to `1..=4096`, display height clamps to `32..=1200`, coordinates clamp to `-16384..=16384`, stroke widths clamp to `0..=64`, dash lengths clamp to `1..=32`.
- `DrawLine` accepts an even list of 4..=90 integer coordinates (2..=45 points, at least 3 points when filled).
- `DrawPath` accepts up to 4096 bytes and 256 commands in `detail`. Only valid SVG path tokens are allowed (`M/m`, `L/l`, `H/h`, `V/v`, `C/c`, `S/s`, `Q/q`, `T/t`, `A/a`, `Z/z`, numbers, commas, whitespace), starting with `M` or `m`.
- `DrawText` requires a non-empty single-line `text` of at most 256 bytes.

## Testing

### Testing a Morrow plugin

Write `test "..."` blocks in your `.mr` file to check state updates, coordinate parsing and the shapes your plugin returns.

```sh
zeile plugin check examples/drawing/src/drawing.mr
zeile plugin test examples/drawing/src/drawing.mr
```

### Testing in Rust

Run these two suites to check the protocol and the renderer.

```sh
# Protocol ABI parity, validation bounds, and Morrow VM execution of examples/drawing
cargo test -p zeile-protocol --test drawing
cargo test -p zeile-protocol --test host_boundary enum_variants_and_record_defaults_agree_with_the_interface

# Rune headless runtime painting, theme recoloring, hit-testing, action dispatch, and accessibility
cargo test -p zeile-ui-rune panel::drawing
```
