+++
schema_version = 1
id = "01M9S68CH6PEZ873CGADCHZ88C"
title = "Reuse Morrow sessions per plugin generation"
date = "2026-12-14"
status = "accepted"
tags = ["plugins", "morrow"]
+++

## Decision

Give each active plugin build, preview and selected typing filter its own Morrow session. Start a fresh invocation for every call.

## Why

Rebuilding the VM and hashing the program for each event adds work while typing. The editor can reuse the execution plan without sharing access to buffers or queued edits.

## Consequences

- Each call gets fresh limits. The broker checks writes and commits them only on success.
- A reload runs migration in a separate session. A failed migration leaves the old session usable.
- A warm VM retains capacity until its owner goes away. The replay ring keeps the original program for each recorded transcript.
- Cancellation drops the unfinished transcript and queued writes. A completed trap can still be replayed.
