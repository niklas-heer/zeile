//! Plain-English capability descriptions for every `editor.*` extern.
//!
//! The host computes `morrow::export_reaches` for each plugin export, folds the result
//! into a [`CapabilitySummary`], shows [`CapabilitySummary::describe`] on first load, and
//! re-prompts only when [`CapabilitySummary::added_since`] is non-empty.

use std::collections::BTreeSet;
use std::fmt;

use morrow::{Program, export_reaches};
use serde::{Deserialize, Serialize};

/// Coarse permission category shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CapabilityKind {
    /// Read the active buffer's text, path, kind, cursors, and selections.
    ReadBuffer,
    /// Read derived workspace data: symbols, diagnostics, git status and diffs, and the
    /// names of files and folders.
    ReadWorkspaceMetadata,
    /// Move the cursor, change selections, open files, split and focus panes, switch
    /// projections, or show status messages and notifications.
    Navigate,
    /// Change buffer text.
    EditBuffer,
    /// Change the git index, create commits, or check out the branch of a pull or merge
    /// request.
    GitMutate,
    /// Run timers and slow tasks in the background.
    AsyncWork,
    /// Read terminal output, its working directory, and detected errors.
    ReadTerminal,
    /// Read coding-agent tasks, their edits, and their logs.
    ReadAgent,
    /// Read local usage statistics.
    ReadStats,
    /// Open terminals and type commands into them.
    Terminal,
    /// Switch the active project.
    Projects,
    /// Start, focus, follow, and steer coding agents.
    Agent,
    /// Install, update, remove, enable, or disable plugins and themes.
    ManagePlugins,
    /// Read pull / merge requests and CI checks via `gh`/`glab`.
    ReadForge,
    /// Create, review, approve, or merge pull / merge requests via `gh`/`glab`.
    WriteForge,
    /// Read values this plugin saved in its own private storage for this workspace.
    ReadStorage,
    /// Save or remove values in this plugin's own private storage for this workspace.
    WriteStorage,
    /// Send small named signals to plugins that opted into receiving them.
    SignalPlugins,
    /// Read workspace text files the user listed for this plugin, in the background.
    ReadWorkspaceFiles,
    /// Fetch HTTPS addresses the user listed for this plugin, in the background.
    FetchWeb,
    /// Give keys another meaning everywhere (`Extensions.keys`).
    BindKeys,
    /// Run code before, after or instead of built-in commands (`Extensions.advice`).
    AdviseCommands,
    /// Draw the command palette, the `:` line or a text prompt (`popup`).
    ReplaceInputChrome,
}

impl CapabilityKind {
    pub const ALL: [Self; 23] = [
        Self::ReadBuffer,
        Self::ReadWorkspaceMetadata,
        Self::ReadTerminal,
        Self::ReadAgent,
        Self::ReadStats,
        Self::ReadForge,
        Self::ReadStorage,
        Self::Navigate,
        Self::EditBuffer,
        Self::GitMutate,
        Self::WriteForge,
        Self::WriteStorage,
        Self::AsyncWork,
        Self::Terminal,
        Self::Projects,
        Self::Agent,
        Self::ManagePlugins,
        Self::SignalPlugins,
        Self::ReadWorkspaceFiles,
        Self::FetchWeb,
        Self::BindKeys,
        Self::AdviseCommands,
        Self::ReplaceInputChrome,
    ];

    /// Whether this capability changes editor, repository, or machine state. The external
    /// data kinds count as writes: they start background I/O, so only a transactional run
    /// may use them.
    pub const fn is_write(self) -> bool {
        matches!(
            self,
            Self::Navigate
                | Self::EditBuffer
                | Self::GitMutate
                | Self::AsyncWork
                | Self::Terminal
                | Self::Projects
                | Self::Agent
                | Self::ManagePlugins
                | Self::WriteForge
                | Self::WriteStorage
                | Self::SignalPlugins
                | Self::ReadWorkspaceFiles
                | Self::FetchWeb
                | Self::AdviseCommands
        )
    }

