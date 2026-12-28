# Program Zeile with Morrow

Turn a Markdown checklist into a board, make a command that edits all your selections, or replace a tool you use every day. You can do all three in Morrow. Zeile supplies the native controls, document history and permission prompts.

Start with [Zeile 1.8.0](https://zeile.nheer.io/docs/#installing). These examples use the default Helix keymap. If you extracted a command-line archive, run `./zeile` in that directory wherever the guide says `zeile`.

Try a [split panel](split-apps.md) with `zeile --scene split_app`. You can also build a [key layer](editing-layers.md), schedule [timers](events.md#timers), request [file and HTTPS access](data-services.md) or install [registry plugins](sharing.md#install-from-the-registry).

## Try the workshop

Start Zeile and choose **Make Zeile yours** to [edit the buffer switcher](workshop.md).

- [Navigate plugin controls with the keyboard](accessibility.md) or [check an older plugin](compatibility.md).
- [Inspect a control](inspect.md), [move a panel](layout.md) or [try a complete setup](environments.md).
- [Change an open window from a terminal or an agent](live.md), with a panel that updates each time you save its code.
- [Turn text into an interactive document](documents.md) or [connect two plugins](events.md).
- [Use the syntax tree](syntax-queries.md), [add completions](language-tools.md) or [configure a language server](languages.md).

## Try a plugin without installing it

```sh
zeile --scene board
```

Choose **Mark done**. The card moves to **Done**. Press `Esc` and look at the first checkbox in the Markdown source. Press `u` in the default Helix keymap to undo the change. The board and the file share one undo history. This scene uses an in-memory note and grants the bundled example permission only in the demo.

[![Zeile showing the three columns of a Morrow task board](../site/public/assets/v09/board.webp)](../examples/task_board/src/task_board.mr)

Open the command palette with `Space p` and choose **New Morrow plugin from template**. In the Inspector, click **Record line count**. Rename the button in the source and watch the preview change. The count survives a compatible edit. A compiler error leaves the previous preview visible with an **Older version** label.

The preview runs `init`, `update` and `view` in a sandbox. It sees one pane with your draft, named `draft.mr`, and the text you selected in it. Git, agent and terminal data are empty. Buttons can change private state. Zeile lists proposed edits and other effects without applying them. Use **Try in place** to see a draft on its bar. The Inspector still handles every preview action. It doesn't install the plugin or grant permissions.

![The Morrow draft and its working preview](../site/public/assets/morrow/preview.webp)

## Try the bundled examples

- Run `zeile --scene pulse` to [turn text into an interactive tracker](projections.md). Set the weekly goal in an installed copy to try [per-project storage](storage.md).
- Run `zeile --scene structural` and press `+` to expand a selection. The [motions guide](motions.md) explains how to write your own text objects.
- Run `zeile --scene drawing` and choose **Sketch** to plot points. [Drawings](drawing.md) work in panels and source blocks.
- Run `zeile --scene layout` to try [bottom tabs and a left sidebar](layout.md).
- Install [the packing list example](../examples/language_tools/) to [add completions, diagnostics and symbols](language-tools.md) to your own file type.

Reuse functions through [shared modules](modules.md). To find examples in a checkout, run `zeile plugin catalog examples`. The [sharing guide](sharing.md) covers testing, packing and installing an offline bundle.

[![The Pulse demo shows seven clickable days for each habit](../site/public/assets/v010/pulse.webp)](../examples/pulse/)

You can [edit the Start Page and the theme and keymap pickers](workshop.md#change-the-start-page-and-pickers). Their Morrow files choose the labels, order and available actions.

## Make the buffer switcher yours

Press `Space b` to see the open files. The [buffer switcher](../plugins/buffers.mr) puts the previous file first. You can change that behavior or build a picker of your own.

1. Run `:plugin-source buffers`. Find `title: "Buffers"` and change it to `title: "My files"`. The scratch copy leaves the original intact.
2. Press `Space h m` to check the draft. Choose **Install a copy** and accept the suggested name `my_buffers`. Zeile saves a separate file and opens it. Review its permission to list open files and change focus.
3. Run `:panel my_buffers`. Type part of a filename and press Enter. Press Escape to cancel. The picker filters locally, so the plugin runs only when it opens and when you choose a row.
4. Choose **Customize tools** in the Inspector’s Morrow tab, then **Buffer switcher** and **my_buffers**. Press `Space b` to open **My files**. Zeile loads your copy at startup. To switch back, open **Config** in the Inspector, choose **Buffer switcher** and select **Use default**. Your copy stays installed.

If you wrote your own `config.mr`, Zeile shows the change to make and leaves your file alone. For a handwritten config, include `"my_buffers"` in `plugins` and add `"buffer_picker": "my_buffers"` to the `replacements` map in `editor.EditorConfig`. Remove that entry to restore the original.

You can also try `:plugin-source files`. The preview shows no workspace entries. After you approve directory access, your copy can expand folders and follow changes inside the workspace.

Each root of a `layout: "picker"` document is a `ListItem`. Set `text`, `detail` and `action` on each row. Set `value` to an open buffer ID for a preview. The selected action reaches `update`. A reload that changes the source invalidates an open picker. The stock switcher falls back to the native list for more than 256 buffers.

## Edit all selections in one step

Run `:plugin-mode editing` to use these keys. Press `Space i e` or run `:panel editing` for the [command list](../plugins/editing.mr). Press `Esc` to leave the mode.

| Key | Action |
| --- | --- |
| `p`, `b`, `c` | Wrap selections in parentheses, brackets or braces |
| `q`, `k` | Wrap in double quotes or backticks |
| `d` | Duplicate selections or whole lines |
| `u`, `l`, `t` | Uppercase, lowercase or toggle case |
| `s` | Sort selected lines and remove duplicates within each block |

Try `"Straße".to_uppercase()` to get `STRASSE`. Lowercase uses word context, so `"ΟΣ".to_lowercase()` gives `ος`. Toggle treats each character separately, so `"ΟΣ".toggle_case()` gives `οσ`.

Zeile keeps each selection around its result, even if its byte length changes. Use undo to recover the original spelling, since toggling twice can turn `ß` into `ss`. Case commands accept up to 32 KiB of selected text.

For a direct shortcut, bind `"space i u": "plugin_command:editing:case.upper"`. The host accepts up to 64 edits per batch. A wrap normally needs two per selection. The plugin refuses work that would exceed its limits and keeps the original text. Read `editor.line_ending(i)` when copying a line to preserve its exact separator.

## Make your own command

Create a project with `zeile init plugin stamp`. In `stamp/src/stamp.mr`, replace the starter with this plugin. It inserts a review marker at the cursor. The palette and status bar share the same action.

```morrow
import editor

pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(commands: ["mark": "Flag for review"], live: true)
}

pub pure fn init() -> editor.StateEnvelope {
    editor.StateEnvelope()
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
    editor.buffer_id, editor.cursor_byte, editor.propose_edit,
] {
    if let editor.Event::Action(a) = ev {
        if a.name == "mark" {
            let at = editor.cursor_byte()
            let _ = editor.propose_edit(editor.buffer_id(), at, at, "REVIEW: ")
        }
    }
    state
}

pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let flag = editor.UiNode(
        id: "flag", kind: editor.NodeKind::Button, text: "Flag for review",
        action: Some(editor.Action(name: "mark")),
    )
    editor.PluginView(
        title: "Review",
        panel: editor.UiDocument(roots: [0], nodes: [flag]),
        surfaces: [editor.Surface(slot: "status", node: flag)],
    )
}

test "the button and command agree" {
    let v = view(init())
    assert_eq(v.panel.nodes[0].action, v.surfaces[0].node.action)
    assert_eq(extensions().commands.get("mark"), Some("Flag for review"))
}
```

Check the requested permissions before you install the plugin. Run these commands from the directory that contains `stamp`.

```sh
zeile plugin check stamp/src/stamp.mr
zeile plugin test stamp/src/stamp.mr
zeile plugin install ./stamp
```

Open your configuration with `Space h c`. Add `"stamp"` to the existing `plugins` list. Keep your other entries. Save and review the prompt. Open a file and run **stamp · Flag for review** from the palette. The Helix command line also accepts `:run stamp:mark`.

To change the installed copy, right-click its status item or run `:plugin-source stamp`. Zeile looks for the node ID in the source and falls back to the view function. For a built-in plugin, you get a scratch copy. Save changes to the installed file and run `:reload-plugins`. If new code requests additional permissions, Zeile keeps running the approved version until you decide.

## Put the Task Board in your own workspace

Run `zeile plugin install ./examples/task_board` from the repository root or the extracted command-line archive. Add `"task_board"` to your plugins and approve it. Open a Markdown note with a line like `- [ ] Review the parser`. Run `:panel task_board` or choose **Open panel: task_board**.

The [Task Board source](../examples/task_board/src/task_board.mr) defines its own keys. From the note, run `:plugin-mode task_board` and press `s` to start the task, `x` to finish it or `n` to find the next open task. Press `Esc` to leave the mode. The [example guide](../examples/task_board/README.md) lists the filters and scan limits.

To use shorter commands, merge these entries into the `keybindings` map in your `editor.EditorConfig`. These examples use the Helix keymap.

```morrow
keybindings: [
    "space i b": "open_plugin_panel:task_board",
    "space i k": "plugin_mode:task_board",
    "space i x": "plugin_command:task_board:task.toggle",
],
```

Use `open_plugin_buffer:task_board` for a keyboard-driven split. Use `inspect_plugin:task_board` to open the source. The [Org plugin](../plugins/org_mode.mr) uses the same command and mode API. In an Org file, try `:plugin-mode org_mode` and press `t` on a heading.

## Choose where your plugin appears

| Goal | API |
| --- | --- |
| Add a palette entry | Map an action name to a label in `Extensions.commands`. |
| Define a mode | Set `mode` and `mode_keys`. Each key maps to one action. Unbound keys fall through to your keymap. |
| Bind keys everywhere | Set `keys`. See [Change keys and built-in commands](#change-keys-and-built-in-commands). |
| Change a built-in command | Set `advice`. See [Change keys and built-in commands](#change-keys-and-built-in-commands). |
| Follow edits | Map `enter`, `change`, `selection`, `save`, `pane` or `mode` to an action in `hooks`. |
| Add controls around the document | Set `live: true` and return `surfaces` from `view`. Use `status`, `toolbar`, `tab`, `breadcrumb`, `context`, `gutter` or `inline`. The last two take a zero-based source line. |
| Build a panel | Return an `editor.UiDocument` with `layout: "sidebar"` or `layout: "canvas"`. Child and root indices refer to its flat `nodes` list. |
| Replace a built-in screen | Choose the plugin in your own `config.mr`, for example `replacements: ["start": "dashboard"]`. |

Zeile evaluates the optional pure `extensions()` export when loading a plugin. Automatic hooks observe changes between frames, so several keystrokes may produce one change event. The action carries the event name in `text_arg` and source buffer ID in `int_arg`. A hook can update the plugin’s state. The broker refuses edits, navigation and background requests from hooks.

A replacement can target `start`, `git`, `agent`, `settings`, `file_picker`, `project_picker`, `buffer_picker`, `global_search`, `theme_picker`, `keymap_picker`, `outline`, `diagnostics`, `file_tree` or `wrapped`. You can also replace `git_status`, `org_mode`, `vault_graph`, `agent_studio`, `terminal_panel`, `forge_reviews` and `editing`. These names select plugin panels. Use `status_line`, `toolbar`, `tabs` or `breadcrumb` to [replace a bar](chrome.md). Replacing the terminal panel leaves the terminal session running. Replacing a tool leaves commands you bound explicitly to the original plugin intact. A missing, unapproved or failing replacement falls back to the built-in tool. A plugin can also [draw the popups](overrides.md#draw-a-popup), such as the completion list and the command palette. The Inspector, plugin manager and approval dialogs always stay Zeile's own, so you can recover your configuration.

## Change keys and built-in commands

A plugin can bind keys outside of a mode, and run one of its actions around a built-in command. Declare both in `extensions()`:

```morrow
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        commands: ["tidy": "Tidy up the line", "archive": "Move the line to the archive"],
        keys: ["g z": "tidy", "insert:C-j": "move_down"],
        advice: [
            editor.Advice(command: "delete_line", kind: editor.AdviceKind::Instead, action: "archive"),
        ],
    )
}
```

The value in `keys` is one of your own `commands`, or a command as in `keybindings`. A key counts in normal mode unless it starts with `insert:` or `select:`. Your keys lie over those of `config.mr` and of the plugins listed before yours. If one of them is wrong, Zeile uses none of them and tells the user why. `zeile plugin check` tells you before that.

`Before` and `After` run your action next to the command. `Instead` runs it in place of the command. If several plugins declare `Instead` for one command, the last one in the `plugins` list counts. The action gets the name of the command in `text_arg` and always 1 in `int_arg`, because Zeile has no repeat counts. It runs however the user starts the command: with a key, from the palette, on the `:` line or with a button.

Call `editor.call_original()` in an `Instead` action to run the built-in command as well. It runs once, after your function has returned and Zeile has made the edits it proposed. Put work that comes after the command into an `After` action, as in [this example](overrides.md#change-a-built-in-command). One undo takes back your edits and those of the command.

The action runs while the user waits for the key press, so it gets 50,000 units of fuel and 2 milliseconds. If it fails or takes longer, Zeile drops its edits and the built-in command runs as usual. Zeile also checks all writes of the action before it makes the first one. If one is not possible, it makes none of them and runs the built-in command. Zeile switches the advice of a plugin off after three failures within five seconds. In such an action you can request a timer or `zeile.compute`, but no other work.

The user approves the keys and commands when they approve the plugin. No plugin can take `Escape`, or change commands that save, undo, quit, type text or open the command palette. When the user presses `Escape`, its command runs without advice. `Ctrl+Alt+Escape` switches everything here off, and on again.

## Ask for text from a command

Add a prompt to a command in `extensions()`. Use the same action name on a button or a key to ask the same question.

```morrow
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        commands: ["ask": "Name bookmark"],
        prompts: ["ask": editor.TextPrompt(
            title: "Add bookmark", label: "Name", submit: "save",
        )],
    )
}
```

Choose **Name bookmark**. Enter a name and press Enter. Your `update` receives the `save` action with the name in `text_arg`. Leave out `submit` to receive `ask` instead. Zeile keeps `int_arg`, so a button can identify the row you selected. A nonempty `text_arg` skips the question.

In the Inspector, the input stays inside the draft preview. An installed plugin opens a dialog with its name in the title. Escape cancels. If the plugin reloads before you submit, Zeile discards the reply. The [terminal panel](../plugins/terminal_panel.mr) uses this API for its **Run** button.

## Compose a panel

You can move a row from one section to another without counting nodes. Return this document in the `panel` field of your plugin’s view. Handle `previous` and `next` in `update`.

```morrow
pure fn navigation() -> editor.UiDocument {
    editor.panel("sidebar", [
        editor.section("matches", "Search results", [
            editor.row("actions", [
                editor.button("prev", "Previous", editor.Action(name: "previous")),
                editor.button("next", "Next", editor.Action(name: "next")),
            ]),
        ]),
    ])
}
```

Wrap a single widget in `editor.leaf(node)`. Use `editor.group(parent, children)` for a grid, table or tabs. For a picker, pass a list of rows to `editor.list_panel("picker", rows)`. Give each widget a unique ID and keep it stable between renders.

### Build a tree of widgets

Zeile 1.2 embeds Morrow 1.5.0. You can give each `editor.UiTree` a widget and a list of child trees. The [Start Page](../plugins/zeile_start.mr) uses this pattern to group its shortcuts and theme choices.

```morrow
pure fn shortcuts() -> editor.UiDocument {
    let open = editor.UiTree(node: editor.UiNode(
        id: "open", kind: editor.NodeKind::Button, text: "Open file",
        action: Some(editor.Action(name: "open")),
    ))
    let files = editor.UiTree(
        node: editor.UiNode(id: "files", kind: editor.NodeKind::Section, text: "Files"),
        children: [open],
    )
    editor.tree_panel("sidebar", [files])
}
```

Return `shortcuts()` in your view’s `panel` field and handle the `open` action in `update`. Put children on the tree. `tree_panel` assigns the widget indices, so it replaces any `UiNode.children` you set by hand. It sends Zeile the same flat document as `editor.panel`. Both support up to 32 levels. Keep using `editor.panel` if your plugin also targets Zeile 1.0.0.

## Build native controls and edit safely

A canvas gives a root `Header` a page title, a `HeroCard` a prominent position and a row of `Metric` nodes individual cards. [Wrapped](../plugins/wrapped.mr) uses the same controls. Use `Grid` for responsive columns, `Tabs` and `Tab` to switch views, and `Table` with `TableRow` to align cells. A `Toggle` sends its action when pressed. A `TextInput` sends its text in `text_arg` on Enter. A `Slider` sends a stepped value in `int_arg`. Use `Progress` for a running job. Give nodes stable IDs so fields keep user input between renders.

Read the primary cursor with `editor.cursor_byte()`. Decode `editor.selections_json()` as `editor.SelectionsInfo`. Send an `editor.EditBatch` with `editor.apply_edits(batch.to_json())` to make several edits in one undo step. Edit offsets refer to the original UTF-8 bytes. Selection offsets refer to the result. Zeile checks the revision, range boundaries and overlaps before committing.

Read `editor.workspace_json()` as `editor.WorkspaceLayout` to find open buffers and panes. Use `split_pane("vertical", -1)` to split the current view, `show_buffer(id)` to show another open buffer and `focus_pane(id)` to return.

`editor.workspace()` and `editor.selections()` return typed results. Use `editor.edit(batch)` and `editor.select(change)` to send records directly. For a directory listing, try `editor.directory("src").unwrap_or([])`. Declare `uses [editor.list_dir]` and mock `editor.list_dir` in tests. These helpers handle the JSON conversion. The underlying host calls still determine which permissions Zeile requests.

The [public API](../plugins/editor.mr) defines the supported controls, records and host calls. The [editing tests](../crates/zeile-plugin-host/tests/live_editing.rs) include a complete plugin that wraps selections and arranges panes. Adding a new native drawing primitive or host operation still requires Rust.
