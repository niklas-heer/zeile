+++
schema_version = 1
id = "01M9TN5R9BVM1Y103B0PRQ49K5"
title = "Bind follow-ups to their thread"
date = "2026-12-14"
status = "accepted"
tags = ["agents"]
+++

## Decision

Keep one queued message in memory per Agent Studio thread. Send it only after the current turn succeeds with the original provider, executable setting, model and permission mode still selected.

## Why

People switch projects and write drafts while agents work. Reading the active composer at delivery time could send the wrong message or use broader permissions.

## Consequences

- A queued message keeps its own text and attachment copies. Switching threads leaves it in place.
- Stopping a run, a failure or a change to the checked settings pauses delivery for review.
- Quitting Zeile discards queued messages along with unsent drafts.
