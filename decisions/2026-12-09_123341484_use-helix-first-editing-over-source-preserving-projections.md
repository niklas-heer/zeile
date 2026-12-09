+++
schema_version = 1
id = "01M9DCQ5KC3D19PFQQGNHTH5F4"
title = "Use Helix-first editing over source-preserving projections"
date = "2026-12-09"
status = "accepted"
tags = ["editing", "markdown", "ux"]
+++

## Decision

Adopt Helix-style selection-first multi-cursor editing over a rope-backed TextDocument where Code and rich Markdown are projections of the same source bytes.

## Why

Selection-first commands fit multi-cursor editing and generated plugin buffers naturally, while keeping raw source bytes as truth prevents Markdown reformatting bugs and lets two panes view one file as prose and source simultaneously.

## Consequences

- Internal positions use UTF-8 byte offset newtypes; UTF-16 conversion happens only at the LSP boundary.
- Commands stay decoupled from keybindings so a Vim keymap and operator layer can be added in v0.2.
- Projection correctness across concealment, wrapping, and islands requires dedicated property tests from M0.
