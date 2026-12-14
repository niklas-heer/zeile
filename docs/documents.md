# Interactive documents

[Drag a chart bar to edit Markdown in the film (2:40)](https://zeile.nheer.com/watch/?t=160)

A Zeile plugin can turn a plain text file into a dashboard, a form, or a chart while the file stays ordinary text. The text is the only store. Every control the plugin draws either reads the file or writes back into it as a normal edit, so undo, diffs, and version control keep working. This page shows the pattern and the four examples that demonstrate it end to end.

Each example in [`examples/`](../examples/) is a complete, installable plugin: one Morrow source file, a `zeile-plugin.toml` manifest, a sample document, and a README. Each ships with tests you can run against the real plugin runtime:

```sh
zeile plugin test examples/csv_dashboard/src/csv_dashboard.mr
```

## The examples

| Example | Document | What it shows |
| --- | --- | --- |
| [csv_dashboard](../examples/csv_dashboard/) | `sales.csv` | Totals, a clickable bar chart, a sortable table, and cell editing that replaces exactly one field's bytes |
| [table_charts](../examples/table_charts/) | `report.md` | Markdown pipe tables drawn as charts in place of their lines. Drag a bar to rewrite that one number; select the lines to get the text back |
| [config_form](../examples/config_form/) | `app.ini` | Switches, sliders, choices, and text fields over `key = value` lines; comments above an entry shape its control |
| [worklog](../examples/worklog/) | `project.wlog` | A Gantt timeline and a log view with level filters over a plain-text journal, with click-to-jump and editable phase and log lines |

Two earlier examples use the same pattern: [pulse](../examples/pulse/) (a habit tracker as cards over its own file format) and [task_board](../examples/task_board/) (a project board over Markdown checkboxes).

## Try a sample in memory

Run `zeile --scene csv`, `zeile --scene form`, `zeile --scene charts` or `zeile --scene worklog`. The scenes use scratch files. A custom chart that covers the same lines as a Markdown table takes priority.

## Install one

Run these commands from the extracted archive or the repository root.

```sh
zeile plugin install ./examples/csv_dashboard
```

Add the plugin name to `plugins` in `~/.config/zeile/config.mr`, review the permissions when Zeile prompts you, then open the example's sample file and run `:panel csv_dashboard`.

## The pattern

Four rules make a document interactive without making it fragile.

**The text is the truth.** `view` parses what the buffer holds right now and draws from that. The plugin keeps no copy of the document; its own state holds only view choices (a selected cell, a chosen tab, filters). When the user edits the text by hand, the next `view` simply shows the new truth. This is the same rule the editor itself follows for rich Markdown: rendered views are projections, never the editable source. See [projections.md](projections.md).

**Widgets are projections.** A sidebar or canvas panel (`PluginView.panel`) works for dashboards and forms. To draw *in place of* the text, return `SourceBlock`s: Zeile shows the widgets while you read and hands the lines back as text the moment your selection touches them. `table_charts` and `pulse` use blocks; `csv_dashboard`, `config_form`, and `worklog` use panels.

**Writes are surgical and re-checked.** A control that edits the document carries enough context to find its target again (a line number, a guard value). Before writing, `update` re-reads and re-parses the target line and refuses with a status message when it changed shape. The write itself replaces the smallest possible byte range through `propose_edit`, so a slipped assumption cannot take neighboring text with it. `config_form` and `csv_dashboard` show this for every control type, including values that need quoting on the way back in.

**A drag is one edit.** A draggable shape sends `start`, many `move`s, and an `end` or a `cancel` (see [drawing.md](drawing.md)). Keep the preview in plugin state and write only on `end`. Then a whole drag is one undo step, and `Escape` needs no rollback because nothing was written. At `start`, record the buffer id, the revision and the target line's text; at `end`, compare all three and refuse when any differs. `table_charts` does this for its bars and replaces only the digits of the dragged cell, so `$`, `%` and padding around the number stay byte for byte.

**Budgets are explicit.** A plugin run has a fuel budget, so every scan is bounded: lines read, rows kept, bars drawn. The view says when it stopped early instead of silently truncating. Each example carries a "huge file" test that mocks a 20,000 to 50,000 line document and asserts the limits hold.

## Control cheat sheet

The examples together exercise most of the interactive `NodeKind`s from [`plugins/editor.mr`](../plugins/editor.mr):

- `Toggle`: booleans (`config_form`, level filters in `worklog`).
- `Slider`: ranged numbers; the host puts the new value into the action's `int_arg`, so route the target line through `text_arg` (`config_form`).
- `TextInput`: free text; the host puts the field text into `text_arg`, so route the target through `int_arg`. Change the node's id after each applied edit so the field remounts with the file's current value (`csv_dashboard`, `config_form`).
- `Table` / `TableRow`: column-aligned data with pressable rows (`csv_dashboard`).
- `Tabs` / `Tab`: two views in one panel (`worklog`).
- `Drawing` with `DrawRect`, `DrawLine`, `DrawText`: bar charts and Gantt bars with clickable shapes; see [drawing.md](drawing.md) (`csv_dashboard`, `table_charts`, `worklog`).
- `editor.draw_draggable_axis` with `editor.draw_gesture`: bars you drag or step with the arrow keys to edit the value they show (`table_charts`).
- `Sparkline`, `Metric`, `Meter`, `HeroCard`, `Badge`, `StatLine`: summaries (all four).

## Testing

`zeile plugin test` compiles the plugin against the public `editor` interface, reports the capabilities each export reaches, and runs the file's `test` blocks with every editor call mocked. The examples test three layers:

1. **Parsing**, down to exact byte spans, because writes depend on them.
2. **Actions**, asserting the precise `propose_edit` byte ranges and every refusal path. A write test mocks `propose_edit` and fails if the plugin touches bytes it should not.
3. **Limits**, rendering a huge mocked document and asserting node counts, scan windows, and the "stopped early" notice.

Property tests (`test "..."(input: String)`) feed generated lines through the parsers to prove they never trap on hostile input.
