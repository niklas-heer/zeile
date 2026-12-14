+++
schema_version = 1
id = "01M9TTP4VN57E3VN6869ZTXN47"
title = "Keep model comparisons user directed"
date = "2026-12-14"
status = "accepted"
tags = ["agents", "privacy", "ux"]
+++

## Decision

Start trials and judges only from an explicit composer submission. Use a fresh session per model and request the provider’s approval mode. Forking prepares a draft.

## Why

A comparison can share project text with several services and incur charges. A suggested action, model selection or local note must never start that work automatically.

## Consequences

- Judges receive the task and bounded answer text. Tool logs and attachments stay behind.
- Providers enforce their own permission modes. Trials share a project directory, so concurrent write approvals can conflict.
- Reasoning preferences apply to future turns per provider and model. A change pauses a queued message.
- Cost estimates use reported tokens at current rates. Missing data stays visible.
