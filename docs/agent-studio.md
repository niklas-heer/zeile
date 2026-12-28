# Agent Studio

Open **Agent Studio** with `Space A` in the Helix keymap. Try `zeile --scene providers` for a tour with sample data. Open a normal session to use your own agents.

## Shortcuts on a Mac

`Alt` in this guide is the Option key. Option also types characters on a Mac: `Option+L` is `@` on a German keyboard, and `Option+E` starts an `é` on a U.S. one. While you write, such a character wins over the shortcut.

Hold Command as well to get the shortcut: `Option+Cmd+L` always chooses a model. This works on every keyboard layout. `Option` alone is enough where it only types a symbol such as `µ` or `∑`, for example `Option+M` and `Option+P`. Use `Option+D` to deny a request, because macOS keeps `Option+Cmd+D` for the Dock. `Shift+F1` lists the keys.

## Compare models in Zeile 1.6

Run `zeile --scene models` to explore a sample picker. Use a normal window for your own providers.

### Choose how much reasoning to use

Press `Alt+L` or click the model name. Use the arrow keys or **Details** to inspect a model without selecting it. Press Enter to choose it. **Suggested use** is a hint based on the model name. The speed figure uses successful turns on your machine, including tool time. The picker also shows the context window when the provider supplies one.

Click **Reasoning** in the picker, use `Alt+R` in the composer, or type `/effort high`. Zeile remembers that choice for future turns with this provider and model across threads. Use `/effort auto` to go back to the provider default. A change pauses a queued message for review.

Codex, Claude Code and Pi accept reasoning options. Zeile uses the levels a model advertises when available. Otherwise the picker offers CLI options, and a particular model may reject one. OpenCode must offer a matching setting through ACP before Zeile sends the prompt. Other providers use their own defaults.

### Compare answers and costs

1. Open a model’s details and click **+ Compare**. Pick two to four models. The list survives a provider switch.
2. Click **Compare** with the selection count. Check the recipients on the first line. Write your task below it. Press Enter to start the runs.
3. Zeile opens the first pair side by side. The rail lists every run. Leave comparison with Escape and choose **Tools → Results** or type `/results` to compare timing, output tokens and estimated cost.
4. To get an independent review, clear the picks and choose one to four judges. Click **Judge**, check the recipients and optionally add a rubric on the next line. Send shares the original task and the first 16 KiB of each completed answer with every judge. Zeile omits model labels and tool logs. An answer can still identify its author or include private information.

Every candidate and judge starts a new session in the same project directory. Zeile requests approval mode. Providers enforce that mode differently. Use a read-only task and avoid approving concurrent edits to the same files. Each run can incur charges. The last trial stays available for judging in this window. Individual threads remain in history.

The same commands work directly in the composer. Replace the model IDs with ones your providers offer. Use Shift+Enter between lines.

```text
/race claude/sonnet codex/your-model
Review the parser for missing error cases. Do not edit files.
```

For a single second opinion, choose **Fork here** or type `/fork claude/sonnet`. Press Enter to prepare a new draft with up to eight recent messages. Review it before sending. The fork uses text only and starts with its own session.

**Usage** estimates the equivalent cost in US dollars. Zeile uses Pi or OpenRouter catalog rates when supplied. For any selected model, `/rate 3 15` sets $3 per million input tokens and $15 per million output tokens. Restore catalog pricing with `/rate reset`. Estimates apply current rates to turns with both counts. They omit discounts, cache adjustments, subscriptions and tool charges. A coverage count shows how many turns contributed.

### Redirect an agent

- **Queue** or Enter holds one follow-up until the turn succeeds. You can edit or remove it. A failure, stop or permission change pauses it.
- **Steer** or `Alt+Enter` sends a plain-text instruction during a Pi RPC turn. Pi can use it after its current tools finish. Zeile adds confirmed instructions to your original message with a **Steered** label. Queue a follow-up instead for an image turn. If Pi never confirms the instruction, check the restored draft before resending.
- Other agents offer **Stop + send** on the same shortcut. This interrupts the current turn and starts another. Work the agent already did remains on disk.

