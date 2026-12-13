+++
schema_version = 1
id = "01M9RWMMW44RM7ZGYX1X1AVWYS"
title = "Answer structural queries from the current syntax tree"
date = "2026-12-13"
status = "accepted"
tags = ["plugins", "editing", "architecture"]
related_to = ["01M9RM6Q9N7SZBC7HSAHHZNT94"]
+++

## Decision

Let approved plugins query the active buffer through editor.syntax_query. The syntax worker publishes the parsed tree with its document and revision. The first query in a plugin run pins that snapshot for the run.

## Why

A command that grows a selection needs byte ranges from exactly the text the user sees. Parsing on every request would also put the cost of a full parse on the editor thread.

## Consequences

- The broker checks the buffer revision and limits the query count, tree traversal and response size.
- A plugin may receive stale or no_tree while the worker is catching up. It can leave the selection alone and let the user retry.
- Adding the extern to a plugin requires approval even if that plugin already reads text.
