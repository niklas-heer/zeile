# CSV Dashboard

A [Zeile](https://zeile.nheer.com/) plugin that turns the CSV file you are editing into a live dashboard. The file stays the only store: every cell edit in the dashboard becomes a normal text edit you can see, undo, and commit.

```csv
region,revenue,users,plan
Berlin,1200,80,Pro
"Lyon, FR",950,61,Team
```

The first line is the header. Quoted cells keep their commas. Numbers may wear decoration: `1,204`, `$99`, `87%`, and `12.5` all count.

## What you get

- **Totals.** Sum, mean, min, and max of a numeric column, picked with one press.
- **A bar chart.** One clickable bar per row; a press jumps to that row's line in the file.
- **A sparkline** of the charted column down the file.
- **A sortable table.** Sorting reorders the view only and never rewrites the file.
- **Cell editing.** Press a table row, pick a column, type the new value, press `Enter`. The plugin replaces exactly that cell's bytes. A value with a comma is quoted on the way back in.

## Try it

From the repository root, with Zeile 0.10.0 or later:

```sh
zeile plugin install ./examples/csv_dashboard
```

Add `"csv_dashboard"` to `plugins` in `~/.config/zeile/config.mr` and review the permissions when Zeile prompts you. Then open the sample data and the panel:

```sh
zeile examples/csv_dashboard/sales.csv
```

Run `:panel csv_dashboard`. Edit the file and watch the dashboard follow; edit a cell in the dashboard and watch the file change.

## Safety and limits

- Opening the dashboard never changes the file. `view` only reads.
- A cell edit replaces exactly the bytes of one field, checked against a freshly parsed line. A stale selection, a non-CSV buffer, or a line the plugin cannot re-encode losslessly is refused with a message.
- A cell can contain commas or doubled quotes (`""`). Keep each record on one line. The editor refuses edits to rows with malformed quotes.
- One run reads the first 500 lines, keeps 200 rows and 16 columns, and skips lines over 2 KiB. The dashboard says when it stopped early.

## Develop

```sh
zeile plugin check src/csv_dashboard.mr
zeile plugin test src/csv_dashboard.mr
```

The tests replace every editor call with a mock. They cover the field parser down to its byte spans, quoting on the way in and out, every refusal, and the limits on a 40,000-line file.
