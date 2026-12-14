//! Shareable environments: `zeile env list|preview|launch|switch|rollback|export|import|remove`.
//!
//! An environment is a portable set of Morrow sources: `config.mr` (theme, keymap, key
//! bindings, layout and the plugin list), loose plugin files, theme files and shared
//! modules. It never carries plugin approvals, secrets, sessions, stats, plugin storage or
//! symbolic links.
//!
//! - **Profiles** live in `~/.config/zeile/environments/<name>/`, with the sources under
//!   `config/` and the profile's own sessions and stats under `data/`. `launch` starts the
//!   editor with [`zeile_protocol::ENVIRONMENT_HOME_ENV`] pointing there, so trying an
//!   environment never touches the user's own profile.
//! - **Switch** makes an environment the user's own setup. It first moves the current
//!   `config.mr`, `plugins/`, `themes/` and `modules/` (and a copy of the approval
//!   lockfile) into a backup, and `rollback` puts them back. A rollback is itself backed
//!   up, so running it twice returns to the environment.
//! - **Import** checks a `.zeile-env.json` bundle statically: exact file paths, size
//!   limits, the credential scanner of `plugin pack`, and Morrow compilation with
//!   `config()` and `theme()` required to be pure. Nothing in the bundle runs.
//! - Plugin approvals stay with the existing capability lockfile. A profile inherits an
//!   approval only for byte-identical plugin code, and `switch` revokes an approval whose
//!   plugin code the environment replaces, so changed code asks again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;
use zeile_plugin_host::CapabilityLockfile;
use zeile_protocol::{
    CONFIG_EXPORT, CapabilitySummary, EditorConfig, InMemoryModules, PLUGIN_EXPORTS, THEME_EXPORT,
};

use crate::cli::{CliEnv, Failure, Report, resolve};

/// `format` of an environment bundle.
pub(crate) const BUNDLE_FORMAT: &str = "zeile-environment";
/// The bundle version this build reads and writes.
pub(crate) const BUNDLE_VERSION: u32 = 1;
/// File name suffix of an environment bundle.
pub(crate) const BUNDLE_EXTENSION: &str = ".zeile-env.json";

const MAX_FILES: usize = 64;
const MAX_FILE_BYTES: usize = 512 * 1024;
const MAX_BUNDLE_BYTES: usize = 4 * 1024 * 1024;
const MAX_TITLE_CHARS: usize = 60;
const MAX_DESCRIPTION_CHARS: usize = 400;
/// Name of a profile's metadata file.
const PROFILE_META: &str = "environment.json";
const BACKUPS_DIR: &str = ".backups";
const CURRENT_FILE: &str = ".current";
/// What `switch` moves aside, by bundle key prefix.
const SWITCH_ITEMS: [&str; 4] = ["config.mr", "plugins", "themes", "modules"];

// ----- bundle ------------------------------------------------------------------------

/// A portable environment: metadata plus Morrow sources by bundle path.
///
/// Paths are exactly `config.mr`, `plugins/<name>.mr`, `themes/<name>.mr` or
/// `modules/<name>.mr`. Unknown fields are refused, so a bundle cannot smuggle approvals
/// or other state past the reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnvironmentBundle {
    pub(crate) format: String,
    pub(crate) version: u32,
    pub(crate) name: String,
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) description: String,
    pub(crate) files: BTreeMap<String, String>,
}

impl EnvironmentBundle {
    fn new(name: &str, title: &str, description: &str, files: BTreeMap<String, String>) -> Self {
        Self {
            format: BUNDLE_FORMAT.to_owned(),
            version: BUNDLE_VERSION,
            name: name.to_owned(),
            title: title.to_owned(),
            description: description.to_owned(),
            files,
        }
    }

    /// Parses bundle JSON without checking it; see [`inspect`].
    pub(crate) fn from_json(text: &str) -> Result<Self, String> {
        if text.len() > MAX_BUNDLE_BYTES {
            return Err(format!(
                "bundle is larger than {} MiB",
                MAX_BUNDLE_BYTES / 1024 / 1024
            ));
        }
        serde_json::from_str(text).map_err(|e| format!("not an environment bundle: {e}"))
    }

    /// Pretty JSON with files in path order, so repeated exports are byte-identical.
    pub(crate) fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into());
        text.push('\n');
        text
    }

    fn modules(&self) -> InMemoryModules {
        InMemoryModules(
            self.files
                .iter()
                .filter_map(|(path, text)| {
                    let name = path.strip_prefix("modules/")?.strip_suffix(".mr")?;
                    Some((name.to_owned(), text.clone()))
                })
                .collect(),
        )
    }

    fn named(&self, dir: &str) -> Vec<(&str, &str)> {
        let prefix = format!("{dir}/");
        self.files
            .iter()
            .filter_map(|(path, text)| {
                let name = path.strip_prefix(&prefix)?.strip_suffix(".mr")?;
                Some((name, text.as_str()))
            })
            .collect()
    }

    fn config_source(&self) -> &str {
        self.files.get("config.mr").map_or("", String::as_str)
    }
}

/// What the static check of a bundle found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Inspection {
    pub(crate) plugins: Vec<PluginInfo>,
    pub(crate) themes: Vec<String>,
    pub(crate) modules: Vec<String>,
}

/// One bundled plugin and the editor access it can reach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PluginInfo {
    pub(crate) name: String,
    /// Plain-English capability lines, as the permission prompt shows them.
    pub(crate) capabilities: Vec<String>,
    /// SHA-256 of the plugin with its shared modules, as the approval lockfile records it.
    pub(crate) sha256: String,
}

/// Checks a bundle without running any of it: metadata, exact paths, sizes, credentials,
/// and Morrow compilation (`config()` and every `theme()` must be pure).
pub(crate) fn inspect(bundle: &EnvironmentBundle) -> Result<Inspection, String> {
    if bundle.format != BUNDLE_FORMAT {
        return Err(format!(
            "unknown format `{}` (expected `{BUNDLE_FORMAT}`)",
            bundle.format
        ));
    }
    if bundle.version != BUNDLE_VERSION {
        return Err(format!(
            "bundle version {} is not supported (this Zeile reads version {BUNDLE_VERSION})",
            bundle.version
        ));
    }
    validate_env_name(&bundle.name)?;
    check_text_field("title", &bundle.title, MAX_TITLE_CHARS)?;
    check_text_field("description", &bundle.description, MAX_DESCRIPTION_CHARS)?;
    if bundle.files.len() > MAX_FILES {
        return Err(format!("too many files (at most {MAX_FILES})"));
    }
    let mut total = 0;
    for (path, text) in &bundle.files {
        check_bundle_path(path)?;
        if text.len() > MAX_FILE_BYTES {
            return Err(format!(
                "`{path}` is larger than {} KiB",
                MAX_FILE_BYTES / 1024
            ));
        }
        total += text.len();
        zeile_services::check_shareable_text(path, text)
            .map_err(|e| e.replace("refusing to pack", "refusing"))?;
    }
    if total > MAX_BUNDLE_BYTES {
        return Err(format!(
            "files total more than {} MiB",
            MAX_BUNDLE_BYTES / 1024 / 1024
        ));
    }
    if !bundle.files.contains_key("config.mr") {
        return Err("an environment needs a `config.mr`".into());
    }
    let modules = bundle.modules();
    let pure = |path: &str, source: &str, export: &str| -> Result<(), String> {
        let resolved = zeile_protocol::resolve_shared(source, &modules)
            .map_err(|e| format!("`{path}`: {e}"))?;
        let module = resolved
            .compile(false)
            .map_err(|e| format!("`{path}`: {e}"))?;
        if module.program.find_export(export).is_none() {
            return Err(format!("`{path}` must export `pub pure fn {export}()`"));
        }
        let reach = CapabilitySummary::for_exports(&module.program, &[export]);
        if !reach.is_pure() {
            return Err(format!(
                "`{path}`: `{export}()` must be pure but can reach {}",
                reach
                    .externs
                    .iter()
                    .chain(&reach.unknown)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        Ok(())
    };
    pure("config.mr", bundle.config_source(), CONFIG_EXPORT)?;
    for (name, source) in bundle.named("themes") {
        pure(&format!("themes/{name}.mr"), source, THEME_EXPORT)?;
    }
    for (name, source) in bundle.named("modules") {
        // A module compiles on its own so a broken one is reported by its own path.
        zeile_protocol::resolve_shared(source, &modules)
            .and_then(|resolved| resolved.compile(false))
            .map_err(|e| format!("`modules/{name}.mr`: {e}"))?;
    }
    let mut plugins = Vec::new();
    for (name, source) in bundle.named("plugins") {
        let path = format!("plugins/{name}.mr");
        let resolved = zeile_protocol::resolve_shared(source, &modules)
            .map_err(|e| format!("`{path}`: {e}"))?;
        let module = resolved
            .compile_plugin(false)
            .map_err(|e| format!("`{path}`: {e}"))?;
        let summary = CapabilitySummary::for_exports(&module.program, PLUGIN_EXPORTS);
        plugins.push(PluginInfo {
            name: name.to_owned(),
            capabilities: summary.describe(),
            sha256: resolved.sha256(),
        });
    }
    Ok(Inspection {
        plugins,
        themes: bundle
            .named("themes")
            .into_iter()
            .map(|(n, _)| n.to_owned())
            .collect(),
        modules: bundle
            .named("modules")
            .into_iter()
            .map(|(n, _)| n.to_owned())
            .collect(),
    })
}

/// `[a-z0-9][a-z0-9_-]{0,39}`: safe as a folder and file name on every platform.
pub(crate) fn validate_env_name(name: &str) -> Result<(), String> {
    let ok = (1..=40).contains(&name.len())
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid environment name `{name}`: use 1 to 40 lowercase letters, digits, `-` or `_`"
        ))
    }
}

fn check_text_field(field: &str, text: &str, max: usize) -> Result<(), String> {
    if text.chars().count() > max {
        return Err(format!("{field} is longer than {max} characters"));
    }
    if text.chars().any(char::is_control) {
        return Err(format!("{field} contains control characters"));
    }
    Ok(())
}

/// Accepts only the four shapes an environment can hold, with validated names. There are
/// no nested folders, so `..`, absolute paths and backslashes never reach the disk.
fn check_bundle_path(path: &str) -> Result<(), String> {
    if path == "config.mr" {
        return Ok(());
    }
    let bad = || {
        format!(
            "`{path}` is not allowed: an environment holds only config.mr, plugins/<name>.mr, themes/<name>.mr and modules/<name>.mr"
        )
    };
    let (dir, file) = path.split_once('/').ok_or_else(bad)?;
    let name = file.strip_suffix(".mr").ok_or_else(bad)?;
    match dir {
        "plugins" => {
            if !zeile_protocol::is_valid_plugin_name(name) {
                return Err(bad());
            }
            if zeile_services::is_reserved_builtin_name(name) || name == "inspector" {
                return Err(format!(
                    "`{path}`: `{name}` is a built-in plugin name and cannot be replaced"
                ));
            }
            Ok(())
        }
        "modules" if zeile_protocol::is_valid_plugin_name(name) => Ok(()),
        "themes" if is_valid_theme_name(name) => Ok(()),
        _ => Err(bad()),
    }
}

fn is_valid_theme_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

// ----- examples ----------------------------------------------------------------------

/// A named environment that ships with Zeile.
pub(crate) struct Example {
    pub(crate) name: &'static str,
    pub(crate) title: &'static str,
    pub(crate) description: &'static str,
    pub(crate) files: &'static [(&'static str, &'static str)],
}

impl Example {
    pub(crate) fn bundle(&self) -> EnvironmentBundle {
        EnvironmentBundle::new(
            self.name,
            self.title,
            self.description,
            self.files
                .iter()
                .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
                .collect(),
        )
    }
}

