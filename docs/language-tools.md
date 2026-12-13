# Add completions, diagnostics and symbols to a file type

A Morrow plugin can teach Zeile about a file format: which words to complete, which lines are wrong, and where the sections are. Zeile shows those results in its usual places. Completions open in the completion menu. Diagnostics appear inline, in the scrollbar ruler and in the status line count. The next and previous diagnostic commands jump to them. Symbols fill the breadcrumb, the `@` symbol search in the palette and the outline panel.

The [packing list example](../examples/language_tools/) does all three in about 120 lines. Open [trip.pack](../examples/language_tools/trip.pack) with the plugin installed to see two errors, two sections and item names you can complete.

## Return language tools from `view`

Set `language_tools` on the `editor.PluginView` your `view` export returns. The `editor.language_tools` helper stamps the result with the active buffer ID and revision, so declare `editor.buffer_id` and `editor.buffer_revision` in the function's `uses` list. Add the functions you call to read the text, such as `editor.line_count` and `editor.line_text`.

```morrow
pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [
    editor.buffer_id, editor.buffer_revision, editor.line_count, editor.line_text,
] {
    let words = [editor.CompletionItem(label: "item", insert: "item 1 ", kind: "keyword")]
    let problems = [editor.SourceDiagnostic(line: 3, message: "Unknown keyword", start: 0, end: 4)]
    let sections = [editor.SymbolInfo(name: "Clothes", kind: "heading", line: 0, depth: 0)]
    editor.PluginView(language_tools: Some(editor.language_tools(words, problems, sections)))
}
```

Zeile runs `view` again after every change to the document, so compute the results from the current text each time. A plugin needs no new permissions for this. It only reads the document.

## Choose which files a plugin serves

Language tools follow the same rules as [source views](projections.md). A plugin that declares an `editor.Language` in `extensions()` serves the files with its suffixes. A plugin with `live: true` and no language declaration serves every document, so check the file yourself in `view` and return `None` for files you do not handle. Zeile asks nothing of a plugin the user has not approved.

## Completions

An `editor.CompletionItem` has a `label`, plus optional `insert`, `detail` and `kind` fields.

- When the user triggers completion, Zeile reads the identifier before the caret: letters, digits and underscores. It keeps the items whose label starts with that identifier, ignoring ASCII case.
- Choosing an item replaces the identifier with `insert`, or with `label` when `insert` is empty. The change is one undo step.
- `detail` is a short description shown beside the label. `kind` is a lowercase tag such as `keyword`, `function` or `variable`.
- If no plugin item matches, the language server answers instead, when one runs for the file.

## Diagnostics

An `editor.SourceDiagnostic` names a zero-based `line` and a `message`.

- `start` and `end` are UTF-8 byte offsets within the line. `end` is exclusive. The defaults, `0` and `-1`, cover the whole line. Zeile moves an offset that cuts through a character to the nearest character boundary.
- `severity` is `"error"` (the default), `"warning"`, `"info"` or `"hint"`.
- Zeile prefixes each message with the plugin name, as in `language_tools · Unknown keyword`. Plugin diagnostics sit beside language server diagnostics. Neither replaces the other.

## Symbols

Return `editor.SymbolInfo` values with a `name`, a lowercase `kind`, a zero-based `line` and a nesting `depth` (`0` for top level). List them in document order. When Zeile has its own symbols for the file, for example from Tree-sitter in a Rust file, it uses those and ignores the plugin's. If several plugins serve one document, the first plugin in alphabetical order that returns symbols wins.

## When results apply

Results belong to one buffer revision. Zeile shows them only while the active document is still at that revision. As soon as the text changes, Zeile drops them and waits for the plugin's next `view`. Results also disappear when the user switches to another document, unloads or disables the plugin, or when `view` fails.

## Limits

One view can return up to 512 completions, 1,024 diagnostics and 4,096 symbols. Labels are at most 128 bytes, inserted text 1,024 bytes, details 256 bytes and messages 1,024 bytes. Symbol names are at most 256 bytes and nest at most 32 levels deep. Zeile rejects a view that breaks these limits and reports the error like any other plugin failure. The normal Morrow execution budget also applies, so the example only reads the first 400 lines.
