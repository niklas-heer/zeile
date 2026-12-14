# Agent Studio

Open **Agent Studio** with `Space A` in the Helix keymap. Try `zeile --scene providers` for a tour with sample data. Open a normal session to use your own agents.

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

The approval button handles requests an ACP agent sends to Zeile. Each CLI also has its own configuration. Pi’s print mode has no interactive approvals. In **Read only**, Zeile gives Pi only the read, grep, find and list tools. **Auto-Edit** adds editing and writing. Both modes disable extensions and MCP. **Full** allows Pi’s configured tools, including the shell.

## Work across projects

**Projects** groups threads by folder. Click the folder name to collapse it. Click **+** beside a folder to start a thread there without switching your editor workspace. Check the folder above the prompt before sending.

**Recent** puts threads from all projects in one list, newest activity first. **Find project or thread** (`Alt+/`) searches names, paths, agents and branches. Opening search also shows projects beyond the short list. Press Enter to keep a filter or Escape to cancel.

Zeile includes the current folder, recent roots and projects from `repot list --json`, up to 100 projects. Toggle **repot** under **Providers** to change this for Agent Studio and the project switcher. Use **Rescan** after adding a repository. For a folder outside the list, choose **New Thread**, then **Project** and paste its absolute path.

## Finish a task

Choose **Settle** or press `Alt+X` when a thread is finished. A running turn must finish or stop first. Resolve pending approvals before settling. **Settled** holds the history, session and worktree. Choose **Reopen** to move a thread back to **Active** and continue it.

Zeile saves threads, settlement, the grouping preference and trusted executable paths in its local thread database. Unsent drafts stay in memory while you switch conversations. Closing Zeile discards them.

## Try the next Agent Studio

These controls and the `zeile agent` commands are in development builds after 1.4.0.

### Choose a default model

Open the model button and type part of a name. Use the arrow keys to browse and Enter to choose. **Set default** changes what the provider uses for new threads. The current conversation keeps its model. **Reset** restores the original choice for future threads.

**Find models** asks all detected providers for their catalogs. **Refresh** asks just the selected provider. These checks can start trusted programs and contact their services. An ACP adapter can create a session to list its models, so Zeile waits for an explicit refresh there and for Gemini CLI. No probe sends a chat prompt. A listed model may still require a different plan or sign-in. If the provider returns no list, use **Custom ID**. The terminal equivalent for Codex is `zeile agent models codex --json`.

### Follow a task

Press `Alt+N`, choose **New agent thread** in the palette, or run `:agent-new` to start in the selected project. **In progress** keeps only running threads and pending approvals in the list. Search looks beyond that filter. Use the list icon to hide the rail.

The transcript follows new replies. Scroll up to read older output. Choose **Latest** to catch up. **Follow Agent** (`Alt+F`) separately follows the files agents change. Click a command to read its output and copy it. Zeile saves up to 16 KiB of output per call with local history. Some agents send only a summary.

### Write and attach

Click the composer to place your caret. Press Shift+Enter for another line and Enter to send. Select text and use the formatting buttons, then check **Preview**. Replies render Markdown while they stream. Links open in your usual browser.

Paste a screenshot, drop files on the studio, or use **Attach** to enter a path. Type a message before sending. You can remove a file with the × beside its name. Zeile reads a copy when you attach it. The draft keeps that copy until you remove it, send the message or quit Zeile. The conversation records the filename. A provider may keep its own copy.

| File | Where to send it |
| --- | --- |
| UTF-8 text up to 32 KiB per file | Any provider, as part of the prompt |
| PNG, JPEG or WebP | Codex, Claude, Pi, an image-capable ACP adapter, or a supported API or Ollama model |
| PDF | Claude CLI, Anthropic API or Gemini API |
| WAV, MP3 with an ID3 header or MP4 | Gemini API |

Attach up to four files totaling 6 MiB. The model must accept the file type. Gemini CLI accepts text attachments here. Zeile sends prompt text and text attachments to Codex, Claude, Gemini and Pi over standard input, keeping them out of the command line it starts. Codex and Pi receive images through private temporary files that Zeile removes when the turn ends.

### Hand off a review

Open **Tools → Handoff** and choose **Read reply** beside another thread. Review the result, then choose **Insert into draft** to use it here. To go the other way, write a message and choose **Draft here →** beside the destination. Check the destination and its existing draft before you send. Files stay with the original thread.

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
