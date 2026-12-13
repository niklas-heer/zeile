//! Shared Morrow modules: reusable code that several user plugins (and `config.mr`) import.
//!
//! A shared module is one `.mr` file in a directory the user owns, normally
//! `~/.config/zeile/modules/`. A plugin imports it under the reserved `shared.` namespace:
//!
//! ```text
//! // ~/.config/zeile/modules/text_kit.mr
//! pub pure fn title_case(s: String) -> String { ... }
//!
//! // ~/.config/zeile/plugins/notes.mr
//! import editor
//! import shared.text_kit as kit
//! ```
//!
//! # Trust and limits
//!
//! - Imports name modules, never paths. `shared.<name>` maps to `<dir>/<name>.mr` only when
//!   `<name>` is `[a-z0-9_]+`, so an import can never leave the directory. Plugin projects
//!   do not choose the directory: the host passes it in.
//! - Only regular files are read; symlinks are refused, so a link cannot pull in a file
//!   from elsewhere.
//! - Only modules a plugin actually imports (directly or through another shared module)
//!   are read and compiled. At most [`MAX_SHARED_MODULES`] modules, each at most
//!   [`MAX_SHARED_MODULE_BYTES`], at most [`MAX_SHARED_TOTAL_BYTES`] together.
//! - Shared modules compile into the plugin's own program, so `morrow::export_reaches`
//!   still sees every `editor.*` extern a shared helper can reach. A plugin that calls an
//!   impure helper asks for that helper's capabilities.
//! - [`ResolvedSource::sha256`] covers the plugin source and the name and text of every
//!   shared module it uses. Changing a dependency changes the hash, so the capability
//!   lockfile asks again whenever the reachable capabilities grow. A plugin with no shared
//!   imports hashes exactly like its bare source.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};

use morrow::{CompileOptions, RenderOptions, SourceSet, compile_with_sources};

use crate::sources::{
    CompiledModule, INTERFACE_MODULE, ProtocolError, REQUIRED_PLUGIN_EXPORTS, ROOT_MODULE,
    is_valid_plugin_name, plugin_extensions,
};

/// Namespace every shared module is imported under: `import shared.<name>`.
pub const SHARED_NAMESPACE: &str = "shared";

/// Most shared modules one plugin can pull in, counting transitive imports.
pub const MAX_SHARED_MODULES: usize = 32;

/// Largest single shared module file.
pub const MAX_SHARED_MODULE_BYTES: usize = 256 * 1024;

/// Largest total size of the shared modules one plugin pulls in.
pub const MAX_SHARED_TOTAL_BYTES: usize = 1024 * 1024;

/// A plugin (or config) source with the shared modules it imports, resolved and read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolvedSource {
    /// The plugin or config text, compiled as module `main`.
    pub root: String,
    /// `(name, text)` of each shared module, by name. `name` excludes the `shared.` prefix.
    pub modules: BTreeMap<String, String>,
}