### Copy one block

Right-click a paragraph, heading, list item or code block. Choose **Markdown**, **Slack** or **Email** above the input. **Copy as…** does the same for a whole message. Markdown keeps the source, Slack uses its formatting markers and Email gives you plain text with link destinations. Expand a tool row to copy the command, output or both.

### Check skills and share context

Choose **Tools → Skills & MCP** or type `/access`. The report separates names reported by the provider from names found in local configuration. Claude can report skills, tools and MCP connection states. Pi can report skill commands. Tools actually used appear separately. A configured server may be disabled or disconnected. Discovery reads names and never starts a server.

Use `/note decision Keep the parser synchronous` to save a note on a thread. Read it with `/notes` or `/notes THREAD_ID`. Each thread holds 16 named notes of up to 2 KiB each. Use `/message` to prepare a handoff for review. Agents receive notes only if you share them.

Save a helper from the composer with `/save-fn shout pub pure fn run(input: String) -> String { input.to_uppercase() }`. Zeile tests it locally with an empty string and creates a new file. An existing name is never overwritten. Run it with `/run shout ready`. Review suggested source before saving.

## Connect an installed agent

Open **Providers** and choose **Rescan**. Zeile checks the application’s search path, Homebrew and common user install folders. Discovery does not start the agents. **Detected** means Zeile found a program or configuration. The provider still handles sign-in and model access.

| Agent | How to connect |
| --- | --- |
| Claude Code, Codex CLI, Gemini CLI | Sign in through the CLI you already use. Select **Use** beside its name. |
| OpenCode | Run `opencode auth login` if needed. Choose **OpenCode**. Zeile starts `opencode acp` for you. |
| Pi | Open `pi`, run `/login` and choose a model with `/model`. Choose **Pi** in Zeile. It streams JSON directly. |
| Another ACP agent | Choose **Add ACP** and enter the name or absolute path of a trusted executable that speaks the Agent Client Protocol on standard input and output. |
| Local model or API | Start Ollama or set the variable shown beside the provider before launching Zeile. |

If a CLI works in Terminal but Zeile cannot find it, run `command -v pi` or the equivalent for your agent. Choose **Set path** on its row and paste the full path, including the executable name. Paths can contain spaces. Leave out quotes, flags and shell commands. **Reset** returns to automatic discovery.

Use **Add ACP** for adapters you run directly. For one that needs arguments, set `ZEILE_ACP_ARGV` before starting Zeile and choose **Custom ACP**. For example, an adapter might take `["/opt/tools/my-agent","acp"]`. Choose a built-in entry when one exists, since each CLI has its own startup arguments.

Select **Use** to remember a provider for new threads. A different provider starts a fresh thread in the same project. Your previous conversation keeps its session and draft. Use the model button to enter a provider-specific model ID or leave it empty for the default. Choosing a model on a new draft saves it for that provider. Changing it inside a conversation affects only that thread.

Run `zeile doctor --json` to see which providers Zeile detects without printing their paths or keys.

### Before giving an agent access

Only run trusted agents in projects you trust. They run on your machine with your user account. A worktree separates Git changes but does not isolate a process from your computer.

When an agent asks for approval, the question appears above the message field with the exact command or path. Answer with **Approve** or **Deny**, or press `Alt+A` or `Alt+D`. In a small window the question opens over the rest.

Zeile approves only what you could read. If something covers the command or the button, the first `Alt+A` only brings the question to the front, and the next one approves. A long command has its own scroll area. Scroll through all of it, or press `Alt+A` to go on page by page, before you can approve it. Invisible characters in a command are written out.