/// Writer, Engineer, Research, Studio and Minimal.
pub(crate) const EXAMPLES: [Example; 5] = [
    Example {
        name: "writer",
        title: "Writer",
        description: "Long-form prose: VS Code keys, large type on warm paper, no line numbers, outline on the left, and a daily writing tracker.",
        files: &[
            (
                "config.mr",
                include_str!("../../../presets/environments/writer/config.mr"),
            ),
            (
                "themes/paper-ink.mr",
                include_str!("../../../presets/environments/writer/themes/paper-ink.mr"),
            ),
            (
                "plugins/pulse.mr",
                include_str!("../../../examples/pulse/src/pulse.mr"),
            ),
        ],
    },
    Example {
        name: "engineer",
        title: "Engineer",
        description: "A dense code workbench: Helix keys, Tokyo Night, relative numbers, every built-in tool, diagnostics on the right, and structural motions.",
        files: &[
            (
                "config.mr",
                include_str!("../../../presets/environments/engineer/config.mr"),
            ),
            (
                "plugins/structural_editing.mr",
                include_str!("../../../examples/structural_editing/src/structural_editing.mr"),
            ),
        ],
    },
    Example {
        name: "research",
        title: "Research",
        description: "Notes and synthesis: Emacs keys with a shared C-c module, a light reading theme, knowledge graph, Org agenda, and a Markdown task board.",
        files: &[
            (
                "config.mr",
                include_str!("../../../presets/environments/research/config.mr"),
            ),
            (
                "modules/research_keys.mr",
                include_str!("../../../presets/environments/research/modules/research_keys.mr"),
            ),
            (
                "plugins/task_board.mr",
                include_str!("../../../examples/task_board/src/task_board.mr"),
            ),
        ],
    },
    Example {
        name: "studio",
        title: "Studio",
        description: "Creative coding: Zed keys, a neon night theme, gliding caret, and the drawing canvas docked under the panes.",
        files: &[
            (
                "config.mr",
                include_str!("../../../presets/environments/studio/config.mr"),
            ),
            (
                "themes/studio-neon.mr",
                include_str!("../../../presets/environments/studio/themes/studio-neon.mr"),
            ),
            (
                "plugins/drawing.mr",
                include_str!("../../../examples/drawing/src/drawing.mr"),
            ),
        ],
    },
    Example {
        name: "minimal",
        title: "Minimal",
        description: "Just the text: Neovim keys, Nord, no toolbar, tabs or breadcrumb, and three essential plugins.",
        files: &[(
            "config.mr",
            include_str!("../../../presets/environments/minimal/config.mr"),
        )],
    },
];

pub(crate) fn example(name: &str) -> Option<&'static Example> {
    EXAMPLES.iter().find(|e| e.name == name)
}

// ----- paths -------------------------------------------------------------------------

/// Where one setup keeps its sources: the user's own, or a profile's `config/` folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Targets {
    pub(crate) config_file: PathBuf,
    pub(crate) plugins_dir: PathBuf,
    pub(crate) themes_dir: PathBuf,
    pub(crate) modules_dir: PathBuf,
    pub(crate) lockfile: PathBuf,
}

impl Targets {
    /// The layout inside a profile's `config/` folder, matching
    /// [`zeile_protocol::environment_config_dir`].
    pub(crate) fn in_dir(dir: &Path) -> Self {
        Self {
            config_file: dir.join("config.mr"),
            plugins_dir: dir.join("plugins"),
            themes_dir: dir.join("themes"),
            modules_dir: dir.join("modules"),
            lockfile: dir.join("capabilities.json"),
        }
    }

    fn item(&self, key: &str) -> &Path {
        match key {
            "config.mr" => &self.config_file,
            "plugins" => &self.plugins_dir,
            "themes" => &self.themes_dir,
            _ => &self.modules_dir,
        }
    }

    fn file_for(&self, bundle_path: &str) -> PathBuf {
        match bundle_path.split_once('/') {
            Some(("plugins", file)) => self.plugins_dir.join(file),
            Some(("themes", file)) => self.themes_dir.join(file),
            Some((_, file)) => self.modules_dir.join(file),
            None => self.config_file.clone(),
        }
    }
}

/// Every folder `zeile env` reads or writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnvPaths {
    /// `~/.config/zeile/environments`: one folder per profile, plus backups.
    pub(crate) root: PathBuf,
    /// The user's own setup, which `switch` replaces and `rollback` restores.
    pub(crate) user: Targets,
    /// The profile this process runs inside, if any.
    pub(crate) inside: Option<PathBuf>,
}

impl EnvPaths {
    /// From the CLI paths. With `system`, the root ignores an active environment so
    /// `zeile env` inside a launched profile still sees every profile.
    pub(crate) fn from_cli(env: &CliEnv) -> Result<Self, String> {
        let config_file = env
            .config_path
            .clone()
            .ok_or("no config directory (set HOME or XDG_CONFIG_HOME)")?;
        let config_dir = config_file
            .parent()
            .map(Path::to_path_buf)
            .ok_or("config path has no folder")?;
        let (root, inside) = if env.system {
            let root = real_config_dir().unwrap_or_else(|| config_dir.clone());
            (
                root.join("environments"),
                zeile_protocol::environment_home(),
            )
        } else {
            (config_dir.join("environments"), None)
        };
        let lockfile = if env.system && inside.is_none() {
            crate::session::default_lockfile_path()
        } else {
            None
        }
        .unwrap_or_else(|| config_dir.join("capabilities.json"));
        Ok(Self {
            root,
            user: Targets {
                plugins_dir: env
                    .plugins_dir
                    .clone()
                    .unwrap_or_else(|| config_dir.join("plugins")),
                themes_dir: env
                    .themes_dir
                    .clone()
                    .unwrap_or_else(|| config_dir.join("themes")),
                modules_dir: config_dir.join("modules"),
                config_file,
                lockfile,
            },
            inside,
        })
    }

    pub(crate) fn from_controller(opts: &crate::controller::ControllerOptions) -> Option<Self> {
        let config_file = match &opts.config_path {
            Some(p) => p.clone(),
            None if opts.system => real_config_dir()?.join("config.mr"),
            None => return None,
        };
        let config_dir = config_file.parent()?.to_path_buf();
        let (root, inside) = if opts.system {
            let root = real_config_dir().unwrap_or_else(|| config_dir.clone());
            (
                root.join("environments"),
                zeile_protocol::environment_home(),
            )
        } else {
            (config_dir.join("environments"), None)
        };
        let lockfile = opts
            .lockfile_path
            .clone()
            .or_else(|| {
                (opts.system && inside.is_none())
                    .then(crate::session::default_lockfile_path)
                    .flatten()
            })
            .unwrap_or_else(|| config_dir.join("capabilities.json"));
        Some(Self {
            root,
            user: Targets {
                plugins_dir: opts
                    .plugin_dir
                    .clone()
                    .unwrap_or_else(|| config_dir.join("plugins")),
                themes_dir: opts
                    .themes_dir
                    .clone()
                    .unwrap_or_else(|| config_dir.join("themes")),
                modules_dir: config_dir.join("modules"),
                config_file,
                lockfile,
            },
            inside,
        })
    }

    pub(crate) fn profile_dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn backups_dir(&self) -> PathBuf {
        self.root.join(BACKUPS_DIR)
    }

    fn refuse_inside(&self, what: &str) -> Result<(), String> {
        match &self.inside {
            Some(home) => Err(format!(
                "this Zeile runs inside the environment at {}; run `zeile env {what}` from a normal terminal",
                home.display()
            )),
            None => Ok(()),
        }
    }
}

/// `$XDG_CONFIG_HOME/zeile` or `~/.config/zeile`, ignoring an active environment.
fn real_config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })
        .map(|base| base.join("zeile"))
}

// ----- profiles ----------------------------------------------------------------------

/// `environment.json` in a profile folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProfileMeta {
    pub(crate) name: String,
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) description: String,
    /// `example`, `import` or `export`.
    pub(crate) origin: String,
}

pub(crate) fn read_profile_meta(dir: &Path) -> Option<ProfileMeta> {
    let text = read_small_file(&dir.join(PROFILE_META), 64 * 1024).ok()?;
    serde_json::from_str(&text).ok()
}

