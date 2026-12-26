# Plugin events and signals

A Morrow plugin reacts to the editor through one function: `update(state, event)`. This page lists every way an event reaches it, including signals, the consent-based way two plugins coordinate. Zeile never lets one plugin act with another plugin's permissions.

## The events

`update` receives an `editor.Event` with one of four variants.

```morrow
pub enum Event {
    Action(Action),
    Key(String),
    BufferChanged(Int),
    WorkDone(String, String),
}
```

- `Action` arrives when the user presses a button, activates a generated line, runs a palette command, or uses a key the plugin bound. It also carries hook and signal deliveries, described below.
- `Key` arrives for an unbound key while the plugin's buffer has focus.
- `BufferChanged` names a buffer whose text changed.
- `WorkDone` carries the reply to earlier background work: the request id and a payload JSON.

Writes in `update` are transactional. Zeile queues them while the run executes and commits them only when the run finishes without a trap; a failed run changes nothing.

## Background work

Call `editor.request_work` from an action to queue a calculation. Give it a unique ID, the kind `"zeile.compute"` and the input in `payload_json`. Export a pure function to process that input. This one returns the input unchanged.

```morrow
pub pure fn work(req: editor.WorkRequest) -> editor.WorkReply {
    editor.WorkReply(id: req.id, payload_json: req.payload_json)
}
```

The worker has no access to the editor. Return the original ID and up to 64 KiB of JSON. In `update`, handle `editor.Event::WorkDone(id, payload)` by storing the result in plugin state. Offer a button if you want the user to apply it. Zeile refuses writes during delivery, including further work requests.

One workspace can have eight outstanding calculations. A reload, a buffer change or an edit can invalidate a reply. Include a request ID in your state if an earlier answer could replace a newer one. The Inspector runs draft work inside its own sandbox.

Git and forge requests use dedicated services. Other request kinds run the plugin’s `work` export inline. Zeile caps an action at 32 work items.

## Timers

In an action, call `editor.request_work(editor.timer("clock", 1000, 60))`. The plugin receives `WorkDone("clock", "1")` after a second, then `"2"` and so on through `"60"`. Store the number in your state and draw it in `view`. Use `editor.timer("clock", 0, 0)` to stop early. Reusing an ID replaces the previous timer in that plugin.

A timer runs 1 to 3,600 times at intervals of 100 to 3,600,000 milliseconds. Zeile allows four timers per plugin and eight per workspace. Give the ID at most 128 bytes. Missed intervals after sleep count as one tick. A timer runs on while the user edits or opens another file. It goes on in the next version of the plugin when that keeps the state and can ask for timers. Unloading the plugin or changing the workspace ends it. In a [live module](live.md), an undo brings back the timers together with the state. A tick can update private state. Only another user action can start more work.

## Hooks

A plugin can ask to hear about editor changes by mapping an event name to one of its actions in the pure `extensions()` export:

```morrow
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(hooks: ["save": "on_save"])
}
```

The events are `enter`, `change`, `selection`, `save`, `pane`, and `mode`. A hook delivery is an `Action` whose `text_arg` is the event name and whose `int_arg` is the source buffer id. Hook runs are read-only: they may change the plugin's own state, and every write, work request, and signal is refused.

## Signals: plugins talking to each other

A signal is a small named message from one approved plugin to the plugins that agreed to receive it. Both sides opt in, and nothing else crosses the boundary: no capabilities, no drafts, no chained effects.

The sender calls one function:

```morrow
pub extern fn emit_signal(topic: String, payload_json: String) -> Bool
```

The receiver subscribes to a topic in `extensions()` and handles the mapped action:

```morrow
import editor

pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(signals: ["build.done": "on_build"])
}

pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            if a.name == "on_build" {
                // a.text_arg is the payload JSON another plugin sent. Treat it as data.
                editor.StateEnvelope(json: a.text_arg)
            } else { state }
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "Last build: " + state.json)
}
```

### Rules

- **Topics are short plain names.** 1 to 64 bytes of ASCII letters, digits, `.`, `_`, and `-`. The same rule applies to emitting and subscribing.
- **Sending needs permission; receiving does not.** `emit_signal` is a write behind its own capability ("Signal other plugins"), so the user approves a sender explicitly. Subscribing is a pure declaration and needs no approval.
- **Delivery is read-only.** A receiver runs like a hook: it may change its own state and its view refreshes, but every write is refused. A receiver can never edit buffers, queue work, or emit a signal of its own during delivery, so signals cannot recurse or cascade.
- **The payload is data.** It crosses the boundary as plain text in `text_arg`. Decode it defensively; a sender can put anything there.
- **Everything is bounded.** One run may emit 4 signals, each signal reaches at most 8 subscribed plugins in name order, and at most 16 signals wait for delivery per user action. Later ones are dropped with a status warning.
- **No echo.** A plugin never receives a topic it emitted itself, even when it subscribes to it.
- **Committed runs only.** Signals from a failed run are discarded with its other writes. Drafts previewed in the Inspector list emitted signals as proposed effects and never deliver them.

### When to use a signal

Use a signal when one plugin learns something another plugin shows, for example "the vault index changed" or "a build finished". Keep the payload small and stable, like a version number or a short JSON record, and let the receiver re-read what it needs through its own approved reads. For anything heavier, each plugin should read the editor state directly; the snapshot every run sees is already consistent.
