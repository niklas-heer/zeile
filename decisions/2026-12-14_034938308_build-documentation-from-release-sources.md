+++
schema_version = 1
id = "01M9SAQ6C46FMH1G0GV1JPT27V"
title = "Build documentation from release sources"
date = "2026-12-14"
status = "accepted"
tags = ["docs", "release"]
+++

## Decision

Generate the website from the editor interface, permission table, preset keymaps and Markdown guides. Give each release its own URLs and local search index. Read earlier manuals and guides as data from Git tags.

## Why

Readers need the shortcuts and permissions for the version they installed. The compiler and editor already know what each preset binds and which calls a helper can reach.

## Consequences

- The website build needs Node, the Rust toolchain and a checkout with release tags.
- Old releases retain their original instructions. Archived pages share the current navigation and search code.
- Cloudflare serves static files. Searching and changing tutorial examples sends no query or source text to a service.
