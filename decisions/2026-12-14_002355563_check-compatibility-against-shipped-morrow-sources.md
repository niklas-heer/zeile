+++
schema_version = 1
id = "01M9RYYGXB8F04WQJ2RNQFX92T"
title = "Check compatibility against shipped Morrow sources"
date = "2026-12-14"
status = "accepted"
tags = ["morrow", "plugins", "compatibility"]
+++

## Decision

Use the public Morrow interface as the 1.x compatibility boundary and run earlier releases' unmodified plugin sources against the new editor.

## Why

People share plugin source and environment bundles. They need a way to check that an editor upgrade still loads those files and runs the same tests.

## Consequences

- Give optional record fields defaults and keep existing host call signatures stable.
- Run scripts/check-upgrades from a checkout with the historical tags. It also checks the gallery environments.
- Compiled programs and native layout keys can change. New host permissions still require approval.
