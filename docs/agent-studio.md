# Agent Studio

This guide covers the development branch after Zeile 1.2.0.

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
