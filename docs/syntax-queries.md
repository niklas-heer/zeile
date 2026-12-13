# Query the syntax tree from Morrow

Run `zeile --scene syntax` from a build of `main`. Choose **Grow to the enclosing node** to expand the selection in the sample Rust file. Choose **Select the enclosing function** to take the whole function.

A Zeile plugin can ask about the syntax tree of the open file. It can find the node under a selection, what encloses it, and its children, descendants and siblings, each with exact byte ranges. Zeile answers from the tree it already keeps for syntax highlighting, so asking never parses the file again. Morrow is Zeile's plugin language, and the calls live in the [editor interface](../plugins/editor.mr).

Read the [programming guide](programming.md) first if you have not written a plugin yet. The [motions guide](motions.md) explains selections and byte offsets, which this guide uses throughout. The [Syntax Select example](../examples/syntax_select/) is a complete plugin built on these calls.

## Ask a question

Build an `editor.SyntaxQuery` and pass it to `editor.syntax_node`, `editor.syntax_nodes` or `editor.syntax`. This command grows the primary selection to the next larger node:

```morrow
import editor

pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(commands: ["grow": "Grow to the enclosing node"])
}

pub pure fn init() -> editor.StateEnvelope {
    editor.StateEnvelope()
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
    editor.selections_json, editor.set_selections, editor.set_status, editor.syntax_query,
] {
    let editor.Event::Action(a) = ev else {
        return state
    }
    let Ok(info) = editor.selections() else {
        return state
    }
    let sel = info.ranges[info.primary]
    let query = editor.SyntaxQuery(
        op: "enclosing",
        start_byte: sel.start,
        end_byte: sel.end,
        revision: info.revision,
    )
    match editor.syntax_node(query) {
        Ok(Some(node)) => {
            let _ = editor.select(editor.SelectionChange(
                buffer_id: info.buffer_id,
                ranges: [editor.node_selection(node)],
            ))
            let _ = editor.set_status(node.kind)
        },
        Ok(None) => { let _ = editor.set_status("Already at the whole file") },
        Err(why) => { let _ = editor.set_status(why) },
    }
    state
}

pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "Grow")
}
```

Every query starts from an anchor: the smallest node that covers `[start_byte, end_byte)`. Leave `end_byte` at `-1` to ask about an empty range at `start_byte`. The `op` field then says what to list, relative to the anchor.

Pass the `revision` you read the selections at. If the text changed since, Zeile answers `stale` instead of acting on old offsets.

## Operations

| `op` | Lists |
| --- | --- |
| `node` | The anchor. With `kinds`, the nearest node of those kinds that contains it. |
| `enclosing` | The smallest node that contains the range and is larger than it. With `kinds`, the smallest such node of those kinds. Use it to grow a selection. |
| `parent` | The anchor's parent. With `kinds`, its nearest ancestor of those kinds. |
| `ancestors` | Every ancestor of the anchor, innermost first, up to the root. |
| `children` | The anchor's children, in source order. |
| `descendants` | Everything below the anchor in source order. `max_depth` limits how many levels down it goes; `0` means all of them. |
| `siblings` | The children of the anchor's parent, the anchor included. |
| `next_sibling` | The nearest sibling after the anchor. With `kinds`, the nearest one of those kinds. |
| `prev_sibling` | The nearest sibling before the anchor. With `kinds`, the nearest one of those kinds. |

Other fields of `SyntaxQuery`:

- `kinds` keeps only nodes of these kinds, such as `["function_item"]`. Kinds come from the language's Tree-sitter grammar. Empty keeps every kind.
- `named_only` (default `true`) skips anonymous nodes: punctuation, brackets and keywords. Set it to `false` to see them too.
- `limit` caps how many nodes come back. `0` means 64, and the most is 256.
- `with_text` attaches the source text of each node, up to 256 bytes.

## The answer

`editor.syntax` returns an `editor.SyntaxQueryResult`. `editor.syntax_nodes` returns just its `nodes`, and `editor.syntax_node` returns the first of them. Both turn every status other than `ok` into an `Err` that starts with the status, such as `"stale: ..."`.