pub(crate) fn list_profiles(paths: &EnvPaths) -> Vec<ProfileMeta> {
    let Ok(entries) = std::fs::read_dir(&paths.root) else {
        return Vec::new();
    };
    let mut out: Vec<ProfileMeta> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            validate_env_name(&name).ok()?;
            read_profile_meta(&e.path()).filter(|m| m.name == name)
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Writes `bundle` as profile `bundle.name`. An existing profile is kept unless `replace`;
/// replacing swaps only its sources and keeps its sessions and stats.
pub(crate) fn install_profile(
    paths: &EnvPaths,
    bundle: &EnvironmentBundle,
    origin: &str,
    replace: bool,
) -> Result<PathBuf, String> {
    let inspection = inspect(bundle)?;
    let dir = paths.profile_dir(&bundle.name);
    let config = dir.join("config");
    refuse_symlink(&dir)?;
    refuse_symlink(&config)?;
    let targets = Targets::in_dir(&config);
    if dir.exists() && !replace {
        return Err(format!(
            "profile `{}` already exists; pass --force to replace its sources",
            bundle.name
        ));
    }
    let meta = ProfileMeta {
        name: bundle.name.clone(),
        title: bundle.title.clone(),
        description: bundle.description.clone(),
        origin: origin.to_owned(),
    };
    let metadata = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&paths.root).map_err(|e| e.to_string())?;
    // Stage on the profile filesystem. Even a failed --force must leave the
    // old sources, local language servers, approvals and session data intact.
    let staging = paths.root.join(format!(".import-{}", bundle.name));
    std::fs::create_dir(&staging).map_err(|e| format!("stage {}: {e}", staging.display()))?;
    let pending = staging.join("new");
    let previous = staging.join("previous");
    let staged = Targets::in_dir(&pending.join("config"));
    let mut undo = Vec::new();
    let result = (|| -> Result<(), String> {
        write_bundle_files(&staged, bundle)?;
        write_atomic(&pending.join(PROFILE_META), &metadata)?;
        if !dir.exists() {
            return std::fs::rename(&pending, &dir).map_err(|e| e.to_string());
        }
        if !replace {
            return Err("profile already exists".into());
        }
        refuse_symlink(&dir)?;
        refuse_symlink(&config)?;
        refuse_symlink(&targets.lockfile)?;
        let mut files = SWITCH_ITEMS
            .iter()
            .map(|name| Path::new("config").join(name))
            .collect::<Vec<_>>();
        if targets.lockfile.exists() {
            std::fs::copy(&targets.lockfile, &staged.lockfile).map_err(|e| e.to_string())?;
            if !revoke_changed_approvals(&staged.lockfile, &inspection)?.is_empty() {
                files.push(PathBuf::from("config/capabilities.json"));
            }
        }
        files.push(PathBuf::from(PROFILE_META));
        for file in files {
            let path = dir.join(&file);
            refuse_symlink(&path)?;
            let old = previous.join(&file);
            let new = pending.join(&file);
            let backup = match std::fs::symlink_metadata(&path) {
                Ok(_) => {
                    move_path(&path, &old)?;
                    Some(old)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.to_string()),
            };
            undo.push((path.clone(), backup));
            if new.try_exists().map_err(|e| e.to_string())? {
                move_path(&new, &path)?;
            }
        }
        Ok(())
    })();
    if let Err(error) = &result {
        for (path, old) in undo.into_iter().rev() {
            remove_path(&path)?;
            if let Some(old) = old {
                move_path(&old, &path).map_err(|e| {
                    format!(
                        "{error}. Recovery failed: {e}. Original files kept at {}",
                        staging.display()
                    )
                })?;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&staging);
    result.map(|()| dir)
}

fn write_bundle_files(targets: &Targets, bundle: &EnvironmentBundle) -> Result<(), String> {
    for (path, text) in &bundle.files {
        check_bundle_path(path)?;
        write_atomic(&targets.file_for(path), text)?;
    }
    Ok(())
}

/// Reads a setup's sources back into a bundle: `config.mr` (the default when missing),
/// the user plugins it enables, every theme file and every shared module. Regular files
/// only; symbolic links are skipped.
pub(crate) fn collect(
    targets: &Targets,
    name: &str,
    title: &str,
    description: &str,
) -> Result<EnvironmentBundle, String> {
    let mut files = BTreeMap::new();
    let config_source = if targets.config_file.exists() {
        read_small_file(&targets.config_file, MAX_FILE_BYTES)?
    } else {
        zeile_protocol::DEFAULT_CONFIG_MR.to_owned()
    };
    let module_dir = zeile_protocol::SharedModuleDir::new(&targets.modules_dir);
    for module in module_dir.list() {
        let path = targets.modules_dir.join(format!("{module}.mr"));
        files.insert(
            format!("modules/{module}.mr"),
            read_small_file(&path, MAX_FILE_BYTES)?,
        );
    }
    let config = zeile_protocol::eval_config_with_modules(&config_source, &module_dir)
        .map_err(|e| format!("{}: {e}", targets.config_file.display()))?;
    files.insert("config.mr".to_owned(), config_source);
    for plugin in &config.plugins {
        if zeile_services::is_reserved_builtin_name(plugin) {
            continue;
        }
        if let Some(entry) = zeile_services::installed_plugin_entry(&targets.plugins_dir, plugin) {
            files.insert(
                format!("plugins/{plugin}.mr"),
                read_small_file(&entry, MAX_FILE_BYTES)?,
            );
        }
    }
    if let Ok(entries) = std::fs::read_dir(&targets.themes_dir) {
        for entry in entries.filter_map(Result::ok) {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let Some(stem) = entry
                .file_name()
                .to_str()
                .and_then(|f| f.strip_suffix(".mr"))
                .map(str::to_owned)
            else {
                continue;
            };
            if is_valid_theme_name(&stem) {
                files.insert(
                    format!("themes/{stem}.mr"),
                    read_small_file(&entry.path(), MAX_FILE_BYTES)?,
                );
            }
        }
    }
    let bundle = EnvironmentBundle::new(name, title, description, files);
    inspect(&bundle)?;
    Ok(bundle)
}

/// Copies approvals from the user's lockfile into a profile, but only for plugins whose
/// code (with shared modules) is byte-identical to what the user approved. Returns the
/// plugin names that were carried over.
pub(crate) fn seed_profile_approvals(
    user_lockfile: &Path,
    profile: &Targets,
    inspection: &Inspection,
) -> Result<Vec<String>, String> {
    let Ok(user) = CapabilityLockfile::load(user_lockfile) else {
        return Ok(Vec::new());
    };
    let mut lock = if profile.lockfile.is_file() {
        CapabilityLockfile::load(&profile.lockfile)?
    } else {
        CapabilityLockfile::new()
    };
    let mut seeded = Vec::new();
    for plugin in &inspection.plugins {
        if lock.get(&plugin.name).is_some()
            || user.approved_sha(&plugin.name) != Some(plugin.sha256.as_str())
        {
            continue;
        }
        if let Some(entry) = user.get(&plugin.name) {
            lock.approve(&plugin.name, &plugin.sha256, &entry.summary());
            seeded.push(plugin.name.clone());
        }
    }
    if !seeded.is_empty() {
        lock.save(&profile.lockfile)?;
    }
    Ok(seeded)
}

/// What a plugin's approval state will be on first launch with `lockfile`.
fn approval_state(lockfile: Option<&CapabilityLockfile>, plugin: &PluginInfo) -> &'static str {
    match lockfile.and_then(|l| l.approved_sha(&plugin.name)) {
        Some(sha) if sha == plugin.sha256 => "approved",
        Some(_) => "changed code: asks again",
        None => "asks on first launch",
    }
}

// ----- switch and rollback -----------------------------------------------------------

/// `manifest.json` of a backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BackupManifest {
    pub(crate) created: u64,
    /// What this backup undoes, such as `switch to writer`.
    pub(crate) label: String,
    /// The environment that was current before (`""` for the user's own setup).
    pub(crate) previous: String,
    /// Items that existed and were saved, by key (`config.mr`, `plugins`, ...).
    pub(crate) saved: Vec<String>,
    pub(crate) lockfile: bool,
}

/// Moves the user's current setup into a new backup. On failure, everything moved so far
/// goes back.
fn snapshot(paths: &EnvPaths, label: &str) -> Result<PathBuf, String> {
    let backups = paths.backups_dir();
    std::fs::create_dir_all(&backups).map_err(|e| format!("create {}: {e}", backups.display()))?;
    // Keep names monotonic even if the wall clock moved backwards.
    let created = now_secs();
    let last = latest_backup(paths).and_then(|path| {
        let (stamp, _) = path.file_name()?.to_str()?.split_once('-')?;
        stamp.parse::<u64>().ok()
    });
    let mut stamp = created.max(last.unwrap_or(0));
    let dir = loop {
        let dir = backups.join(format!("{stamp:012}-000"));
        match std::fs::create_dir(&dir) {
            Ok(()) => break dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                stamp = stamp.checked_add(1).ok_or("backup timestamp overflow")?;
            }
            Err(e) => return Err(format!("create {}: {e}", dir.display())),
        }
    };
    let mut saved = Vec::new();
    let result = (|| -> Result<(), String> {
        let lockfile = paths
            .user
            .lockfile
            .try_exists()
            .map_err(|e| e.to_string())?;
        if lockfile {
            refuse_symlink(&paths.user.lockfile)?;
            std::fs::copy(&paths.user.lockfile, dir.join("capabilities.json"))
                .map_err(|e| format!("back up plugin approvals: {e}"))?;
        }
        for key in SWITCH_ITEMS {
            let from = paths.user.item(key);
            match std::fs::symlink_metadata(from) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("read {}: {e}", from.display())),
                Ok(_) => {}
            }
            move_path(from, &dir.join(key))?;
            saved.push(key.to_owned());
        }
        let manifest = BackupManifest {
            created,
            label: label.to_owned(),
            previous: current_name(paths),
            saved: saved.clone(),
            lockfile,
        };
        write_atomic(
            &dir.join("manifest.json"),
            &serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?,
        )
    })();
    if let Err(error) = result {
        for key in saved {
            move_path(&dir.join(&key), paths.user.item(&key)).map_err(|e| {
                format!(
                    "{error}. Recovery failed: {e}. Backup kept at {}",
                    dir.display()
                )
            })?;
        }
        let _ = std::fs::remove_dir_all(&dir);
        return Err(error);
    }
    Ok(dir)
}

/// Puts a backup's items back in place of the user's setup.
fn restore_backup(paths: &EnvPaths, dir: &Path, manifest: &BackupManifest) -> Result<(), String> {
    for key in SWITCH_ITEMS {
        remove_path(paths.user.item(key))?;
    }
    for key in &manifest.saved {
        if !SWITCH_ITEMS.contains(&key.as_str()) {
            continue;
        }
        // Leave the backup intact until every item has been restored.
        copy_tree(&dir.join(key), paths.user.item(key))?;
    }
    if manifest.lockfile {
        let saved = dir.join("capabilities.json");
        if let Some(parent) = paths.user.lockfile.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        refuse_symlink(&paths.user.lockfile)?;
        std::fs::copy(&saved, &paths.user.lockfile)
            .map_err(|e| format!("restore {}: {e}", paths.user.lockfile.display()))?;
    } else if paths.user.lockfile.is_file() {
        remove_path(&paths.user.lockfile)?;
    }
    Ok(())
}

/// Result of a switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Switched {
    pub(crate) backup: PathBuf,
    /// Approvals revoked because the environment replaces that plugin's code.
    pub(crate) revoked: Vec<String>,
}

/// Makes `bundle` the user's setup. The previous setup moves into a backup first, and a
/// failure part-way restores it.
pub(crate) fn switch_to(paths: &EnvPaths, bundle: &EnvironmentBundle) -> Result<Switched, String> {
    paths.refuse_inside("switch")?;
    let inspection = inspect(bundle)?;
    let backup = snapshot(paths, &format!("switch to {}", bundle.name))?;
    let manifest = read_manifest(&backup)?;
    let applied = write_bundle_files(&paths.user, bundle)
        .and_then(|()| revoke_changed_approvals(&paths.user.lockfile, &inspection))
        .and_then(|revoked| {
            set_current(paths, &bundle.name)?;
            Ok(revoked)
        });
    match applied {
        Ok(revoked) => Ok(Switched { backup, revoked }),
        Err(e) => {
            restore_backup(paths, &backup, &manifest)
                .map_err(|r| format!("{e}; restoring the previous setup also failed: {r}"))?;
            let _ = std::fs::remove_dir_all(&backup);
            Err(e)
        }
    }
}

/// Removes approvals whose plugin code the environment replaces, so the existing approval
/// prompt asks again. Identical code keeps its approval.
fn revoke_changed_approvals(
    lockfile: &Path,
    inspection: &Inspection,
) -> Result<Vec<String>, String> {
    let Ok(mut lock) = CapabilityLockfile::load(lockfile) else {
        return Ok(Vec::new());
    };
    let mut revoked = Vec::new();
    for plugin in &inspection.plugins {
        if lock
            .approved_sha(&plugin.name)
            .is_some_and(|sha| sha != plugin.sha256)
        {
            lock.revoke(&plugin.name);
            revoked.push(plugin.name.clone());
        }
    }
    if !revoked.is_empty() {
        lock.save(lockfile)?;
    }
    Ok(revoked)
}

/// Result of a rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RolledBack {
    /// What the restored backup undid.
    pub(crate) undid: String,
    /// The environment that is current again (`""` for the user's own setup).
    pub(crate) current: String,
}

/// Restores the newest backup. The setup it replaces is backed up first, so a second
/// rollback returns to it.
pub(crate) fn rollback(paths: &EnvPaths) -> Result<RolledBack, String> {
    paths.refuse_inside("rollback")?;
    let Some(dir) = latest_backup(paths) else {
        return Err("nothing to roll back: no switch has been made".into());
    };
    let manifest = read_manifest(&dir)?;
    let undo = snapshot(paths, &format!("rollback of {}", manifest.label))?;
    let undo_manifest = read_manifest(&undo)?;
    if let Err(e) =
        restore_backup(paths, &dir, &manifest).and_then(|()| set_current(paths, &manifest.previous))
    {
        restore_backup(paths, &undo, &undo_manifest).map_err(|r| {
            format!("{e}; restoring the setup before the rollback also failed: {r}")
        })?;
        let _ = std::fs::remove_dir_all(&undo);
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(RolledBack {
        undid: manifest.label,
        current: manifest.previous,
    })
}

fn latest_backup(paths: &EnvPaths) -> Option<PathBuf> {
    let entries = std::fs::read_dir(paths.backups_dir()).ok()?;
    entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| e.path().join("manifest.json").is_file())
        .map(|e| e.path())
        .max()
}

fn read_manifest(dir: &Path) -> Result<BackupManifest, String> {
    let text = read_small_file(&dir.join("manifest.json"), 64 * 1024)?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", dir.display()))
}

/// The environment the user's setup was last switched to, or `""`.
pub(crate) fn current_name(paths: &EnvPaths) -> String {
    read_small_file(&paths.root.join(CURRENT_FILE), 256)
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| validate_env_name(s).is_ok())
        .unwrap_or_default()
}

fn set_current(paths: &EnvPaths, name: &str) -> Result<(), String> {
    let path = paths.root.join(CURRENT_FILE);
    if name.is_empty() {
        return remove_path(&path);
    }
    write_atomic(&path, &format!("{name}\n"))
}

