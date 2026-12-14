# Zeile plugins

Zeile’s [Morrow](https://github.com/morrow-lang/morrow) plugins share the public [editor interface](editor.mr). Start with the [programming guide](../docs/programming.md) to build a command, preview a panel or replace a tool. The [Task Board](../examples/task_board/) shows how one plugin can own a full screen and add controls to a Markdown note.

Rust handles native rendering, approvals and document transactions. Some built-in tools also have dedicated Rust views and actions.

Try [source views and language support](../docs/projections.md), [completions, diagnostics and symbols](../docs/language-tools.md), [custom motions](../docs/motions.md), [syntax tree queries](../docs/syntax-queries.md), [vector graphics](../docs/drawing.md) or [window layouts](../docs/layout.md). [Shared modules](../docs/modules.md) reuse code across plugins. [Plugin storage](../docs/storage.md) keeps project preferences. [Events and signals](../docs/events.md) cover hooks, background work and consent-based plugin-to-plugin messages. The [sharing guide](../docs/sharing.md) covers the registry and offline bundles. See [editing layers](../docs/editing-layers.md), [split panels](../docs/split-apps.md) and [data services](../docs/data-services.md).

## Built-in plugins

| File | Default key | What it shows | What it may change |
| --- | --- | --- | --- |
| [`zeile_files.mr`](zeile_files.mr) | File picker | File suffixes and paths to skip | Which files appear |
| [`zeile_search.mr`](zeile_search.mr) | Global search | File suffixes and paths to skip | Which files Zeile searches |
| [`zeile_start.mr`](zeile_start.mr) | `space h s` | Start Page shortcuts, sections and favorite themes | Only the action you choose |
| [`zeile_themes.mr`](zeile_themes.mr) | `space t t` | Theme choices | The theme you select |
| [`zeile_keymaps.mr`](zeile_keymaps.mr) | `space t k` | Keymap choices | The keymap you select |
| [`buffers.mr`](buffers.mr) | `space b` | Searchable open files with previews | Which pane or buffer has focus |
| [`editing.mr`](editing.mr) | `space i e` | Wrap, duplicate, change Unicode case and sort selected lines | Selections and text in one undo step |
| [`outline.mr`](outline.mr) | `space o` | Symbols, headings, and tasks of the open file | The cursor |
| [`diagnostics.mr`](diagnostics.mr) | `space d` | Errors and warnings, grouped by file | The cursor |
| [`git_status.mr`](git_status.mr) | `space g` | Staged, unstaged, and untracked files with a diff preview | The git index and commits |
| [`org_mode.mr`](org_mode.mr) | `space a` | Org TODO states, checkboxes, and an agenda across the workspace | Text of the open file |
| [`vault_graph.mr`](vault_graph.mr) | `space v b` | Backlinks, tags, orphan notes, and the note graph | The cursor |
| [`agent_studio.mr`](agent_studio.mr) | `space i a` | Coding agents at work across projects | Agent tasks, the active project |
| [`files.mr`](files.mr) | `space i f` | The workspace as a file tree with git badges | Which file is open |
| [`projects.mr`](projects.mr) | `space i p` | Local checkouts you can switch to | The active project |
| [`forge_reviews.mr`](forge_reviews.mr) | `space i r` | Pull requests (GitHub) or merge requests (GitLab, Gitea) of the repository | Reviews, the checked-out branch |
| [`terminal_panel.mr`](terminal_panel.mr) | `space i t` | The focused terminal's status and the errors in its output | Terminal input |
| [`wrapped.mr`](wrapped.mr) | `space i w` | A local summary of your coding time | Nothing |
| [`plugin_manager.mr`](plugin_manager.mr) | `space i m` | Installed plugins, themes, and keymaps | Installed plugins and themes |

Two more files live here and are not plugins:

- [`editor.mr`](editor.mr) is the interface. It declares every record a plugin can
  build and every function a plugin can call. It is at ABI version 1: changes add
  declarations and leave the existing ones as they are.
- [`default_config.mr`](default_config.mr) is the configuration Zeile uses until you
  write your own `~/.config/zeile/config.mr`.

## How a plugin works

Every plugin exports `init`, `update` and `view`. An optional pure `extensions()` export declares commands, hooks and a key layer.

Save this plugin as `navigate.mr` and run `zeile plugin test navigate.mr`. Its button jumps to the first line of the active file. The test checks the action with a mock file.

```morrow
import editor

pub pure fn init() -> editor.StateEnvelope {
    editor.StateEnvelope()
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
    editor.buffer_path, editor.jump_to,
] {
    if let editor.Event::Action(a) = ev {
        if a.name == "top" {
            let _ = editor.jump_to(editor.buffer_path(), 0)
        }
    }
    state
}

pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let top = editor.UiNode(
        id: "top", kind: editor.NodeKind::Button, text: "Go to first line",
        action: Some(editor.Action(name: "top")),
    )
    editor.PluginView(title: "Navigate", panel: editor.UiDocument(roots: [0], nodes: [top]))
}

test "the button goes to the first line of this file" {
    mock editor.buffer_path = || "notes.md"
    mock editor.jump_to = |path, line| {
        assert_eq(path, "notes.md")
        assert_eq(line, 0)
        true
    }
    let action = editor.Action(name: "top")
    assert_eq(view(init()).panel.nodes[0].action, Some(action))
    assert_eq(update(init(), editor.Event::Action(action)), init())
}
```

The `pure` and `uses [...]` parts are optional, but every built-in plugin writes them.
They are explained under [Capabilities](#capabilities).

`init` returns the first state. `update` receives the state and one event (a key, a
clicked action, a finished background job) and returns the next state. `view` turns a
state into what you see: a panel of typed nodes such as `Section`, `ListItem`, `Button`,
and `Badge`, plus a plain text buffer with the same content for keyboard use.

Zeile keeps the state as JSON between events. To remember a preference across launches, ask for [project storage](../docs/storage.md).

Morrow checks the types before a plugin runs. A plugin that misspells a field or passes
a value of the wrong type does not compile, and Zeile never loads it.

## Capabilities

A plugin cannot open a file, start a process, or reach the network. Everything it can
do is an `extern fn` in `editor.mr`, for example `editor.git_stage(path)` or
`editor.forge_list_json()`.

The Morrow compiler reports which of those functions each export can reach. Zeile
groups them into capabilities and shows them in plain words before a plugin first
runs, for example "Change git: can stage files in git". Your approval is stored in
`~/.config/zeile/capabilities.json`. Zeile asks again only when a new version of the
plugin reaches a function the old version could not.

You can also state the limit yourself, and the compiler holds the plugin to it:

- A `pure fn` can call pure helpers such as `editor.row` and `editor.panel`. It cannot reach a host extern. See [Compose a panel](../docs/programming.md#compose-a-panel).
- `uses [editor.buffer_path, editor.list_dir]` allows exactly those functions and no
  others.

A call outside the limit is a compile error (`E0342`) that shows the chain of calls
leading to it. Put `pure` on `init` and on helpers that only compute, and give `view`
and `update` a `uses [...]` list. A reviewer then sees what each export may do from
its first line, and a later change that adds a write to `view` fails to compile.

Three rules hold for every plugin, built-in or not:

1. **`view` and `init` only read.** Zeile refuses every write they attempt, and the
   function returns `false`. Opening a panel can never change your files or repository.
2. **Writes are all or nothing.** While `update` runs, Zeile queues its writes. It
   applies them only when the run finishes cleanly. A run that crashes or runs out of
   fuel changes nothing.
3. **Zeile checks each write again.** An approved plugin still cannot stage a path
   outside the workspace, edit a file other than the open one, or review a pull
   request with an unknown verdict.

## Contracts on editor functions

Some `editor.*` functions state what they need with a `requires` clause, and the
compiler checks every call against it:

| Function | Rule | Message |
| --- | --- | --- |
| `line_text(index)` | `index >= 0` | line_text requires a non-negative line index |
| `line_start_byte(line)` | `line >= 0` | line_start_byte requires a non-negative line index |
| `propose_edit(id, start, end, text)` | `0 <= start <= end` | propose_edit requires 0 <= start_byte <= end_byte |
| `jump_to(path, line)` | `line >= 0` | jump_to requires a non-negative line index |
| `set_status(msg)` | `msg` is not empty | status message cannot be empty |

A call that always breaks a rule, such as `editor.line_text(-1)`, does not compile
(`E0420`, with the message above). When the compiler cannot tell, for example for a line
number taken from a key binding, the rule is checked when the call runs. A broken rule
stops the run before Zeile sees the call, and like any failed run it changes nothing.

Clamp numbers that come from actions or JSON before you pass them on. The built-in
plugins use a helper whose result type proves the value is valid:

```morrow
pure fn line_index(line: Int) -> editor.NonNegative {
    if line < 0 { 0 } else { line }
}
```

`line_count` and `line_start_byte` also promise something about their answers
(`ensures`): a count is never negative, and a start byte is an offset or `-1`.

## Settings with ranges

`config.mr` uses the same checks. Five settings have a range, written as a type in
`editor.mr`:

| Setting | Type | Range |
| --- | --- | --- |
| `font_size` | `editor.FontSize` | 10 to 28 pt |
| `line_height_pct` | `editor.LineHeightPct` | 115 to 200 percent |
| `tab_width` | `editor.TabWidth` | 1 to 16 |
| `zen_width` | `editor.ZenWidth` | 400 to 1600 px |
| `whichkey_delay_ms` | `editor.WhichKeyDelayMs` | 0 to 5000 ms |

`font_size: 4` does not compile, and the error starts with
"font_size must be between 10 and 28 pt". A value the compiler cannot work out, such as
the result of your own function, must go through `editor.FontSize.of(n)`, which answers
`None` when `n` is out of range.

## Fuel limits

Morrow counts the work a run does in fuel, roughly one unit per instruction. One run of
an export gets:

- 2,000,000 fuel, handed out in slices of 20,000 so the editor stays responsive
- 32 MiB of memory
- a call depth of 128

A run that exceeds a limit stops. Zeile discards its writes and shows the error in the
Inspector (`space h d`). An endless loop in a plugin ends when its fuel is spent, so it
cannot freeze the editor.

For scale: the test in `forge_reviews.mr` that builds and draws a list of 100 pull
requests uses about 180,000 fuel, under a tenth of the budget.

## Deterministic replays

A Morrow run has no clock and no random numbers. Its only inputs are its arguments and
the answers of the `editor.*` functions it calls. Zeile records those answers as a
transcript for every `init` and `update` run and for every `view` run that fails. It
keeps the last 16 transcripts per plugin.

Running a transcript again reproduces the run exactly: the same calls, the same result
or error, the same fuel count. The Inspector does this for any recorded run and reports
"Replay verified bit-for-bit" when everything matches. A bug in a plugin can therefore
be replayed on another machine from the transcript alone.

## Write your own plugin

Create a project:

```sh
zeile init plugin my_tool
```

This writes `my_tool/zeile-plugin.toml` (the manifest), `my_tool/src/my_tool.mr` (a
working plugin with tests), and a README. Plugin names use lowercase letters, digits,
and `_`.

Edit `src/my_tool.mr`. Add an `editor.*` call only when the plugin needs it, because
each new call is a capability your users must approve.

Install it from the folder and turn it on:

```sh
zeile plugin install ./my_tool
```

Then add `"my_tool"` to `plugins` in `~/.config/zeile/config.mr`, and bind a key to it
if you like:

```morrow
keybindings: ["space i x": "plugin.my_tool"],
```

To publish, push the folder to a Git repository. Others install it with
`zeile plugin install <owner>/<repo>`.

## Morrow notes

A few rules of the Morrow version Zeile uses today cost time when you first meet them:

- **Decoding JSON is strict.** `text.parse_json()` into a record fails when the JSON
  lacks a field, even one with a default value. Only `Option` fields may be missing.
  Fields the record does not know are ignored. Handle the `Err` case: the built-in
  panels show a short "unavailable" state for a payload they cannot read.
- **A list constant needs its type:** `const TABS: List<String> = ["all", "mine"]`.
- **There are no tuples and no list patterns in `match`.** Check `xs.is_empty()` and
  index the list.
- **Lambdas only work as arguments** to methods such as `map`, `filter`, and `all`.
  Anything you want to reuse is a named function.
- **A line cannot start with an operator.** Keep `a + b` on one line, or name the
  parts with `let`.

The compiler reports each of these with the line and a short explanation.

## Test a plugin

Tests live in the plugin file as `test` blocks. A test replaces the editor functions it
needs with `mock` lambdas and calls the exports directly. The plugin that
`zeile init plugin` creates comes with this one:

```morrow
test "view shows the buffer path and line count" {
    mock editor.buffer_path = || "src/lib.rs"
    mock editor.line_count = || 42
    let v = view(init())
    assert_eq(v.title, "My Tool")
    assert_eq(v.lines[1].text, "  File: src/lib.rs")
    assert_eq(v.lines[2].text, "  Lines: 42")
    assert_eq(v.keys.get("c"), Some(click()))
}
```

A call to a function the test did not mock fails the test. This lets a test prove that
a view only reads: mock the reads, call `view`, and any write fails the test.

A mock can also assert its arguments. `forge_reviews.mr` uses this to check that
approving review 42 sends the verdict `approve` for number 42.

A test with parameters is a property test. Morrow generates 16 inputs for it (256 with
`--fuzz`), and `assume(...)` skips the inputs a property is not about. From
`outline.mr` (shortened):

```morrow
test "byte prefixes stay within budget and never split UTF-8"(s: String, max: Int) {
    assume(max >= 0 && max <= 300)
    let head = byte_prefix(s, max)
    assert(head.byte_len() <= max)
    assert(s.starts_with(head))
}
```

A property test fails when one input breaks it, and also when `assume` skipped every
input, because then it checked nothing.

Run the tests of your own plugin with the Morrow command-line tool. Point `--lib` at
this folder's `editor.mr`, and use Zeile's fuel budget instead of Morrow's smaller
default:

```sh
morrow test --lib editor=path/to/zeile/plugins/editor.mr --fuel 2000000 my_tool/src/my_tool.mr
```

The built-in plugins are tested as part of the Rust test suite:

```sh
cargo test -p zeile-protocol -p zeile-plugin-host
```

That run compiles every file in this folder, runs all of its `test` blocks, and checks
that no built-in `view` or `init` can reach a write. It also checks that each built-in
`uses [...]` list names exactly the functions the export reaches.

## Add a built-in plugin

1. Add `plugins/<name>.mr` with its tests. Declare `pub pure fn init()` and a
   `uses [...]` list on `view` and `update` that names exactly what each one calls.
2. Embed it in `crates/zeile-protocol/src/sources.rs` and add it to `BUILTIN_PLUGINS`.
3. Add the name to the default `plugins` list in `editor.mr`, in `default_config.mr`,
   and in `EditorConfig::default()` in `crates/zeile-protocol/src/abi.rs`.
4. Run the two test crates above.

If the plugin needs something no `extern fn` offers yet, append the function at the end
of `editor.mr`. Then give it a row in `crates/zeile-protocol/src/capability.rs`.
Existing declarations stay as they are, so installed plugins keep working.