impl ResolvedSource {
    /// A source with no shared modules.
    pub fn bare(root: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            modules: BTreeMap::new(),
        }
    }

    /// Full Morrow module names of the dependencies (`shared.text_kit`), sorted.
    pub fn module_names(&self) -> Vec<String> {
        self.modules
            .keys()
            .map(|name| format!("{SHARED_NAMESPACE}.{name}"))
            .collect()
    }

    /// Source hash used for capability approval. With no shared modules it equals the
    /// SHA-256 of `root`, so existing lockfile entries stay valid. Otherwise it hashes
    /// `root` followed by, for each module in name order, a NUL, the module name, a NUL,
    /// the byte length, a NUL, and the text.
    pub fn sha256(&self) -> String {
        let mut bytes = self.root.as_bytes().to_vec();
        for (name, text) in &self.modules {
            bytes.push(0);
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(0);
            bytes.extend_from_slice(text.len().to_string().as_bytes());
            bytes.push(0);
            bytes.extend_from_slice(text.as_bytes());
        }
        let digest = morrow::sha256::sha256(&bytes);
        let mut hex = String::with_capacity(64);
        for byte in digest {
            let _ = write!(hex, "{byte:02x}");
        }
        hex
    }

    /// `SourceSet` with `editor`, `main`, and every `shared.<name>` module.
    pub fn source_set(&self) -> Result<SourceSet, ProtocolError> {
        let mut sources = crate::sources::source_set(&self.root)?;
        for (name, text) in &self.modules {
            sources
                .add(format!("{SHARED_NAMESPACE}.{name}"), text.clone())
                .map_err(|e| ProtocolError::Compile(e.to_string()))?;
        }
        Ok(sources)
    }

    /// Compile against the interface and the shared modules. With `include_tests`, `test`
    /// blocks of the root are kept.
    pub fn compile(&self, include_tests: bool) -> Result<CompiledModule, ProtocolError> {
        let sources = self.source_set()?;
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

    /// Compile as a plugin: required exports present and `extensions` metadata valid.
    pub fn compile_plugin(&self, include_tests: bool) -> Result<CompiledModule, ProtocolError> {
        let mut module = self.compile(include_tests)?;
        for export in REQUIRED_PLUGIN_EXPORTS {
            if module.program.find_export(export).is_none() {
                return Err(ProtocolError::MissingExport((*export).to_owned()));
            }
        }
        module.extensions = plugin_extensions(&module.program)?;
        Ok(module)
    }
}

/// Where shared modules come from. Implemented by [`SharedModuleDir`] for disk and by
/// [`InMemoryModules`] for tests and editor buffers.
pub trait ModuleProvider {
    /// Text of `shared.<name>`, `Ok(None)` when there is no such module. `name` is already
    /// validated as `[a-z0-9_]+`.
    fn read_module(&self, name: &str) -> Result<Option<String>, ProtocolError>;
}

/// A directory of shared modules, `<dir>/<name>.mr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedModuleDir {
    dir: PathBuf,
}

impl SharedModuleDir {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// Names of the modules in the directory (`[a-z0-9_]+.mr` regular files), sorted.
    /// A missing directory has none.
    pub fn list(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|entry| {
                let file = entry.file_name().into_string().ok()?;
                let stem = file.strip_suffix(".mr")?;
                is_valid_plugin_name(stem).then(|| stem.to_owned())
            })
            .collect();
        names.sort();
        names
    }
}

impl ModuleProvider for SharedModuleDir {
    fn read_module(&self, name: &str) -> Result<Option<String>, ProtocolError> {
        if !is_valid_plugin_name(name) {
            return Ok(None);
        }
        let path = self.dir.join(format!("{name}.mr"));
        let io = |e: std::io::Error| ProtocolError::Io {
            path: path.clone(),
            message: e.to_string(),
        };
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io(e)),
        };
        if !meta.file_type().is_file() {
            return Err(ProtocolError::Io {
                path,
                message: "shared modules must be regular files, not links or directories".into(),
            });
        }
        if meta.len() > MAX_SHARED_MODULE_BYTES as u64 {
            return Err(too_large(name, meta.len() as usize));
        }
        // The file can grow between stat and read. Bound the read itself too.
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        std::fs::File::open(&path)
            .map_err(io)?
            .take(MAX_SHARED_MODULE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(io)?;
        if bytes.len() > MAX_SHARED_MODULE_BYTES {
            return Err(too_large(name, bytes.len()));
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|error| ProtocolError::Io {
                path,
                message: error.to_string(),
            })
    }
}

/// Shared modules held in memory, `name -> text`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InMemoryModules(pub BTreeMap<String, String>);

impl InMemoryModules {
    pub fn with(mut self, name: &str, text: &str) -> Self {
        self.0.insert(name.to_owned(), text.to_owned());
        self
    }
}

impl ModuleProvider for InMemoryModules {
    fn read_module(&self, name: &str) -> Result<Option<String>, ProtocolError> {
        Ok(self.0.get(name).cloned())
    }
}

/// No shared modules at all: every `shared.*` import fails to resolve.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoModules;

impl ModuleProvider for NoModules {
    fn read_module(&self, _: &str) -> Result<Option<String>, ProtocolError> {
        Ok(None)
    }
}

