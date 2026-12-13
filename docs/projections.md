# Give a text file its own interface

Run `zeile --scene pulse` in Zeile 0.10.0. Click Monday on the first card, then choose **Show source**. The first digit changed from `1` to `0`. Press `u` in the Helix keymap to undo it. The entire tracker lives in [one Morrow file](../examples/pulse/src/pulse.mr).

```text
week 14 – 20 December
track 1110100  Morning pages
track 0110000  Practice piano
```

The same technique works for a test matrix, a build log or a file format you invent. Pick the lines that benefit from a different view. The rest keep their usual editing behavior.

## Register a file type

Return a language from your plugin’s pure `extensions()` export. Give the type a name and a list of file suffixes without dots. The optional formatter names a command in the same declaration.

```morrow
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        language: Some(editor.Language(
            name: "Pulse", extensions: ["pulse"], formatter: "format",
        )),
        commands: ["format": "Format weekly tracker"],
    )
}
```

Zeile matches suffixes without regard to ASCII case. If several approved plugins claim one, the first plugin in alphabetical order wins. Its palette commands and mode apply to matching files. The status line shows the language name. **Format buffer** sends the named action to `update`. Opening or displaying a file never invokes that action.

A language declaration provides custom styling, native widgets and a formatting command. It adds no parser or language server. You can also add a view to an existing language. Set `live: true` without a language declaration and decide in `view` which documents to handle.

## Draw over the current revision

Return `source: Some(editor.project(marks, blocks))` from `view`. The helper records the active buffer ID and revision. Declare `editor.buffer_id` and `editor.buffer_revision` in the function’s `uses` list, along with the functions you call to read the text.

- An `editor.Highlight` names a zero-based line. Its `editor.Span` values use UTF-8 byte offsets from the start of that line. The end is exclusive. Zeile ignores spans that cut through a character.
- An `editor.SourceBlock` covers whole lines from `first` through `last`, inclusive. Give it a stable ID and a sidebar document. That document can contain buttons, text fields, grids and [drawings](drawing.md).
- Emit blocks in source order without overlaps. If two views overlap, the earliest starting block wins. A tie favors the longer block. For identical ranges, a fold takes priority, then the plugin, then the built-in Markdown view. Zeile drops stale views when the document changes.

Here is a block for a one-line checklist item. Pass the original line to the action so that `update` can verify it before editing.

```morrow
pure fn item(line: Int, original: String) -> editor.SourceBlock {
    let button = editor.UiNode(
        id: "done", kind: editor.NodeKind::Button, text: "Mark done",
        action: Some(editor.Action(name: "check", int_arg: line, text_arg: original)),
    )
    editor.SourceBlock(
        id: "task-" + line.to_string(), first: line, last: line,
        panel: editor.list_panel("sidebar", [button]),
    )
}
```

In `update`, read the line again. If it still matches, use `editor.line_start_byte` and `editor.propose_edit` to replace the marker. For several changes, use [one revision-checked edit batch](programming.md#edit-all-selections-in-one-step). All writes need the usual approval.

## Keep the text accessible

Choose **Edit source** on a block or move a cursor into it. Any selection touching those lines reveals the original text. Move away to see the block again. Use **Show source** for the whole file. In Markdown and Org, use the existing projection switch. Source views follow the active document. Only the focused pane accepts widget actions.

Keep views small. A plugin can return up to 128 blocks and 4,096 widgets across those blocks. Highlighting allows 4,096 entries, 256 ordered spans per entry and 16,384 spans overall. The normal Morrow execution budget also applies. The [Pulse guide](../examples/pulse/) explains how its example limits work on longer files.
