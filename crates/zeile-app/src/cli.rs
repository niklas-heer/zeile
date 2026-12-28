//! Headless subcommands: `zeile init|plugin|theme|stats|projects|doctor|env`, including the
//! Morrow v1.0 analyses `zeile plugin explore` and `zeile plugin impact`. `zeile live` and
//! `zeile mcp` change a running editor instead; see [`live`].
//!
//! These run before any window or GPU setup, so they work over SSH and in CI. Every
//! query command takes `--json` for machine-readable output. Write errors on stdout (a
//! closed pipe after `| head`) are ignored rather than turned into panics.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use zeile_core::{Keymap, KeymapPreset};
use zeile_plugin_host::authoring::KeysOver;
use zeile_plugin_host::{
    CapabilityLockfile, ConfigManager, ExploreSummary, HostSnapshot, PluginBrokerPolicy,
    PluginImpactSummary, PluginSupervisor, binding_target, explore_resolved,
};
use zeile_services::{StatsPeriod, StatsStore, WrappedReport};

use crate::studio::{builtin_extensions, local_utc_offset_secs, tilde};
use crate::themes::{AUTO_THEME, FALLBACK_DARK, OMARCHY_ID, build_catalog};

pub(crate) mod live;

/// The first words that select a subcommand instead of opening files.
pub(crate) const SUBCOMMANDS: [&str; 10] = [
    "init", "plugin", "theme", "stats", "projects", "doctor", "env", "agent", "live", "mcp",
];

/// Help for the subcommands, appended to `zeile --help`.
pub(crate) const SUBCOMMAND_USAGE: &str = "\
Commands (headless, no display needed; add --json for machine-readable output):
  agent stats                  local token counts and timing by provider
  agent models PROVIDER       query the trusted provider without sending a chat
  init plugin NAME [--dir D]   scaffold a Morrow plugin project (default ./NAME)
  init theme NAME [--dir D]    scaffold a Morrow theme project (default ./NAME)
  init config [--force]        write the default config.mr to ~/.config/zeile/
  plugin list                  built-in, installed, and enabled plugins and themes
  plugin catalog [PATH] [--query Q] [--kind plugin|theme]
                               discover and search local projects and portable bundles
  plugin registry [-q TEXT]    search the published Zeile plugin catalog
  plugin install @NAME[@X.Y.Z] install a registry entry and its pinned dependencies
  plugin update NAME           update a clean registry install to a newer version
  plugin pack [PATH] [--out FILE | --dir D] [--force]
                               validate and pack a project into a portable bundle
  plugin check NAME            compile a plugin and inspect its capabilities
  plugin test NAME             check a plugin and run its tests with mocked host calls
  plugin install REPO          install from owner/repo, an https:// URL, a local dir, or a bundle
  plugin storage NAME          list saved keys and sizes for this project
  plugin storage NAME clear    remove just that plugin's saved data here
  plugin remove NAME           remove an installed plugin or theme
  plugin explore NAME [--export FN]
                               symbolic branch coverage of a pure export (default init);
                               NAME is a built-in, an installed plugin, or a .mr file
  plugin impact NAME CANDIDATE.mr
                               replay NAME's init and view offline against a candidate
                               and report behavior and capability changes
  env list                     example environments, your profiles, and the active one
  env preview NAME|FILE        what an environment sets and which permissions it asks for
  env launch NAME|FILE [PATH]...
                               open Zeile in an isolated profile; your own setup is untouched
  env switch NAME|FILE         make an environment your setup (backed up first)
  env rollback                 undo the last switch or rollback
  env export [NAME] [--out FILE] [--force]
                               share your setup (or profile NAME) as a .zeile-env.json bundle
  env import FILE [NAME] [--force]
                               check a bundle and add it as a profile, without running it
  env remove NAME --force      delete a profile with its sessions and stats
  theme list                   the 42 built-in themes, Omarchy, and custom themes
  theme omarchy                the live Omarchy system theme, if any
  stats [PERIOD]               your Wrapped: week, month, quarter, year (default), all
  projects                     the current, recent, and repot projects
  doctor                       check config, tools on PATH, stats, and built-ins

Commands for a Zeile that is running:
  live                         a prompt to try Morrow and change the window; see `live help`
  live eval|put|look|undo|...  one such change from a script
  mcp                          the same for coding agents, as an MCP server on stdio
";

/// Where the subcommands read and write. Tests point every path into a temp dir.
#[derive(Debug, Clone)]
pub(crate) struct CliEnv {
    pub(crate) cwd: PathBuf,
    pub(crate) config_path: Option<PathBuf>,
    pub(crate) plugins_dir: Option<PathBuf>,
    pub(crate) themes_dir: Option<PathBuf>,
    pub(crate) stats_path: Option<PathBuf>,
    pub(crate) storage_dir: Option<PathBuf>,
    /// Read the machine: Omarchy, `repot`, and tools on `PATH`.
    pub(crate) system: bool,
}

impl CliEnv {
    fn modules_dir(&self) -> Option<PathBuf> {
        self.config_path
            .as_deref()
            .or(self.plugins_dir.as_deref())
            .and_then(Path::parent)
            .map(|p| p.join("modules"))
    }
    fn modules(&self) -> Box<dyn zeile_protocol::ModuleProvider> {
        match self.modules_dir() {
            Some(dir) => Box::new(zeile_protocol::SharedModuleDir::new(dir)),
            None => Box::new(zeile_protocol::NoModules),
        }
    }

    /// The real user paths.
    pub(crate) fn from_system() -> Self {
        Self {
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            config_path: zeile_plugin_host::default_config_path(),
            plugins_dir: crate::session::user_plugin_dir(),
            themes_dir: zeile_plugin_host::default_themes_dir(),
            stats_path: zeile_services::default_stats_path(),
            storage_dir: crate::plugin_storage::storage_root(
                crate::session::default_session_path(Path::new(".")).as_deref(),
            ),
            system: true,
        }
    }

