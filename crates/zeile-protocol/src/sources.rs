//! Embedded Morrow sources, disk loading, and compile/eval helpers shared by the host and
//! tests. Running plugins (VMs, stepping, host-call answering) belongs to
//! `zeile-plugin-host`; this module only compiles and evaluates pure config.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use morrow::{
    CompileOptions, ConfigError, HostValue, Limits, Program, RenderOptions, SourceSet,
    compile_with_sources, eval_pure_value, export_reaches,
};

use std::collections::BTreeMap;

use crate::abi::{
    EditorConfig, KEYMAP_PRESETS, PluginView, ThemeDef, accepted_keymap_presets,
    canonical_keymap_preset,
};
use crate::codec::{DecodeError, HostCodec};
use crate::validate::{ThemeError, ViewError};

/// Version of the `editor.mr` interface; matches `editor.ABI_VERSION`.
pub const ABI_VERSION: i64 = 1;

/// Module name the interface must be compiled under. Type names on the wire depend on it.
pub const INTERFACE_MODULE: &str = "editor";

/// Module name for the plugin or config source compiled against the interface.
pub const ROOT_MODULE: &str = "main";

/// The versioned host interface every plugin and config imports as `editor`.
pub const EDITOR_INTERFACE_MR: &str = include_str!("../../../plugins/editor.mr");

/// The default, pure user configuration (`config() -> editor.EditorConfig`).
pub const DEFAULT_CONFIG_MR: &str = include_str!("../../../plugins/default_config.mr");

pub const OUTLINE_MR: &str = include_str!("../../../plugins/outline.mr");
pub const DIAGNOSTICS_MR: &str = include_str!("../../../plugins/diagnostics.mr");
pub const GIT_STATUS_MR: &str = include_str!("../../../plugins/git_status.mr");
pub const ORG_MODE_MR: &str = include_str!("../../../plugins/org_mode.mr");
pub const VAULT_GRAPH_MR: &str = include_str!("../../../plugins/vault_graph.mr");
pub const AGENT_STUDIO_MR: &str = include_str!("../../../plugins/agent_studio.mr");
pub const PROJECTS_MR: &str = include_str!("../../../plugins/projects.mr");
pub const TERMINAL_PANEL_MR: &str = include_str!("../../../plugins/terminal_panel.mr");
pub const WRAPPED_MR: &str = include_str!("../../../plugins/wrapped.mr");
pub const PLUGIN_MANAGER_MR: &str = include_str!("../../../plugins/plugin_manager.mr");
pub const FILES_MR: &str = include_str!("../../../plugins/files.mr");
pub const FORGE_REVIEWS_MR: &str = include_str!("../../../plugins/forge_reviews.mr");

/// Pure keymap preset modules. Each exports `pub pure fn keybindings() -> Map<String, String>`
/// in `config.mr` keybinding syntax (`"C-s": "save"`, `"insert:C-a": "line_start"`),
/// applied on top of Zeile's Helix-style defaults.
pub const KEYMAP_HELIX_MR: &str = include_str!("../../../presets/keymap_helix.mr");
pub const KEYMAP_NEOVIM_MR: &str = include_str!("../../../presets/keymap_neovim.mr");
pub const KEYMAP_EMACS_MR: &str = include_str!("../../../presets/keymap_emacs.mr");
pub const KEYMAP_DOOM_MR: &str = include_str!("../../../presets/keymap_doom.mr");
pub const KEYMAP_VSCODE_MR: &str = include_str!("../../../presets/keymap_vscode.mr");
pub const KEYMAP_ZED_MR: &str = include_str!("../../../presets/keymap_zed.mr");

/// Keymap presets as `(name, source)`, in [`KEYMAP_PRESETS`] order.
pub const BUILTIN_KEYMAP_PRESETS: &[(&str, &str)] = &[
    ("helix", KEYMAP_HELIX_MR),
    ("neovim", KEYMAP_NEOVIM_MR),
    ("emacs", KEYMAP_EMACS_MR),
    ("doom", KEYMAP_DOOM_MR),
    ("vscode", KEYMAP_VSCODE_MR),
    ("zed", KEYMAP_ZED_MR),
];

