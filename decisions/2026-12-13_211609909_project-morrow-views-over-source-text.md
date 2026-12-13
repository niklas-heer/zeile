+++
schema_version = 1
id = "01M9RM6Q9N7SZBC7HSAHHZNT94"
title = "Project Morrow views over source text"
date = "2026-12-13"
status = "accepted"
tags = ["morrow", "editing", "architecture"]
related_to = ["01M9R9BZ64MCC250JBQ9AVAX4X", "01M9DCQ5KC3D19PFQQGNHTH5F4"]
+++

## Decision

Let approved Morrow plugins describe highlighting and interactive blocks for an exact buffer revision. Keep the document, selections and undo history in the editor.

## Why

A weekly tracker or a new file format can have a native interface while its text stays readable and editable in any editor.

## Consequences

- Moving a selection into a block reveals the original lines. Raw view hides all plugin blocks.
- The host discards stale views. Clicking a control requests a normal editor transaction.
- The first approved language provider in plugin name order handles a file suffix. Only an explicit formatting request invokes its formatter.
