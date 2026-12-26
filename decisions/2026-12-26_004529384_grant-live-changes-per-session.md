+++
schema_version = 1
id = "01MAQWYMD8ZW0QKZ7325RNG4EW"
title = "Grant live changes per session"
date = "2026-12-26"
status = "proposed"
tags = ["morrow", "plugins", "agents", "architecture"]
related_to = ["01M9R9BZ64MCC250JBQ9AVAX4X", "01M9RW4CFV17ZC8S5KXW1G9W8P", "01M9TKMNHFE6ARJTECWP8R2045"]
+++

## Decision

Let a person allow one client to change the running editor for one session, with a scope, instead of reviewing each version of a live module. Every client uses the same local path: the Ask field, the terminal prompt and agents.

## Why

An agent improves a panel in many small steps. A review for each step would stop the person's work, and a restart would lose it.

## Consequences

- Live modules run in the same sandbox as plugins. What lies outside the scope still asks, and managing agents or plugins is always refused.
- A live change goes away with the session. Keeping one goes through the normal install and approval.
- A failing version returns to the last good one. The person can undo, pause or end everything at any time.
- The connection is a local socket for the same user. There is no network access and no native code reload.