    fn config(&self) -> ConfigManager {
        self.config_path
            .as_deref()
            .map_or_else(ConfigManager::load_default, ConfigManager::load_or_default)
    }

    fn omarchy(&self) -> Option<zeile_services::OmarchyTheme> {
        self.system
            .then(zeile_services::load_omarchy_theme)
            .flatten()
    }
}

/// Whether `--help` among `args` belongs to a subcommand that explains itself.
pub(crate) fn has_own_help(args: &[String]) -> bool {
    matches!(args.first().map(String::as_str), Some("live" | "mcp"))
}

/// Runs `args` as a subcommand when the first word is one. `None` means "not a
/// subcommand: start the editor".
pub(crate) fn run(args: &[String]) -> Option<i32> {
    let first = args.first()?;
    if !SUBCOMMANDS.contains(&first.as_str()) {
        return None;
    }
    // These read input and write from several threads, so they cannot hold the locks below.
    if has_own_help(args) {
        return Some(live::run(args));
    }
    let env = CliEnv::from_system();
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let code = run_with(&env, args, &mut out, &mut err);
    let _ = out.flush();
    Some(code)
}

/// Parsed flags shared by every subcommand.
struct Args {
    words: Vec<String>,
    json: bool,
    force: bool,
    dir: Option<PathBuf>,
    /// `--out FILE` / `-o FILE` for `plugin pack`.
    out: Option<PathBuf>,
    /// `--query TEXT` / `-q TEXT` for `plugin catalog`.
    query: Option<String>,
    /// `--kind plugin|theme` for `plugin catalog`.
    kind: Option<String>,
    /// `--export FN` for `plugin explore`.
    export: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args {
        words: Vec::new(),
        json: false,
        force: false,
        dir: None,
        out: None,
        query: None,
        kind: None,
        export: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => parsed.json = true,
            "--force" | "-f" => parsed.force = true,
            "--dir" => {
                let d = it.next().ok_or("--dir needs a directory")?;
                parsed.dir = Some(PathBuf::from(d));
            }
            s if s.starts_with("--dir=") => parsed.dir = Some(PathBuf::from(&s[6..])),
            "--out" | "-o" => {
                let o = it.next().ok_or("--out needs a file path")?;
                parsed.out = Some(PathBuf::from(o));
            }
            s if s.starts_with("--out=") => parsed.out = Some(PathBuf::from(&s[6..])),
            "--query" | "-q" => {
                let q = it.next().ok_or("--query needs search text")?;
                parsed.query = Some(q.clone());
            }
            s if s.starts_with("--query=") => parsed.query = Some(s[8..].to_owned()),
            "--kind" => {
                let k = it.next().ok_or("--kind needs plugin or theme")?;
                parsed.kind = Some(k.clone());
            }
            s if s.starts_with("--kind=") => parsed.kind = Some(s[7..].to_owned()),
            "--export" => {
                let e = it.next().ok_or("--export needs a function name")?;
                parsed.export = Some(e.clone());
            }
            s if s.starts_with("--export=") => parsed.export = Some(s[9..].to_owned()),
            s if s.starts_with('-') && s.len() > 1 => return Err(format!("unknown option `{s}`")),
            _ => parsed.words.push(a.clone()),
        }
    }
    Ok(parsed)
}

/// Runs one subcommand against `env`, writing to `out` and `err`. Returns the exit code:
/// 0 on success, 1 when the command failed, 2 for bad usage.
pub(crate) fn run_with(
    env: &CliEnv,
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let a = match parse_args(args) {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(err, "zeile: {e}");
            return 2;
        }
    };
    let words: Vec<&str> = a.words.iter().map(String::as_str).collect();
    let result = match words.as_slice() {
        ["init", "plugin", name] => init_project(env, &a, name, false),
        ["init", "theme", name] => init_project(env, &a, name, true),
        ["init", "config"] => init_config(env, &a),
        ["plugin", "list"] | ["plugin"] | ["plugins"] => Ok(plugin_list(env, &a)),
        ["plugin", "storage", name] => plugin_storage(env, name, false),
        ["plugin", "storage", name, "clear"] => plugin_storage(env, name, true),
        ["plugin", "catalog"] => {
            crate::plugin_catalog::plugin_catalog(env, None, a.query.as_deref(), a.kind.as_deref())
        }
        ["plugin", "catalog", path] => crate::plugin_catalog::plugin_catalog(
            env,
            Some(path),
            a.query.as_deref(),
            a.kind.as_deref(),
        ),
        ["plugin", "pack"] => crate::plugin_catalog::plugin_pack(
            env,
            None,
            a.out.as_deref(),
            a.dir.as_deref(),
            a.force,
        ),
        ["plugin", "pack", path] => crate::plugin_catalog::plugin_pack(
            env,
            Some(path),
            a.out.as_deref(),
            a.dir.as_deref(),
            a.force,
        ),
        ["plugin", "registry"] => {
            crate::registry::command(env, a.dir.as_deref(), a.query.as_deref(), None, false)
        }
        ["plugin", "install", spec] if spec.starts_with('@') => {
            crate::registry::command(env, a.dir.as_deref(), None, Some(&spec[1..]), false)
        }
        ["plugin", "update", name] => crate::registry::command(
            env,
            a.dir.as_deref(),
            None,
            Some(name.trim_start_matches('@')),
            true,
        ),
        ["plugin", "install", spec] => plugin_install(env, &a, spec),
        ["plugin", "remove", name] => plugin_remove(env, &a, name),
        ["plugin", "check", name] => plugin_check(env, name, false),
        ["plugin", "test", name] => plugin_check(env, name, true),
        ["plugin", "explore", name] => plugin_explore(env, &a, name),
        ["plugin", "impact", name, candidate] => plugin_impact(env, &a, name, candidate),
        ["env", rest @ ..] => crate::environments::command(env, rest, a.force, a.out.as_deref()),
        ["theme", "list"] | ["theme"] | ["themes"] => Ok(theme_list(env, &a)),
        ["theme", "omarchy"] => theme_omarchy(env, &a),
        ["stats"] => stats(env, &a, StatsPeriod::default()),
        ["stats", period] => match StatsPeriod::parse(period) {
            Some(p) => stats(env, &a, p),
            None => Err(Failure::Usage(format!(
                "unknown period `{period}` (week, month, quarter, year, all)"
            ))),
        },
        ["projects"] => Ok(projects(env, &a)),
        ["agent", "stats"] => {
            let path = env
                .stats_path
                .as_deref()
                .and_then(Path::parent)
                .map(|p| p.join("threads.db"));
            let threads = path
                .filter(|p| p.exists())
                .map(|p| zeile_services::AgentThreadStore::read_threads(&p))
                .transpose();
            threads
                .map(|ts| crate::agents::usage_report(&ts.unwrap_or_default()))
                .map_err(Failure::Failed)
        }
        ["agent", "models", id] if env.system => agent_models(env, id),
        ["doctor"] => Ok(doctor(env, &a)),
        _ => Err(Failure::Usage(format!(
            "unknown command `{}`\n\n{SUBCOMMAND_USAGE}",
            words.join(" ")
        ))),
    };
    match result {
        Ok(Report { json, text, code }) => {
            let _ = if a.json {
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&json).unwrap_or_else(|_| "{}".into())
                )
            } else {
                write!(out, "{text}")
            };
            code
        }
        Err(Failure::Usage(e)) => {
            let _ = writeln!(err, "zeile: {e}");
            2
        }
        Err(Failure::Failed(e)) => {
            if a.json {
                let _ = writeln!(out, "{}", json!({ "ok": false, "error": e }));
            }
            let _ = writeln!(err, "zeile: {e}");
            1
        }
    }
}

