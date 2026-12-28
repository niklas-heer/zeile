#![forbid(unsafe_code)]
//! `zeile [files_or_dir...]`: the Zeile editor.
//!
//! With no arguments Zeile restores the last session for the current directory, or opens a
//! Start Page. `zeile init|plugin|theme|stats|projects|doctor|env` run headless
//! subcommands, and `zeile live|mcp` change a running editor (see [`cli`]). `--snap PATH --scene NAME` renders a scene headlessly
//! (Rune's own flags); see [`scenes::SCENES`] for the names.

mod advice;
mod agents;
mod appearance;
mod authoring;
mod cli;
mod controller;
mod convert;
mod data_access;
mod environments;
mod extensions;
mod gallery;
mod git_workbench;
mod inspector;
mod languages;
mod live;
mod live_notes;
mod notes;
mod overlay;
mod panels;
mod plugin_catalog;
mod plugin_editing;
mod plugin_storage;
mod plugins;
mod popup;
mod projections;
mod registry;
mod replacements;
mod reviews;
mod scenes;
mod session;
mod settings;
mod shell;
mod studio;
mod styles;
mod syntax_queries;
mod templates;
#[cfg(test)]
mod tests;
mod themes;

use std::path::{Path, PathBuf};

use controller::{Controller, ControllerOptions};
use zeile_ui_rune::LaunchSpec;

const USAGE: &str = "\
usage: zeile [FILE|DIR]...
       zeile COMMAND [ARGS] [--json]

Opens files (or a directory as the workspace root). Without arguments, restores the last
session for the current directory or opens the Start Page. To open a file named like
a command, write `./doctor`.

Options:
  -V, --version          print the version
  -h, --help             print this help
  --snap PATH --scene S  render scene S headlessly. Scenes:
                           code       Rust with tabs, git gutter, a warning, and the outline
                           markdown   rich Markdown with a live Mermaid diagram
                           live_notes Markdown and its linked Rust function side by side
                           compact    compact editor with tabs and breadcrumbs
                           compare    two agent results side by side
                           morrow     plugin editor with test results
                           csv        sort sales and edit a cell in a Morrow dashboard
                           charts     Markdown tables as clickable charts
                           form       edit INI settings with native form controls
                           packing    language diagnostics and completion in Morrow
                           worklog    project timeline and log filters
                           workshop   change and try the buffer switcher in a sandbox
                           pulse      interactive weekly tracker written in Morrow
                           drawing    interactive Morrow charts, diagrams and sketch pad
                           syntax     grow a Rust selection with Tree-sitter and Morrow
                           structural Morrow motions, selections and text objects
                           layout     left sidebar and bottom toolbar
                           board      Morrow task board over a Markdown checklist
                           time_travel replay a Morrow plugin with a different input
                           git        the Morrow git status buffer with a diff preview
                           palette    the unified palette with a live file preview
                           stress     a 100,000-line buffer
                           themes     the live theme picker previewing Catppuccin Mocha
                           inspector  the plugin, config, and key inspector
                           org        a rich Org roadmap with the Morrow agenda
                           graph      a 9-note vault with the native knowledge graph
                           zen        distraction-free zen mode on a Markdown note
                           agent      Agent Studio following a live agent edit
                           terminal   the terminal drawer with clickable test errors
                           wrapped    your year in Zeile: hours, languages, projects
                           start      the start page: keymap homes, themes, projects
                           whichkey   the which-key sheet after `space`
                           light      the code scene in Zeile Light
                           clay       every part restyled by the examples/clay config
                           git_workbench  the full-canvas Git Workbench with hunk controls
                           settings   the Config Studio with the live typography card
                           reviews    the Git Workbench's Reviews tab on a pull request
                           live       a panel and a status item an agent added to the window
                           panels     three plugin panels that share the right edge
  --theme NAME           paint the scene in theme NAME, such as tokyo-night
";

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.iter().any(|a| a == "--version" || a == "-V") {
        println!("zeile {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if !cli::has_own_help(&raw) && raw.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}\n{}", cli::SUBCOMMAND_USAGE);
        return;
    }
    if let Some(code) = cli::run(&raw) {
        std::process::exit(code);
    }
    let scripted = raw
        .iter()
        .any(|a| a.starts_with("--snap") || a.starts_with("--scene"))
        || zeile_ui_rune::is_headless();
    let args: Vec<PathBuf> = zeile_ui_rune::cli_extra_args()
        .into_iter()
        .filter(|a| !a.starts_with('-'))
        .map(PathBuf::from)
        .collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let named = matches!(args.as_slice(), [dir] if dir.is_dir());
    let (root, files, launched_from_root) = resolve_launch_target(args, cwd, home.clone());
    let project = scripted || opens_project(&root, named, home.as_deref());
    // `/tmp` is `/private/tmp` on macOS: use the real path so sessions and `repot`
    // project paths agree with the workspace root.
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let mut opts = if scripted {
        ControllerOptions::isolated(&root)
    } else {
        ControllerOptions::interactive(&root)
    };
    opts.project = project;
    let mut c = Controller::new(opts);
    if scripted {
        c.scene_theme = scene_theme(&raw);
    } else {
        c.restore_preferences();
    }
    if !files.is_empty() {
        for e in c.open_cli_paths(&files) {
            eprintln!("zeile: {e}");
        }
    } else if scripted {
        scenes::welcome(&mut c);
    } else if launched_from_root || c.restore_session() == 0 {
        // Nothing to come back to (or launched from Finder/launcher at `/`):
        // greet on the start page with recent projects ready to pick.
        c.open_start_page();
    }
    // Coding agents can only join a window with a person in front of it.
    if !scripted
        && let Err(e) = zeile_services::live::live_runtime_dir().and_then(|dir| c.start_live(&dir))
    {
        eprintln!("zeile: live sessions are off: {e}");
    }
    let launch = LaunchSpec {
        // Inside `zeile env launch NAME` the title names the environment.
        title: environments::window_title()
            .map_or("Zeile", |title| Box::leak(title.into_boxed_str())),
        size: (1440.0, 900.0),
        scenes: scenes::SCENES.to_vec(),
        rune_args: None,
    };
    #[cfg(target_os = "macos")]
    if !scripted {
        zeile_app::prepare_launch();
    }
    if let Err(e) = zeile_ui_rune::try_run(Box::new(c), launch) {
        eprintln!("zeile: {e}");
        std::process::exit(1);
    }
}

