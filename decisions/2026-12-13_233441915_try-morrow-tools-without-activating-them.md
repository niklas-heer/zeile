+++
schema_version = 1
id = "01M9RW4CFV17ZC8S5KXW1G9W8P"
title = "Try Morrow tools without activating them"
date = "2026-12-13"
status = "accepted"
tags = ["morrow", "plugins", "architecture"]
related_to = ["01M9R9BZ64MCC250JBQ9AVAX4X", "01M9R5V2KAEF73DDEB675TW8DZ"]
+++

## Decision

Use Zeile’s panel, canvas and picker controls for draft trials. Route their actions only to a private preview session. Keep installation, permissions and recovery under host control.

## Why

Trying a switcher requires real interaction. A draft can name a button after any editor command, so the name alone must never route the click to an installed tool.

## Consequences

- The preview shows proposed effects and discards them. Its checkpoints stay in memory.
- Pure expressions can call shared helpers. The evaluator refuses any path to an editor extern.
- Plugin controls can lead to their source. Native screens offer replacement templates or settings.
