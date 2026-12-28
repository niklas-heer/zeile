# Measure editor performance

Run `mise run bench` from the repository root to measure 46 editor workloads in a release build. Each workload checks its results after every warmup and sample. The command exits with an error if a check fails.

## Run the suite

Run `mise run bench-quick` for a smoke test. To keep a report for later comparison, pass `--out` after the separator.

```sh
mise run bench -- --require-ui --out scratch/bench.json
mise run bench -- --filter markdown --json
mise run bench -- --filter frame_
mise run bench -- --filter live_
mise run bench -- --quick --filter rust_snippet
cargo run --release -p zeile-app --example bench_editor -- --list
```

The [benchmark runner](../crates/zeile-app/examples/bench_editor.rs) builds its fixtures in memory or in a temporary directory. It removes the directory when the run finishes.

| Mode | Warmups | Samples | UI warmups | UI samples |
| --- | ---: | ---: | ---: | ---: |
| Default | 3 | 15 | 5 | 20 |
| Quick | 1 | 3 | 2 | 6 |

`--filter` runs the benchmarks whose name contains the text. Quick mode keeps the 100,000-line Rust workloads and shrinks the other fixtures. Use `--warmups N` and `--samples N` to override the counts.

By default, the runner skips UI benchmarks if it cannot initialize a graphics adapter. Use `--require-ui` to make that an error or `--no-ui` to mark the UI workloads as skipped.

## Measure a whole frame

The `frame` benchmarks run the real editor without a window. They load what you might have open on a working day: 20 files, 20 plugins, 50 diagnostics, 36 Git diffs and 12 agent threads. Each sample covers 50 frames, so divide by 50 to get one frame. At 60 frames per second, a frame has 16.7 ms.

They measure what the editor does before drawing, such as handling replies and running plugins. Layout and painting are in the `ui_layout` benchmarks.

## Measure live changes

The `live` benchmarks send a new version of a module to the editor, as [`zeile live`](live.md) does. Meanwhile they type one letter per frame at 120 frames per second, where a frame has 8.3 ms. Each change gives two results:

- the time until the new version is in the window (`live_put_small`, `live_put_500_lines`)
- the longest frame during the change (the same names with `_frame`)

Compare the longest frame with `live_typing_frame`, which types the same way without a change. A separate thread compiles the module. Its time adds to the first result but should not make a frame longer.

The session benchmark below splits a live change into its steps.

## Measure a long agent reply

This replays an agent's reply of 50 KB in 500 pieces, with Agent Studio open and hidden, and with one and four agents.

```sh
cargo test --release -p zeile-app agents::bench -- --ignored --nocapture
```

It prints a table with the time of each stage in milliseconds. The conversation is saved next to the test binary, because `/tmp` is often in memory and would hide the cost of the disk.

## Measure plugin calls

Run the [session benchmark](../crates/zeile-plugin-host/examples/bench_sessions.rs) separately when changing the Morrow runtime or plugin host.

```sh
cargo run --release --locked -p zeile-plugin-host --example bench_sessions
```

It renders a 42-row theme picker, sends a buffer change to the same plugin and converts a curly quote with the editing plugin. The picker records traps only. The buffer change records a full transcript, which the benchmark verifies after timing.

It also changes a small module and a 500-line module 200 times each. It prints the time for the preparation on a separate thread and for the two steps on the thread that draws the window. The last line of each shows the slowest undo and how much memory the changes took. Memory is only measured on Linux.

Every other workload warms up for 20 calls and reports the median time per call across seven batches of 200 calls. Use the same machine and build profile for both revisions. These numbers include host dispatch and decoding where applicable. The other workloads exclude plugin compilation. All of them exclude disk access, layout and painting.

## Workloads