fn too_large(name: &str, bytes: usize) -> ProtocolError {
    ProtocolError::Compile(format!(
        "shared module `{SHARED_NAMESPACE}.{name}` is {bytes} bytes; the limit is {MAX_SHARED_MODULE_BYTES}"
    ))
}

/// Module paths a Morrow source imports (`import a.b as c` gives `a.b`), in order.
///
/// Best-effort hints for incomplete sources, e.g. when watching a missing dependency.
/// Only the compiler's parser can trigger reads in [`resolve_shared_sources`].
pub fn imported_modules(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            if words.next()? != "import" {
                return None;
            }
            words.next()
        })
        .map(|path| path.trim_end_matches(';').to_owned())
        .collect()
}

/// Shared module names (`text_kit` for `import shared.text_kit`) a source imports.
pub fn shared_imports(source: &str) -> Vec<String> {
    imported_modules(source)
        .into_iter()
        .filter_map(|path| {
            path.strip_prefix(SHARED_NAMESPACE)
                .and_then(|rest| rest.strip_prefix('.'))
                .map(str::to_owned)
        })
        .collect()
}

/// Read `root` and every shared module it imports, directly or transitively.
///
/// Fails on an import of a missing or malformed `shared.*` name, an unreadable or linked
/// file, or when the limits in the [module docs](self) are exceeded.
pub fn resolve_shared(
    root: &str,
    provider: &dyn ModuleProvider,
) -> Result<ResolvedSource, ProtocolError> {
    let sources = resolve_shared_sources(crate::sources::source_set(root)?, provider)
        .map_err(|err| ProtocolError::Compile(err.render(RenderOptions::plain())))?;
    let mut resolved = ResolvedSource::bare(root);
    for file in sources.files() {
        if let Some(name) = file.name.strip_prefix("shared.") {
            resolved.modules.insert(name.to_owned(), file.text.clone());
        }
    }
    Ok(resolved)
}

/// Resolve imports with Morrow's parser. The editor supplies the root and interface,
/// and retains diagnostic spans for drafts and the host's limits on module reads.
pub fn resolve_shared_sources(
    sources: SourceSet,
    provider: &dyn ModuleProvider,
) -> Result<SourceSet, morrow::CompileError> {
    // Skip the extra parse for the common single-file plugin, including unfinished drafts.
    if sources
        .get_by_name(ROOT_MODULE)
        .is_some_and(|root| !root.text.contains(SHARED_NAMESPACE))
    {
        return Ok(sources);
    }
    let limits = morrow::ImportLimits {
        max_modules: MAX_SHARED_MODULES,
        max_module_bytes: MAX_SHARED_MODULE_BYTES,
        max_total_bytes: MAX_SHARED_TOTAL_BYTES,
    };
    morrow::resolve_imports(sources, ROOT_MODULE, limits, |module, cap| {
        let Some(name) = module
            .strip_prefix("shared.")
            .filter(|name| is_valid_plugin_name(name))
        else {
            return Err("expected shared.<name> with lowercase letters, digits, and `_`".into());
        };
        let text = provider.read_module(name).map_err(|err| err.to_string())?.ok_or_else(|| {
            format!("no shared module `{module}` (create `{name}.mr` in the shared modules directory)")
        })?;
        if text.len() > cap {
            return Err(format!(
                "shared module exceeds the remaining limit of {cap} bytes"
            ));
        }
        Ok(text)
    })
}

