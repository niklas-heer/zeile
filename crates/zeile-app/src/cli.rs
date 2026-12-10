//! Headless subcommands: `zeile init|plugin|theme|stats|projects|doctor`.
//!
//! These run before any window or GPU setup, so they work over SSH and in CI. Every
//! query command takes `--json` for machine-readable output. Write errors on stdout (a
//! closed pipe after `| head`) are ignored rather than turned into panics.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use zeile_plugin_host::ConfigManager;
use zeile_services::{StatsPeriod, StatsStore, WrappedReport};

use crate::studio::{builtin_extensions, local_utc_offset_secs, tilde};
use crate::themes::{AUTO_THEME, FALLBACK_DARK, OMARCHY_ID, build_catalog};

/// The first words that select a subcommand instead of opening files.
pub(crate) const SUBCOMMANDS: [&str; 6] =
    ["init", "plugin", "theme", "stats", "projects", "doctor"];

/// Help for the subcommands, appended to `zeile --help`.
pub(crate) const SUBCOMMAND_USAGE: &str = "\
Commands (headless, no display needed; add --json for machine-readable output):
  init plugin NAME [--dir D]   scaffold a Morrow plugin project (default ./NAME)
  init theme NAME [--dir D]    scaffold a Morrow theme project (default ./NAME)
  init config [--force]        write the default config.mr to ~/.config/zeile/
  plugin list                  built-in, installed, and enabled plugins and themes
  plugin install REPO          install from owner/repo, an https:// URL, or a local dir
  plugin remove NAME           remove an installed plugin or theme
  theme list                   the 42 built-in themes, Omarchy, and custom themes
  theme omarchy                the live Omarchy system theme, if any
  stats [PERIOD]               your Wrapped: week, month, quarter, year (default), all
  projects                     the current, recent, and repot projects
  doctor                       check config, tools on PATH, stats, and built-ins
";

/// Where the subcommands read and write. Tests point every path into a temp dir.
#[derive(Debug, Clone)]
pub(crate) struct CliEnv {
    pub(crate) cwd: PathBuf,
    pub(crate) config_path: Option<PathBuf>,
    pub(crate) plugins_dir: Option<PathBuf>,
    pub(crate) themes_dir: Option<PathBuf>,
    pub(crate) stats_path: Option<PathBuf>,
    /// Read the machine: Omarchy, `repot`, and tools on `PATH`.
    pub(crate) system: bool,
}

impl CliEnv {
    /// The real user paths.
    pub(crate) fn from_system() -> Self {
        Self {
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            config_path: zeile_plugin_host::default_config_path(),
            plugins_dir: crate::session::user_plugin_dir(),
            themes_dir: zeile_plugin_host::default_themes_dir(),
            stats_path: zeile_services::default_stats_path(),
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

/// Runs `args` as a subcommand when the first word is one. `None` means "not a
/// subcommand: start the editor".
pub(crate) fn run(args: &[String]) -> Option<i32> {
    let first = args.first()?;
    if !SUBCOMMANDS.contains(&first.as_str()) {
        return None;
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
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args {
        words: Vec::new(),
        json: false,
        force: false,
        dir: None,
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
        ["plugin", "install", spec] => plugin_install(env, &a, spec),
        ["plugin", "remove", name] => plugin_remove(env, &a, name),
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
struct Report {
    json: Value,
    text: String,
    code: i32,
}

impl Report {
    fn ok(json: Value, text: String) -> Self {
        Self {
            json,
            text,
            code: 0,
        }
    }
}

enum Failure {
    Usage(String),
    Failed(String),
}

impl From<String> for Failure {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

fn resolve(env: &CliEnv, p: &Path) -> PathBuf {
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
    let kind = if theme { "theme" } else { "plugin" };
    let mut text = format!("Created {kind} `{name}` in {}\n", dir.display());
    for f in &files {
        text.push_str(&format!(
            "  {}\n",
            f.strip_prefix(&dir).unwrap_or(f).display()
        ));
    }
    text.push_str(&format!(
        "\nNext: push it to a Git repository, then `zeile plugin install <owner>/<repo>`.\n\
         Local test: `zeile plugin install {}`\n",
        dir.display()
    ));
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
    // `./dir`, `../dir`, and a bare existing directory name are local checkouts relative
    // to the caller; anything else (`owner/repo`, URLs) goes to the spec parser as is.
    let local = spec.starts_with("./")
        || spec.starts_with("../")
        || (!spec.contains('/') && env.cwd.join(spec).is_dir());
    let spec = if local {
        env.cwd.join(spec).display().to_string()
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

/// The Morrow release Zeile embeds (the workspace pins its exact commit).
pub(crate) const MORROW_VERSION: &str = "0.9.0";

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
                "0 of {} ready · install an official agent CLI, an ACP adapter, or Ollama, or set a provider API key",
                providers.len()
            ),
        );
    }
    (
        Level::Ok,
        format!(
            "{} of {} ready: {}",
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
            "v{MORROW_VERSION} embedded · profiler, regression replay, MRSE v1 sealing{}",
            morrow_cli.map_or_else(String::new, |p| format!(" · CLI {}", tilde(&p)))
        ),
    ));

    let providers = if env.system {
        zeile_services::discover_providers()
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
