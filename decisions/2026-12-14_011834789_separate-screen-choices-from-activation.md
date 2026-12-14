+++
schema_version = 1
id = "01M9S22K957NZN04YXQPNGTYJH"
title = "Separate screen choices from activation"
date = "2026-12-14"
status = "accepted"
tags = ["plugins", "morrow", "architecture"]
related_to = ["01M9R9BZ64MCC250JBQ9AVAX4X", "01M9RW4CFV17ZC8S5KXW1G9W8P"]
+++

## Decision

Let Morrow choose the contents of the Start Page and appearance pickers. Zeile validates each choice and handles activation on a user gesture.

## Why

People can edit and share the actual screen definitions. A read-only catalog keeps the plugin from changing preferences on its own. Filtering a list locally avoids running the VM for every key.

## Consequences

- The Inspector uses sample choices and ignores attempts to apply them.
- An open picker keeps its rows until closed. Zeile discards a selection if the replacement plugin changed.
- Adding a new native action requires a host change. Generic plugin panels keep their own update handlers.