| Benchmark | Category | What it measures | Default workload |
| --- | --- | --- | --- |
| `load_100k_rust` | `load` | Read a 100,000-line Rust file from disk into a rope with UTF-8 decoding and content hashing (`TextDocument::open`). | 100,000 lines (~2.5 MiB), 1 file |
| `load_utf8_crlf_bom` | `load` | Decode and load a UTF-8 BOM + CRLF multilingual file from disk (`DocumentText::load`). | 20,000 lines (~2.4 MiB), 1 file |
| `edit_100k_multi_1000` | `edit` | Apply 1,000 non-overlapping length-changing edits across a 100,000-line buffer in one atomic transaction. Includes undo inverse and Tree-sitter edit generation. | 100,000 lines, 1,000 edits |
| `edit_100k_typing_burst` | `edit` | Apply 200 sequential single-byte typing transactions in the middle of a 100,000-line buffer. | 100,000 lines, 200 edits |
| `undo_redo_100k` | `history` | Undo 100 multi-edit transactions back to the original content hash, then redo all 100 back to the edited hash. | 100,000 lines, 200 ops |
| `nav_100k_modal` | `navigation` | Run 260 modal commands (`DocEnd`, `DocStart`, `PageDown`, `PageUp`, line/word motions, `MatchBracket`) through `Workspace::execute_command`. | 100,000 lines, 260 commands |
| `utf8_grapheme_and_utf16` | `utf8` | Step forward and backward across extended grapheme clusters (CJK, umlauts, combining marks, ZWJ and flag emoji). Also snaps mid-codepoint offsets, round-trips UTF-8/UTF-16 LSP positions, and applies multi-byte edits. | 20,000 lines, 6,450 ops |
| `markdown_parse_and_viewport` | `markdown` | Cold parse of a large Markdown document (`parse_markdown_document`) plus rich projection (`ProjectionKind::MarkdownRich`) and 60-row viewport materialization. | 10,000 lines, 60 viewport rows |
| `markdown_viewport_cached` | `markdown` | Five rich Markdown projection rebuilds reusing a cached `ParsedMarkdown`, including moving the caret onto a collapsed table and embed to verify reveal. | 10,000 lines, 5 x 60 rows |
| `org_parse_and_viewport` | `org` | Cold parse of a large Org-mode outline (`parse_org_document`) plus rich projection (`ProjectionKind::OrgRich`) and 60-row viewport materialization. | 10,000 lines, 60 viewport rows |
| `org_viewport_cached` | `org` | Four rich Org projection rebuilds reusing a cached `ParsedOrg`, including table reveal and heading verification. | 10,000 lines, 4 x 60 rows |
| `search_file_index_build` | `search` | Walk and index an isolated directory tree with `FileIndex::build`, respecting `.gitignore` and skipped directories. | 402 indexed files |
| `search_fuzzy_filter` | `search` | Run 20 `nucleo` fuzzy file-picker queries over the workspace index (`FileIndex::fuzzy_filter`). | 402 paths, 20 queries |
| `search_workspace_grep` | `search` | Run a regex search across the isolated workspace (`workspace_grep`), skipping binary and ignored files. | 402 files, 80 expected hits |
| `syntax_parse_rust` | `syntax` | Full Tree-sitter Rust parse from rope chunks (`SyntaxEngine::parse`). | 10,000 lines |
| `syntax_incremental_edit_rust` | `syntax` | Single-line edit, incremental Tree-sitter reparse (`SyntaxEngine::apply_edits`), and 60-line viewport highlight. | 10,000 lines, 60 viewport rows |
| `syntax_highlight_viewport_rust` | `syntax` | Query highlight spans across top, middle, and bottom 60-line viewports from a cached syntax tree (`SyntaxEngine::highlight_range`). | 10,000 lines, 180 viewport rows |
| `rust_snippet` | `snippets` | Extract and syntax-highlight live-note Rust snippets for both a free function and a qualified `Type::method` lookup (`zeile_services::syntax::rust_snippet`). | 4,000 lines, 2 lookups |
| `frame_idle` | `frame` | Poll the editor while nothing happens. Checks that no plugin runs. | 50 frames |
| `frame_idle_inspector` | `frame` | The same with the Inspector open. | 50 frames |
| `frame_cursor_move` | `frame` | Move the caret one line and refresh the plugins that show it. | 50 frames |
| `key_unadvised` | `frame` | Press a key whose command no plugin changes. | 50 keys, 21 plugins |
| `key_advised` | `frame` | Press a key whose command a plugin replaces and then runs. | 50 keys, 21 plugins |
| `frame_diagnostics_reply` | `frame` | Receive new diagnostics for one file and refresh the plugins that show them. | 50 frames |
| `frame_diagnostics_burst` | `frame` | Receive diagnostics for ten files at once with the diagnostics panel open. | 50 frames |
| `frame_agent_delta` | `frame` | Receive one piece of an agent's reply. | 50 frames |
| `plugin_snapshots` | `frame` | Build the data that one plugin run may read, for each installed plugin in turn. | 50 snapshots |
| `extension_listing` | `frame` | List the installed plugins and themes for the plugin manager. | 50 lists |
| `hot_reload_touched_file` | `frame` | Notice that a plugin's file changed on disk and reload it. | 50 reloads |
| `live_put_small` | `live` | Time from sending a new version of a 21-line module until it is on screen, while typing. | 1 change |
| `live_put_small_frame` | `live` | The longest frame during that change. | 1 change |
| `live_put_500_lines` | `live` | The same for a module of 504 lines. | 1 change |
| `live_put_500_lines_frame` | `live` | The longest frame during that change. | 1 change |
| `live_typing_frame` | `live` | The longest of 20 frames of typing without a change. | 20 frames |
| `ui_layout_code_100k` | `ui_layout` | Drive Rune's headless frame loop (`zeile_ui_rune::try_run`) on a 100,000-line Rust buffer at 1280x800. Steps the viewport each frame and checks row virtualization in the dumped layout tree. | 100,000 lines, 1280x800 frame |
| `ui_layout_code_styled` | `ui_layout` | The same with a style for the text, the caret, the gutter and the syntax colours. | 100,000 lines, 1280x800 frame |
| `ui_layout_markdown_rich` | `ui_layout` | Drive Rune's headless frame loop on a large rich Markdown buffer at 1280x800. Steps the cursor each frame and checks laid-out rows in the tree. | 10,000 lines, 1280x800 frame |
| `style_resolve` | `style` | Combine four style sheets into one table, as a change of a style does. | 1,024 rules |
| `style_change_frame` | `style` | Change one rule and draw the next frame. | 100,000 lines, 1280x800 frame |
| `popup_completion_native` | `popup` | Move down one row in the completion list and draw the frame. | 200 suggestions |
| `popup_completion_replaced` | `popup` | The same with a list that a plugin draws. | 200 suggestions |
| `popup_completion_run` | `popup` | Run only the plugin that draws a page of the list. | 14 rows |