/// Chooses `(workspace_root, files, launched_from_root)` from CLI arguments and cwd.
///
/// Finder, Spotlight, and desktop launchers start GUI bundles with cwd set to `/`.
/// Falling back to `$HOME` (or a passed file's parent) prevents indexing the entire
/// filesystem root while still landing cleanly on the Start Page.
fn resolve_launch_target(
    args: Vec<PathBuf>,
    cwd: PathBuf,
    home: Option<PathBuf>,
) -> (PathBuf, Vec<PathBuf>, bool) {
    match args.as_slice() {
        [dir] if dir.is_dir() => (dir.clone(), Vec::new(), false),
        _ => {
            let files: Vec<PathBuf> = args.into_iter().filter(|p| !p.is_dir()).collect();
            let launched_from_root = cwd.parent().is_none();
            if let Some(first) = files.first()
                && launched_from_root
                && let Some(parent) = first.parent().filter(|p| !p.as_os_str().is_empty())
            {
                return (parent.to_path_buf(), files, false);
            }
            if files.is_empty() && launched_from_root {
                let fallback = home.filter(|h| h.is_dir()).unwrap_or(cwd);
                return (fallback, files, true);
            }
            (cwd, files, false)
        }
    }
}

/// Whether someone means to work in `root`. An app launcher or a fresh terminal also starts
/// Zeile in the home folder, and it must not look through all of that. `zeile ~` still does.
fn opens_project(root: &Path, named: bool, home: Option<&Path>) -> bool {
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    named || (root.parent().is_some() && home.is_none_or(|home| real(home) != real(root)))
}

/// The theme named by `--theme NAME` or `--theme=NAME` for a scripted render. `dark` and
/// `light` are Rune's own values for the system appearance and name no theme.
fn scene_theme(raw: &[String]) -> Option<String> {
    let mut args = raw.iter();
    let mut found = None;
    while let Some(arg) = args.next() {
        let value = match arg.strip_prefix("--theme") {
            Some("") => args.next().map(String::as_str),
            Some(rest) => rest.strip_prefix('='),
            None => None,
        };
        if let Some(value) = value {
            found = Some(value);
        }
    }
    found
        .filter(|name| !matches!(*name, "" | "dark" | "light"))
        .map(str::to_owned)
}

#[cfg(test)]
#[path = "../../zeile-services/tests/script/mod.rs"]
mod test_script;

/// A fresh, empty directory under the system temp dir for one test.
#[cfg(test)]
pub(crate) fn test_dir(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("zeile-app-{}-{name}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create test dir");
    dir
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    #[test]
    fn finder_launch_at_filesystem_root_falls_back_to_home() {
        let home = test_dir("finder-home");
        let (root, files, from_root) =
            resolve_launch_target(Vec::new(), PathBuf::from("/"), Some(home.clone()));
        assert_eq!(root, home);
        assert!(files.is_empty());
        assert!(from_root);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn finder_launch_with_file_uses_its_parent_directory() {
        let dir = test_dir("finder-file");
        let file = dir.join("note.md");
        std::fs::write(&file, "# hi\n").expect("write");
        let (root, files, from_root) =
            resolve_launch_target(vec![file.clone()], PathBuf::from("/"), None);
        assert_eq!(root, dir);
        assert_eq!(files, vec![file]);
        assert!(!from_root);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_chosen_folder_is_a_project() {
        let home = test_dir("opens-project");
        let project = home.join("notes");
        std::fs::create_dir_all(&project).expect("create");
        let opens = |root: &Path, named| opens_project(root, named, Some(&home));
        assert!(opens(&project, false), "a terminal in a project");
        assert!(!opens(&home, false), "the Dock, or a fresh terminal");
        assert!(!opens(Path::new("/"), false));
        assert!(opens(&home, true), "`zeile ~` asks for it");
        assert!(opens_project(&home, false, None));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn terminal_launch_keeps_working_directory() {
        let dir = test_dir("terminal-cwd");
        let (root, files, from_root) =
            resolve_launch_target(Vec::new(), dir.clone(), Some(PathBuf::from("/tmp")));
        assert_eq!(root, dir);
        assert!(files.is_empty());
        assert!(!from_root);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
