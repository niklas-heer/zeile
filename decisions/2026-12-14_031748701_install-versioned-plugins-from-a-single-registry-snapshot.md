+++
schema_version = 1
id = "01M9S8WXGXG6A1PWHX059WPV88"
title = "Install versioned plugins from a single registry snapshot"
date = "2026-12-14"
status = "accepted"
tags = ["plugins", "distribution"]
+++

## Decision

Distribute checked source bundles and exact companion versions in a bounded static index. Resolve and test the full install plan locally. Keep activation and permission checks separate from installation.

## Why

A single snapshot lets people inspect and reproduce the same install online or offline without following package-supplied download links.

## Consequences

- The registry builder runs when publishing the site. Index size limits the number of releases it can hold.
- The client verifies bundle integrity and checks installed files against their receipt before updates. Users still decide which publishers and plugins they trust.