// ----- launch ------------------------------------------------------------------------

/// The command that opens Zeile inside `profile_dir`. Only Zeile's own paths move; `HOME`
/// and `XDG_*` stay, so git, shells and language servers see the real machine.
pub(crate) fn launch_command(
    exe: &Path,
    profile_dir: &Path,
    name: &str,
    cwd: &Path,
    args: &[PathBuf],
) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args)
        .current_dir(cwd)
        .env(zeile_protocol::ENVIRONMENT_HOME_ENV, profile_dir)
        .env(zeile_protocol::ENVIRONMENT_NAME_ENV, name)
        .stdin(std::process::Stdio::null());
    cmd
}

/// The window title inside a launched environment, such as `Zeile · writer`.
pub(crate) fn window_title() -> Option<String> {
    zeile_protocol::environment_home()?;
    let name = std::env::var(zeile_protocol::ENVIRONMENT_NAME_ENV).ok()?;
    validate_env_name(&name).ok()?;
    Some(format!("Zeile · {name}"))
}

// ----- interactive chooser & bundle import helpers -----------------------------------

/// True when `path` names a local `.zeile-env.json` environment bundle.
pub(crate) fn is_bundle_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().ends_with(BUNDLE_EXTENSION))
}

/// Which entry a row in the native environments chooser refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChooserTarget {
    Example(&'static str),
    Profile(String),
    Gallery(Box<EnvironmentBundle>),
}

/// Result of preparing an isolated profile for launch or import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedLaunch {
    pub(crate) name: String,
    pub(crate) profile_dir: PathBuf,
    pub(crate) created: bool,
    pub(crate) seeded: Vec<String>,
    pub(crate) asks: Vec<String>,
}

/// True when a saved profile folder for `name` already exists on disk.
pub(crate) fn profile_exists(paths: Option<&EnvPaths>, name: &str) -> bool {
    paths.is_some_and(|p| {
        validate_env_name(name).is_ok()
            && (read_profile_meta(&p.profile_dir(name)).is_some() || p.profile_dir(name).exists())
    })
}

/// Builds a static UI preview (settings + Morrow capability summary) without executing any
/// plugin code or writing to disk.
pub(crate) fn preview_bundle(
    bundle: &EnvironmentBundle,
    origin: &str,
    lockfile: Option<&CapabilityLockfile>,
) -> Result<zeile_ui_rune::EnvironmentPreview, String> {
    let inspection = inspect(bundle)?;
    // `config()` was just proved pure by `inspect`: evaluating it reads values and cannot act.
    let config =
        zeile_protocol::eval_config_with_modules(bundle.config_source(), &bundle.modules())
            .map_err(|e| format!("config.mr: {e}"))?;
    let plugins = inspection
        .plugins
        .iter()
        .map(|p| zeile_ui_rune::EnvironmentPluginSummary {
            name: p.name.clone(),
            capabilities: p.capabilities.clone(),
            approval: approval_state(lockfile, p).to_owned(),
        })
        .collect();
    Ok(zeile_ui_rune::EnvironmentPreview {
        name: bundle.name.clone(),
        title: bundle.title.clone(),
        description: bundle.description.clone(),
        origin: origin.to_owned(),
        theme: config.theme.clone(),
        keymap: config.keymap.clone(),
        extra_keybindings: config.keybindings.len(),
        font_size: config.font_size,
        line_height_pct: config.line_height_pct,
        layout: layout_line(&config),
        enabled_plugins: config.plugins,
        bundled_themes: inspection.themes,
        shared_modules: inspection.modules,
        plugins,
        error: None,
    })
}

fn preview_profile(
    paths: &EnvPaths,
    name: &str,
    origin: &str,
) -> Result<zeile_ui_rune::EnvironmentPreview, String> {
    let (bundle, _) = source_bundle(paths, &Source::Profile(name.to_owned()))?;
    let lockfile = CapabilityLockfile::load(
        &Targets::in_dir(&paths.profile_dir(name).join("config")).lockfile,
    )
    .ok();
    preview_bundle(&bundle, origin, lockfile.as_ref())
}

fn error_preview(
    name: &str,
    title: &str,
    description: &str,
    origin: &str,
    err: String,
) -> zeile_ui_rune::EnvironmentPreview {
    zeile_ui_rune::EnvironmentPreview {
        name: name.to_owned(),
        title: title.to_owned(),
        description: description.to_owned(),
        origin: origin.to_owned(),
        error: Some(err),
        ..zeile_ui_rune::EnvironmentPreview::default()
    }
}

/// Lists the 5 built-in presets followed by any additional saved profiles, each with its
/// static permission summary.
pub(crate) fn chooser_entries(
    paths: Option<&EnvPaths>,
) -> (
    Vec<zeile_ui_rune::EnvironmentRow>,
    Vec<ChooserTarget>,
    String,
) {
    let profiles = paths.map(list_profiles).unwrap_or_default();
    let current = paths.map(current_name).unwrap_or_default();
    let inside_name = paths
        .and_then(|p| p.inside.as_ref())
        .and_then(|home| home.file_name())
        .and_then(|n| n.to_str())
        .map(str::to_owned);
    let user_lockfile = paths.and_then(|p| CapabilityLockfile::load(&p.user.lockfile).ok());

    let mut rows = Vec::new();
    let mut targets = Vec::new();

    for ex in &EXAMPLES {
        let saved = profiles.iter().find(|p| p.name == ex.name);
        let (target, badge, preview) = match (paths, saved) {
            (Some(p), Some(meta)) => {
                let pv = preview_profile(p, &meta.name, "profile").unwrap_or_else(|e| {
                    error_preview(&meta.name, &meta.title, &meta.description, "profile", e)
                });
                (
                    ChooserTarget::Profile(meta.name.clone()),
                    "Preset · saved".to_owned(),
                    pv,
                )
            }
            _ => {
                let pv = preview_bundle(&ex.bundle(), "example", user_lockfile.as_ref())
                    .unwrap_or_else(|e| {
                        error_preview(ex.name, ex.title, ex.description, "example", e)
                    });
                (ChooserTarget::Example(ex.name), "Preset".to_owned(), pv)
            }
        };
        rows.push(zeile_ui_rune::EnvironmentRow {
            name: ex.name.to_owned(),
            title: ex.title.to_owned(),
            description: ex.description.to_owned(),
            badge,
            has_profile: saved.is_some(),
            running_here: inside_name.as_deref() == Some(ex.name),
            current_setup: current == ex.name,
            preview,
        });
        targets.push(target);
    }

    let mut extra_profiles = 0usize;
    if let Some(p) = paths {
        for meta in &profiles {
            if example(&meta.name).is_some() {
                continue;
            }
            extra_profiles += 1;
            let origin_label = if meta.origin == "import" {
                "Imported"
            } else {
                "Profile"
            };
            let pv = preview_profile(p, &meta.name, &meta.origin).unwrap_or_else(|e| {
                error_preview(&meta.name, &meta.title, &meta.description, &meta.origin, e)
            });
            rows.push(zeile_ui_rune::EnvironmentRow {
                name: meta.name.clone(),
                title: meta.title.clone(),
                description: if meta.description.is_empty() {
                    format!("Saved profile `{}`", meta.name)
                } else {
                    meta.description.clone()
                },
                badge: origin_label.to_owned(),
                has_profile: true,
                running_here: inside_name.as_deref() == Some(meta.name.as_str()),
                current_setup: current == meta.name,
                preview: pv,
            });
            targets.push(ChooserTarget::Profile(meta.name.clone()));
        }
    }

    let status = if extra_profiles > 0 {
        format!("{} presets · {extra_profiles} saved", EXAMPLES.len())
    } else {
        format!("{} presets", EXAMPLES.len())
    };
    (rows, targets, status)
}

/// Statically reads, validates, and previews a local `.zeile-env.json` file without running
/// any bundled plugin code or modifying disk state.
pub(crate) fn inspect_bundle_file(
    paths: Option<&EnvPaths>,
    path: &Path,
) -> Result<(EnvironmentBundle, zeile_ui_rune::EnvironmentPreview), String> {
    let bundle = read_bundle_file(path)?;
    let user_lockfile = paths.and_then(|p| CapabilityLockfile::load(&p.user.lockfile).ok());
    let preview = preview_bundle(&bundle, "file", user_lockfile.as_ref())?;
    Ok((bundle, preview))
}

/// Ensures an isolated profile exists for `target` and seeds approvals for byte-identical
/// plugins. Never modifies the user's own config.
pub(crate) fn prepare_launch_target(
    paths: &EnvPaths,
    target: &ChooserTarget,
) -> Result<PreparedLaunch, String> {
    let source = match target {
        ChooserTarget::Example(name) => {
            let ex = example(name).ok_or_else(|| format!("unknown preset `{name}`"))?;
            Source::Example(ex)
        }
        ChooserTarget::Profile(name) => Source::Profile(name.clone()),
        ChooserTarget::Gallery(_) => return Err("Use the gallery install action first".into()),
    };
    let (name, created) = ensure_profile(paths, &source)?;
    let dir = paths.profile_dir(&name);
    let targets = Targets::in_dir(&dir.join("config"));
    let (bundle, _) = source_bundle(paths, &Source::Profile(name.clone()))?;
    let inspection = inspect(&bundle)?;
    let seeded = if paths.inside.is_none() {
        seed_profile_approvals(&paths.user.lockfile, &targets, &inspection)?
    } else {
        Vec::new()
    };
    let asks = inspection
        .plugins
        .iter()
        .filter(|p| !seeded.contains(&p.name))
        .map(|p| p.name.clone())
        .collect();
    Ok(PreparedLaunch {
        name,
        profile_dir: dir,
        created,
        seeded,
        asks,
    })
}

/// Imports a validated bundle into a new isolated profile named `profile_name` without
/// overwriting existing profiles or the user's own config.
pub(crate) fn import_bundle_profile(
    paths: &EnvPaths,
    bundle: &EnvironmentBundle,
    profile_name: &str,
) -> Result<PreparedLaunch, String> {
    let name = profile_name.trim().to_ascii_lowercase();
    validate_env_name(&name)?;
    let mut bundle = bundle.clone();
    bundle.name.clone_from(&name);
    let inspection = inspect(&bundle)?;
    let dir = install_profile(paths, &bundle, "import", false)?;
    let targets = Targets::in_dir(&dir.join("config"));
    let seeded = if paths.inside.is_none() {
        seed_profile_approvals(&paths.user.lockfile, &targets, &inspection)?
    } else {
        Vec::new()
    };
    let asks = inspection
        .plugins
        .iter()
        .filter(|p| !seeded.contains(&p.name))
        .map(|p| p.name.clone())
        .collect();
    Ok(PreparedLaunch {
        name,
        profile_dir: dir,
        created: true,
        seeded,
        asks,
    })
}

/// Spawns an isolated Zeile window for `prepared` using [`launch_command`]. When `spawn` is
/// false (isolated tests), verifies command creation without starting an OS child process.
pub(crate) fn spawn_isolated_window(
    prepared: &PreparedLaunch,
    cwd: &Path,
    spawn: bool,
) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| format!("find the zeile binary: {e}"))?;
    let mut cmd = launch_command(&exe, &prepared.profile_dir, &prepared.name, cwd, &[]);
    if !spawn {
        return Ok(false);
    }
    let mut child = cmd.spawn().map_err(|e| format!("start zeile: {e}"))?;
    // Opening another window must neither block the UI nor leave a zombie on exit.
    let _ = std::thread::Builder::new()
        .name("zeile-profile".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(true)
}

// ----- CLI ---------------------------------------------------------------------------

