+++
schema_version = 1
id = "01M9RW4CG8XP19ZE71JYE2DKK2"
title = "Keep environment bundles separate from local authority"
date = "2026-12-13"
status = "accepted"
tags = ["morrow", "plugins", "architecture"]
related_to = ["01M9R9BZ64MCC250JBQ9AVAX4X"]
+++

## Decision

Share a fixed set of Morrow sources. Launch them under a Zeile profile with its own config and data roots. Keep language server commands in the local languages.toml file outside the bundle.

## Why

Trying a setup should leave the user’s files intact. Importing a package must never select an executable or grant permission to a plugin.

## Consequences

- Each profile can keep its own plugin approvals, sessions and statistics. The shell and development tools retain the normal home directory.
- Switching the default setup takes a backup. Rollback restores the previous sources and approvals.
- A person who wants a custom language server supplies its executable locally.