## Read the report

Use `--json` for standard output or `--out PATH` for a file. Rune writes its own frame diagnostics to standard error. Schema version 1 records the editor version, build profile, operating system, architecture, mode, timestamp and a summary.

Each entry in `benchmarks` gives the workload size, warmups, sample count, correctness checks and status. A skipped benchmark includes a reason. Completed benchmarks report raw durations in `samples_ms` and the minimum, median (`p50`), mean, interpolated 95th percentile (`p95`) and maximum in `timing_ms`. The median determines throughput in operations and MiB per second.

## Compare runs

Use the same release profile, power settings, workload sizes and viewport dimensions. Close other demanding programs. Compare the median and 95th percentile over several runs.

- The runner writes files just before it measures loading and search. Expect a warm OS page cache.
- Core and service benchmarks measure synchronous work. They exclude queueing and delivery through `ServiceHub`.
- UI benchmarks measure the interval between consecutive polls in a headless Rune session. This includes view construction, text shaping, layout and painting. It excludes GPU setup and the final layout dump.
- The UI uses `SimpleHost` with no language servers, file watchers or terminals. A software renderer can give different results from a desktop GPU.

## Measure a plugin refresh

The [session benchmark](#measure-plugin-calls) also measures a refresh. Its last row before the live changes measures one change and one panel refresh for each of 32 instances of the same small plugin. They share a snapshot of a 100,000-line file. The result is the median of seven batches of 200 iterations, in nanoseconds per complete iteration.

This measures warm plugin calls. It excludes drawing, disk access, network latency and the cost of opening the file. Use the editor benchmarks above to check layout separately.