/// Where a `NAME|FILE` argument points.
enum Source {
    Profile(String),
    Example(&'static Example),
    File(PathBuf),
}

fn resolve_source(env: &CliEnv, paths: &EnvPaths, target: &str) -> Result<Source, Failure> {
    let looks_like_file = target.contains('/')
        || target.contains('\\')
        || target.ends_with(".json")
        || target.starts_with('.');
    if looks_like_file {
        return Ok(Source::File(resolve(env, Path::new(target))));
    }
    let name = target.to_ascii_lowercase();
    if validate_env_name(&name).is_ok() && read_profile_meta(&paths.profile_dir(&name)).is_some() {
        return Ok(Source::Profile(name));
    }
    if let Some(example) = example(&name) {
        return Ok(Source::Example(example));
    }
    let file = resolve(env, Path::new(target));
    if file.is_file() {
        return Ok(Source::File(file));
    }
    Err(Failure::Failed(format!(
        "no environment `{target}`; try one of {} or a .zeile-env.json file (`zeile env list`)",
        EXAMPLES.map(|e| e.name).join(", ")
    )))
}

fn read_bundle_file(path: &Path) -> Result<EnvironmentBundle, String> {
    let text = read_small_file(path, MAX_BUNDLE_BYTES)?;
    EnvironmentBundle::from_json(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The bundle and origin for a source, reading a profile's current files.
fn source_bundle(
    paths: &EnvPaths,
    source: &Source,
) -> Result<(EnvironmentBundle, &'static str), String> {
    match source {
        Source::Profile(name) => {
            let dir = paths.profile_dir(name);
            let meta =
                read_profile_meta(&dir).ok_or_else(|| format!("profile `{name}` is damaged"))?;
            let bundle = collect(
                &Targets::in_dir(&dir.join("config")),
                &meta.name,
                &meta.title,
                &meta.description,
            )?;
            Ok((bundle, "profile"))
        }
        Source::Example(example) => Ok((example.bundle(), "example")),
        Source::File(path) => Ok((read_bundle_file(path)?, "file")),
    }
}

/// Runs `zeile env WORDS...`.
pub(crate) fn command(
    env: &CliEnv,
    words: &[&str],
    force: bool,
    out: Option<&Path>,
) -> Result<Report, Failure> {
    let paths = EnvPaths::from_cli(env)?;
    match words {
        [] | ["list"] => Ok(list(&paths)),
        ["preview", target] => preview(env, &paths, target),
        ["launch" | "try", target, files @ ..] => launch(env, &paths, target, files),
        ["switch", target] => switch(env, &paths, target),
        ["rollback"] => {
            let r = rollback(&paths)?;
            let now = if r.current.is_empty() {
                "your own setup".to_owned()
            } else {
                format!("environment `{}`", r.current)
            };
            Ok(Report::ok(
                json!({"ok": true, "undid": r.undid, "current": r.current}),
                format!(
                    "Rolled back the {}. You are on {now} again.\nRun `zeile env rollback` again to undo this.\n",
                    r.undid
                ),
            ))
        }
        ["export"] => export(env, &paths, None, out, force),
        ["export", name] => export(env, &paths, Some(name), out, force),
        ["import", file] => import(env, &paths, file, None, force),
        ["import", file, name] => import(env, &paths, file, Some(name), force),
        ["remove", name] => remove(&paths, name, force),
        _ => Err(Failure::Usage(format!(
            "unknown command `env {}`\n\n{}",
            words.join(" "),
            crate::cli::SUBCOMMAND_USAGE
        ))),
    }
}

fn list(paths: &EnvPaths) -> Report {
    let profiles = list_profiles(paths);
    let current = current_name(paths);
    let inside = paths
        .inside
        .as_ref()
        .and_then(|home| home.file_name())
        .and_then(|n| n.to_str())
        .map(str::to_owned);
    let mut text = String::from("Examples (try one with `zeile env launch NAME`):\n");
    let mut examples = Vec::new();
    for e in &EXAMPLES {
        let has_profile = profiles.iter().any(|p| p.name == e.name);
        text.push_str(&format!("  {:<10} {}\n", e.name, e.description));
        examples.push(json!({"name": e.name, "title": e.title, "description": e.description, "profile": has_profile}));
    }
    text.push_str("\nYour profiles:\n");
    if profiles.is_empty() {
        text.push_str("  none yet. Launching an example creates one.\n");
    }
    for p in &profiles {
        let mut marks = Vec::new();
        if p.name == current {
            marks.push("your setup");
        }
        if inside.as_deref() == Some(p.name.as_str()) {
            marks.push("running here");
        }
        let marks = if marks.is_empty() {
            String::new()
        } else {
            format!("  ({})", marks.join(", "))
        };
        text.push_str(&format!(
            "  {:<10} {} [{}]{marks}\n",
            p.name, p.title, p.origin
        ));
    }
    let backups = std::fs::read_dir(paths.backups_dir())
        .map(|d| d.filter_map(Result::ok).count())
        .unwrap_or(0);
    text.push_str(&format!(
        "\nYour setup: {}. {backups} backup(s) for `zeile env rollback`.\n",
        if current.is_empty() {
            "your own config".to_owned()
        } else {
            format!("switched to `{current}`")
        }
    ));
    Report::ok(
        json!({
            "examples": examples, "profiles": profiles, "current": current,
            "inside": inside, "backups": backups, "root": paths.root.display().to_string(),
        }),
        text,
    )
}

fn layout_line(c: &EditorConfig) -> String {
    let l = &c.layout;
    let panel = if l.sidebar_panel.is_empty() {
        String::new()
    } else {
        format!(" showing {}", l.sidebar_panel)
    };
    format!(
        "sidebar {:?}{panel} · toolbar {:?} · status {:?} · tabs {:?}{}",
        l.sidebar,
        l.toolbar,
        l.status,
        l.tabs,
        if l.breadcrumb {
            ""
        } else {
            " · no breadcrumb"
        }
    )
}

fn preview(env: &CliEnv, paths: &EnvPaths, target: &str) -> Result<Report, Failure> {
    let source = resolve_source(env, paths, target)?;
    let (bundle, origin) = source_bundle(paths, &source)?;
    let inspection = inspect(&bundle)?;
    // `config()` is pure and fuel-bounded: evaluating it reads values and cannot act.
    let config =
        zeile_protocol::eval_config_with_modules(bundle.config_source(), &bundle.modules())
            .map_err(|e| format!("config.mr: {e}"))?;
    let lockfile = CapabilityLockfile::load(&match &source {
        Source::Profile(name) => Targets::in_dir(&paths.profile_dir(name).join("config")).lockfile,
        _ => paths.user.lockfile.clone(),
    })
    .ok();
    let mut text = format!("{} ({}, {origin})\n", bundle.title, bundle.name);
    if !bundle.description.is_empty() {
        text.push_str(&format!("  {}\n", bundle.description));
    }
    text.push_str(&format!(
        "\n  theme     {}\n  keymap    {} with {} extra binding(s)\n  type      {} pt, {}% line height{}\n  layout    {}\n  plugins   {}\n",
        config.theme,
        config.keymap,
        config.keybindings.len(),
        config.font_size,
        config.line_height_pct,
        if config.show_line_numbers {
            if config.relative_numbers { ", relative numbers" } else { ", line numbers" }
        } else {
            ", no line numbers"
        },
        layout_line(&config),
        config.plugins.join(", "),
    ));
    if !inspection.themes.is_empty() {
        text.push_str(&format!("  themes    {}\n", inspection.themes.join(", ")));
    }
    if !inspection.modules.is_empty() {
        text.push_str(&format!(
            "  modules   shared.{}\n",
            inspection.modules.join(", shared.")
        ));
    }
    let mut plugins = Vec::new();
    if !inspection.plugins.is_empty() {
        text.push_str("\nBundled plugins and what they can do:\n");
    }
    for p in &inspection.plugins {
        let state = approval_state(lockfile.as_ref(), p);
        text.push_str(&format!("  {} ({state})\n", p.name));
        for line in &p.capabilities {
            text.push_str(&format!("    {line}\n"));
        }
        plugins.push(json!({"name": p.name, "capabilities": p.capabilities, "approval": state}));
    }
    text.push_str(&format!(
        "\nTry it without changing your setup: zeile env launch {}\n",
        match &source {
            Source::File(path) => path.display().to_string(),
            _ => bundle.name.clone(),
        }
    ));
    Ok(Report::ok(
        json!({
            "ok": true, "name": bundle.name, "title": bundle.title, "description": bundle.description,
            "origin": origin, "theme": config.theme, "keymap": config.keymap,
            "keybindings": config.keybindings, "font_size": config.font_size,
            "layout": config.layout, "enabled_plugins": config.plugins, "plugins": plugins,
            "themes": inspection.themes, "modules": inspection.modules,
            "files": bundle.files.keys().collect::<Vec<_>>(),
        }),
        text,
    ))
}

/// Ensures a profile exists for `source` and returns its name and whether it was created.
fn ensure_profile(paths: &EnvPaths, source: &Source) -> Result<(String, bool), String> {
    match source {
        Source::Profile(name) => Ok((name.clone(), false)),
        Source::Example(example) => {
            if read_profile_meta(&paths.profile_dir(example.name)).is_some() {
                return Ok((example.name.to_owned(), false));
            }
            install_profile(paths, &example.bundle(), "example", false)?;
            Ok((example.name.to_owned(), true))
        }
        Source::File(path) => {
            let bundle = read_bundle_file(path)?;
            if read_profile_meta(&paths.profile_dir(&bundle.name)).is_some() {
                return Err(format!(
                    "profile `{}` already exists; launch it by name, or `zeile env import {} --force` to replace it",
                    bundle.name,
                    path.display()
                ));
            }
            install_profile(paths, &bundle, "import", false)?;
            Ok((bundle.name, true))
        }
    }
}

fn launch(env: &CliEnv, paths: &EnvPaths, target: &str, files: &[&str]) -> Result<Report, Failure> {
    let source = resolve_source(env, paths, target)?;
    let (name, created) = ensure_profile(paths, &source)?;
    let dir = paths.profile_dir(&name);
    let targets = Targets::in_dir(&dir.join("config"));
    let (bundle, _) = source_bundle(paths, &Source::Profile(name.clone()))?;
    let inspection = inspect(&bundle)?;
    let seeded = if paths.inside.is_none() {
        seed_profile_approvals(&paths.user.lockfile, &targets, &inspection)?
    } else {
        Vec::new()
    };
    let args: Vec<PathBuf> = files.iter().map(|f| resolve(env, Path::new(f))).collect();
    let mut text = String::new();
    if created {
        text.push_str(&format!("Created profile `{name}` in {}\n", dir.display()));
    }
    if !seeded.is_empty() {
        text.push_str(&format!(
            "Kept your approval for identical plugin code: {}\n",
            seeded.join(", ")
        ));
    }
    let asks: Vec<&str> = inspection
        .plugins
        .iter()
        .filter(|p| !seeded.contains(&p.name))
        .map(|p| p.name.as_str())
        .collect();
    let launched = if env.system {
        let exe = std::env::current_exe().map_err(|e| format!("find the zeile binary: {e}"))?;
        launch_command(&exe, &dir, &name, &env.cwd, &args)
            .spawn()
            .map_err(|e| format!("start zeile: {e}"))?;
        text.push_str(&format!(
            "Opened Zeile in environment `{name}`. Your own setup is untouched.\n"
        ));
        true
    } else {
        text.push_str(&format!("Would open Zeile in environment `{name}`.\n"));
        false
    };
    if !asks.is_empty() {
        text.push_str(&format!(
            "Zeile asks before running these plugins: {}\n",
            asks.join(", ")
        ));
    }
    text.push_str(&format!(
        "Keep it with `zeile env switch {name}`; edit it in {}\n",
        targets.config_file.display()
    ));
    Ok(Report::ok(
        json!({
            "ok": true, "name": name, "profile": dir.display().to_string(), "created": created,
            "launched": launched, "approvals_kept": seeded, "asks_approval": asks,
            "args": args.iter().map(|a| a.display().to_string()).collect::<Vec<_>>(),
        }),
        text,
    ))
}

fn switch(env: &CliEnv, paths: &EnvPaths, target: &str) -> Result<Report, Failure> {
    let source = resolve_source(env, paths, target)?;
    let (bundle, _) = source_bundle(paths, &source)?;
    let s = switch_to(paths, &bundle)?;
    let mut text = format!(
        "Switched your setup to `{}`. Your previous config, plugins, themes and modules are saved in\n  {}\nUndo with `zeile env rollback`. A running Zeile reloads the config on its own.\n",
        bundle.name,
        s.backup.display()
    );
    if !s.revoked.is_empty() {
        text.push_str(&format!(
            "These plugins have different code now, so Zeile asks again before running them: {}\n",
            s.revoked.join(", ")
        ));
    }
    Ok(Report::ok(
        json!({"ok": true, "name": bundle.name, "backup": s.backup.display().to_string(), "revoked": s.revoked}),
        text,
    ))
}

fn export(
    env: &CliEnv,
    paths: &EnvPaths,
    name: Option<&str>,
    out: Option<&Path>,
    force: bool,
) -> Result<Report, Failure> {
    let (bundle, what) = match name {
        Some(name) => {
            let name = name.to_ascii_lowercase();
            validate_env_name(&name)?;
            if read_profile_meta(&paths.profile_dir(&name)).is_some() {
                (
                    source_bundle(paths, &Source::Profile(name.clone()))?.0,
                    format!("profile `{name}`"),
                )
            } else if let Some(example) = example(&name) {
                (example.bundle(), format!("example `{name}`"))
            } else {
                let title = title_case(&name);
                (
                    collect(&paths.user, &name, &title, "")?,
                    "your setup".to_owned(),
                )
            }
        }
        None => (
            collect(&paths.user, "my-setup", "My setup", "")?,
            "your setup".to_owned(),
        ),
    };
    let target = out.map_or_else(
        || env.cwd.join(format!("{}{BUNDLE_EXTENSION}", bundle.name)),
        |o| resolve(env, o),
    );
    if target.exists() && !force {
        return Err(Failure::Failed(format!(
            "{} already exists; pass --force to overwrite it",
            target.display()
        )));
    }
    write_atomic(&target, &bundle.to_json())?;
    let files: Vec<&String> = bundle.files.keys().collect();
    let mut text = format!(
        "Exported {what} as `{}` to {}\n",
        bundle.name,
        target.display()
    );
    for f in &files {
        text.push_str(&format!("  {f}\n"));
    }
    text.push_str("Plugin approvals, sessions, stats and plugin data are never included.\nReview the files before you share them.\n");
    Ok(Report::ok(
        json!({"ok": true, "name": bundle.name, "path": target.display().to_string(), "files": files}),
        text,
    ))
}

fn import(
    env: &CliEnv,
    paths: &EnvPaths,
    file: &str,
    name: Option<&str>,
    force: bool,
) -> Result<Report, Failure> {
    let path = resolve(env, Path::new(file));
    let mut bundle = read_bundle_file(&path)?;
    if let Some(name) = name {
        bundle.name = name.to_ascii_lowercase();
    }
    let inspection = inspect(&bundle)?;
    let dir = install_profile(paths, &bundle, "import", force)?;
    let mut text = format!(
        "Imported `{}` as a profile in {}\nNothing ran. Preview it with `zeile env preview {}` or try it with `zeile env launch {}`.\n",
        bundle.name,
        dir.display(),
        bundle.name,
        bundle.name
    );
    if !inspection.plugins.is_empty() {
        text.push_str(&format!(
            "Zeile asks before running its plugins: {}\n",
            inspection
                .plugins
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(Report::ok(
        json!({"ok": true, "name": bundle.name, "profile": dir.display().to_string(), "inspection": inspection}),
        text,
    ))
}

fn remove(paths: &EnvPaths, name: &str, force: bool) -> Result<Report, Failure> {
    let name = name.to_ascii_lowercase();
    validate_env_name(&name)?;
    let dir = paths.profile_dir(&name);
    if read_profile_meta(&dir).is_none() {
        return Err(Failure::Failed(format!("no profile `{name}`")));
    }
    if paths.inside.as_deref() == Some(dir.as_path()) {
        return Err(Failure::Failed(format!(
            "profile `{name}` is running in this Zeile; close it first"
        )));
    }
    if !force {
        return Err(Failure::Failed(format!(
            "this deletes profile `{name}` with its sessions and stats; pass --force to confirm (export it first to keep a copy)"
        )));
    }
    refuse_symlink(&dir)?;
    std::fs::remove_dir_all(&dir).map_err(|e| format!("remove {}: {e}", dir.display()))?;
    Ok(Report::ok(
        json!({"ok": true, "removed": name}),
        format!("Removed profile `{name}`. Your own setup is untouched.\n"),
    ))
}

fn title_case(name: &str) -> String {
    name.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ----- files -------------------------------------------------------------------------

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Reads a regular file (not a symbolic link) of at most `max` bytes.
fn read_small_file(path: &Path, max: usize) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > max as u64 {
        return Err(format!(
            "{} is larger than {} KiB",
            path.display(),
            max / 1024
        ));
    }
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn refuse_symlink(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "{} is a symbolic link; refusing to change it",
            path.display()
        )),
        _ => Ok(()),
    }
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    refuse_symlink(path)?;
    use std::io::Write;
    let tmp = path.with_extension(format!("env.{}.tmp", std::process::id()));
    let mut file =
        std::fs::File::create_new(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    if let Err(e) = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", tmp.display()));
    }
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("write {}: {e}", path.display())
    })
}

/// Removes a file, link or folder; a missing path is fine. Links are removed, never
/// followed.
fn remove_path(path: &Path) -> Result<(), String> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    let result = if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    result.map_err(|e| format!("remove {}: {e}", path.display()))
}

/// Moves a file or folder, copying across file systems. Links are moved as links.
fn move_path(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    match std::fs::rename(from, to) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {}
        Err(e) => return Err(format!("move {} to {}: {e}", from.display(), to.display())),
    }
    copy_tree(from, to).inspect_err(|_| {
        let _ = remove_path(to);
    })?;
    remove_path(from)
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("copy {} to {}: {e}", from.display(), to.display());
    let meta = std::fs::symlink_metadata(from).map_err(fail)?;
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        {
            let link = std::fs::read_link(from).map_err(fail)?;
            return std::os::unix::fs::symlink(link, to).map_err(fail);
        }
        #[cfg(not(unix))]
        return Err(format!(
            "cannot move the link {} across drives",
            from.display()
        ));
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to).map_err(fail)?;
        for entry in std::fs::read_dir(from).map_err(fail)? {
            let entry = entry.map_err(fail)?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    std::fs::copy(from, to).map(|_| ()).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn cli_env(dir: &Path) -> CliEnv {
        CliEnv {
            cwd: dir.join("work"),
            config_path: Some(dir.join("config/zeile/config.mr")),
            plugins_dir: Some(dir.join("config/zeile/plugins")),
            themes_dir: Some(dir.join("config/zeile/themes")),
            stats_path: None,
            storage_dir: None,
            system: false,
        }
    }

    fn run(env: &CliEnv, args: &[&str]) -> (i32, String, String) {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = crate::cli::run_with(env, &args, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap_or_default(),
            String::from_utf8(err).unwrap_or_default(),
        )
    }

    fn setup(name: &str) -> (PathBuf, CliEnv, EnvPaths) {
        let dir = crate::test_dir(name);
        let env = cli_env(&dir);
        std::fs::create_dir_all(&env.cwd).expect("cwd");
        let paths = EnvPaths::from_cli(&env).expect("paths");
        (dir, env, paths)
    }

    #[test]
    fn every_example_passes_the_static_check_and_evaluates() {
        let mut themes = std::collections::BTreeSet::new();
        let mut keymaps = std::collections::BTreeSet::new();
        for example in &EXAMPLES {
            let bundle = example.bundle();
            let inspection = inspect(&bundle).unwrap_or_else(|e| panic!("{}: {e}", example.name));
            let config =
                zeile_protocol::eval_config_with_modules(bundle.config_source(), &bundle.modules())
                    .unwrap_or_else(|e| panic!("{}: {e}", example.name));
            for (name, source) in bundle.named("themes") {
                let theme = zeile_plugin_host::load_theme_source(source)
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                assert_eq!(theme.name, name);
            }
            for plugin in &inspection.plugins {
                assert!(
                    config.plugins.contains(&plugin.name),
                    "{} enables {}",
                    example.name,
                    plugin.name
                );
            }
            themes.insert(config.theme);
            keymaps.insert(config.keymap);
        }
        assert_eq!(
            themes.len(),
            EXAMPLES.len(),
            "each example has its own theme"
        );
        assert_eq!(
            keymaps.len(),
            EXAMPLES.len(),
            "each example has its own keymap"
        );
        let names: Vec<&str> = EXAMPLES.iter().map(|e| e.title).collect();
        assert_eq!(
            names,
            ["Writer", "Engineer", "Research", "Studio", "Minimal"]
        );
    }

    #[test]
    fn inspect_refuses_unsafe_paths_secrets_impure_config_and_extra_fields() {
        let base = example("minimal").expect("minimal").bundle();
        let with = |path: &str, text: &str| {
            let mut b = base.clone();
            b.files.insert(path.to_owned(), text.to_owned());
            inspect(&b)
        };
        for path in [
            "../config.mr",
            "/etc/passwd",
            "plugins/../x.mr",
            "plugins/a/b.mr",
            "capabilities.json",
            "data/stats.db",
            "plugins/Bad.mr",
            "modules/x.txt",
            "themes\\x.mr",
        ] {
            assert!(
                with(path, "import editor\n").is_err(),
                "{path} must be refused"
            );
        }
        let err = with("plugins/outline.mr", "x").unwrap_err();
        assert!(err.contains("built-in"), "{err}");
        let token = format!("// ghp_{}\n", "a".repeat(36));
        let err = with("modules/leak.mr", &token).unwrap_err();
        assert!(
            err.contains("secret detected") && !err.contains("aaaa"),
            "{err}"
        );
        let mut impure = base.clone();
        impure.files.insert(
            "config.mr".into(),
            "import editor\npub fn config() -> editor.EditorConfig {\n    let _ = editor.line_count()\n    editor.EditorConfig()\n}\n".into(),
        );
        let err = inspect(&impure).unwrap_err();
        assert!(err.contains("config"), "{err}");
        let mut missing = base.clone();
        missing.files.remove("config.mr");
        assert!(inspect(&missing).is_err());
        let mut bad_name = base;
        bad_name.name = "../up".into();
        assert!(inspect(&bad_name).is_err());
        let json = r#"{"format":"zeile-environment","version":1,"name":"x","title":"X","files":{},"approvals":{}}"#;
        assert!(EnvironmentBundle::from_json(json).is_err());
    }

    #[test]
    fn launch_creates_an_isolated_profile_and_never_touches_the_user_setup() {
        let (dir, env, paths) = setup("env-launch");
        std::fs::create_dir_all(paths.user.config_file.parent().expect("parent")).expect("mkdir");
        std::fs::write(&paths.user.config_file, "import editor\npub pure fn config() -> editor.EditorConfig { editor.EditorConfig(theme: \"nord\") }\n").expect("write");
        let before = std::fs::read_to_string(&paths.user.config_file).expect("read");
        let (code, out, err) = run(&env, &["env", "launch", "Writer", "--json"]);
        assert_eq!(code, 0, "{err}");
        let v: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["name"], "writer");
        assert_eq!(v["created"], true);
        assert_eq!(v["launched"], false);
        let profile = paths.profile_dir("writer").join("config");
        assert!(profile.join("config.mr").is_file());
        assert!(profile.join("themes/paper-ink.mr").is_file());
        assert!(profile.join("plugins/pulse.mr").is_file());
        assert!(
            !profile.join("capabilities.json").exists(),
            "nothing approved yet"
        );
        assert_eq!(
            std::fs::read_to_string(&paths.user.config_file).expect("read"),
            before
        );
        // A second launch keeps the user's edits to the profile.
        std::fs::write(profile.join("modules_note.txt"), "kept").expect("write");
        let (code, out, _) = run(&env, &["env", "launch", "writer", "--json"]);
        assert_eq!(code, 0);
        assert!(out.contains("\"created\": false"));
        assert!(profile.join("modules_note.txt").exists());

        let cmd = launch_command(
            Path::new("/bin/zeile"),
            &paths.profile_dir("writer"),
            "writer",
            &env.cwd,
            &[PathBuf::from("/tmp/a.md")],
        );
        let envs: BTreeMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v?.to_str()?.to_owned())))
            .collect();
        assert_eq!(
            envs.get(zeile_protocol::ENVIRONMENT_NAME_ENV)
                .map(String::as_str),
            Some("writer")
        );
        assert!(envs.contains_key(zeile_protocol::ENVIRONMENT_HOME_ENV));
        assert!(!envs.keys().any(|k| k.starts_with("XDG_") || k == "HOME"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn approvals_carry_into_a_profile_only_for_identical_code() {
        let (dir, _env, paths) = setup("env-approvals");
        let bundle = example("research").expect("research").bundle();
        let inspection = inspect(&bundle).expect("inspect");
        let board = &inspection.plugins[0];
        let mut user = CapabilityLockfile::new();
        user.approve(&board.name, &board.sha256, &CapabilitySummary::default());
        user.approve("other", "abc", &CapabilitySummary::default());
        user.save(&paths.user.lockfile).expect("save");
        let profile = Targets::in_dir(&dir.join("p"));
        let seeded =
            seed_profile_approvals(&paths.user.lockfile, &profile, &inspection).expect("seed");
        assert_eq!(seeded, vec![board.name.clone()]);
        let lock = CapabilityLockfile::load(&profile.lockfile).expect("load");
        assert!(lock.get("other").is_none());

        let mut changed = CapabilityLockfile::new();
        changed.approve(&board.name, "different", &CapabilitySummary::default());
        changed.save(&paths.user.lockfile).expect("save");
        let fresh = Targets::in_dir(&dir.join("q"));
        assert!(
            seed_profile_approvals(&paths.user.lockfile, &fresh, &inspection)
                .expect("seed")
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_profile_replacement_keeps_the_old_sources_and_local_data() {
        let (_dir, _, paths) = setup("profile-replacement");
        let bundle = example("minimal").unwrap().bundle();
        let dir = install_profile(&paths, &bundle, "example", false).unwrap();
        let config = dir.join("config");
        std::fs::write(config.join("config.mr"), "// local changes").unwrap();
        std::fs::write(config.join("languages.toml"), "# local server").unwrap();
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("data/session"), "local session").unwrap();
        // An unreadable approval file prevents staging the new profile.
        std::fs::create_dir(config.join("capabilities.json")).unwrap();
        assert!(install_profile(&paths, &bundle, "import", true).is_err());
        assert_eq!(
            std::fs::read_to_string(config.join("config.mr")).unwrap(),
            "// local changes"
        );
        std::fs::remove_dir(config.join("capabilities.json")).unwrap();
        install_profile(&paths, &bundle, "import", true).unwrap();
        assert_eq!(
            std::fs::read_to_string(config.join("config.mr")).unwrap(),
            bundle.config_source()
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("data/session")).unwrap(),
            "local session"
        );
        assert_eq!(
            std::fs::read_to_string(config.join("languages.toml")).unwrap(),
            "# local server"
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_late_profile_conflict_rolls_back_moved_files() {
        let (_dir, _, paths) = setup("profile-rollback");
        let bundle = example("minimal").unwrap().bundle();
        let dir = install_profile(&paths, &bundle, "example", false).unwrap();
        let config = dir.join("config");
        std::fs::write(config.join("config.mr"), "// local changes").unwrap();
        std::fs::create_dir_all(config.join("plugins")).unwrap();
        std::fs::write(config.join("plugins/mine.mr"), "// private").unwrap();
        // This conflict occurs after the config and plugins have moved.
        std::os::unix::fs::symlink(dir.join("elsewhere"), config.join("themes")).unwrap();
        let err = install_profile(&paths, &bundle, "import", true).unwrap_err();
        assert!(err.contains("symbolic link"), "{err}");
        assert_eq!(
            std::fs::read_to_string(config.join("config.mr")).unwrap(),
            "// local changes"
        );
        assert_eq!(
            std::fs::read_to_string(config.join("plugins/mine.mr")).unwrap(),
            "// private"
        );
        assert!(config.join("themes").is_symlink());
        assert!(!paths.root.join(".import-minimal").exists());
    }

    #[test]
    fn failed_switch_restores_sources_and_does_not_consume_a_backup() {
        let (_dir, _, paths) = setup("env-failed-switch");
        std::fs::create_dir_all(paths.root.join(CURRENT_FILE)).unwrap();
        std::fs::write(&paths.user.config_file, "mine").unwrap();
        let bundle = example("minimal").unwrap().bundle();
        assert!(switch_to(&paths, &bundle).is_err());
        assert_eq!(
            std::fs::read_to_string(&paths.user.config_file).unwrap(),
            "mine"
        );
        assert!(latest_backup(&paths).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn force_import_never_replaces_files_through_a_profile_link() {
        let (dir, _, paths) = setup("env-config-link");
        let profile = paths.profile_dir("minimal");
        std::fs::create_dir_all(&profile).unwrap();
        let private = dir.join("local");
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(private.join("config.mr"), "mine").unwrap();
        std::os::unix::fs::symlink(&private, profile.join("config")).unwrap();
        assert!(
            install_profile(
                &paths,
                &example("minimal").unwrap().bundle(),
                "import",
                true
            )
            .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(private.join("config.mr")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn switch_backs_up_the_user_setup_and_rollback_restores_it_both_ways() {
        let (dir, env, paths) = setup("env-switch");
        let own = "import editor\npub pure fn config() -> editor.EditorConfig { editor.EditorConfig(theme: \"dracula\") }\n";
        std::fs::create_dir_all(&paths.user.plugins_dir).expect("mkdir");
        std::fs::write(&paths.user.config_file, own).expect("write");
        std::fs::write(paths.user.plugins_dir.join("mine.mr"), "// mine\n").expect("write");
        let mut lock = CapabilityLockfile::new();
        lock.approve("task_board", "old-sha", &CapabilitySummary::default());
        lock.approve("mine", "m", &CapabilitySummary::default());
        lock.save(&paths.user.lockfile).expect("save");

        let (code, out, err) = run(&env, &["env", "switch", "research", "--json"]);
        assert_eq!(code, 0, "{err}");
        let v: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["revoked"], json!(["task_board"]));
        let now = std::fs::read_to_string(&paths.user.config_file).expect("read");
        assert!(now.contains("flexoki-light"));
        assert!(paths.user.modules_dir.join("research_keys.mr").is_file());
        assert!(!paths.user.plugins_dir.join("mine.mr").exists());
        let lock = CapabilityLockfile::load(&paths.user.lockfile).expect("load");
        assert!(lock.get("task_board").is_none() && lock.get("mine").is_some());
        assert_eq!(current_name(&paths), "research");

        let (code, _, err) = run(&env, &["env", "rollback"]);
        assert_eq!(code, 0, "{err}");
        assert_eq!(
            std::fs::read_to_string(&paths.user.config_file).expect("read"),
            own
        );
        assert!(paths.user.plugins_dir.join("mine.mr").is_file());
        assert!(!paths.user.modules_dir.exists());
        assert!(
            CapabilityLockfile::load(&paths.user.lockfile)
                .expect("load")
                .get("task_board")
                .is_some()
        );
        assert_eq!(current_name(&paths), "");

        // Rolling back again returns to the environment.
        let (code, _, _) = run(&env, &["env", "rollback"]);
        assert_eq!(code, 0);
        assert!(
            std::fs::read_to_string(&paths.user.config_file)
                .expect("read")
                .contains("flexoki-light")
        );
        assert_eq!(current_name(&paths), "research");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_and_import_round_trip_without_state_or_links() {
        let (dir, env, paths) = setup("env-share");
        let source = example("studio").expect("studio").bundle();
        write_bundle_files(&paths.user, &source).expect("write");
        std::fs::write(&paths.user.lockfile, "{}").expect("lockfile");
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hostname", paths.user.themes_dir.join("linked.mr"))
            .expect("link");

        let (code, out, err) = run(&env, &["env", "export", "my-studio", "--json"]);
        assert_eq!(code, 0, "{err}");
        let v: Value = serde_json::from_str(&out).expect("json");
        let file = PathBuf::from(v["path"].as_str().expect("path"));
        let bundle = read_bundle_file(&file).expect("bundle");
        assert_eq!(bundle.name, "my-studio");
        assert_eq!(
            bundle.files, source.files,
            "same sources, no lockfile, no link"
        );
        let (code, _, _) = run(&env, &["env", "export", "my-studio"]);
        assert_eq!(code, 1, "refuses to overwrite without --force");

        let (code, _, err) = run(
            &env,
            &[
                "env",
                "import",
                file.to_str().expect("utf8"),
                "shared-studio",
            ],
        );
        assert_eq!(code, 0, "{err}");
        let profile = paths.profile_dir("shared-studio").join("config");
        assert!(profile.join("plugins/drawing.mr").is_file());
        assert!(!profile.join("capabilities.json").exists());
        let (code, out, _) = run(&env, &["env", "list", "--json"]);
        assert_eq!(code, 0);
        assert!(out.contains("shared-studio"));
        let (code, out, err) = run(&env, &["env", "preview", "shared-studio"]);
        assert_eq!(code, 0, "{err}");
        assert!(
            out.contains("studio-neon") && out.contains("drawing (asks on first launch)"),
            "{out}"
        );
        let (code, _, _) = run(&env, &["env", "remove", "shared-studio"]);
        assert_eq!(code, 1, "remove needs --force");
        let (code, _, _) = run(&env, &["env", "remove", "shared-studio", "--force"]);
        assert_eq!(code, 0);
        assert!(!paths.profile_dir("shared-studio").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_reads_an_example_without_writing_anything() {
        let (dir, env, paths) = setup("env-preview");
        let (code, out, err) = run(&env, &["env", "preview", "engineer"]);
        assert_eq!(code, 0, "{err}");
        assert!(
            out.contains("tokyo-night")
                && out.contains("helix")
                && out.contains("structural_editing"),
            "{out}"
        );
        assert!(!paths.root.exists());
        let (code, _, _) = run(&env, &["env", "preview", "nope"]);
        assert_eq!(code, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn controller_with_config(name: &str) -> (PathBuf, PathBuf, crate::controller::Controller) {
        let dir = crate::test_dir(name);
        let work = dir.join("work");
        let config_dir = dir.join("config/zeile");
        std::fs::create_dir_all(&work).expect("work");
        std::fs::create_dir_all(&config_dir).expect("config");
        let config_file = config_dir.join("config.mr");
        let own = "import editor\npub pure fn config() -> editor.EditorConfig { editor.EditorConfig(theme: \"zeile-dark\") }\n";
        std::fs::write(&config_file, own).expect("write config");
        let mut opts = crate::controller::ControllerOptions::isolated(&work);
        opts.config_path = Some(config_file.clone());
        opts.plugin_dir = Some(config_dir.join("plugins"));
        opts.themes_dir = Some(config_dir.join("themes"));
        opts.lockfile_path = Some(config_dir.join("capabilities.json"));
        let c = crate::controller::Controller::new(opts);
        (dir, config_file, c)
    }

    #[test]
    fn gallery_inspects_before_install_and_never_grants_new_permissions() {
        use zeile_ui_rune::{EditorHost, UiCommand, UiOverlay};
        let (_dir, file, mut c) = controller_with_config("ui-env-gallery");
        let before = std::fs::read(&file).unwrap();
        let paths = EnvPaths::from_controller(&c.opts).unwrap();
        c.command(UiCommand::OpenEnvironments);
        c.handle_key(zeile_core::KeyInput::char('g'));
        let Some(UiOverlay::EnvironmentChooser(ui)) = c.overlay() else {
            panic!("gallery")
        };
        let i = ui
            .rows
            .iter()
            .position(|r| r.name == "field-notes")
            .unwrap();
        assert_eq!(ui.rows[i].preview.plugins[0].name, "line_count");
        assert!(!ui.rows[i].preview.plugins[0].capabilities.is_empty());
        let target = paths.profile_dir("field-notes");
        assert!(!target.exists());
        c.command(UiCommand::EnvironmentSelect(i));
        c.command(UiCommand::EnvironmentLaunch(i));
        c.command(UiCommand::InstallGalleryProfile("review-desk".into()));
        assert!(!target.exists());
        c.command(UiCommand::InstallGalleryProfile("field-notes".into()));
        assert!(target.join("config/plugins/line_count.mr").is_file());
        assert!(!target.join("config/capabilities.json").exists());
        assert_eq!(before, std::fs::read(&file).unwrap());
        assert!(c.last_env_launch.is_none());
        c.command(UiCommand::OpenEnvironments);
        c.command(UiCommand::BrowseEnvironments);
        c.command(UiCommand::EnvironmentSelect(i));
        c.command(UiCommand::InstallGalleryProfile("field-notes".into()));
        assert!(matches!(c.overlay(),Some(UiOverlay::EnvironmentImport(p)) if p.name_exists));
        c.command(UiCommand::EnvironmentImportOpenRaw);
        assert!(
            c.ws.active_document()
                .unwrap()
                .text()
                .to_string()
                .contains("plugins/line_count.mr")
        );
    }

    #[test]
    fn native_chooser_lists_five_presets_and_saved_profiles_and_launches_isolated() {
        use zeile_core::{KeyInput, LogicalKey};
        use zeile_ui_rune::{EditorHost, UiCommand, UiOverlay};

        let (dir, config_file, mut c) = controller_with_config("ui-env-chooser");
        let before_config = std::fs::read_to_string(&config_file).expect("read config");
        let paths = EnvPaths::from_controller(&c.opts).expect("env paths");

        // Pre-install one saved profile alongside the 5 built-in presets.
        let mut custom = example("minimal").expect("minimal").bundle();
        custom.name = "team-rust".into();
        custom.title = "Team Rust".into();
        custom.description = "Shared team profile".into();
        install_profile(&paths, &custom, "import", false).expect("install");

        // Open via command palette (`>` + `environment` + Enter).
        c.command(UiCommand::OpenCommandPalette);
        for ch in "environment".chars() {
            c.handle_key(KeyInput::char(ch));
        }
        let Some(UiOverlay::Picker(p)) = c.overlay() else {
            panic!("expected command palette");
        };
        assert_eq!(
            p.rows.first().map(|r| r.label.as_str()),
            Some("Choose environment"),
            "command palette finds Choose environment: {:?}",
            p.rows.iter().map(|r| &r.label).collect::<Vec<_>>()
        );
        c.handle_key(KeyInput::new(LogicalKey::Enter));

        let Some(UiOverlay::EnvironmentChooser(chooser)) = c.overlay() else {
            panic!("expected environment chooser overlay");
        };
        let names: Vec<&str> = chooser.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "writer",
                "engineer",
                "research",
                "studio",
                "minimal",
                "team-rust"
            ]
        );
        assert_eq!(chooser.rows[0].preview.plugins[0].name, "pulse");
        assert!(!chooser.rows[0].preview.plugins[0].capabilities.is_empty());
        assert!(chooser.rows[4].preview.plugins.is_empty());
        assert_eq!(chooser.rows[5].badge, "Imported");

        // Select Engineer and launch in an isolated profile.
        c.command(UiCommand::EnvironmentSelect(1));
        assert!(matches!(
            c.overlay(),
            Some(UiOverlay::EnvironmentChooser(ch)) if ch.selected == 1
        ));
        c.command(UiCommand::EnvironmentLaunch(1));
        assert!(c.overlay().is_none(), "chooser closes after launch");

        let launched = c.last_env_launch.as_ref().expect("launch recorded");
        assert_eq!(launched.prepared.name, "engineer");
        assert!(!launched.spawned, "isolated test never spawns OS window");
        assert!(
            launched
                .prepared
                .profile_dir
                .join("config/config.mr")
                .is_file()
        );
        assert!(
            launched
                .prepared
                .profile_dir
                .join("config/plugins/structural_editing.mr")
                .is_file()
        );
        assert!(
            !launched
                .prepared
                .profile_dir
                .join("config/capabilities.json")
                .exists(),
            "no plugin pre-approved"
        );
        assert_eq!(
            std::fs::read_to_string(&config_file).expect("read config"),
            before_config,
            "user config stays untouched"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_bundle_from_cli_or_file_picker_previews_and_imports_without_overwriting() {
        use zeile_core::{KeyInput, LogicalKey};
        use zeile_ui_rune::{EditorHost, UiCommand, UiOverlay};

        let (dir, config_file, mut c) = controller_with_config("ui-env-import");
        let before_config = std::fs::read_to_string(&config_file).expect("read config");
        let before_theme = c.theme_id.clone();
        let before_keymap = c.ws.keymap().preset();
        let paths = EnvPaths::from_controller(&c.opts).expect("env paths");

        let mut bundle = example("studio").expect("studio").bundle();
        bundle.name = "shared-studio".into();
        let bundle_path = c.root.join("shared-studio.zeile-env.json");
        std::fs::write(&bundle_path, bundle.to_json()).expect("write bundle");

        // 1. CLI path triggers static preview confirmation without running or writing anything.
        let errs = c.open_cli_paths(std::slice::from_ref(&bundle_path));
        assert!(errs.is_empty(), "{errs:?}");
        let Some(UiOverlay::EnvironmentImport(imp)) = c.overlay() else {
            panic!("expected EnvironmentImport confirmation screen");
        };
        assert_eq!(imp.profile_name, "shared-studio");
        assert!(!imp.name_exists);
        assert!(imp.error.is_none());
        let pv = imp.preview.as_ref().expect("preview");
        assert_eq!(pv.theme, "studio-neon");
        assert_eq!(pv.plugins.len(), 1);
        assert_eq!(pv.plugins[0].name, "drawing");
        assert_eq!(pv.plugins[0].approval, "asks on first launch");
        assert!(!paths.profile_dir("shared-studio").exists());
        assert_eq!(c.theme_id, before_theme);
        assert_eq!(c.ws.keymap().preset(), before_keymap);
        assert!(c.buffer_for_path(&bundle_path).is_none());

        // Cancel and open via the file picker instead.
        c.handle_key(KeyInput::new(LogicalKey::Escape));
        assert!(c.overlay().is_none());
        c.open_file_picker();
        c.set_palette_files(&["shared-studio.zeile-env.json"]);
        c.overlay_pick(0);
        assert!(matches!(
            c.overlay(),
            Some(UiOverlay::EnvironmentImport(imp)) if imp.profile_name == "shared-studio"
        ));

        // Launch isolated from confirmation screen: creates profile, never touches user config.
        c.command(UiCommand::EnvironmentImportLaunch);
        assert!(c.overlay().is_none());
        let launched = c.last_env_launch.as_ref().expect("launch recorded");
        assert_eq!(launched.prepared.name, "shared-studio");
        assert!(
            paths
                .profile_dir("shared-studio")
                .join("config/plugins/drawing.mr")
                .is_file()
        );
        assert_eq!(
            std::fs::read_to_string(&config_file).expect("read config"),
            before_config
        );
        assert_eq!(c.theme_id, before_theme);
        assert_eq!(c.ws.keymap().preset(), before_keymap);

        // Opening the same bundle again flags the existing profile name and refuses overwrite.
        let opened = c.open_user_path(&bundle_path).expect("open_user_path");
        assert!(opened.is_none());
        assert!(matches!(
            c.overlay(),
            Some(UiOverlay::EnvironmentImport(imp)) if imp.name_exists
        ));
        c.command(UiCommand::EnvironmentImportLaunch);
        assert!(
            matches!(c.overlay(), Some(UiOverlay::EnvironmentImport(_))),
            "overwrite refused while profile name already exists"
        );

        // Editing the profile name resolves the conflict and imports cleanly into a new profile.
        c.handle_key(KeyInput::char('-'));
        c.handle_key(KeyInput::char('2'));
        assert!(matches!(
            c.overlay(),
            Some(UiOverlay::EnvironmentImport(imp))
                if imp.profile_name == "shared-studio-2" && !imp.name_exists
        ));
        c.command(UiCommand::EnvironmentImportSave);
        assert!(c.overlay().is_none());
        assert!(
            paths
                .profile_dir("shared-studio-2")
                .join("config/config.mr")
                .is_file()
        );
        assert_eq!(
            std::fs::read_to_string(&config_file).expect("read config"),
            before_config
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn untrusted_bundle_blocks_import_and_keeps_ordinary_file_access_working() {
        use zeile_ui_rune::{EditorHost, UiCommand, UiOverlay};

        let (dir, config_file, mut c) = controller_with_config("ui-env-untrusted");
        let before_config = std::fs::read_to_string(&config_file).expect("read config");
        let paths = EnvPaths::from_controller(&c.opts).expect("env paths");

        // Create a bundle with an impure config() that attempts to call editor.line_count().
        let mut impure = example("minimal").expect("minimal").bundle();
        impure.name = "bad-env".into();
        impure.files.insert(
            "config.mr".into(),
            "import editor\npub fn config() -> editor.EditorConfig {\n    let _ = editor.line_count()\n    editor.EditorConfig()\n}\n".into(),
        );
        let bad_path = c.root.join("bad.zeile-env.json");
        std::fs::write(&bad_path, impure.to_json()).expect("write bad bundle");

        let note_path = c.root.join("notes.md");
        std::fs::write(&note_path, "# Hello\n").expect("write note");

        // Opening both via CLI opens the ordinary file normally and shows the error screen for the bundle.
        let errs = c.open_cli_paths(&[note_path.clone(), bad_path.clone()]);
        assert!(errs.is_empty(), "{errs:?}");
        assert!(
            c.buffer_for_path(&note_path).is_some(),
            "ordinary file opened"
        );
        let Some(UiOverlay::EnvironmentImport(imp)) = c.overlay() else {
            panic!("expected confirmation screen with validation error");
        };
        assert!(imp.error.is_some());
        assert!(imp.preview.is_none());

        // Attempting to launch an invalid bundle is refused and nothing is written.
        c.command(UiCommand::EnvironmentImportLaunch);
        assert!(matches!(c.overlay(), Some(UiOverlay::EnvironmentImport(_))));
        assert!(!paths.profile_dir("bad-env").exists());
        assert!(c.last_env_launch.is_none());

        // Ordinary raw JSON file access remains one action away.
        c.command(UiCommand::EnvironmentImportOpenRaw);
        assert!(c.overlay().is_none());
        assert!(
            c.buffer_for_path(&bad_path).is_some(),
            "raw .zeile-env.json opened as ordinary text buffer"
        );
        assert_eq!(
            std::fs::read_to_string(&config_file).expect("read config"),
            before_config
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