/// What a successful command prints, in both formats.
pub(crate) struct Report {
    pub(crate) json: Value,
    pub(crate) text: String,
    pub(crate) code: i32,
}

impl Report {
    pub(crate) fn ok(json: Value, text: String) -> Self {
        Self {
            json,
            text,
            code: 0,
        }
    }
}

pub(crate) enum Failure {
    Usage(String),
    Failed(String),
}

impl From<String> for Failure {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

pub(crate) fn resolve(env: &CliEnv, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        env.cwd.join(p)
    }
}

// ----- init --------------------------------------------------------------------------

fn init_project(env: &CliEnv, a: &Args, name: &str, theme: bool) -> Result<Report, Failure> {
    let dir = resolve(env, a.dir.as_deref().unwrap_or_else(|| Path::new(name)));
    let files = if theme {
        zeile_services::scaffold_theme_project(&dir, name)?
    } else {
        zeile_services::scaffold_plugin_project(&dir, name)?
    };
    // Replace the entry file with the Morrow v1.0 template: pure exports, `uses [...]`
    // capability lists, `ensures` contracts, and starter `test` blocks.
    if let Some(entry) = files
        .iter()
        .find(|f| f.extension().is_some_and(|e| e == "mr"))
    {
        let source = if theme {
            crate::templates::theme_source(name)
        } else {
            crate::templates::plugin_source(name)
        };
        std::fs::write(entry, source).map_err(|e| format!("write {}: {e}", entry.display()))?;
    }
    let kind = if theme { "theme" } else { "plugin" };
    let mut text = format!("Created {kind} `{name}` in {}\n", dir.display());
    for f in &files {
        text.push_str(&format!(
            "  {}\n",
            f.strip_prefix(&dir).unwrap_or(f).display()
        ));
    }
    if !theme {
        text.push_str(&format!(
            "\nFrom the new project directory, check the plugin and run its tests.\n  zeile plugin check src/{name}.mr\n  zeile plugin test src/{name}.mr\n"
        ));
    }
    text.push_str(
        "\nTo install locally, run `zeile plugin install .` inside the project directory.\n",
    );
    let files: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
    Ok(Report::ok(
        json!({ "ok": true, "kind": kind, "name": name, "dir": dir.display().to_string(), "files": files }),
        text,
    ))
}

