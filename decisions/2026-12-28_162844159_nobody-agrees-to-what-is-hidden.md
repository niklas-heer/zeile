+++
schema_version = 1
id = "01MAYQQ6QZGGC9MFDQTPQQPC6X"
title = "Nobody agrees to what is hidden"
date = "2026-12-28"
status = "accepted"
tags = ["plugins", "styling", "safety"]
+++

## Decision

Zeile itself draws every question that can lose work or allow something, in the plain theme and inside the window, and it carries out only what it showed by its real name.

## Why

Styles, popups and live keys may change nearly everything. Each of them could hide a question, relabel its button or put a harmless face on a command such as close_buffer_force.

## Consequences

- The first click on a row that a plugin draws runs nothing and shows the real name. A second click on the same exact action, at least half a second later, runs it if the name stayed inside the window with nothing over it.
- A notice's button works on the text the notice was made for, or on nothing if that text is closed.
- A free key for a sealed or losing command, or for an action of somebody else, waits for a yes that names it.
- A question with no room of its own opens over the window, and an agent's approval counts only once all of the command was in sight and while nothing covers it.
- A yes that loses changes or allows something counts only while nothing covers the question or still fades out over it. A click on it counts half a second after the question came into sight, so a double click on something that closes cannot answer it. Every open question has a time of its own, which starts again when the question moves. A key counts only for a question that was in sight before it.
- What a plugin asks to do, what closing would lose and which file a discard is about counts as answered only once all of it was in sight. Until then a yes goes on to the next page.
- These questions do not follow the look a person chose with a style.