/// A sample standalone theme file (`pub pure fn theme() -> editor.ThemeDef`), the template
/// for `~/.config/zeile/themes/<name>.mr`.
pub const EXAMPLE_THEME_SOURCE: &str = include_str!("../../../presets/theme_example.mr");

/// Amber Slate: a second sample theme file that derives its colors from a small palette
/// with ordinary Morrow functions.
pub const THEME_AMBER_SLATE_MR: &str = include_str!("../../../presets/theme_amber_slate.mr");

/// The sample theme files in `presets/` as `(file stem, source)`.
pub const EXAMPLE_THEMES: &[(&str, &str)] = &[
    ("theme_example", EXAMPLE_THEME_SOURCE),
    ("theme_amber_slate", THEME_AMBER_SLATE_MR),
];

/// The pure export of a keymap preset module.
pub const KEYMAP_EXPORT: &str = "keybindings";

/// The pure export of a standalone theme file.
pub const THEME_EXPORT: &str = "theme";

/// First-party plugins as `(name, source)`; `name` is also the file stem on disk.
pub const BUILTIN_PLUGINS: &[(&str, &str)] = &[
    ("outline", OUTLINE_MR),
    ("diagnostics", DIAGNOSTICS_MR),
    ("git_status", GIT_STATUS_MR),
    ("org_mode", ORG_MODE_MR),
    ("vault_graph", VAULT_GRAPH_MR),
    ("agent_studio", AGENT_STUDIO_MR),
    ("projects", PROJECTS_MR),
    ("terminal_panel", TERMINAL_PANEL_MR),
    ("wrapped", WRAPPED_MR),
    ("plugin_manager", PLUGIN_MANAGER_MR),
    ("files", FILES_MR),
    ("forge_reviews", FORGE_REVIEWS_MR),
    ("editing", include_str!("../../../plugins/editing.mr")),
    ("buffers", include_str!("../../../plugins/buffers.mr")),
    (
        "zeile_start",
        include_str!("../../../plugins/zeile_start.mr"),
    ),
    (
        "zeile_themes",
        include_str!("../../../plugins/zeile_themes.mr"),
    ),
    (
        "zeile_keymaps",
        include_str!("../../../plugins/zeile_keymaps.mr"),
    ),
    (
        "zeile_files",
        include_str!("../../../plugins/zeile_files.mr"),
    ),
    (
        "zeile_search",
        include_str!("../../../plugins/zeile_search.mr"),
    ),
];

/// Exports a plugin may define. `init`, `update`, and `view` are required; `work` and
/// `migrate` are optional. Summarize capabilities over all of them.
pub const PLUGIN_EXPORTS: &[&str] = &["init", "update", "view", "work", "migrate"];

/// Required plugin exports.
pub const REQUIRED_PLUGIN_EXPORTS: &[&str] = &["init", "update", "view"];

/// Default whole-run fuel budget of one plugin export run (`zeile-plugin-host` uses it for
/// `PluginLimits::default()`; Morrow `test` blocks of the built-ins run under it too).
pub const PLUGIN_TOTAL_FUEL: u64 = 2_000_000;

/// Default fuel per stepped `resume` slice before the VM yields back to the host.
pub const PLUGIN_SLICE_FUEL: u64 = 20_000;

/// Default number of fuel slices a run may use. `PLUGIN_SLICE_FUEL * PLUGIN_MAX_SLICES`
/// equals [`PLUGIN_TOTAL_FUEL`], so the slice count never cancels a run that is still
/// within its fuel budget.
pub const PLUGIN_MAX_SLICES: usize = 100;

/// The pure export of `config.mr`.
pub const CONFIG_EXPORT: &str = "config";

