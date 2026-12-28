+++
schema_version = 1
id = "01MAXCJCJVBNDABT0JVZAVK2E8"
title = "One style sheet for every part"
date = "2026-12-28"
status = "accepted"
tags = ["appearance", "plugins"]
+++

## Decision

Themes, config.mr, plugins and live sessions restyle Zeile with the same small sheet: named colours and flat rules for a fixed list of parts and states. A more specific rule wins, then the later layer, in the order theme, config, plugins, live sessions.

## Why

People should be able to point at anything in the window and change it, like in a web browser. Full CSS would make every frame pay for matching selectors, and a wrong selector fails in silence. With a fixed list Zeile can name every mistake and work out the finished look once per change.

## Consequences

- One rule works in a theme, a config, a plugin and a live session, and can move between them.
- A restyled frame costs about the same as a plain one.
- A new part of the window needs a new name in the list before anyone can style it.
- Permission, quit and live prompts always use the plain theme, so no style can hide them.
