+++
schema_version = 1
id = "01M9DCQ5K8BTGWFR1SM59K9M85"
title = "Isolate Anomaly Rune behind zeile-ui-rune"
date = "2026-12-09"
status = "accepted"
tags = ["ui", "architecture", "rune"]
+++

## Decision

Use Anomaly's Rune as the GPU UI framework, isolated strictly inside zeile-ui-rune and wired by zeile-app.

## Why

In the 2026-12-09 head-to-head spike against GPUI Fast, Rune felt smoother while scrolling, gave Parley rich text with padded inline code spans, hanging indent, and El::conceal, and provided built-in headless PNG and tree snapshots with fewer crates under MIT.

## Consequences

- All editor logic, display projections, services, and Morrow plugins compile and test without Rune.
- Upgrading Rune requires updating 9 pinned [patch.crates-io] overrides together, gated by headless snapshots.
- If M0 editing-surface performance or IME fails on Wayland or macOS, zeile-ui-rune can be swapped for GPUI without rewriting core crates.
