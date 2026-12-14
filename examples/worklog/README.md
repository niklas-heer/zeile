# Worklog

A [Zeile](https://zeile.nheer.com/) plugin that turns a plain-text project journal into an interactive timeline and log view. Click **Edit line** beneath a phase or log entry. Change the dates, title, level or message in the field above the tabs. Enter applies one undoable edit. Cancel leaves the file alone.

```wlog
# Zeile 0.10 release
today 2026-12-14

phase 2026-11-03 .. 2026-11-21  Parser rewrite #core

2026-11-04 09:12 info  indexing started
2026-11-05 10:01 error plugin trap in update
```

Three kinds of lines matter; everything else is ignored:

- `phase START .. END  Title #tag` draws a bar on the timeline.
- `DATE TIME level message` (level `info`, `warn`, or `error`) feeds the log view.
- `today DATE` places the dashed today marker. Keeping the date in the file keeps the view deterministic and testable.

## What you get

- **A Gantt timeline.** One clickable bar per phase, colored by its first `#tag`, solid once the phase lies behind the today marker. A press jumps to the phase line.
- **A log view.** Counts per level, an errors-per-day chart, level switches, and the latest entries, each one press away from its source line.
- **Tabs.** Timeline and Log live in one panel; `worklog · Switch between timeline and log` flips them from the palette.

## Try it

From the repository root, with Zeile 0.10.0 or later:

```sh
zeile plugin install ./examples/worklog
```

Add `"worklog"` to `plugins` in `~/.config/zeile/config.mr` and review the permissions when Zeile prompts you. Then open the sample journal:

```sh
zeile examples/worklog/project.wlog
```

Run `:panel worklog`. Append a log line or stretch a phase's end date and watch the charts follow.

## Safety and limits

- The plugin requests edit permission. It checks the file, revision and original line again before replacing up to 4,096 bytes.
- Dates map onto the chart through a simple ordinal (`year * 372 + month * 31 + day`), which orders and spaces calendar days closely enough for a bar chart.
- One run reads the first 600 lines and keeps 16 phases and 400 log entries. The panel says when it stopped early.

## Develop

```sh
zeile plugin check src/worklog.mr
zeile plugin test src/worklog.mr
```

The tests replace every editor call with a mock. They cover date, phase, and log parsing, the Gantt geometry, tab and filter state, and the limits on a 50,000-line file.