The approval button handles requests an ACP agent sends to Zeile. Each CLI also has its own configuration. Pi’s print mode has no interactive approvals. In **Read only**, Zeile gives Pi only the read, grep, find and list tools. **Auto-Edit** adds editing and writing. Both modes disable extensions and MCP. [Live](#let-an-agent-change-the-window) adds only Zeile’s own tools. **Full** allows Pi’s configured tools, including the shell.

## Let an agent change the window

An agent can change Zeile while you keep working: add a panel, a status item or a command, or restyle the window. Press `Ctrl+Alt+Space` (`Cmd+I` on a Mac), type what you want in one line, such as “Show the longest functions of this file”, and press Enter. The agent works in the background. **Stop** in the bar ends its work, and a message says what is new when it is done.

The first request starts a new thread with your default provider and lets that thread change the window. Later requests go to the same thread until you [choose another agent](live.md#ask-field). If its agent is busy, Pi gets the request during its turn. Other agents get it after their turn.

To allow it for a thread in Agent Studio, click **Live off** below the message field, or press `Alt+E` (`Option+Cmd+E` on a Mac) to step through the choices.

| Choice | What the agent may do |
| --- | --- |
| Off | Work on your project. This is the default for every thread. |
| Window | Add and restyle panels, buttons and commands, move around, and read the open file and its folder’s file names. Your text stays as it is. |
| Window and text | The same, and its buttons may edit open files when you press them. |

A line above the message field shows the choice for as long as it is on. It ends when you turn it off, settle or delete the thread, or quit. If you turn it on during a turn, it starts with your next message.

Live is separate from the permission mode. A read-only agent stays read-only in your project and gains only Zeile’s own tools. Your own MCP servers work as before.

Live works with Claude Code, Codex, Pi, OpenCode and other ACP agents. Gemini CLI, API providers and Ollama cannot use it, and Zeile says so when you try.

[Change Zeile while it runs](live.md) explains how to undo, pause and keep these changes, and how to connect an agent that runs outside Zeile.

## Work across projects

**Projects** groups threads by folder. Click the folder name to collapse it. Click **+** beside a folder to start a thread there without switching your editor workspace. Check the folder above the prompt before sending.

**Recent** puts threads from all projects in one list, newest activity first. **Find project or thread** (`Alt+/`) searches names, paths, agents and branches. Opening search also shows projects beyond the short list. Press Enter to keep a filter or Escape to cancel.

Zeile includes the current folder, recent roots and projects from `repot list --json`, up to 100 projects. Toggle **repot** under **Providers** to change this for Agent Studio and the project switcher. Use **Rescan** after adding a repository. For a folder outside the list, choose **New Thread**, then **Project** and paste its absolute path.

## Finish a task

Choose **Settle** or press `Alt+X` when a thread is finished. A running turn must finish or stop first. Resolve pending approvals before settling. **Settled** holds the history, session and worktree. Choose **Reopen** to move a thread back to **All** and continue it.

Zeile saves threads, settlement, the grouping preference and trusted executable paths in its local thread database. Unsent drafts stay in memory while you switch conversations. Closing Zeile discards them.

## Manage conversations

### Choose a default model

Open the model list and type part of a name. Scroll or use the arrow keys, Page Up, Page Down, Home and End. Press Enter to choose the highlighted model.

- In an existing thread, your choice takes effect on the next turn. A running turn keeps its model.
- In a new draft, your choice becomes the provider’s default for future threads.
- Use **Set default** to change the default without switching an existing thread. **Reset** restores the provider’s original choice.

**Find models** asks all detected providers for their catalogs. **Refresh** asks just the selected provider. These checks can start trusted programs and contact their services. An ACP adapter can create a session to list its models, so Zeile waits for an explicit refresh there and for Gemini CLI. No probe sends a chat prompt. A listed model may still require a different plan or sign-in. If the provider returns no list, use **Custom ID**. The terminal equivalent for Codex is `zeile agent models codex --json`.

### Follow a task

Press `Alt+N`, choose **New agent thread** in the palette, or run `:agent-new` to start in the selected project. Choose whether to use a separate worktree before sending the first message.

Choose **Running** to see agents at work and requests for approval. Search looks beyond that filter. **Needs approval** marks threads waiting for a decision. **Unread** marks background threads that finished while you were elsewhere. Open the thread to clear the badge.

Each transcript follows new replies until you scroll up. Choose **Latest** to catch up in that thread. **Follow Agent** (`Alt+F`) tracks files changed by the selected thread. While you’re in Studio, choose **Open file** to jump to the edit. After you close Studio, Follow still tracks the selected thread. File changes from other threads won’t move your cursor.

Click a command to read its output and copy it. Zeile saves up to 16 KiB of output per call with local history. Some agents send only a summary.

### Write and attach

Start typing or click the composer to place the caret. Press Shift+Enter for another line and Enter to send. Escape leaves the field. Open **Format** to style selected text and check **Preview**. Replies render Markdown while they stream. **Copy** keeps the original Markdown. Links open in your usual browser.

While the agent works, press Enter or choose **Queue** to send one follow-up when the turn succeeds. You can switch projects and write another draft. The queued text and attachments stay with the original thread.

If you stop the turn, it fails, or the provider, executable setting, model or permission mode differs at delivery, Zeile pauses the message. Clear the composer before choosing **Edit** to bring it back for review. **Remove** discards it. Quitting Zeile discards queued messages too.

Paste a screenshot, drop files on the studio, or use **Attach** to enter a path. Type a message before sending. You can remove a file with the × beside its name. Zeile reads a copy when you attach it. The draft keeps that copy until you remove it, send the message or quit Zeile. The conversation records the filename. A provider may keep its own copy.

| File | Where to send it |
| --- | --- |
| UTF-8 text up to 32 KiB per file | Any provider, as part of the prompt |
| PNG, JPEG or WebP | Codex, Claude, Pi, an image-capable ACP adapter, or a supported API or Ollama model |
| PDF | Claude CLI, Anthropic API or Gemini API |
| WAV, MP3 with an ID3 header or MP4 | Gemini API |

Attach up to four files totaling 6 MiB. The model must accept the file type. Gemini CLI accepts text attachments here. Zeile sends prompt text and text attachments to Codex, Claude, Gemini and Pi over standard input, keeping them out of the command line it starts. Codex and Pi receive images through private temporary files that Zeile removes when the turn ends.

### Hand off a review

Open **Tools → Handoff** and choose **Read reply** beside another thread. Review the result, then choose **Insert into draft** to use it here. To go the other way, write a message and choose **Copy draft →** beside the destination. Check the destination and its existing draft before you send. Files stay with the original thread.

| Command | What it does |
| --- | --- |
| `/threads` | List local IDs, projects, states and titles |
| `/read ID` | Show up to 16 KiB of the latest assistant reply |
| `/message ID TEXT` | Add text to the other thread’s draft |
| `/system` | Show the Zeile version, OS, CPU count, project name and available providers |
| `/brief` | Prepare instructions for an agent to suggest actions and Morrow panels |
| `/new` | Start a draft in this project |
| `/help` | Show the local command list |

Use **Brief agent** to review what you want the model to know. Insert the brief and send it yourself. A reply can suggest a command in a fenced `zeile` block. **Use in draft** copies it for review. A complete plugin in a fenced `morrow` block has a **Preview in sandbox** button. It opens an unsaved file in the Inspector. Previewing a plugin does not install it or grant permissions.

### Save a Morrow function

Create a `studio` directory beside `config.mr`. Save this as `studio/shout.mr`.

```morrow
pub pure fn run(input: String) -> String {
    input.to_uppercase()
}
```

Type `/functions` to check the list. Run `/run shout ready for review` to see `READY FOR REVIEW`. Zeile passes the input as a string. Functions can share helpers from this directory. They cannot call editor functions. Input and output each have a 32 KiB limit.

### Read the numbers

Open **Usage** for this thread. Open it on a new draft for totals across threads. The totals include successful turns with a recorded duration. Providers report the token counts. A dash means no measurement. Providers count cached input differently, so avoid adding cached reads to the input total.

**First text** measures the wait for the first text fragment. Output tokens per second divides the reported output by the whole turn duration, including tools and waits. On a new draft, Zeile averages the recorded waits for first text and divides total output by the time spent on turns that reported output.

Run `zeile agent stats` for totals by provider. Add `--json` to save a report without prompts, project names, local adapter names or model IDs.
