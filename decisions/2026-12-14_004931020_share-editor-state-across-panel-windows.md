+++
schema_version = 1
id = "01M9S0DCCCBPFD3309JYPZNXYQ"
title = "Share editor state across panel windows"
date = "2026-12-14"
status = "accepted"
tags = ["plugins", "rune"]
+++

## Decision

Use Rune shared windows for detachable Morrow panels. Keep one controller and separate input state for each window.

## Why

A detached panel needs the same live document, plugin instance and approval state as its docked view. Starting another editor would give it a different undo history.

## Consequences

- Closing a panel window returns the tool to its dock.
- Trusted prompts suspend detached controls. Changing projects closes the windows.
- Up to four configured panels can detach. Their geometry and focus stay local to the session.
