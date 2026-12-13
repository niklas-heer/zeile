# Language tools

This plugin turns a packing list into a small language with completions, error checking and an outline. A list has three kinds of lines:

```text
# Clothes
item 3 shirts
note pack the adapter last
```

A `#` line starts a section. An `item` line needs a positive count and a name. A `note` line holds any text.

## What you get

- **Completions.** Trigger completion to get `item` and `note`, plus every item name already on the list. Type `ra` on a new item line and choose `rain jacket`.
- **Diagnostics.** Unknown keywords, missing counts and missing names are errors. A count of zero is a warning. They show inline, in the scrollbar ruler and in the status line.
- **Symbols.** Each section appears in the breadcrumb, in the palette's `@` symbol search and in the outline panel.

## Use it in your project

From the Zeile checkout, build a portable copy and install it.

```sh
zeile plugin pack examples/language_tools --out language_tools.zeile-bundle.json
zeile plugin install ./language_tools.zeile-bundle.json
```

Add `"language_tools"` to the `plugins` list in your `config.mr` and approve the plugin. Open [trip.pack](trip.pack). Line 4 misspells `item`, and line 8 has a word where the count belongs.

The plugin only reads the open file. It looks at the first 400 lines and skips lines longer than 512 bytes.

Read [the Morrow source](src/language_tools.mr) or [the language tools guide](../../docs/language-tools.md).
