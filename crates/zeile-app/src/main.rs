#![forbid(unsafe_code)]
//! `zeile [files_or_dir...]`: the Zeile editor.
//!
//! With no arguments Zeile restores the last session for the current directory, or opens a
//! welcome workspace. `zeile init|plugin|theme|stats|projects|doctor` run headless
//! subcommands (see [`cli`]). `--snap PATH --scene NAME` renders a scene headlessly
//! (Rune's own flags); see [`scenes::SCENES`] for the names.

mod cli;
mod controller;
mod convert;
mod git_workbench;
mod inspector;
mod notes;
mod overlay;
mod plugins;
mod reviews;
mod scenes;
mod session;
mod settings;
mod shell;
mod studio;
#[cfg(test)]
mod tests;
mod themes;

use std::path::PathBuf;

use controller::{Controller, ControllerOptions};
use zeile_ui_rune::LaunchSpec;

const USAGE: &str = "\
usage: zeile [FILE|DIR]...
       zeile COMMAND [ARGS] [--json]

Opens files (or a directory as the workspace root). Without arguments, restores the last
session for the current directory or opens a welcome workspace. To open a file named like
a command, write `./doctor`.

Options:
  -V, --version          print the version
  -h, --help             print this help
  --snap PATH --scene S  render scene S headlessly. Scenes:
                           code       Rust with tabs, git gutter, a warning, and the outline
                           markdown   rich Markdown with a live Mermaid diagram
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
                           git_workbench  the full-canvas Git Workbench with hunk controls
                           settings   the Config Studio with the live typography card
                           reviews    the Git Workbench's Reviews tab on a pull request
  --theme NAME           paint the scene in theme NAME, such as tokyo-night
";

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.iter().any(|a| a == "--version" || a == "-V") {
        println!("zeile {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if raw.iter().any(|a| a == "-h" || a == "--help") {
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
    let (root, files): (PathBuf, Vec<PathBuf>) = match args.as_slice() {
        [dir] if dir.is_dir() => (dir.clone(), Vec::new()),
        _ => (cwd, args.into_iter().filter(|p| !p.is_dir()).collect()),
    };
    // `/tmp` is `/private/tmp` on macOS: use the real path so sessions and `repot`
    // project paths agree with the workspace root.
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let opts = if scripted {
        ControllerOptions::isolated(&root)
    } else {
        ControllerOptions::interactive(&root)
    };
    let mut c = Controller::new(opts);
    if scripted {
        c.scene_theme = scene_theme(&raw);
    } else {
        c.restore_preferences();
    }
    if !files.is_empty() {
        for f in &files {
            if let Err(e) = c.open_path(f) {
                eprintln!("zeile: {e}");
            }
        }
        c.drop_empty_scratch();
    } else if scripted {
        scenes::welcome(&mut c);
    } else if c.restore_session() == 0 {
        // Nothing to come back to: the start page greets, over the welcome workspace.
        scenes::welcome(&mut c);
        c.open_start_page();
    }
    let launch = LaunchSpec {
        title: "Zeile",
        size: (1440.0, 900.0),
        scenes: scenes::SCENES.to_vec(),
        rune_args: None,
    };
    if let Err(e) = zeile_ui_rune::try_run(Box::new(c), launch) {
        eprintln!("zeile: {e}");
        std::process::exit(1);
    }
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
