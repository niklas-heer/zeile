//! Embedded Morrow sources, disk loading, and compile/eval helpers shared by the host and
//! tests. Running plugins (VMs, stepping, host-call answering) belongs to
//! `zeile-plugin-host`; this module only compiles and evaluates pure config.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use morrow::{
    CompileOptions, ConfigError, HostValue, Limits, Program, RenderOptions, SourceSet,
    compile_with_sources, eval_pure_value, export_reaches,
};

use crate::abi::{EditorConfig, PluginView};
use crate::codec::{DecodeError, HostCodec};
use crate::validate::ViewError;

/// Version of the `editor.mr` interface; matches `editor.ABI_VERSION`.
pub const ABI_VERSION: i64 = 1;

/// Module name the interface must be compiled under. Type names on the wire depend on it.
pub const INTERFACE_MODULE: &str = "editor";

/// Module name for the plugin or config source compiled against the interface.
pub const ROOT_MODULE: &str = "main";

/// The versioned host interface every plugin and config imports as `editor`.
pub const EDITOR_INTERFACE_MR: &str = include_str!("../plugins/editor.mr");

/// The default, pure user configuration (`config() -> editor.EditorConfig`).
pub const DEFAULT_CONFIG_MR: &str = include_str!("../plugins/default_config.mr");

pub const OUTLINE_MR: &str = include_str!("../plugins/outline.mr");
pub const DIAGNOSTICS_MR: &str = include_str!("../plugins/diagnostics.mr");
pub const GIT_STATUS_MR: &str = include_str!("../plugins/git_status.mr");

/// First-party plugins as `(name, source)`; `name` is also the file stem on disk.
pub const BUILTIN_PLUGINS: &[(&str, &str)] = &[
    ("outline", OUTLINE_MR),
    ("diagnostics", DIAGNOSTICS_MR),
    ("git_status", GIT_STATUS_MR),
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

/// Directory holding the editable `.mr` sources of the embedded files (for development
/// hot reload; release builds use the embedded constants).
pub fn builtin_plugins_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins")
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
    Ok(CompiledModule { program, sources })
}

/// Compile a plugin and check that it defines every required export.
pub fn compile_plugin(source: &str, include_tests: bool) -> Result<CompiledModule, ProtocolError> {
    let module = compile_module(source, include_tests)?;
    for export in REQUIRED_PLUGIN_EXPORTS {
        if module.program.find_export(export).is_none() {
            return Err(ProtocolError::MissingExport((*export).to_owned()));
        }
    }
    Ok(module)
}

/// Compile a built-in plugin by name.
pub fn compile_builtin_plugin(
    name: &str,
    include_tests: bool,
) -> Result<CompiledModule, ProtocolError> {
    let source =
        builtin_plugin_source(name).ok_or_else(|| ProtocolError::UnknownPlugin(name.to_owned()))?;
    compile_plugin(source, include_tests)
}

/// Compile a `config.mr` source, require `config()` to be pure, evaluate it, and decode
/// the result.
pub fn eval_config(source: &str) -> Result<EditorConfig, ProtocolError> {
    let module = compile_module(source, false)?;
    let reaches = export_reaches(&module.program, CONFIG_EXPORT)
        .ok_or_else(|| ProtocolError::MissingExport(CONFIG_EXPORT.to_owned()))?;
    if !reaches.is_empty() {
        return Err(ProtocolError::ImpureConfig(reaches));
    }
    let outcome = eval_pure_value(&module.program, CONFIG_EXPORT, &[], Limits::default()).map_err(
        |e| match e {
            ConfigError::ImpureExport { reaches, .. } => ProtocolError::ImpureConfig(reaches),
            ConfigError::Trap(trap) => {
                ProtocolError::Eval(trap.render(Some(&module.sources), RenderOptions::plain()))
            }
            other => ProtocolError::Eval(other.to_string()),
        },
    )?;
    Ok(EditorConfig::from_host_value(&outcome.value)?)
}

/// Decode a `view` result and validate it before rendering.
pub fn decode_view(value: &HostValue) -> Result<PluginView, ProtocolError> {
    let view = PluginView::from_host_value(value)?;
    view.validate()?;
    Ok(view)
}
