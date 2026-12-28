+++
schema_version = 1
id = "01MAX4BGBK2XNJW24C6BQ7F658"
title = "Every yank reaches the system clipboard"
date = "2026-12-28"
status = "proposed"
tags = ["editing", "clipboard"]
+++

## Decision

Zeile keeps one clipboard with the desktop. Every yank, cut and delete goes to it, and every paste reads it, in all six keymaps.

## Why

Copying in Zeile and pasting in another app failed, and Cmd+V pasted old text from the editor's own register. Vim's `+` register would keep the two apart, but people first have to know it. One rule is easier to predict than a rule per keymap.

## Consequences

- Copy and paste work between Zeile and other apps, also with `y` and `p`.
- Deleting text replaces what was on the clipboard, like Vim with `clipboard=unnamedplus`.
- The editor core stays free of the desktop: it reports what was copied and asks the host for a paste.
- Zeile still keeps its own register, for linewise pastes and for systems without a clipboard.