fn init_config(env: &CliEnv, a: &Args) -> Result<Report, Failure> {
    let path = env
        .config_path
        .clone()
        .ok_or_else(|| "no config directory (set HOME or XDG_CONFIG_HOME)".to_owned())?;
    let existed = path.exists();
    if existed && !a.force {
        return Err(Failure::Failed(format!(
            "{} already exists; pass --force to overwrite it",
            path.display()
        )));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::write(&path, zeile_protocol::DEFAULT_CONFIG_MR)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    let verb = if existed { "Overwrote" } else { "Wrote" };
    Ok(Report::ok(
        json!({ "ok": true, "path": path.display().to_string(), "overwritten": existed }),
        format!(
            "{verb} {}\nEdit it while Zeile runs; it reloads on save.\n",
            path.display()
        ),
    ))
}

// ----- plugins -----------------------------------------------------------------------

fn plugin_list(env: &CliEnv, _a: &Args) -> Report {
    let config = env.config();
    let configured = &config.config().plugins;
    let exts = zeile_services::list_installed_extensions(
        env.plugins_dir.as_deref(),
        env.themes_dir.as_deref(),
        &builtin_extensions(),
    );
    let mut rows = Vec::new();
    let mut text = String::new();
    for e in &exts {
        let enabled = match e.kind.as_str() {
            "plugin" => e.builtin || configured.contains(&e.name),
            _ => true,
        };
        rows.push(json!({
            "name": e.name, "kind": e.kind, "version": e.version, "description": e.description,
            "author": e.author, "source": e.source, "path": e.path, "builtin": e.builtin,
            "enabled": enabled,
        }));
        let mark = if enabled { "●" } else { "○" };
        let origin = if e.builtin {
            "built-in"
        } else {
            e.source.as_str()
        };
        text.push_str(&format!(
            "{mark} {:<20} {:<7} {:<9} {origin}\n",
            e.name, e.kind, e.version
        ));
    }
    let user = exts.iter().filter(|e| !e.builtin).count();
    text.push_str(&format!(
        "\n{} built-in, {user} installed. ● enabled  ○ installed but not in config.mr plugins\n",
        exts.len() - user
    ));
    Report::ok(
        json!({ "plugins_dir": env.plugins_dir.as_ref().map(|p| p.display().to_string()), "extensions": rows }),
        text,
    )
}

fn plugin_storage(env: &CliEnv, name: &str, clear: bool) -> Result<Report, Failure> {
    use crate::plugin_storage::PluginStore;
    use std::fmt::Write as _;
    if !zeile_protocol::is_valid_plugin_name(name) {
        return Err(Failure::Usage("expected a plugin name".into()));
    }
    let store = env
        .storage_dir
        .as_deref()
        .and_then(|dir| PluginStore::new(dir, &env.cwd, name))
        .ok_or_else(|| Failure::Failed("no plugin storage directory for this project".into()))?;
    if clear {
        store.clear()?;
    }
    let entries = store.load()?;
    let sizes: std::collections::BTreeMap<_, _> = entries
        .iter()
        .map(|(key, value)| (key, value.len()))
        .collect();
    let mut text = if clear {
        format!("Cleared {name} storage for this project.\n")
    } else {
        format!("{name} · {} saved keys in this project\n", entries.len())
    };
    for (key, size) in &sizes {
        let _ = writeln!(text, "  {key}  {size} bytes");
    }
    Ok(Report::ok(
        json!({"plugin":name, "cleared":clear, "keys":sizes}),
        text,
    ))
}

fn plugin_dirs(env: &CliEnv) -> Result<(PathBuf, PathBuf), Failure> {
    match (&env.plugins_dir, &env.themes_dir) {
        (Some(p), Some(t)) => Ok((p.clone(), t.clone())),
        _ => Err(Failure::Failed(
            "no config directory (set HOME or XDG_CONFIG_HOME)".to_owned(),
        )),
    }
}

fn plugin_install(env: &CliEnv, _a: &Args, spec: &str) -> Result<Report, Failure> {
    let (plugins, themes) = plugin_dirs(env)?;
    // `./dir`, `../dir`, a bare existing local path, or a relative bundle file resolve
    // against the caller's cwd; anything else (`owner/repo`, URLs) goes to the spec
    // parser as is.
    let candidate = env.cwd.join(spec);
    let local = spec.starts_with("./")
        || spec.starts_with("../")
        || (!spec.contains('/') && (candidate.is_dir() || candidate.is_file()))
        || (zeile_services::is_bundle_file_name(spec) && candidate.is_file());
    let spec = if local {
        candidate.display().to_string()
    } else {
        spec.to_owned()
    };
    let ext = zeile_services::install_extension_from_git(&spec, &plugins, &themes)?;
    let hint = if ext.kind == "theme" {
        format!(
            "Select it with `theme: \"{}\"` in config.mr or the theme picker.",
            ext.name
        )
    } else {
        format!(
            "Enable it by adding \"{}\" to `plugins` in config.mr.",
            ext.name
        )
    };
    Ok(Report::ok(
        json!({ "ok": true, "installed": ext }),
        format!(
            "Installed {} `{}` {} from {}\n  {}\n{hint}\n",
            ext.kind, ext.name, ext.version, ext.source, ext.path
        ),
    ))
}

fn plugin_remove(env: &CliEnv, _a: &Args, name: &str) -> Result<Report, Failure> {
    let (plugins, themes) = plugin_dirs(env)?;
    if builtin_extensions().iter().any(|(n, _)| *n == name) {
        return Err(Failure::Failed(format!(
            "`{name}` is built in; remove it from `plugins` in config.mr to disable it"
        )));
    }
    let message = zeile_services::remove_extension(name, &plugins, &themes)?;
    Ok(Report::ok(
        json!({ "ok": true, "name": name, "message": message }),
        format!("{message}\n"),
    ))
}

// ----- Morrow v1.0 analyses -------------------------------------------------------------

/// A plugin's source for `plugin explore` and `plugin impact`.
pub(crate) struct PluginSource {
    /// A valid plugin name: the built-in or installed name, or a `.mr` file's stem.
    pub(crate) name: String,
    pub(crate) source: String,
    /// `built-in`, `installed`, or `file`.
    pub(crate) origin: &'static str,
}

/// `./my-plugin.mr` → `my_plugin`: a file stem as a valid plugin name.
fn plugin_name_from_stem(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let name: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if name.is_empty() {
        "plugin".to_owned()
    } else {
        name
    }
}

/// Resolves `spec` as a `.mr` file path, a built-in plugin, or an installed plugin.
fn resolve_plugin_source(env: &CliEnv, spec: &str) -> Result<PluginSource, Failure> {
    let as_path = resolve(env, Path::new(spec));
    if spec.ends_with(".mr") || spec.contains('/') || spec.contains(std::path::MAIN_SEPARATOR) {
        let source =
            std::fs::read_to_string(&as_path).map_err(|e| format!("{}: {e}", as_path.display()))?;
        return Ok(PluginSource {
            name: plugin_name_from_stem(&as_path),
            source,
            origin: "file",
        });
    }
    if let Some(source) = zeile_protocol::builtin_plugin_source(spec) {
        return Ok(PluginSource {
            name: spec.to_owned(),
            source: source.to_owned(),
            origin: "built-in",
        });
    }
    if let Some(entry) = env
        .plugins_dir
        .as_deref()
        .and_then(|d| zeile_services::installed_plugin_entry(d, spec))
    {
        let source =
            std::fs::read_to_string(&entry).map_err(|e| format!("{}: {e}", entry.display()))?;
        return Ok(PluginSource {
            name: spec.to_owned(),
            source,
            origin: "installed",
        });
    }
    Err(Failure::Failed(format!(
        "no built-in or installed plugin named `{spec}`, and no `.mr` file at {}",
        as_path.display()
    )))
}

fn with_fields(mut json: Value, fields: &[(&str, Value)]) -> Value {
    if let Value::Object(map) = &mut json {
        for (key, value) in fields {
            map.insert((*key).to_owned(), value.clone());
        }
    }
    json
}

/// The keymap a plugin's keys lie on: the home from `config.mr` with the bindings that are not
/// the ones every config starts with.
fn own_keymap(config: &ConfigManager) -> Keymap {
    let config = config.config();
    let mut keymap = Keymap::for_preset(KeymapPreset::parse(&config.keymap).unwrap_or_default());
    let defaults = ConfigManager::load_default();
    let defaults = &defaults.config().keybindings;
    let own = config.keybindings.iter();
    let own = own
        .filter(|(key, value)| defaults.get(*key) != Some(*value))
        .map(|(key, value)| (key.clone(), binding_target(value)))
        .collect();
    // A mistake in the config is not one of the plugin, and the editor tells about it.
    let _ = keymap.apply_config(&own);
    keymap
}

fn plugin_check(env: &CliEnv, spec: &str, tests: bool) -> Result<Report, Failure> {
    use std::fmt::Write as _;
    let plugin = resolve_plugin_source(env, spec)?;
    let report = zeile_plugin_host::authoring::check_source_over(
        &plugin.source,
        tests,
        env.modules().as_ref(),
        KeysOver::Person(&own_keymap(&env.config())),
    );
    let mut text = format!("{} · {}\n", plugin.name, report.summary);
    let mut messages = Vec::new();
    for message in report.messages {
        let line = message.line.map(|n| n + 1);
        let column = message.column.map(|n| n + 1);
        if let Some(line) = line {
            let _ = write!(text, "{spec}:{line}:{}  ", column.unwrap_or(1));
        }
        let _ = writeln!(text, "{}", message.text);
        messages
            .push(json!({"line":line,"column":column,"error":message.error,"text":message.text}));
    }
    Ok(Report {
        code: i32::from(!report.ok),
        text,
        json: json!({
           "name":plugin.name,"origin":plugin.origin,"ok":report.ok,"summary":report.summary,
           "tests_passed":report.tests_passed,"tests_failed":report.tests_failed,"messages":messages,
        }),
    })
}

fn plugin_explore(env: &CliEnv, a: &Args, spec: &str) -> Result<Report, Failure> {
    let plugin = resolve_plugin_source(env, spec)?;
    let export = a.export.as_deref().unwrap_or("init");
    let resolved = zeile_protocol::resolve_shared(&plugin.source, env.modules().as_ref())
        .map_err(|e| e.to_string())?;
    let summary = explore_resolved(&plugin.name, &resolved, export)?;
    // A trap witness is a real bug in the plugin, so scripts and CI see a failure.
    let found_bug = summary.trap_witness.is_some() || summary.status == "counterexample";
    let json = with_fields(
        serde_json::to_value(&summary).unwrap_or(Value::Null),
        &[("ok", json!(!found_bug)), ("origin", json!(plugin.origin))],
    );
    Ok(Report {
        json,
        text: explore_text(&summary, plugin.origin),
        code: i32::from(found_bug),
    })
}

pub(crate) fn explore_text(s: &ExploreSummary, origin: &str) -> String {
    let mut t = format!(
        "Explore {}.{} ({origin})\n  status    {}\n  branches  {}/{} covered · {} unreachable · {} uncovered\n",
        s.plugin,
        s.export,
        s.status,
        s.branches_covered,
        s.branches_total,
        s.branches_unreachable,
        s.branches_uncovered,
    );
    match &s.trap_witness {
        Some(w) => t.push_str(&format!("  trap      {w}\n")),
        None => t.push_str("  trap      none found\n"),
    }
    t.push_str(&format!("\n{}\n", s.summary_line));
    t
}

/// The read-only buffer `plugin impact` records its baseline against: a small Rust file
/// with two symbols, a TODO, and the cursor inside `impl Parser`. It never changes, so two
/// runs of `plugin impact` record the same transcripts.
pub(crate) fn impact_snapshot() -> HostSnapshot {
    let lines = [
        "pub struct Parser {",
        "    // TODO: track spans",
        "}",
        "",
        "impl Parser {",
        "    pub fn parse(&self) {}",
        "}",
    ];
    let mut snap = HostSnapshot::from_lines(lines);
    snap.buffer_id = 1;
    "code".clone_into(&mut snap.buffer_kind);
    "src/lib.rs".clone_into(&mut snap.buffer_path);
    snap.cursor_line = 5;
    let symbol = |name: &str, kind: &str, line: usize, depth: usize| zeile_protocol::SymbolInfo {
        name: name.to_owned(),
        kind: kind.to_owned(),
        line,
        depth,
    };
    if let Ok(json) = zeile_protocol::json_payload(&[
        symbol("Parser", "struct", 0, 0),
        symbol("Parser", "impl", 4, 0),
        symbol("parse", "fn", 5, 1),
    ]) {
        snap.symbols_json = json;
    }
    snap
}

/// Records `baseline`'s `init` and one `view` offline (writes refused, the fixed
/// [`impact_snapshot`] buffer), then replays those transcripts against `candidate` with
/// Morrow's impact analysis. The baseline program is the comparison target, so capability
/// changes are known too.
pub(crate) fn offline_impact(
    baseline: &PluginSource,
    candidate: &str,
    env: &CliEnv,
) -> Result<PluginImpactSummary, String> {
    let mut sup = PluginSupervisor::new(
        CapabilityLockfile::new(),
        PluginBrokerPolicy::for_workspace(&env.cwd),
    );
    sup.set_shared_modules_dir(env.modules_dir());
    sup.set_record_all_runs(true);
    // A local file may share a built-in's name; it is still the file that is analyzed.
    let name = if baseline.origin != "built-in" && sup.is_reserved_builtin(&baseline.name) {
        format!("{}_local", baseline.name)
    } else {
        baseline.name.clone()
    };
    if baseline.origin == "built-in" {
        sup.load_builtin(&name)?;
    } else {
        sup.load_from_source(&name, &baseline.source)?;
    }
    sup.approve_plugin(&name)?;
    sup.refresh_view(&name, &impact_snapshot())?;
    let mut summary = sup.analyze_reload_impact(&name, candidate)?;
    summary.plugin.clone_from(&baseline.name);
    Ok(summary)
}

fn plugin_impact(env: &CliEnv, _a: &Args, spec: &str, candidate: &str) -> Result<Report, Failure> {
    let baseline = resolve_plugin_source(env, spec)?;
    let path = resolve(env, Path::new(candidate));
    let source = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let summary = offline_impact(&baseline, &source, env)?;
    let json = with_fields(
        serde_json::to_value(&summary).unwrap_or(Value::Null),
        &[
            ("ok", json!(true)),
            ("origin", json!(baseline.origin)),
            ("candidate", json!(path.display().to_string())),
        ],
    );
    Ok(Report::ok(
        json,
        impact_text(&summary, baseline.origin, &tilde(&path)),
    ))
}

pub(crate) fn impact_text(s: &PluginImpactSummary, origin: &str, candidate: &str) -> String {
    let mut t = format!(
        "Impact of {candidate} on {} ({origin})\n  runs        {} analyzed · {} changed · {} unchanged · {} trapped\n  capability  {}",
        s.plugin,
        s.transcripts_analyzed,
        s.changed_runs,
        s.unchanged_runs,
        s.trapped_runs,
        s.permission_status,
    );
    if !s.added_externs.is_empty() {
        t.push_str(&format!(" · + {}", s.added_externs.join(", ")));
    }
    if !s.removed_externs.is_empty() {
        t.push_str(&format!(" · − {}", s.removed_externs.join(", ")));
    }
    t.push('\n');
    if s.groups.is_empty() {
        t.push_str("\nNo behavior change in the recorded runs.\n");
    }
    for g in &s.groups {
        t.push_str(&format!(
            "\n{} ×{}  {}\n",
            g.change_kind, g.count, g.summary
        ));
        for change in &g.field_changes {
            t.push_str(&format!("    {change}\n"));
        }
        if let Some(site) = &g.site {
            t.push_str(&format!("    at {site}\n"));
        }
    }
    t
}

// ----- themes ------------------------------------------------------------------------

fn theme_list(env: &CliEnv, _a: &Args) -> Report {
    let config = env.config();
    let omarchy = env.omarchy();
    let (catalog, custom) =
        build_catalog(config.config(), env.themes_dir.as_deref(), omarchy.as_ref());
    let wanted = config.config().theme.trim().to_owned();
    let active_query =
        if wanted.eq_ignore_ascii_case(AUTO_THEME) || wanted.eq_ignore_ascii_case(OMARCHY_ID) {
            if omarchy.is_some() {
                OMARCHY_ID
            } else {
                FALLBACK_DARK
            }
        } else {
            wanted.as_str()
        };
    let active = catalog
        .get(active_query)
        .map_or_else(|| FALLBACK_DARK.to_owned(), |p| p.id.clone());
    let builtin_count = zeile_display::builtin_themes().len();
    let mut rows = Vec::new();
    let mut text = String::new();
    let mut family = String::new();
    for p in catalog.all() {
        let source = if p.id == OMARCHY_ID {
            "omarchy"
        } else if catalog.is_custom(&p.id) {
            "custom"
        } else {
            "builtin"
        };
        rows.push(json!({
            "id": p.id, "name": p.name, "family": p.family, "is_light": p.is_light,
            "source": source, "active": p.id == active, "bg": p.bg, "fg": p.fg, "accent": p.accent,
        }));
        if p.family != family {
            family.clone_from(&p.family);
            text.push_str(&format!("{family}\n"));
        }
        let mark = if p.id == active { "●" } else { " " };
        let shade = if p.is_light { "light" } else { "dark" };
        text.push_str(&format!("  {mark} {:<26} {:<28} {shade}\n", p.id, p.name));
    }
    let errors: Vec<String> = custom
        .errors
        .iter()
        .map(|e| format!("{}: {}", e.path.display(), e.message))
        .collect();
    for e in &errors {
        text.push_str(&format!("warning: {e}\n"));
    }
    text.push_str(&format!(
        "\n{} themes: {builtin_count} built-in, {} custom{}. Active: {active}\n",
        catalog.all().len(),
        custom.count(),
        if omarchy.is_some() { ", Omarchy" } else { "" },
    ));
    Report::ok(
        json!({
            "active": active,
            "configured": wanted,
            "count": catalog.all().len(),
            "builtin": builtin_count,
            "custom": custom.count(),
            "omarchy": omarchy.as_ref().map(|o| o.name.clone()),
            "errors": errors,
            "themes": rows,
        }),
        text,
    )
}

fn theme_omarchy(env: &CliEnv, _a: &Args) -> Result<Report, Failure> {
    let Some(om) = env.omarchy() else {
        return Err(Failure::Failed(
            "no Omarchy theme found under ~/.local/state/omarchy/current".to_owned(),
        ));
    };
    let generation = zeile_services::omarchy_theme_generation();
    let dir = zeile_services::omarchy_state_dir().map(|d| d.display().to_string());
    let text = format!(
        "Omarchy theme: {} ({})\n  bg {}  fg {}  accent {}\n  state {}\n\
         Use it with `theme: \"omarchy\"` (or \"auto\") in config.mr; Zeile follows theme switches live.\n",
        om.name,
        if om.is_light { "light" } else { "dark" },
        om.bg,
        om.fg,
        om.accent,
        dir.as_deref().unwrap_or("?"),
    );
    Ok(Report::ok(
        json!({ "ok": true, "detected": true, "state_dir": dir, "generation": generation, "theme": om }),
        text,
    ))
}

// ----- stats -------------------------------------------------------------------------

/// `412h 5m`, `35m`.
pub(crate) fn fmt_minutes(mins: u64) -> String {
    match (mins / 60, mins % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

fn open_stats(env: &CliEnv) -> Result<(StatsStore, bool), String> {
    // Never create a database just to report that it is empty.
    let store = match env.stats_path.as_deref().filter(|p| p.is_file()) {
        Some(p) => (StatsStore::open(p)?, true),
        None => (StatsStore::open_in_memory()?, false),
    };
    store.0.set_utc_offset_secs(if env.system {
        local_utc_offset_secs()
    } else {
        0
    });
    Ok(store)
}

fn bar(percent: u64, width: usize) -> String {
    let filled = (percent as usize * width).div_ceil(100).min(width);
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

fn stats_text(r: &WrappedReport) -> String {
    let mut t = format!(
        "Zeile Wrapped · {}\n\n  {} active · {} days · {}-day streak\n  +{} −{} lines · {} saves · {} plugin runs\n",
        r.period_label,
        fmt_minutes(r.total_active_mins),
        r.active_days,
        r.streak_days,
        r.total_lines_added,
        r.total_lines_removed,
        r.total_saves,
        r.total_plugin_runs,
    );
    if r.active_days > 0 {
        t.push_str(&format!("  peak hour {:02}:00", r.peak_hour));
        if !r.favorite_theme.is_empty() {
            t.push_str(&format!(" · theme {}", r.favorite_theme));
        }
        if !r.favorite_keymap.is_empty() {
            t.push_str(&format!(" · keymap {}", r.favorite_keymap));
        }
        t.push('\n');
    }
    for (title, buckets) in [
        ("Languages", &r.top_languages),
        ("Projects", &r.top_projects),
    ] {
        if buckets.is_empty() {
            continue;
        }
        t.push_str(&format!("\n{title}\n"));
        for b in buckets {
            t.push_str(&format!(
                "  {:<14} {} {:>3}%\n",
                b.name,
                bar(b.percent, 20),
                b.percent
            ));
        }
    }
    let max = r.daily_activity.iter().map(|d| d.score).max().unwrap_or(0);
    if max > 0 {
        const TICKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        let spark: String = r
            .daily_activity
            .iter()
            .map(|d| {
                if d.score == 0 {
                    ' '
                } else {
                    TICKS[((d.score * 7) / max) as usize]
                }
            })
            .collect();
        t.push_str(&format!("\nLast 14 days  {spark}\n"));
    }
    if r.active_days == 0 {
        t.push_str("\nNo activity recorded yet. Zeile records it while you edit.\n");
    }
    t
}

fn stats(env: &CliEnv, _a: &Args, period: StatsPeriod) -> Result<Report, Failure> {
    let (store, on_disk) = open_stats(env)?;
    let report = store.wrapped(period)?;
    let mut json = serde_json::to_value(&report).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut json {
        map.insert("on_disk".into(), Value::Bool(on_disk));
        map.insert(
            "db_path".into(),
            json!(env.stats_path.as_ref().map(|p| p.display().to_string())),
        );
    }
    Ok(Report::ok(json, stats_text(&report)))
}

// ----- projects ----------------------------------------------------------------------

fn projects(env: &CliEnv, _a: &Args) -> Report {
    let list = if env.system {
        zeile_services::discover_projects(&env.cwd, &[])
    } else {
        zeile_services::discover_projects_with(&env.cwd, &[], &[])
    };
    let mut text = String::new();
    for p in &list {
        let mark = if p.active { "●" } else { " " };
        let dirty = if p.dirty { "*" } else { "" };
        text.push_str(&format!(
            "{mark} {:<24} {:<18} {}\n",
            p.name,
            format!("{}{dirty}", p.branch),
            tilde(Path::new(&p.path))
        ));
    }
    text.push_str(&format!("\n{} projects\n", list.len()));
    Report::ok(json!({ "count": list.len(), "projects": list }), text)
}

// ----- doctor ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Ok,
    Info,
    Warn,
    Error,
}

impl Level {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    const fn mark(self) -> &'static str {
        match self {
            Self::Ok => "✓",
            Self::Info => "·",
            Self::Warn => "!",
            Self::Error => "✗",
        }
    }
}

/// The exact morrow-lang version pinned in the workspace manifest.
pub(crate) const MORROW_VERSION: &str = "1.5.0";

/// The `ai-providers` doctor check: how many terms-of-service-safe providers are ready,
/// and their names. Only names and lanes are reported, never a key or its value.
pub(crate) fn ai_providers_check(
    providers: &[zeile_services::ProviderStatus],
    system: bool,
) -> (Level, String) {
    if !system {
        return (Level::Info, "not checked in isolated mode".to_owned());
    }
    let ready: Vec<&str> = providers
        .iter()
        .filter(|p| p.available)
        .map(|p| p.name.as_str())
        .collect();
    if ready.is_empty() {
        return (
            Level::Info,
            format!(
                "0 of {} detected · install an official agent CLI, an ACP adapter, or Ollama, or set a provider API key",
                providers.len()
            ),
        );
    }
    (
        Level::Ok,
        format!(
            "{} of {} detected: {}",
            ready.len(),
            providers.len(),
            ready.join(", ")
        ),
    )
}

/// Providers as `doctor --json` lists them: id, name, lane, and readiness only.
pub(crate) fn ai_providers_json(providers: &[zeile_services::ProviderStatus]) -> Value {
    Value::Array(
        providers
            .iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "lane": crate::agents::lane_label(p.lane),
                    "available": p.available,
                })
            })
            .collect(),
    )
}