    /// Short label for a permission prompt.
    pub const fn title(self) -> &'static str {
        match self {
            Self::ReadBuffer => "Read the open file",
            Self::ReadWorkspaceMetadata => "Read workspace information",
            Self::Navigate => "Move around the editor",
            Self::EditBuffer => "Edit files",
            Self::GitMutate => "Change git",
            Self::AsyncWork => "Run timers and tasks in the background",
            Self::ReadTerminal => "Read the terminal",
            Self::ReadAgent => "Read coding-agent activity",
            Self::ReadStats => "Read your usage statistics",
            Self::Terminal => "Run terminal commands",
            Self::Projects => "Switch projects",
            Self::Agent => "Control coding agents",
            Self::ManagePlugins => "Manage plugins",
            Self::ReadForge => "Read pull and merge requests",
            Self::WriteForge => "Change pull and merge requests",
            Self::ReadStorage => "Read its saved data",
            Self::WriteStorage => "Save data",
            Self::SignalPlugins => "Signal other plugins",
            Self::ReadWorkspaceFiles => "Read allowed workspace files",
            Self::FetchWeb => "Fetch allowed web addresses",
            Self::BindKeys => "Change keys",
            Self::AdviseCommands => "Change built-in commands",
            Self::ReplaceInputChrome => "Draw where you type commands",
        }
    }

    /// One-sentence explanation for a permission prompt.
    pub const fn plain_english(self) -> &'static str {
        match self {
            Self::ReadBuffer => {
                "Can read the text, path, cursors, and selections of the file you are editing."
            }
            Self::ReadWorkspaceMetadata => {
                "Can read symbols, diagnostics, git status, diffs, note links, Org tasks, your project list, installed plugins, and the names of files and folders in the workspace, and which files and panes are open."
            }
            Self::Navigate => {
                "Can move your cursors and selections, open files, split and focus panes, switch views, and show status messages and notifications."
            }
            Self::EditBuffer => "Can propose changes to the text of open files.",
            Self::GitMutate => {
                "Can stage, unstage, and commit changes in your git repository, and check out the branch of a pull or merge request."
            }
            Self::AsyncWork => {
                "Can run timers and slow tasks in the background, such as a countdown or a long calculation."
            }
            Self::ReadTerminal => {
                "Can read recent terminal output, which may include anything a command printed."
            }
            Self::ReadAgent => {
                "Can read coding-agent tasks, the files they edit, and their logs, across projects."
            }
            Self::ReadStats => {
                "Can read the coding statistics Zeile keeps on this machine, such as hours and languages."
            }
            Self::Terminal => {
                "Can open terminals and run commands in them, with your user's permissions."
            }
            Self::Projects => "Can switch Zeile to another project on this machine.",
            Self::Agent => "Can start, focus, follow, stop, and approve coding-agent tasks.",
            Self::ManagePlugins => {
                "Can install, update, remove, enable, and disable plugins and themes."
            }
            Self::ReadForge => {
                "Can read the pull and merge requests of this repository, with their reviews, comments, and CI checks, through the gh or glab command-line tool."
            }
            Self::WriteForge => {
                "Can open pull and merge requests and review them (approve, request changes, or comment) through the gh or glab command-line tool, as the account you are signed in with."
            }
            Self::ReadStorage => {
                "Can read small values it saved earlier for this project. It cannot see other plugins' data or other projects' data."
            }
            Self::WriteStorage => {
                "Can save and delete small values for this project in its own private storage under your Zeile data folder, up to a fixed size limit."
            }
            Self::SignalPlugins => {
                "Can send a few small named messages per run to plugins that chose to receive them. Receivers handle a message without gaining any extra access."
            }
            Self::ReadWorkspaceFiles => {
                "Can read text files of this workspace in the background, but only the files and folders you list for it in data-access.toml."
            }
            Self::FetchWeb => {
                "Can download web pages and data with HTTPS GET, but only from the addresses you list for it in data-access.toml. It sends no cookies or passwords and follows no redirects."
            }
            Self::BindKeys => {
                "Can give the keys listed here another meaning. Saving, undo, Escape and the pause key always keep working."
            }
            Self::AdviseCommands => {
                "Can run its own code before, after or instead of the built-in commands listed here. When that code fails or takes too long, the built-in command runs."
            }
            Self::ReplaceInputChrome => {
                "Can draw the command palette, the command line or text prompts. Zeile still decides what a choice does and shows its real name."
            }
        }
    }
}

impl fmt::Display for CapabilityKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.title())
    }
}