/// Everything that can go wrong at the protocol boundary.
#[derive(Debug, Clone, PartialEq)]
pub enum ProtocolError {
    /// The source failed to compile; holds the rendered diagnostics.
    Compile(String),
    /// No built-in plugin has this name.
    UnknownPlugin(String),
    /// Plugin names are lowercase ASCII letters, digits, and `_`.
    InvalidPluginName(String),
    Io {
        path: PathBuf,
        message: String,
    },
    /// The program lacks a required export.
    MissingExport(String),
    /// `config()` can reach these externs, so it is not pure.
    ImpureConfig(Vec<String>),
    /// Another export that must be pure (`theme`, `keybindings`) can reach these externs.
    ImpureExport {
        export: String,
        reaches: Vec<String>,
    },
    /// `config()` returned a value with an unknown `keymap` or a broken custom theme.
    InvalidConfig(String),
    /// No keymap preset has this name.
    UnknownKeymap(String),
    InvalidTheme(ThemeError),
    /// Evaluation trapped or failed; holds the rendered error.
    Eval(String),
    Decode(DecodeError),
    InvalidView(ViewError),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compile(msg) => write!(f, "compile error:\n{msg}"),
            Self::UnknownPlugin(name) => write!(f, "no built-in plugin named `{name}`"),
            Self::InvalidPluginName(name) => write!(
                f,
                "invalid plugin name `{name}`: use lowercase letters, digits, and `_`"
            ),
            Self::Io { path, message } => write!(f, "{}: {message}", path.display()),
            Self::MissingExport(name) => write!(f, "missing export `{name}`"),
            Self::ImpureConfig(reaches) => write!(
                f,
                "config() must be pure but can call: {}",
                reaches.join(", ")
            ),
            Self::ImpureExport { export, reaches } => write!(
                f,
                "{export}() must be pure but can call: {}",
                reaches.join(", ")
            ),
            Self::InvalidConfig(msg) => write!(f, "invalid config: {msg}"),
            Self::UnknownKeymap(name) => write!(
                f,
                "unknown keymap `{name}`; choose one of: {}",
                KEYMAP_PRESETS.join(", ")
            ),
            Self::InvalidTheme(err) => write!(f, "invalid theme: {err}"),
            Self::Eval(msg) => write!(f, "evaluation failed: {msg}"),
            Self::Decode(err) => write!(f, "decode error: {err}"),
            Self::InvalidView(err) => write!(f, "invalid view: {err}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

impl From<DecodeError> for ProtocolError {
    fn from(err: DecodeError) -> Self {
        Self::Decode(err)
    }
}

impl From<ThemeError> for ProtocolError {
    fn from(err: ThemeError) -> Self {
        Self::InvalidTheme(err)
    }
}

impl From<ViewError> for ProtocolError {
    fn from(err: ViewError) -> Self {
        Self::InvalidView(err)
    }
}

/// Source of a built-in plugin.
pub fn builtin_plugin_source(name: &str) -> Option<&'static str> {
    BUILTIN_PLUGINS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, src)| *src)
}

/// Source of a keymap preset (`"helix"`, `"neovim"`, `"emacs"`, `"doom"`).
pub fn builtin_keymap_preset_source(name: &str) -> Option<&'static str> {
    BUILTIN_KEYMAP_PRESETS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, src)| *src)
}

/// The repository root: two levels above this crate (`crates/zeile-protocol`).
fn repository_root() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .ancestors()
        .nth(2)
        .unwrap_or(manifest_dir)
        .to_path_buf()
}

/// Directory holding the editable `.mr` sources of the embedded interface, default config,
/// and built-in plugins: `plugins/` at the repository root (for development hot reload;
/// release builds use the embedded constants).
pub fn builtin_plugins_dir() -> PathBuf {
    repository_root().join("plugins")
}

/// Directory holding the editable `.mr` sources of the embedded keymap presets and example
/// themes: `presets/` at the repository root.
pub fn builtin_presets_dir() -> PathBuf {
    repository_root().join("presets")
}