fn doctor(env: &CliEnv, _a: &Args) -> Report {
    let mut checks: Vec<(&str, Level, String)> = Vec::new();
    checks.push((
        "version",
        Level::Ok,
        format!("zeile {}", env!("CARGO_PKG_VERSION")),
    ));

    let config = env.config();
    checks.push(match env.config_path.as_deref() {
        None => ("config", Level::Warn, "no config directory".to_owned()),
        Some(p) if !p.exists() => (
            "config",
            Level::Info,
            format!(
                "{} not found; using defaults (`zeile init config`)",
                tilde(p)
            ),
        ),
        Some(p) => match config.last_error() {
            Some(e) => ("config", Level::Error, format!("{}: {e}", tilde(p))),
            None => (
                "config",
                Level::Ok,
                format!(
                    "{} · theme {} · keymap {}",
                    tilde(p),
                    config.config().theme,
                    config.config().keymap
                ),
            ),
        },
    });

    let omarchy = env.omarchy();
    checks.push(match &omarchy {
        Some(om) => (
            "omarchy",
            Level::Ok,
            format!("theme `{}` detected", om.name),
        ),
        None => ("omarchy", Level::Info, "not detected".to_owned()),
    });

    for (tool, missing) in [
        ("git", Level::Warn),
        ("repot", Level::Info),
        ("rust-analyzer", Level::Info),
    ] {
        let found = if env.system {
            zeile_services::lsp::find_on_path(tool)
        } else {
            None
        };
        checks.push(match found {
            Some(p) => (tool, Level::Ok, tilde(&p)),
            None => (tool, missing, "not on PATH".to_owned()),
        });
    }

    // The Morrow runtime is built in; a `morrow` CLI on PATH is optional.
    let morrow_cli = if env.system {
        zeile_services::lsp::find_on_path("morrow")
    } else {
        None
    };
    checks.push((
        "morrow",
        Level::Ok,
        format!(
            "v{MORROW_VERSION} embedded · reusable sessions, recursive records, Unicode text and motions, refined types, host policies, impact, replay forks, explore, profiler, MRSE v1{}",
            morrow_cli.map_or_else(String::new, |p| format!(" · CLI {}", tilde(&p)))
        ),
    ));

    let providers = if env.system {
        let prefs = env
            .stats_path
            .as_deref()
            .and_then(Path::parent)
            .and_then(|dir| {
                zeile_services::AgentThreadStore::read_preferences(&dir.join("threads.db")).ok()
            })
            .unwrap_or_default();
        zeile_services::discover_with_paths(&prefs.paths)
    } else {
        Vec::new()
    };
    let (level, detail) = ai_providers_check(&providers, env.system);
    checks.push(("ai-providers", level, detail));

    checks.push(match env.stats_path.as_deref() {
        None => (
            "stats",
            Level::Warn,
            "no data directory; stats stay in memory".to_owned(),
        ),
        Some(p) if !p.is_file() => (
            "stats",
            Level::Info,
            format!("{} is created on first launch", tilde(p)),
        ),
        Some(p) => match open_stats(env).and_then(|(s, _)| s.wrapped(StatsPeriod::All)) {
            Ok(r) => (
                "stats",
                Level::Ok,
                format!(
                    "{} · {} active over {} days",
                    tilde(p),
                    fmt_minutes(r.total_active_mins),
                    r.active_days
                ),
            ),
            Err(e) => ("stats", Level::Error, format!("{}: {e}", tilde(p))),
        },
    });

    let mut broken = Vec::new();
    for (name, _) in zeile_protocol::BUILTIN_PLUGINS {
        if let Err(e) = zeile_protocol::compile_builtin_plugin(name, false) {
            broken.push(format!("{name}: {e}"));
        }
    }
    let total = zeile_protocol::BUILTIN_PLUGINS.len();
    checks.push(if broken.is_empty() {
        ("builtin-plugins", Level::Ok, format!("{total} compile"))
    } else {
        ("builtin-plugins", Level::Error, broken.join("; "))
    });

    let (catalog, custom) =
        build_catalog(config.config(), env.themes_dir.as_deref(), omarchy.as_ref());
    checks.push(if custom.errors.is_empty() {
        (
            "themes",
            Level::Ok,
            format!(
                "{} available ({} custom)",
                catalog.all().len(),
                custom.count()
            ),
        )
    } else {
        (
            "themes",
            Level::Warn,
            format!("{} custom theme files failed to load", custom.errors.len()),
        )
    });

    let installed = zeile_services::list_installed_extensions(
        env.plugins_dir.as_deref(),
        env.themes_dir.as_deref(),
        &[],
    );
    let missing: Vec<&String> = config
        .config()
        .plugins
        .iter()
        .filter(|n| {
            zeile_protocol::builtin_plugin_source(n).is_none()
                && env
                    .plugins_dir
                    .as_deref()
                    .and_then(|d| zeile_services::installed_plugin_entry(d, n))
                    .is_none()
        })
        .collect();
    checks.push(if missing.is_empty() {
        (
            "user-plugins",
            Level::Ok,
            format!("{} installed", installed.len()),
        )
    } else {
        (
            "user-plugins",
            Level::Warn,
            format!(
                "config.mr names missing plugins: {}",
                missing
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
    });

    let ok = checks.iter().all(|(_, l, _)| *l != Level::Error);
    let mut text = String::new();
    for (name, level, detail) in &checks {
        text.push_str(&format!("{} {name:<16} {detail}\n", level.mark()));
    }
    text.push_str(if ok {
        "\nAll good.\n"
    } else {
        "\nSome checks failed.\n"
    });
    let rows: Vec<Value> = checks
        .iter()
        .map(|(name, level, detail)| json!({ "name": name, "status": level.as_str(), "detail": detail }))
        .collect();
    Report {
        json: json!({
            "ok": ok,
            "version": env!("CARGO_PKG_VERSION"),
            "checks": rows,
            "ai_providers": ai_providers_json(&providers),
        }),
        text,
        code: i32::from(!ok),
    }
}

fn agent_models(env: &CliEnv, id: &str) -> Result<Report, Failure> {
    let prefs = env
        .stats_path
        .as_deref()
        .and_then(Path::parent)
        .and_then(|dir| {
            zeile_services::AgentThreadStore::read_preferences(&dir.join("threads.db")).ok()
        })
        .unwrap_or_default();
    if !zeile_services::discover_with_paths(&prefs.paths)
        .iter()
        .any(|p| p.available && p.id == id)
    {
        return Err(Failure::Failed(
            "Choose a detected provider from zeile doctor".into(),
        ));
    }
    let models =
        zeile_services::discover_agent_models(id, prefs.paths.get(id).map(PathBuf::as_path))?;
    Ok(Report::ok(
        json!({"provider":id,"models":models,"default":prefs.models.get(id)}),
        models.join("\n"),
    ))
}
