+++
schema_version = 1
id = "01M9TARJEVJS1XW4H7TWFMM07M"
title = "Keep agent setup local"
date = "2026-12-14"
status = "accepted"
tags = ["agents", "storage"]
+++

## Decision

Store trusted executable paths and project discovery preferences in the local Agent Studio database. Store settlement separately from the outcome of each turn.

## Why

Users need to select installed agents across projects without letting a checkout choose the executable. Finishing a task should keep its session, changes and worktree available.

## Consequences

- Switching projects keeps the same provider choices. The doctor command reads them without creating a database.
- Old conversations open as active. Reopening a settled thread preserves its session.
- Users must configure paths separately on each machine.
