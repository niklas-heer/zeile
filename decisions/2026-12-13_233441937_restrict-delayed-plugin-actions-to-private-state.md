+++
schema_version = 1
id = "01M9RW4CGHBDX4ZHPAG4HNT8ZT"
title = "Restrict delayed plugin actions to private state"
date = "2026-12-13"
status = "accepted"
tags = ["morrow", "plugins", "architecture"]
related_to = ["01M9R9BZ64MCC250JBQ9AVAX4X", "01M9RM6Q9N7SZBC7HSAHHZNT94"]
+++

## Decision

Run explicit zeile.compute requests in a bounded worker with no host calls. Deliver results only to the same plugin build and source revision. Run delayed replies and signals with writes disabled.

## Why

The user may change files before a calculation finishes. A signal sender also has no claim on the receiving plugin’s permissions.

## Consequences

- A reply or signal can change the receiving plugin’s state and its next view. It cannot edit a buffer, start another job or relay a signal.
- A plugin that needs to apply a result must expose an explicit user action.
- Synchronous typing filters require explicit activation for one buffer and an approved editing plugin. A pure filter has no host calls and falls back to the original input on failure.