/// Whether `name` is a safe plugin file stem: non-empty `[a-z0-9_]+`.
pub fn is_valid_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Read `<dir>/<name>.mr`. Names are validated, so they cannot escape `dir`.
pub fn read_plugin_source(dir: &Path, name: &str) -> Result<String, ProtocolError> {
    if !is_valid_plugin_name(name) {
        return Err(ProtocolError::InvalidPluginName(name.to_owned()));
    }
    let path = dir.join(format!("{name}.mr"));
    std::fs::read_to_string(&path).map_err(|e| ProtocolError::Io {
        path,
        message: e.to_string(),
    })
}

/// A compiled module plus the full source set (including bundled `std.*` modules) needed
/// to render traps and diagnostics.
#[derive(Debug, Clone)]
pub struct CompiledModule {
    pub program: Arc<Program>,
    pub sources: SourceSet,
    /// Validated once when a plugin is compiled. A failed reload never changes registrations.
    pub extensions: crate::Extensions,
}

impl CompiledModule {
    /// Every host function that `export` can call, straight or through others. `None` when
    /// there is no such export.
    pub fn reaches(&self, export: &str) -> Option<Vec<String>> {
        let names = morrow::export_reaches(&self.program, export)?;
        Some(names.iter().map(|name| name.to_string()).collect())
    }
}

/// `SourceSet` with the interface as `editor` and `root_source` as `main`.
pub fn source_set(root_source: &str) -> Result<SourceSet, ProtocolError> {
    let mut sources = SourceSet::new();
    sources
        .add(INTERFACE_MODULE, EDITOR_INTERFACE_MR.to_owned())
        .map_err(|e| ProtocolError::Compile(e.to_string()))?;
    sources
        .add(ROOT_MODULE, root_source.to_owned())
        .map_err(|e| ProtocolError::Compile(e.to_string()))?;
    Ok(sources)
}

/// Compile `root_source` against the embedded interface. With `include_tests`, `test`
/// blocks are kept so `morrow::run_tests` can run them.
pub fn compile_module(
    root_source: &str,
    include_tests: bool,
) -> Result<CompiledModule, ProtocolError> {
    let sources = source_set(root_source)?;
    let options = CompileOptions {
        include_tests,
        ..CompileOptions::default()
    };
    let (program, sources) = compile_with_sources(&sources, ROOT_MODULE, &options)
        .map_err(|e| ProtocolError::Compile(e.render(RenderOptions::plain())))?;
    Ok(CompiledModule {
        program,
        sources,
        extensions: Default::default(),
    })
}

/// Compile a plugin and check that it defines every required export.
pub fn compile_plugin(source: &str, include_tests: bool) -> Result<CompiledModule, ProtocolError> {
    let mut module = compile_module(source, include_tests)?;
    for export in REQUIRED_PLUGIN_EXPORTS {
        if module.program.find_export(export).is_none() {
            return Err(ProtocolError::MissingExport((*export).to_owned()));
        }
    }
    module.extensions = plugin_extensions(&module.program)?;
    Ok(module)
}

/// Evaluate metadata without host access or an additional compilation.
pub fn plugin_extensions(program: &Arc<Program>) -> Result<crate::Extensions, ProtocolError> {
    let Some(reaches) = export_reaches(program, "extensions") else {
        return Ok(crate::Extensions::default());
    };
    if !reaches.is_empty() {
        return Err(ProtocolError::ImpureExport {
            export: "extensions".into(),
            reaches,
        });
    }
    let result = eval_pure_value(
        program,
        "extensions",
        &[],
        Limits {
            fuel: 100_000,
            memory_bytes: 4 * 1024 * 1024,
            call_depth: 64,
        },
    )
    .map_err(|e| ProtocolError::Eval(format!("extensions: {e}")))?;
    let spec = crate::Extensions::from_host_value(&result.value)?;
    spec.validate()
        .map_err(|msg| ProtocolError::Eval(format!("extensions: {msg}")))?;
    Ok(spec)
}

