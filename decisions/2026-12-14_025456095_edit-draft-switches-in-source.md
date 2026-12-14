+++
schema_version = 1
id = "01M9S7K12ZEKJRQ6QC2RKKTSF1"
title = "Edit draft switches in source"
date = "2026-12-14"
status = "accepted"
tags = ["plugins", "morrow", "inspector"]
+++

## Decision

Use the Morrow compiler’s source ranges to turn each annotated Boolean literal into an undoable edit in the open draft.

## Why

The editor, preview and installed copy should agree on the value. Keeping a separate list of preferences would make it easy to lose a choice when sharing a plugin.

## Consequences

- Plugin authors can add a switch with a doc comment. See the [workshop guide](../docs/workshop.md#add-a-switch-to-your-draft).
- Zeile ignores a click if the draft or revision has changed since the check.
- Computed values and imported constants need a manual edit.
