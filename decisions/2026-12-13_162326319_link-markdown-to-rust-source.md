+++
schema_version = 1
id = "01M9R3EQBFZ5KMYZ9W1BFHM09E"
title = "Link Markdown to Rust source"
date = "2026-12-13"
status = "accepted"
tags = ["markdown", "editing", "rust"]
related_to = ["01M9DCQ5KC3D19PFQQGNHTH5F4"]
+++

## Decision

Render a standalone `![[src/lib.rs#function]]` in rich Markdown as a read-only view of a Rust function. Open the source in a split for editing.

## Why

A pasted example can drift from the code. A link keeps the note portable and leaves the Rust file in charge of edits and undo.

## Consequences

- Paths start at the workspace root. The preview uses an open buffer first and marks unsaved edits.
- A background worker resolves the function. Zeile drops replies when the note or source changes.
- A missing or ambiguous name shows an error. Renaming a function may require updating its links.
