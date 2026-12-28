+++
schema_version = 1
id = "01MAX4BGDXDQ0KHEET2KDEWCR1"
title = "A start folder is not a project"
date = "2026-12-28"
status = "accepted"
tags = ["ui", "macos", "privacy"]
+++

## Decision

When Zeile starts in the home folder or `/` and nobody named that folder, it opens no project. It does not list, search or watch the files there, and starts no language server for them.

## Why

The Dock and a new terminal both start Zeile in the home folder. Reading all of it is slow, and on a Mac it asks for access to Desktop and Documents before the person has done anything.

## Consequences

- A new user sees the Start Page with **Open Folder** and no permission prompt.
- `zeile ~` still opens the home folder as a project.
- The file picker and text search are empty until someone opens a folder.
- A language server for a single file works in the project that the file belongs to, or does not start.