/// Prepare the embedded modules once per process. The editor loads all of them
/// at startup. Only compilation runs concurrently. Approval and initialization
/// still run in manifest order with the current profile's policy.
pub fn prepare_builtin_plugins() {
    static PREPARED: OnceLock<()> = OnceLock::new();
    PREPARED.get_or_init(|| {
        let count = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(4);
        if count == 1 {
            return;
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let compile = || {
                while let Some((name, _)) =
                    BUILTIN_PLUGINS.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    // Results, including errors, belong to the normal loading path.
                    let _ = compile_builtin_plugin(name, false);
                }
            };
            for _ in 1..count {
                // If a worker cannot start, the calling thread drains the queue.
                let _ = std::thread::Builder::new()
                    .name("zeile-compile".into())
                    .stack_size(8 * 1024 * 1024)
                    .spawn_scoped(scope, compile);
            }
            compile();
        });
    });
}

/// Compile a built-in plugin by name.
pub fn compile_builtin_plugin(
    name: &str,
    include_tests: bool,
) -> Result<CompiledModule, ProtocolError> {
    let index = BUILTIN_PLUGINS
        .iter()
        .position(|(id, _)| *id == name)
        .ok_or_else(|| ProtocolError::UnknownPlugin(name.to_owned()))?;
    let source = BUILTIN_PLUGINS[index].1;
    if include_tests {
        return compile_plugin(source, true);
    }
    // Seeding approvals and starting the editor need the exact same program.
    // Share only the immutable embedded code. Every instance still gets its own
    // state, capability check, broker, telemetry and VM limits.
    static MODULES: [OnceLock<Result<CompiledModule, ProtocolError>>; BUILTIN_PLUGINS.len()] =
        [const { OnceLock::new() }; BUILTIN_PLUGINS.len()];
    MODULES[index]
        .get_or_init(|| compile_plugin(source, false))
        .clone()
}

/// Compile `source`, require the zero-argument `export` to be pure (no reachable
/// `editor.*` extern), evaluate it under `limits`, and decode the result.
///
/// An impure `config` export reports [`ProtocolError::ImpureConfig`]; any other export
/// reports [`ProtocolError::ImpureExport`].
pub fn eval_pure_export<T: HostCodec>(
    source: &str,
    export: &str,
    limits: Limits,
) -> Result<T, ProtocolError> {
    eval_pure_resolved(
        &crate::modules::ResolvedSource::bare(source),
        export,
        limits,
    )
}

/// [`eval_pure_export`] for a source compiled with its shared modules
/// ([`crate::modules::resolve_shared`]). Purity covers helpers in shared modules too.
pub fn eval_pure_resolved<T: HostCodec>(
    resolved: &crate::modules::ResolvedSource,
    export: &str,
    limits: Limits,
) -> Result<T, ProtocolError> {
    let module = resolved.compile(false)?;
    let impure = |reaches: Vec<String>| {
        if export == CONFIG_EXPORT {
            ProtocolError::ImpureConfig(reaches)
        } else {
            ProtocolError::ImpureExport {
                export: export.to_owned(),
                reaches,
            }
        }
    };
    let reaches = export_reaches(&module.program, export)
        .ok_or_else(|| ProtocolError::MissingExport(export.to_owned()))?;
    if !reaches.is_empty() {
        return Err(impure(reaches));
    }
    let outcome = eval_pure_value(&module.program, export, &[], limits).map_err(|e| match e {
        ConfigError::ImpureExport { reaches, .. } => impure(reaches),
        ConfigError::Trap(trap) => {
            ProtocolError::Eval(trap.render(Some(&module.sources), RenderOptions::plain()))
        }
        other => ProtocolError::Eval(other.to_string()),
    })?;
    Ok(T::from_host_value(&outcome.value)?)
}

/// Compile a `config.mr` source, require `config()` to be pure, evaluate it, decode the
/// result, and check that `keymap` names a preset and every custom theme is valid.
///
/// `keymap` comes back canonical: `"VS-Code"` and `"code"` become `"vscode"` (see
/// [`crate::canonical_keymap_preset`]).
pub fn eval_config(source: &str) -> Result<EditorConfig, ProtocolError> {
    eval_config_with_modules(source, &crate::modules::NoModules)
}

