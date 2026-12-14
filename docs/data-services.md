# Data services for plugins

A Morrow plugin can read workspace text files and fetch HTTPS data in the background. You decide what it may reach. Two checks must both pass before Zeile does any I/O:

1. You approve the plugin's capability when Zeile asks: **Read allowed workspace files** (`editor.read_workspace_file`) or **Fetch allowed web addresses** (`editor.fetch_https`).
2. You list the exact files, folders, or URLs for that plugin in `data-access.toml`.

Without an entry in `data-access.toml`, every request is refused, even for an approved plugin.

## Grant access in data-access.toml

Create `data-access.toml` in the same folder as your `config.mr` (usually `~/.config/zeile/`). Add one table per plugin name:

```toml
[plugins.weather]
urls = [
    "https://api.open-meteo.com/v1/forecast",
    "https://status.example.com/api/",
]
files = [
    "data/cities.json",
    "notes/weather/",
]
```

Rules for entries:

- An entry that ends with `/` covers everything below it. Any other entry names exactly one file or one URL path.
- File entries are relative to the workspace root. Zeile rejects absolute paths, `..`, and a bare `.` for the whole workspace. Name the folders you mean.
- URL entries must start with `https://` and may not contain a user name, password, query, or fragment. A request may add any query to an allowed path, such as `?latitude=52.5`.
- Host and port must match exactly. `https://api.example.com/` does not cover `https://cdn.example.com/` or port 8443.

Zeile reads this file again for every request, so a change applies right away. It ignores the file when group or other users can write to it, and it never reads a `data-access.toml` from a workspace, so a cloned repository cannot grant itself access. Mistakes in the file show up in the status line, and the broken entries grant nothing.

## Request data from a plugin

Both externs only queue a request. They return `true` when Zeile accepted it. The answer arrives later as `editor.Event::WorkDone(id, payload_json)`, where the payload is an `editor.DataReply`:

```morrow
pub record DataReply {
    id: String,
    ok: Bool,
    kind: String,           // "file" or "https"
    target: String,         // the normalized path or URL Zeile used
    status: Int = 0,        // HTTP status, 0 for files and failed connections
    content_type: String = "",
    body: String = "",      // at most 128 KiB of UTF-8 text
    error: String = "",     // why ok is false
}
```

This plugin fetches a forecast and reads a local file when the user runs its `refresh` action. It keeps the latest reply in its state:

```morrow
import editor

pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, event: editor.Event) -> editor.StateEnvelope uses [
    editor.fetch_https, editor.read_workspace_file,
] {
    if let editor.Event::Action(a) = event {
        if a.name == "refresh" {
            let _ = editor.fetch_https(
                "forecast",
                "https://api.open-meteo.com/v1/forecast?latitude=52.5&longitude=13.4&current=temperature_2m",
            )
            let _ = editor.read_workspace_file("cities", "data/cities.json")
        }
    }
    if let editor.Event::WorkDone(id, payload) = event {
        let parsed: Result<editor.DataReply, String> = payload.parse_json()
        if let Ok(reply) = parsed {
            return editor.StateEnvelope(json: reply.to_json())
        }
    }
    state
}

pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "Weather")
}
```

Check `reply.ok` before you use `reply.body`, and match `reply.id` to the request you sent.

## What Zeile allows

Requests can only start from a run the user caused: `update` or `work`. Zeile refuses them from `init`, `view`, hooks, signal deliveries, Inspector drafts, and delivered replies (including `WorkDone` from compute work, timers, and earlier data requests). A plugin therefore cannot start a loop of fetches on its own.

For files, Zeile refuses symbolic links in any part of the path below the workspace root. It reads regular files only, at most 128 KiB, and only valid UTF-8 text.

For HTTPS, Zeile runs `curl` with a fixed set of options:

- Only `GET` and only `https`, with certificate checks on.
- No redirects. A 3xx answer arrives with `ok: false`, its status, and an empty body.
- No `.curlrc`, no cookies, no netrc passwords, and no inherited environment variables such as proxy settings. Only `PATH`, `SSL_CERT_FILE`, and `SSL_CERT_DIR` are passed on.
- A 5-second connection limit, a 10-second total limit, and a 128 KiB body limit.

A non-2xx status arrives with `ok: false`, the status, and the body. `curl` must be installed. Without it, requests answer `ok: false` with an error.

## Limits

- One run may queue 4 data requests. Later calls return `false`.
- One plugin may have 4 requests in flight, and a workspace 8. Requests past that answer `ok: false` with "too many data requests in flight".
- Ids are 1 to 128 bytes without control characters. URLs are at most 2048 bytes of printable ASCII.

## When a reply is dropped

Each reply is tied to the moment of the request. Zeile drops it without delivery when, before it arrives:

- the plugin was reloaded, edited, or disabled,
- the open file changed, or you switched to another file, or
- you changed this plugin's entry in `data-access.toml`.

Keep the request id in your state if a later answer must not replace a newer one, and offer a refresh action so the user can ask again.
