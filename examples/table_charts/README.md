# Table Charts

A [Zeile](https://zeile.nheer.com/) plugin that draws every Markdown pipe table in the open document as a native bar chart, in place of the table's lines. The Markdown stays the single source of truth: the moment your selection touches a chart, Zeile hands the table lines back as text.

```markdown
| Quarter | Revenue | Users |
| ------- | ------: | ----: |
| Q1      | 1,200   | 80    |
| Q2      | $1430   | 102   |
```

The first non-numeric column names the bars. Decorated numbers (`1,204`, `$99`, `87%`, `12.5`) all count. Tables inside code fences stay text.

## What you get

- **A chart per table**, drawn where the table is. Press a bar to jump to that data row.
- **A column switch.** When a table has several numeric columns, chips above the chart pick which one it shows. The choice is remembered per table.
- **A sidebar list** of every table with its row count and line, one press away.
- **Nothing ever writes.** The plugin reads and navigates; editing is just editing Markdown.

## Try it

Run `zeile --scene charts` using a build from `main`. That build gives the plugin priority over the built-in table. To install it from the repository root, run

```sh
zeile plugin install ./examples/table_charts
```

Add `"table_charts"` to `plugins` in `~/.config/zeile/config.mr` and review the permissions when Zeile prompts you. Then open the sample report:

```sh
zeile examples/table_charts/report.md
```

Run `:panel table_charts`. Move your cursor into a chart to edit the table under it; move away and the chart comes back.

## Safety and limits

- The plugin never changes the document. Its only write capability is moving the cursor.
- Escaped pipes (`\|`) inside cells are not supported; such a row splits into more cells.
- One run reads the first 800 lines and keeps 12 tables of 24 rows and 10 columns. A chart draws at most 16 bars and says how many rows it left out.

## Develop

```sh
zeile plugin check src/table_charts.mr
zeile plugin test src/table_charts.mr
```

The tests replace every editor call with a mock. They cover row and separator parsing, fence skipping, block line ranges, chart geometry, per-table column picks, and the limits on a 30,000-line document.
