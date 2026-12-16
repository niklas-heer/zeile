+++
schema_version = 1
id = "01M9Y753V1VY2DV7EGT3X78N2W"
title = "Keep the original Zeile registry reachable without redirects"
date = "2026-12-16"
status = "accepted"
tags = []
supersedes = []
superseded_by = []
depends_on = []
related_to = []
+++
## Decision

Serve Zeile at [zeile.nheer.io](https://zeile.nheer.io/). Keep both hostnames on the same Worker. Serve `/registry/v1.json` directly on both. Redirect other requests from zeile.nheer.com to the same path and query on the new host.

## Why

Zeile is moving to the shared project domain. Zeile 1.6.0 fetches the [plugin registry](../crates/zeile-app/src/registry.rs) with curl over HTTPS without following redirects. A blanket redirect would break plugin discovery and installation for existing users.

## Consequences

Keep the old domain and certificate active. Use one registry build and compare both responses without following redirects after each deployment. A Cloudflare zone rule handles the move so static pages still bypass the Worker. Remove only that rule to resume serving the old site. Website counters cover the homepage and its plugin builder. Registry lookups and local reports stay outside the counters.
