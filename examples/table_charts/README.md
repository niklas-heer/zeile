# Table Charts

A [Zeile](https://zeile.nheer.com/) plugin that draws every Markdown pipe table in the open document as a native bar chart, in place of the table's lines. Drag a bar and the number in the table changes with it. The Markdown stays the single source of truth: a drag rewrites only that number's bytes, and the moment your selection touches a chart, Zeile hands the table lines back as text.

```markdown
| Quarter | Revenue | Users |
| ------- | ------: | ----: |
| Q1      | 1,200   | 80    |
| Q2      | $1430   | 102   |
```

The first non-numeric column names the bars. Decorated numbers (`1,204`, `$99`, `87%`, `12.5`) all count. Tables inside code fences stay text.

## What you get

- **A chart per table**, drawn where the table is. Press a bar to jump to that data row.
- **Bars you can drag.** Drag a bar left or right to change its value. The chart previews the new value while you drag and writes it when you release, as one edit that one undo takes back. Press `Escape` during a drag to leave the file untouched.
- **Keyboard editing.** Focus a bar with `Tab` and use the arrow keys for small steps, `Shift`+arrow or `PageUp`/`PageDown` for large ones, and `Home`/`End` for zero and the track edge. Each key press is one edit.
- **A column switch.** When a table has several numeric columns, chips above the chart pick which one it shows. The choice is remembered per table.
- **A sidebar list** of every table with its row count and line, one press away.
- **Surgical writes.** A drag replaces the digits of one cell and nothing else. `$1430` keeps its `$`, `87%` its `%`, and `1,200` its thousands comma. Column padding is left as it is, so a number that changes length shifts the pipes of that row.

## Try it

Run `zeile --scene charts` using a build from `main`. That build gives the plugin priority over the built-in table. To install it from the repository root, run

```sh
zeile plugin install ./examples/table_charts
```

Add `"table_charts"` to `plugins` in `~/.config/zeile/config.mr` and review the permissions when Zeile prompts you. Then open the sample report:

```sh
zeile examples/table_charts/report.md
```

Run `:panel table_charts`. Drag a bar to change its number, or move your cursor into a chart to edit the table under it as text; move away and the chart comes back.

## Safety and limits

- The plugin writes only when a drag ends or a key steps a bar, and only the bytes of that one number. It asks for the "Edit files" permission for this.
- Before writing, it checks that the buffer, its revision, and the row's text are still what the drag started on. If anything changed, it writes nothing and says so in the status line. A bar drawn from an older value cannot start a drag.
- Values are whole numbers. Dragging a cell like `12.5` writes a whole number and drops the fraction. Dragged values snap to round steps (1 below 1,000, then 10, 100, and so on) and never go below zero. Negative cells are drawn but cannot be dragged.
- The largest bar leaves a fifth of the track free, so you can drag any value up to 125% of the current maximum in one drag.
- Escaped pipes (`\|`) inside cells are not supported; such a row splits into more cells.
- One run reads the first 800 lines and keeps 12 tables of 24 rows and 10 columns. A chart draws at most 16 bars and says how many rows it left out.

## Develop

```sh
zeile plugin check src/table_charts.mr
zeile plugin test src/table_charts.mr
```

The tests replace every editor call with a mock. They cover row and separator parsing, fence skipping, block line ranges, chart geometry, per-table column picks, and the limits on a 30,000-line document. The drag tests assert the exact `propose_edit` byte range for plain and decorated cells, that start, move and cancel never write, and that a changed revision, row or buffer refuses the write.