/// One `editor.*` extern and what it lets a plugin do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternCapability {
    /// Qualified name as reported by `export_reaches`, such as `editor.git_stage`.
    pub name: &'static str,
    pub kind: CapabilityKind,
    /// What the call does, phrased to follow "Can ...".
    pub description: &'static str,
}

const fn ext(
    name: &'static str,
    kind: CapabilityKind,
    description: &'static str,
) -> ExternCapability {
    ExternCapability {
        name,
        kind,
        description,
    }
}

/// Every extern declared in `editor.mr`, in declaration order.
pub const EDITOR_EXTERNS: &[ExternCapability] = &[
    ext(
        "editor.buffer_id",
        CapabilityKind::ReadBuffer,
        "identify the open file",
    ),
    ext(
        "editor.buffer_kind",
        CapabilityKind::ReadBuffer,
        "see whether the open file is code or Markdown",
    ),
    ext(
        "editor.buffer_path",
        CapabilityKind::ReadBuffer,
        "read the path of the open file",
    ),
    ext(
        "editor.line_count",
        CapabilityKind::ReadBuffer,
        "count the lines of the open file",
    ),
    ext(
        "editor.cursor_line",
        CapabilityKind::ReadBuffer,
        "see which line your cursor is on",
    ),
    ext(
        "editor.line_text",
        CapabilityKind::ReadBuffer,
        "read lines of the open file",
    ),
    ext(
        "editor.line_start_byte",
        CapabilityKind::ReadBuffer,
        "inspect line byte offsets in the active buffer",
    ),
    ext(
        "editor.symbols_json",
        CapabilityKind::ReadWorkspaceMetadata,
        "read the symbols of the open file",
    ),
    ext(
        "editor.diagnostics_json",
        CapabilityKind::ReadWorkspaceMetadata,
        "read errors and warnings",
    ),
    ext(
        "editor.git_status_json",
        CapabilityKind::ReadWorkspaceMetadata,
        "read git status",
    ),
    ext(
        "editor.git_diff_json",
        CapabilityKind::ReadWorkspaceMetadata,
        "read git diffs",
    ),
    ext(
        "editor.vault_graph_json",
        CapabilityKind::ReadWorkspaceMetadata,
        "read workspace note links and graph metadata",
    ),
    ext(
        "editor.org_agenda_json",
        CapabilityKind::ReadWorkspaceMetadata,
        "read Org-mode headings, TODO states, and schedule dates across the workspace",
    ),
    ext(
        "editor.terminal_snapshot_json",
        CapabilityKind::ReadTerminal,
        "read terminal output and detected errors",
    ),
    ext(
        "editor.projects_json",
        CapabilityKind::ReadWorkspaceMetadata,
        "list your local projects with their branches and changes",
    ),
    ext(
        "editor.agent_activity_json",
        CapabilityKind::ReadAgent,
        "read coding-agent tasks, edits, and logs",
    ),
    ext(
        "editor.stats_json",
        CapabilityKind::ReadStats,
        "read local coding statistics",
    ),
    ext(
        "editor.plugins_registry_json",
        CapabilityKind::ReadWorkspaceMetadata,
        "list installed plugins and themes",
    ),
    ext(
        "editor.list_dir",
        CapabilityKind::ReadWorkspaceMetadata,
        "list the files and folders of the workspace",
    ),
    ext(
        "editor.propose_edit",
        CapabilityKind::EditBuffer,
        "change the text of open files",
    ),
    ext(
        "editor.jump_to",
        CapabilityKind::Navigate,
        "move the cursor to a line",
    ),
    ext("editor.open_file", CapabilityKind::Navigate, "open files"),
    ext(
        "editor.switch_projection",
        CapabilityKind::Navigate,
        "switch between code and Markdown views",
    ),
    ext(
        "editor.set_status",
        CapabilityKind::Navigate,
        "show status messages",
    ),
    ext(
        "editor.notify",
        CapabilityKind::Navigate,
        "show notifications",
    ),
    ext(
        "editor.request_work",
        CapabilityKind::AsyncWork,
        "run timers and tasks in the background",
    ),
    ext(
        "editor.git_stage",
        CapabilityKind::GitMutate,
        "stage files in git",
    ),
    ext(
        "editor.git_unstage",
        CapabilityKind::GitMutate,
        "unstage files in git",
    ),
    ext(
        "editor.git_commit",
        CapabilityKind::GitMutate,
        "create git commits",
    ),
    ext(
        "editor.terminal_open",
        CapabilityKind::Terminal,
        "open terminals and run commands",
    ),
    ext(
        "editor.terminal_send",
        CapabilityKind::Terminal,
        "type into the terminal",
    ),
    ext(
        "editor.switch_project",
        CapabilityKind::Projects,
        "switch the active project",
    ),
    ext(
        "editor.agent_control",
        CapabilityKind::Agent,
        "start, focus, follow, and steer coding agents",
    ),
    ext(
        "editor.plugin_manage",
        CapabilityKind::ManagePlugins,
        "install, update, and remove plugins and themes",
    ),
    ext(
        "editor.forge_list_json",
        CapabilityKind::ReadForge,
        "list open pull and merge requests with their review and CI state",
    ),
    ext(
        "editor.forge_detail_json",
        CapabilityKind::ReadForge,
        "read the description, checks, and comments of a pull or merge request",
    ),
    ext(
        "editor.forge_create",
        CapabilityKind::WriteForge,
        "open pull and merge requests",
    ),
    ext(
        "editor.forge_review",
        CapabilityKind::WriteForge,
        "approve, request changes on, or comment on pull and merge requests",
    ),
    ext(
        "editor.forge_checkout",
        CapabilityKind::GitMutate,
        "check out the branch of a pull or merge request",
    ),
    ext(
        "editor.agent_providers_json",
        CapabilityKind::ReadAgent,
        "list the coding-agent providers and models available on this machine",
    ),
    ext(
        "editor.agent_threads_json",
        CapabilityKind::ReadAgent,
        "read agent threads with their provider, model, worktree branch, turns, and pending approvals",
    ),
    ext(
        "editor.cursor_byte",
        CapabilityKind::ReadBuffer,
        "see the exact cursor position in the open file",
    ),
    ext(
        "editor.buffer_revision",
        CapabilityKind::ReadBuffer,
        "see when the open file last changed",
    ),
    ext(
        "editor.selections_json",
        CapabilityKind::ReadBuffer,
        "read every cursor and selection in the open file",
    ),
    ext(
        "editor.workspace_json",
        CapabilityKind::ReadWorkspaceMetadata,
        "list open files and editor panes",
    ),
    ext(
        "editor.set_selections",
        CapabilityKind::Navigate,
        "move and change your cursors and selections",
    ),
    ext(
        "editor.apply_edits",
        CapabilityKind::EditBuffer,
        "change the text of the open file in one undoable step",
    ),
    ext(
        "editor.split_pane",
        CapabilityKind::Navigate,
        "split the editor into panes",
    ),
    ext(
        "editor.focus_pane",
        CapabilityKind::Navigate,
        "move focus between panes",
    ),
    ext(
        "editor.show_buffer",
        CapabilityKind::Navigate,
        "show files that are already open",
    ),
    ext(
        "editor.line_ending",
        CapabilityKind::ReadBuffer,
        "read the exact line breaks",
    ),
    ext(
        "editor.storage_get",
        CapabilityKind::ReadStorage,
        "read values it saved for this project",
    ),
    ext(
        "editor.storage_set",
        CapabilityKind::WriteStorage,
        "save values for this project",
    ),
    ext(
        "editor.storage_remove",
        CapabilityKind::WriteStorage,
        "delete values it saved for this project",
    ),
    ext(
        "editor.emit_signal",
        CapabilityKind::SignalPlugins,
        "send small named signals to plugins that subscribed to them",
    ),
    ext(
        "editor.syntax_query",
        CapabilityKind::ReadBuffer,
        "read the syntax tree of the open file",
    ),
    ext(
        "editor.appearance",
        CapabilityKind::ReadWorkspaceMetadata,
        "read available themes and keymaps and which are active",
    ),
    ext(
        "editor.read_workspace_file",
        CapabilityKind::ReadWorkspaceFiles,
        "read workspace text files you allowed in the background",
    ),
    ext(
        "editor.fetch_https",
        CapabilityKind::FetchWeb,
        "fetch HTTPS addresses you allowed in the background",
    ),
    ext(
        "editor.call_original",
        CapabilityKind::AdviseCommands,
        "run the built-in command it stands in for",
    ),
];

