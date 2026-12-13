# Program Zeile with Morrow

Turn a Markdown checklist into a board, make a command that edits all your selections, or replace a tool you use every day. You can do all three in Morrow. Zeile supplies the native controls, document history and permission prompts.

**Use a build from `main` for this guide.** The [v0.8.0 plugin guide](https://zeile.nheer.com/docs/#plugins) covers the earlier API in the published download.

## Try a plugin without installing it

Build from the repository root. The [build guide](https://zeile.nheer.com/docs/#source) lists platform dependencies.

```sh
cargo build --locked --release -p zeile-app
export PATH="$PWD/target/release:$PATH"
zeile --scene board
```

Choose **Mark done**. The card moves to **Done**. Press `Esc` and look at the first checkbox in the Markdown source. Press `u` in the default Helix keymap to undo the change. The board and the file share one undo history. This scene uses an in-memory note and grants the bundled example permission only in the demo.

[![Zeile showing the three columns of a Morrow task board](../site/public/assets/morrow/board.webp)](../examples/task_board/src/task_board.mr)

Open the command palette with `Space p` and choose **New Morrow plugin from template**. In the Inspector, click **Record line count**. Rename the button in the source and watch the preview change. The count survives a compatible edit. A compiler error leaves the previous preview visible with an **Older version** label.

The preview runs `init`, `update` and `view` in a sandbox. Its only document is the draft, named `draft.mr`. The workspace, Git, agent and terminal data are empty. Buttons can change private state. Zeile lists proposed edits and other effects without applying them. The preview keeps commands and status items inside the Inspector. It doesn't install the plugin or grant permissions.

![The Morrow draft and its working preview](../site/public/assets/morrow/preview.webp)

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

Run `zeile plugin install ./examples/task_board` from the repository root. Add `"task_board"` to your plugins and approve it. Open a Markdown note with a line like `- [ ] Review the parser`. Run `:panel task_board` or choose **task_board · Open panel**.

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
| Follow edits | Map `enter`, `change`, `selection`, `save`, `pane` or `mode` to an action in `hooks`. |
| Add controls around the document | Set `live: true` and return `surfaces` from `view`. Use `status`, `toolbar`, `tab`, `context`, `gutter` or `inline`. The last two take a zero-based source line. |
| Build a panel | Return an `editor.UiDocument` with `layout: "sidebar"` or `layout: "canvas"`. Child and root indices refer to its flat `nodes` list. |
| Replace a built-in screen | Choose the plugin in your own `config.mr`, for example `replacements: ["start": "dashboard"]`. |

Zeile evaluates the optional pure `extensions()` export when loading a plugin. Automatic hooks observe changes between frames, so several keystrokes may produce one change event. The action carries the event name in `text_arg` and source buffer ID in `int_arg`. A hook can update the plugin’s state. The broker refuses edits, navigation and background requests from hooks.

A replacement can target `start`, `git`, `agent`, `settings`, `file_picker`, `project_picker`, `buffer_picker`, `global_search`, `theme_picker`, `keymap_picker`, `outline`, `diagnostics`, `file_tree` or `wrapped`. A missing, unapproved or failing replacement falls back to the built-in tool. The command palette, Inspector, plugin manager and approval dialogs remain available to recover your configuration.

## Build native controls and edit safely

Use `Grid` for responsive columns, `Tabs` and `Tab` to switch views, and `Table` with `TableRow` to align cells. A `Toggle` sends its action when pressed. A `TextInput` sends its text in `text_arg` on Enter. A `Slider` sends a stepped value in `int_arg`. Use `Progress` for a running job. Give nodes stable IDs so fields keep user input between renders.

Read the primary cursor with `editor.cursor_byte()`. Decode `editor.selections_json()` as `editor.SelectionsInfo`. Send an `editor.EditBatch` with `editor.apply_edits(batch.to_json())` to make several edits in one undo step. Edit offsets refer to the original UTF-8 bytes. Selection offsets refer to the result. Zeile checks the revision, range boundaries and overlaps before committing.

Read `editor.workspace_json()` as `editor.WorkspaceLayout` to find open buffers and panes. Use `split_pane("vertical", -1)` to split the current view, `show_buffer(id)` to show another open buffer and `focus_pane(id)` to return.

The [public API](../plugins/editor.mr) defines the supported controls, records and host calls. The [editing tests](../crates/zeile-plugin-host/tests/live_editing.rs) include a complete plugin that wraps selections and arranges panes. Adding a new native drawing primitive or host operation still requires Rust.
