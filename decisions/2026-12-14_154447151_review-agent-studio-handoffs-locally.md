+++
schema_version = 1
id = "01M9TKMNHFE6ARJTECWP8R2045"
title = "Review Agent Studio handoffs locally"
date = "2026-12-14"
status = "accepted"
tags = ["agents", "morrow"]
+++

## Decision

Keep cross-thread reads and Morrow results local until the user adds them to a draft and sends it.

## Why

One window can contain agents from unrelated projects. A reply that asks to read another thread must not silently acquire its contents.

## Consequences

- A suggested command needs user action. A handoff opens a draft for review in the destination thread.
- Saved functions can transform input but cannot call editor functions. Generated panels open in the existing sandbox.
- Usage exports include provider totals and timing. They omit prompts, local identifiers and model names.
