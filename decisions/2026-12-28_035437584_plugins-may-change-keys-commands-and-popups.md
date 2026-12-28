+++
schema_version = 1
id = "01MAXCJCMGKS7ZNQ7KM9PQ535J"
title = "Plugins may change keys, commands and popups"
date = "2026-12-28"
status = "accepted"
tags = ["plugins", "keymap", "safety"]
+++

## Decision

A plugin or a live session may bind keys everywhere, run code before, after or instead of a built-in command, and draw popups such as completion and the command palette. The person agrees once to each key and command by name. Save, undo, redo, quit, Escape, plain typing, plugin management and the pause key cannot be taken.

## Why

Changing how the editor works while it runs is what people love about Emacs. In Emacs one bad change can also leave you without a working editor. A short list of fixed commands and a pause key always bring you back.

## Consequences

- A plugin that takes one more key or command asks again.
- An override that fails or takes more than 2 ms is dropped, and the built-in command runs in the same key press.
- Zeile keeps the text field, the filter and the effect of a choice in every popup. A plugin only draws it.
- config.mr belongs to the person and may bind any key without a question.
