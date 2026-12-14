+++
schema_version = 1
id = "01M9TF6N32XWZRGWRMH5YY4R2R"
title = "Let each installation channel own Zeile updates"
date = "2026-12-14"
status = "accepted"
tags = ["macos", "release"]
+++

## Decision

Use Sparkle for signed Mac apps downloaded directly from GitHub. Verify each final stapled zip against the appcast and keep the Ed25519 signing key in the release Mac’s Keychain. Homebrew and Arch own their upgrades. Check the Homebrew cask receipt before starting Sparkle. Link the optional user command directly to the app executable.

## Why

People who install the Mac app need an update path without a package manager. Two installers changing the same app could leave a stale receipt or replace a managed command.

## Consequences

- The CLI loads without Sparkle. A direct installation can provide a command without sudo or shell edits.
- Each stable release must include appcast.xml and use the original signing key. Keep a secure backup.
- The tap and Arch repository independently verify the release checksums and test their packages before publishing.
