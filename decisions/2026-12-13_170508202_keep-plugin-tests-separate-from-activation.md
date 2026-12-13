+++
schema_version = 1
id = "01M9R5V2KAEF73DDEB675TW8DZ"
title = "Keep plugin tests separate from activation"
date = "2026-12-13"
status = "accepted"
tags = ["plugins", "morrow"]
related_to = ["01M9DCQ5KABG8V95VJPMDPD0J7"]
+++

## Decision

Check Morrow plugin drafts against the embedded editor interface. Run tests only on request, with mocked host calls and the plugin budget.

## Why

Authors need feedback on unsaved edits before deciding whether to install or reload a plugin.

## Consequences

- The editor and CLI share diagnostics, capability previews and test results.
- A test must mock every editor call it reaches. Tests cannot change an open file or grant capabilities.
- A passing check leaves the approval decision to the plugin loader.
