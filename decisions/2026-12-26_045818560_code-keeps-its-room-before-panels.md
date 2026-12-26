+++
schema_version = 1
id = "01MARBDJ20SRVVZXKJ5MGKXYMG"
title = "Code keeps its room before panels"
date = "2026-12-26"
status = "proposed"
tags = ["ui", "layout", "plugins"]
+++

## Decision

Docked panels get only the space that is left after the editor has 50 columns and 8 rows. Panels at the same edge share one column, become tabs when height runs out, and fold into a bar when no column fits.

## Why

With a column per panel, three panels on a 900 pixel window left no code visible, and typing still changed the file. Agents and kept modules make several panels common.

## Consequences

- The code stays readable in every window from 420x400 up.
- A panel may sit behind a tab or in the bar. A folded one opens over the code until the person goes back to typing.
- Zeile measures 50 columns in the code font, so a larger font folds panels sooner.
- Closing hides a panel for this window only. It needs no question, because the plugin or live module stays.