| `status` | Meaning |
| --- | --- |
| `ok` | Answered from a tree that matches the text. `nodes` can still be empty, for example when the root has no parent. |
| `no_tree` | The file has no Tree-sitter grammar, or no file is open. |
| `stale` | The tree trails the text, or the query named another revision. Ask again on the next command. The tree catches up within milliseconds of an edit. |
| `invalid` | The query was malformed: an unknown `op`, a negative or reversed range, a range past the end of the file, or too many `kinds`. `error` says which. |
| `budget` | The run already asked 64 questions. |

The result also carries `buffer_id`, `revision`, `language` (such as `"rust"`), the `anchor` node, and `truncated`, which is `true` when more nodes matched than `limit` allowed.

Each `editor.SyntaxNode` has:

- `kind`, such as `"call_expression"`, and `named`.
- `field`: the node's role in its parent, such as `"name"`, `"body"` or `"arguments"`, or `""`.
- `start_byte` and `end_byte`: UTF-8 byte offsets, ready for `editor.forward` or `editor.node_selection`.
- `start_line`, `start_col`, `end_line` and `end_col`: zero-based. Columns count bytes, and lines follow the file's own line breaks, like `editor.line_text`.
- `depth`: `0` for the root.
- `index`: the node's position among its parent's children, and `child_count`: how many children it has. Both count only named nodes when the query was `named_only`. `index` is `-1` for the root.
- `has_error`: the node is or contains a syntax error.
- `text` and `text_truncated` when the query set `with_text`.

## Languages

Syntax queries work in files that Zeile parses with Tree-sitter: Rust, Python, JavaScript, Go, C, Bash, JSON and TOML. Markdown, Org, Morrow and plain text answer `no_tree`. A plugin that serves several languages can list the kinds of each in one `kinds` filter, as the example does for functions.

## Permissions

`editor.syntax_query` belongs to the **Read the open file** permission, the same one as `editor.line_text`. The tree only describes text the plugin could already read. When you install a plugin that uses it, the permission prompt lists "read the syntax tree of the open file". A plugin approved before it started using syntax queries asks again.

Queries are read-only. They work in `view`, `update` and hooks, and they never change the buffer or the selections.

## Limits

Zeile keeps each query cheap and bounded:

- A query sees only the file the plugin run describes. It never reaches another open file.
- One run may ask 64 questions. The 65th answers `budget`. The count starts again on the next run.
- One answer lists at most 256 nodes and visits at most 20,000 tree nodes. A walk that runs out sets `truncated`.
- A query's JSON may be at most 4 KiB, with at most 16 `kinds` of up to 64 bytes each.

## How it stays fast

Zeile parses each file once, on a background worker, and updates the tree incrementally after every edit. After each parse the worker shares the new tree. Sharing copies a pointer, not the tree.

A plugin run takes no tree until it asks its first question. The first question pins the latest tree for the rest of that run, so all of a run's answers describe the same text. If that tree is older than the text the run sees, Zeile answers `stale` rather than parse on the spot. Nothing here runs on every frame, and a plugin that never asks pays nothing.

## Test a plugin

`zeile plugin test` runs a plugin's `test` blocks with every editor call mocked. Mock `editor.syntax_query` with the JSON Zeile would send. Building it from the records keeps every field present, which `parse_json` needs:

```morrow
pure fn answer(nodes: List<editor.SyntaxNode>) -> String {
    editor.SyntaxQueryResult(
        status: "ok", error: "", buffer_id: 3, revision: 7, language: "rust",
        anchor: None, nodes: nodes, truncated: false,
    ).to_json()
}

test "grow asks for the enclosing node" {
    mock editor.syntax_query = |json| {
        assert(json.contains("\"op\":\"enclosing\""))
        answer([])
    }
    // ...
}
```

The [Syntax Select example](../examples/syntax_select/src/syntax_select.mr) has complete tests for grow, sibling steps, empty answers and a stale tree.
