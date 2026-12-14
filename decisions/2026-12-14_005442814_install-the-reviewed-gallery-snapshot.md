+++
schema_version = 1
id = "01M9S0PWVYKRNWA5A4X5Z18ZC1"
title = "Install the reviewed gallery snapshot"
date = "2026-12-14"
status = "accepted"
tags = ["plugins", "architecture"]
+++

## Decision

Fetch one bounded catalog from the Zeile repository when the user requests it, then install the selected profile from the same bytes Zeile checked.

## Why

A second download could change a plugin between the permission review and installation.

## Consequences

- The chooser can fall back to a checked, bundled copy when GitHub is unreachable.
- Installing saves an isolated profile. Its plugins still need approval before they run.
- Contributors add profiles through review in the project repository. The catalog is limited to 16 profiles and 2 MiB.