/// Look up a qualified extern name, or a declared reach such as `"keys:C-j"`
/// ([`crate::Extensions::declared_reaches`]).
pub fn capability_of(extern_name: &str) -> Option<&'static ExternCapability> {
    EDITOR_EXTERNS
        .iter()
        .find(|c| c.name == extern_name)
        .or_else(|| crate::overrides::declared_capability(extern_name))
}

/// Union of the externs a set of exports can reach, grouped by capability.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CapabilitySummary {
    pub kinds: BTreeSet<CapabilityKind>,
    /// Known `editor.*` externs that are reachable.
    pub externs: BTreeSet<String>,
    /// Reachable externs outside this ABI. Hosts must refuse to load such a plugin.
    pub unknown: BTreeSet<String>,
}

impl CapabilitySummary {
    /// Build a summary from qualified extern names, as returned by `export_reaches`.
    pub fn from_reaches<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut out = Self::default();
        for name in names {
            let name = name.as_ref();
            match capability_of(name) {
                Some(cap) => {
                    out.kinds.insert(cap.kind);
                    out.externs.insert(name.to_owned());
                }
                None => {
                    out.unknown.insert(name.to_owned());
                }
            }
        }
        out
    }

    /// Union of `export_reaches` over `exports`; exports the program lacks are skipped.
    pub fn for_exports(program: &Program, exports: &[&str]) -> Self {
        Self::from_reaches(
            exports
                .iter()
                .filter_map(|export| export_reaches(program, export))
                .flatten(),
        )
    }

    /// Union of `export_reaches` over `exports` plus keys and advice declared in
    /// `extensions` ([`crate::Extensions::declared_reaches`]).
    pub fn for_plugin(program: &Program, exports: &[&str], extensions: &crate::Extensions) -> Self {
        let calls = exports
            .iter()
            .filter_map(|export| export_reaches(program, export))
            .flatten();
        Self::from_reaches(calls.chain(extensions.declared_reaches()))
    }

    /// [`Self::for_plugin`] for a compiled plugin module.
    pub fn for_module(module: &crate::CompiledModule, exports: &[&str]) -> Self {
        Self::for_plugin(&module.program, exports, &module.extensions)
    }

    /// No reachable host calls at all (required for `config.mr`).
    pub fn is_pure(&self) -> bool {
        self.externs.is_empty() && self.unknown.is_empty()
    }

    pub fn has(&self, kind: CapabilityKind) -> bool {
        self.kinds.contains(&kind)
    }

    /// Whether the qualified extern `name` is reachable.
    pub fn reaches(&self, name: &str) -> bool {
        self.externs.contains(name) || self.unknown.contains(name)
    }

    /// Externs reachable now that were not reachable in `previous` (lockfile growth).
    pub fn added_since(&self, previous: &Self) -> BTreeSet<String> {
        self.externs
            .iter()
            .chain(&self.unknown)
            .filter(|name| !previous.reaches(name))
            .cloned()
            .collect()
    }

    /// Plain-English lines for a permission prompt, one per capability kind, such as
    /// `"Change git: can stage files in git, unstage files in git (editor.git_stage, editor.git_unstage)"`.
    pub fn describe(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for kind in CapabilityKind::ALL {
            let members: Vec<&ExternCapability> = EDITOR_EXTERNS
                .iter()
                .filter(|c| c.kind == kind && self.externs.contains(c.name))
                .collect();
            let declared: Vec<String> = self
                .externs
                .iter()
                .filter(|name| capability_of(name).is_some_and(|c| c.kind == kind))
                .filter_map(|name| crate::overrides::describe_declared(name))
                .collect();
            if !declared.is_empty() {
                lines.push(format!("{}: can {}", kind.title(), declared.join(", ")));
            }
            if members.is_empty() {
                continue;
            }
            let what: Vec<&str> = members.iter().map(|c| c.description).collect();
            let names: Vec<&str> = members.iter().map(|c| c.name).collect();
            lines.push(format!(
                "{}: can {} ({})",
                kind.title(),
                what.join(", "),
                names.join(", ")
            ));
        }
        for name in &self.unknown {
            lines.push(format!("Unknown host call: {name}"));
        }
        if lines.is_empty() {
            lines.push("No access: this code cannot call into the editor.".to_owned());
        }
        lines
    }
}
