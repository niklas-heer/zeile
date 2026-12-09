+++
schema_version = 1
id = "01M9DCQ5KABG8V95VJPMDPD0J7"
title = "Use Morrow for plugins and typed config"
date = "2026-12-09"
status = "accepted"
tags = ["plugins", "morrow", "architecture"]
+++

## Decision

Embed Morrow for user configuration (pure config.mr) and sandboxed editor plugins using transactional write externs and stepped async work exports.

## Why

Morrow gives static typing, zero GC pauses, hard fuel and memory caps, mid-run cancellation, offline replay, and static capability graphs (export_reaches) without needing language changes for v0.1.

## Consequences

- Buffer mutations enter through transactional extern functions so export_reaches stays truthful and failed runs roll back cleanly.
- Plugin state uses versioned JSON StateEnvelope records so morrow bindgen and hot-reload migration work without user-defined generics.
- Plugins describe either Magit-style generated text buffers or flat-arena UI panels instead of recursive UI trees or escaping closures.
