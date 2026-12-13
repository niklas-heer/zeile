+++
schema_version = 1
id = "01M9R5V2JFRDZCD3BRFVDBDZAW"
title = "Share source selectors across languages"
date = "2026-12-13"
status = "accepted"
tags = ["markdown", "editing"]
related_to = ["01M9R3EQBFZ5KMYZ9W1BFHM09E"]
+++

## Decision

Use one selector grammar for Markdown recognition and snippet lookup. Each supported code language accepts its own function names and all supported source files accept one-based inclusive line ranges.

## Why

A note can point to a method in a class or a few lines of configuration. The editor must open the same source the card shows.

## Consequences

- The worker groups requests by file and revision so cards can share a parse.
- Names can survive nearby edits. Line numbers can drift when lines move.
- A selector such as `L10` always selects a line, even if a function has that name.
