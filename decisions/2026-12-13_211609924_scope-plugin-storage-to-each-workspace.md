+++
schema_version = 1
id = "01M9RM6QA4QTMJKS9AB4EABMGB"
title = "Scope plugin storage to each workspace"
date = "2026-12-13"
status = "accepted"
tags = ["morrow", "plugins", "storage"]
related_to = ["01M9R9BZ64MCC250JBQ9AVAX4X"]
+++

## Decision

Give each approved plugin a bounded store for each workspace. Require separate permissions to read and write it.

## Why

Plugins need to remember project preferences without gaining general access to files or another plugin’s data.

## Consequences

- Keys stay inside a private data file. The editor checks the stored plugin name and project path before using a file.
- Writes from a successful run commit together. Concurrent windows can overwrite each other’s changes.
- Removing a plugin keeps its saved data. Drafts and isolated scenes have no persistent store.
