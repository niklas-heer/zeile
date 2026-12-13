+++
schema_version = 1
id = "01M9R9BZ64MCC250JBQ9AVAX4X"
title = "Program Zeile through public Morrow APIs"
date = "2026-12-13"
status = "accepted"
tags = ["morrow", "architecture", "plugins"]
related_to = ["01M9DCQ5KABG8V95VJPMDPD0J7", "01M9R5V2KAEF73DDEB675TW8DZ"]
+++

## Decision

Build editor workflows with the public Morrow interface. Keep document transactions, permission checks and native rendering in Rust.

## Why

Users need to change editing behavior and build interactive tools without maintaining a private Rust fork. Built-in workflows exercise the same interface as user plugins.

## Consequences

- A pure extensions export declares commands, hooks and key layers. The active approved module owns its registrations through reloads.
- Automatic hooks can change plugin state. Only explicit user actions can request transactional edits or other host effects.
- Unapproved previews see only the draft as a document. The Inspector displays proposed effects locally and never registers a preview in the editor.
- Installing a copy gives it a new name and a separate permission review. Loading it at startup can update an unchanged, generated configuration. The user edits handwritten settings.
- Users choose screen replacements in their own configuration. Approval and recovery controls stay with the host.
- Every new widget or operation needs a bounded interface and a host implementation before plugins can use it.