/// Whether `module` (a full Morrow module name) is reserved for the host: `editor`, `main`,
/// `std.*`. Shared modules live under `shared.*` and cannot shadow these.
pub fn is_host_module(module: &str) -> bool {
    module == INTERFACE_MODULE
        || module == ROOT_MODULE
        || module == "std"
        || module.starts_with("std.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::CapabilitySummary;
    use crate::sources::PLUGIN_EXPORTS;

    const TEXT_KIT: &str = r#"
import std.text as t

/// Pure helper shared across plugins.
pub pure fn shout(s: String) -> String { s + t.repeat("!", 2) }
"#;

    const PANEL_KIT: &str = r#"
import editor
import shared.text_kit as kit

/// A reusable panel component: a titled section of plain lines.
pub fn section(id: String, title: String) -> editor.UiNode {
    editor.UiNode(id: id, kind: editor.NodeKind::Section, text: kit.shout(title))
}

/// An impure helper: reaching an extern shows up in the plugin's capabilities.
pub fn active_path() -> String { editor.buffer_path() }
"#;

    fn plugin(body: &str) -> String {
        format!(
            r#"import editor
import shared.panel_kit as panel

pub fn init() -> editor.StateEnvelope {{ editor.StateEnvelope(version: 1, json: "{{}}") }}
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView {{
{body}
}}
"#
        )
    }

    fn kits() -> InMemoryModules {
        InMemoryModules::default()
            .with("text_kit", TEXT_KIT)
            .with("panel_kit", PANEL_KIT)
    }

    #[test]
    fn imports_are_scanned_from_line_starts() {
        let src = "import editor\n  import shared.a as a\n// import shared.nope\nimport std.text\n";
        assert_eq!(imported_modules(src), ["editor", "shared.a", "std.text"]);
        assert_eq!(shared_imports(src), ["a"]);
    }

    #[test]
    fn only_parsed_imports_enter_the_approval_hash() {
        let source = "import editor\nconst SAMPLE = r#\"\nimport shared.private\n\"#\n";
        let bare = resolve_shared(source, &NoModules).unwrap();
        assert_eq!(bare, ResolvedSource::bare(source));
        let with_tab = resolve_shared("import\tshared.text_kit as kit\n", &kits()).unwrap();
        assert_eq!(with_tab.module_names(), ["shared.text_kit"]);
    }

    #[test]
    fn bare_sources_hash_like_their_text() {
        let bare = ResolvedSource::bare("import editor\n");
        let direct = morrow::sha256::sha256(b"import editor\n");
        let hex: String = direct.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(bare.sha256(), hex);
    }

    #[test]
    fn transitive_modules_resolve_and_change_the_hash() {
        let root = plugin("    editor.PluginView(title: \"x\", lines: [])");
        let resolved = resolve_shared(&root, &kits()).unwrap();
        assert_eq!(
            resolved.module_names(),
            ["shared.panel_kit", "shared.text_kit"]
        );

        let edited = kits().with("text_kit", &TEXT_KIT.replace("2)", "3)"));
        let changed = resolve_shared(&root, &edited).unwrap();
        assert_ne!(resolved.sha256(), changed.sha256());
        assert_ne!(resolved.sha256(), ResolvedSource::bare(root).sha256());
    }

    #[test]
    fn missing_and_malformed_imports_fail_before_reading() {
        let err = resolve_shared("import shared.nope\n", &kits()).unwrap_err();
        assert!(err.to_string().contains("no shared module `shared.nope`"));
        let err = resolve_shared("import shared.Bad\n", &kits()).unwrap_err();
        assert!(err.to_string().contains("lowercase"));
        let err = resolve_shared("import shared.a.b\n", &kits()).unwrap_err();
        assert!(err.to_string().contains("lowercase"));
    }

    #[test]
    fn module_count_and_size_are_capped() {
        let mut many = InMemoryModules::default();
        for i in 0..=MAX_SHARED_MODULES {
            let next = format!("import shared.m{}\n", i + 1);
            many = many.with(&format!("m{i}"), &next);
        }
        let err = resolve_shared("import shared.m0\n", &many).unwrap_err();
        assert!(err.to_string().contains("module count limit"), "{err}");

        let big = "x".repeat(MAX_SHARED_MODULE_BYTES + 1);
        let err = resolve_shared(
            "import shared.big\n",
            &InMemoryModules::default().with("big", &big),
        )
        .unwrap_err();
        assert!(err.to_string().contains("limit"), "{err}");
    }

    #[test]
    fn shared_helpers_compile_into_the_plugin_and_keep_capability_truth() {
        let pure_view = plugin(
            "    editor.PluginView(panel: editor.UiDocument(roots: [0], nodes: [panel.section(\"s\", \"Notes\")]))",
        );
        let module = resolve_shared(&pure_view, &kits())
            .unwrap()
            .compile_plugin(false)
            .unwrap();
        let caps = CapabilitySummary::for_exports(&module.program, PLUGIN_EXPORTS);
        assert!(!caps.externs.contains("editor.buffer_path"), "{caps:?}");

        let impure_view = plugin("    editor.PluginView(title: panel.active_path(), lines: [])");
        let module = resolve_shared(&impure_view, &kits())
            .unwrap()
            .compile_plugin(false)
            .unwrap();
        let caps = CapabilitySummary::for_exports(&module.program, PLUGIN_EXPORTS);
        assert!(caps.externs.contains("editor.buffer_path"), "{caps:?}");
    }

    #[test]
    fn shared_modules_cannot_reach_files_outside_the_directory() {
        let dir = std::env::temp_dir().join(format!("zeile-shared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("modules")).unwrap();
        std::fs::write(dir.join("secret.mr"), "pub pure fn s() -> Int { 1 }\n").unwrap();
        std::fs::write(
            dir.join("modules/ok.mr"),
            "pub pure fn one() -> Int { 1 }\n",
        )
        .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("secret.mr"), dir.join("modules/linked.mr")).unwrap();
        let shared = SharedModuleDir::new(dir.join("modules"));

        assert!(resolve_shared("import shared.ok\n", &shared).is_ok());
        struct NoReads;
        impl ModuleProvider for NoReads {
            fn read_module(&self, name: &str) -> Result<Option<String>, ProtocolError> {
                panic!("unexpected module read for {name}");
            }
        }
        for path in [
            "shared..secret",
            "shared.../secret",
            "shared.Secret",
            "shared.a.b",
        ] {
            assert!(resolve_shared(&format!("import {path}\n"), &NoReads).is_err());
        }
        #[cfg(unix)]
        {
            let err = resolve_shared("import shared.linked\n", &shared).unwrap_err();
            assert!(err.to_string().contains("regular files"), "{err}");
            assert_eq!(shared.list(), ["ok"]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exports_must_come_from_the_plugin_itself() {
        let lib = "import editor\npub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: \"{}\") }\n";
        let root = "import editor\nimport shared.lib as lib\npub fn update(s: editor.StateEnvelope, e: editor.Event) -> editor.StateEnvelope { s }\npub fn view(s: editor.StateEnvelope) -> editor.PluginView { editor.PluginView() }\n";
        let err = resolve_shared(root, &InMemoryModules::default().with("lib", lib))
            .unwrap()
            .compile_plugin(false)
            .unwrap_err();
        assert_eq!(err, ProtocolError::MissingExport("init".into()));
    }

    #[test]
    fn config_can_use_pure_shared_helpers_but_not_impure_ones() {
        let palette = "pub pure fn tab_width() -> Int { 2 }\n";
        let config = crate::sources::DEFAULT_CONFIG_MR.replacen(
            "import editor",
            "import editor\nimport shared.palette as palette",
            1,
        );
        let modules = InMemoryModules::default().with("palette", palette);
        crate::sources::eval_config_with_modules(&config, &modules).unwrap();

        let impure = "import editor\npub fn path() -> String { editor.buffer_path() }\n";
        let config = "import editor\nimport shared.palette as palette\n\
            pub fn config() -> editor.EditorConfig {\n    let _ = palette.path()\n    editor.EditorConfig()\n}\n";
        let modules = InMemoryModules::default().with("palette", impure);
        let err = crate::sources::eval_config_with_modules(config, &modules).unwrap_err();
        assert!(
            matches!(err, ProtocolError::ImpureConfig(ref r) if r.iter().any(|x| x == "editor.buffer_path")),
            "{err}"
        );
    }

    #[test]
    fn host_modules_stay_reserved() {
        assert!(is_host_module("editor"));
        assert!(is_host_module("std.text"));
        assert!(!is_host_module("shared.text_kit"));
    }
}
