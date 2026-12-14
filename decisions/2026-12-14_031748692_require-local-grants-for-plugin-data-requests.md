+++
schema_version = 1
id = "01M9S8WXGM7SB9M190ADVEEM6H"
title = "Require local grants for plugin data requests"
date = "2026-12-14"
status = "accepted"
tags = ["plugins", "morrow"]
+++

## Decision

Check each file read or HTTPS GET against both the approved Morrow externs and a per-plugin list in data-access.toml beside the user config. Deliver bounded replies and timer ticks as read-only WorkDone events tied to the originating plugin build and source revision.

## Why

Approving a plugin function does not tell Zeile which files or destinations the user intends to share. A project and a shared environment must never be able to grant themselves access.

## Consequences

- Users list allowed paths and URLs locally. Importing a profile carries no access grants.
- Workers limit response size and concurrency. The editor discards stale replies and callbacks can only change private state.