/// [`eval_config`] where `config.mr` may `import shared.<name>` from `modules`
/// (normally a [`crate::modules::SharedModuleDir`] over `~/.config/zeile/modules`).
/// `config()` must stay pure through every shared helper it calls.
pub fn eval_config_with_modules(
    source: &str,
    modules: &dyn crate::modules::ModuleProvider,
) -> Result<EditorConfig, ProtocolError> {
    let resolved = crate::modules::resolve_shared(source, modules)?;
    let mut config: EditorConfig = eval_pure_resolved(&resolved, CONFIG_EXPORT, Limits::default())?;
    validate_config(&config)?;
    if let Some(canonical) = canonical_keymap_preset(&config.keymap) {
        canonical.clone_into(&mut config.keymap);
    }
    Ok(config)
}

/// The checks [`eval_config`] applies after decoding. `keymap` may be any spelling
/// [`crate::canonical_keymap_preset`] resolves.
pub fn validate_config(config: &EditorConfig) -> Result<(), ProtocolError> {
    if canonical_keymap_preset(&config.keymap).is_none() {
        let accepted: Vec<&str> = accepted_keymap_presets().collect();
        return Err(ProtocolError::InvalidConfig(format!(
            "unknown keymap `{}`; choose one of: {}",
            config.keymap,
            accepted.join(", ")
        )));
    }
    for (i, theme) in config.custom_themes.iter().enumerate() {
        theme.validate().map_err(|e| {
            ProtocolError::InvalidConfig(format!("custom_themes[{i}] (`{}`): {e}", theme.name))
        })?;
    }
    config
        .layout
        .validate()
        .map_err(|e| ProtocolError::InvalidConfig(format!("layout: {e}")))?;
    config
        .style
        .validate()
        .map_err(|e| ProtocolError::InvalidConfig(format!("style: {e}")))?;
    validate_replacements(&config.replacements)
}

/// `EditorConfig.replacements` must name known surfaces and plausible plugin names. Whether
/// the plugin is loaded is the host's concern: it keeps the built-in surface until it is.
fn validate_replacements(replacements: &BTreeMap<String, String>) -> Result<(), ProtocolError> {
    for (surface, plugin) in replacements {
        let known = [crate::REPLACEABLE_SURFACES, crate::POPUP_SURFACES].concat();
        if !known.contains(&surface.as_str()) {
            return Err(ProtocolError::InvalidConfig(format!(
                "replacements: unknown surface `{surface}`; choose one of: {}",
                known.join(", ")
            )));
        }
        if !is_valid_plugin_name(plugin) {
            return Err(ProtocolError::InvalidConfig(format!(
                "replacements[\"{surface}\"]: `{plugin}` is not a plugin name"
            )));
        }
    }
    Ok(())
}

/// Evaluate a standalone theme file's pure `theme()` export under `limits` and validate
/// the result.
pub fn eval_theme(source: &str, limits: Limits) -> Result<ThemeDef, ProtocolError> {
    let theme: ThemeDef = eval_pure_export(source, THEME_EXPORT, limits)?;
    theme.validate()?;
    Ok(theme)
}

/// Evaluate the keymap preset `name` (`"helix"`, `"neovim"`, `"emacs"`, `"doom"`) into
/// its keybinding overrides.
pub fn eval_keymap_preset(name: &str) -> Result<BTreeMap<String, String>, ProtocolError> {
    let source = builtin_keymap_preset_source(name)
        .ok_or_else(|| ProtocolError::UnknownKeymap(name.to_owned()))?;
    eval_pure_export(source, KEYMAP_EXPORT, Limits::default())
}

/// Decode a `view` result and validate it before rendering.
pub fn decode_view(value: &HostValue) -> Result<PluginView, ProtocolError> {
    let view = PluginView::from_host_value(value)?;
    view.validate()?;
    Ok(view)
}
