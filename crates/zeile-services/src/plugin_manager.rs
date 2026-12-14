//! Installs, lists, and removes plugins and themes kept in Git repositories, and
//! scaffolds new plugin and theme projects.
//!
//! A repository holds a `zeile-plugin.toml` manifest at its root:
//!
//! ```toml
//! name = "word_count"
//! kind = "plugin"            # or "theme"
//! version = "0.1.0"
//! entry = "src/word_count.mr"
//! description = "Counts words in the active buffer"
//! author = "Ada"
//! repository = "https://github.com/ada/zeile-word-count"
//! ```
//!
//! Plugins install as `<plugins_dir>/<name>/` (the checkout without `.git` and without
//! symbolic links); [`installed_plugin_entry`] finds the entry file. Themes install as
//! the single file `<themes_dir>/<name>.mr`, with the manifest kept in
//! `<themes_dir>/.manifests/`. Cloning runs `git clone --depth 1 -- <url>` with the
//! `ext` transport disabled and no terminal prompts, so a repository spec can never
//! become a git option or a command. A local directory without `.git` that holds a
//! manifest (a freshly scaffolded project) is copied instead, skipping symbolic links.
//!
//! Every install and update first fetches into a hidden staging directory and validates
//! the manifest, entry file, and size limits there; [`update_extension_from_git`] only
//! swaps the new files in after that succeeds, so a broken update keeps the working
//! install.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The manifest file name at a repository root.
pub const MANIFEST_FILE: &str = "zeile-plugin.toml";

/// Records which URL an installed plugin came from (inside the plugin directory).
const SOURCE_FILE: &str = ".zeile-source";

/// Hidden directory in the themes directory that keeps theme manifests.
const THEME_MANIFEST_DIR: &str = ".manifests";

/// Largest manifest accepted.
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// Largest entry `.mr` file accepted.
pub const MAX_ENTRY_BYTES: u64 = 1024 * 1024;

/// Largest installed plugin checkout, in bytes and files.
pub const MAX_INSTALL_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_INSTALL_FILES: usize = 2000;

/// Portable single-file bundle extension, format tag, and limits.
pub const BUNDLE_EXTENSION: &str = ".zeile-bundle.json";
pub const BUNDLE_FORMAT: &str = "zeile-plugin-bundle";
pub const BUNDLE_FORMAT_VERSION: u32 = 1;
pub const MAX_BUNDLE_BYTES: u64 = 32 * 1024 * 1024;

/// Bounds for local catalog discovery so scanning a large workspace never stalls.
pub const MAX_CATALOG_DEPTH: usize = 4;
pub const MAX_CATALOG_ENTRIES: usize = 256;
pub const MAX_CATALOG_VISITED: usize = 4096;

/// How long `git clone` may run.
pub const CLONE_TIMEOUT: Duration = Duration::from_secs(120);

/// Names of Zeile's built-in plugins, which no installed plugin or theme may take.
pub const RESERVED_BUILTIN_NAMES: [&str; 20] = [
    "outline",
    "diagnostics",
    "git_status",
    "org_mode",
    "vault_graph",
    "agent_studio",
    "projects",
    "terminal_panel",
    "wrapped",
    "plugin_manager",
    "files",
    "forge_reviews",
    "buffers",
    "zeile_start",
    "zeile_themes",
    "zeile_keymaps",
    "zeile_files",
    "zeile_search",
    "editing",
    "inspector",
];

/// Whether `name` belongs to a built-in plugin.
#[must_use]
pub fn is_reserved_builtin_name(name: &str) -> bool {
    RESERVED_BUILTIN_NAMES.contains(&name)
}

/// A parsed and validated `zeile-plugin.toml`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PluginManifest {
    pub name: String,
    /// `"plugin"` or `"theme"`.
    pub kind: String,
    pub version: String,
    /// Relative path of the `.mr` entry file inside the repository.
    pub entry: String,
    pub description: String,
    pub author: String,
    pub repository: String,
}

/// A plugin or theme known to the editor.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct InstalledExtension {
    pub name: String,
    /// `"plugin"` or `"theme"`.
    pub kind: String,
    pub version: String,
    pub description: String,
    pub author: String,
    /// The clone URL, `"builtin"`, or `"local"` for hand-placed files.
    pub source: String,
    /// The entry `.mr` file, or `""` for built-ins.
    pub path: String,
    pub builtin: bool,
    /// Always `true` here; the caller overlays what the config enables.
    pub enabled: bool,
}

#[derive(Deserialize)]
struct RawManifest {
    name: Option<String>,
    kind: Option<String>,
    version: Option<String>,
    entry: Option<String>,
    description: Option<String>,
    author: Option<String>,
    repository: Option<String>,
}

/// Parses and validates a manifest.
///
/// `name` is required and must match `[a-z0-9_-]{1,64}` (plugins: `[a-z0-9_]`, because
/// the plugin host refuses `-`). `kind` defaults to `plugin`; `entry` defaults to
/// `src/<name>.mr` for plugins and `<name>.mr` for themes and must be a relative path
/// ending in `.mr` without `..`, absolute, or backslash components.
pub fn parse_plugin_manifest(toml_src: &str) -> Result<PluginManifest, String> {
    let raw: RawManifest =
        toml::from_str(toml_src).map_err(|e| format!("{MANIFEST_FILE}: {}", e.message()))?;
    let name = raw
        .name
        .map(|n| n.trim().to_owned())
        .ok_or_else(|| format!("{MANIFEST_FILE}: missing `name`"))?;
    validate_name(&name)?;
    let kind = raw
        .kind
        .map_or_else(|| "plugin".to_owned(), |k| k.trim().to_owned());
    match kind.as_str() {
        "plugin" if name.contains('-') => {
            return Err(format!(
                "plugin name `{name}` may only use a-z, 0-9, and `_`"
            ));
        }
        "plugin" | "theme" => {}
        other => return Err(format!("unknown kind `{other}` (expected plugin or theme)")),
    }
    let entry = raw.entry.map_or_else(
        || {
            if kind == "theme" {
                format!("{name}.mr")
            } else {
                format!("src/{name}.mr")
            }
        },
        |e| e.trim().to_owned(),
    );
    validate_entry(&entry)?;
    let text = |v: Option<String>| v.map(|s| s.trim().to_owned()).unwrap_or_default();
    Ok(PluginManifest {
        name,
        kind,
        version: raw
            .version
            .map_or_else(|| "0.0.0".to_owned(), |v| v.trim().to_owned()),
        entry,
        description: text(raw.description),
        author: text(raw.author),
        repository: text(raw.repository),
    })
}

/// `[a-z0-9_-]{1,64}`, not starting with `-`.
pub fn validate_name(name: &str) -> Result<(), String> {
    let ok = (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid name `{name}`: use 1-64 characters from a-z, 0-9, `_`, and `-`"
        ))
    }
}

fn validate_entry(entry: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("invalid entry `{entry}`: {why}"));
    if entry.is_empty() || entry.len() > 255 {
        return bad("must be 1-255 characters");
    }
    if !entry.ends_with(".mr") {
        return bad("must end in `.mr`");
    }
    if entry.contains('\\') || entry.contains('\0') || entry.contains(':') {
        return bad("must use `/` separators only");
    }
    let path = Path::new(entry);
    if path.is_absolute() || entry.starts_with('/') {
        return bad("must be relative");
    }
    if !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return bad("must stay inside the repository");
    }
    Ok(())
}

/// Turns a user-supplied repository spec into a clone URL.
///
/// Accepts `owner/repo` (GitHub), `https://` URLs, and existing local directories
/// (absolute or starting with `./`, `../`, or `~/`). Rejects anything that could act as
/// a git option (`-...`) or a transport helper (`ext::...`), whitespace, and control
/// characters.
pub fn normalize_repo_spec(spec: &str) -> Result<String, String> {
    let s = spec.trim();
    let reject = |why: &str| Err(format!("unsupported repository `{s}`: {why}"));
    if s.is_empty() {
        return reject("empty");
    }
    if s.starts_with('-') {
        return reject("looks like a command-line option");
    }
    if s.contains("::") {
        return reject("transport helpers are not allowed");
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return reject("contains whitespace or control characters");
    }
    if let Some(rest) = s.strip_prefix("https://") {
        let host_ok = rest
            .split('/')
            .next()
            .is_some_and(|h| !h.is_empty() && !h.starts_with('-'));
        if !host_ok || rest.split('/').count() < 2 {
            return reject("expected https://host/owner/repo");
        }
        return Ok(s.to_owned());
    }
    if s.contains("://") {
        return reject("only https:// URLs are supported");
    }
    let local = if let Some(rest) = s.strip_prefix("~/") {
        dirs::home_dir().map(|h| h.join(rest))
    } else if Path::new(s).is_absolute() || s.starts_with("./") || s.starts_with("../") {
        Some(PathBuf::from(s))
    } else {
        None
    };
    if let Some(path) = local {
        return match std::fs::canonicalize(&path) {
            Ok(p) if p.is_dir() || p.is_file() => Ok(p.display().to_string()),
            _ => reject("no such local directory or bundle file"),
        };
    }
    let mut parts = s.splitn(2, '/');
    let (owner, repo) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let part_ok = |p: &str| {
        !p.is_empty()
            && !p.starts_with('.')
            && !p.starts_with('-')
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if part_ok(owner) && part_ok(repo) {
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        return Ok(format!("https://github.com/{owner}/{repo}.git"));
    }
    reject("expected owner/repo, an https:// URL, or a local directory")
}

/// The entry file of an installed plugin: `<plugins_dir>/<name>/<entry>` from its
/// manifest, else a hand-placed `<plugins_dir>/<name>.mr`.
#[must_use]
pub fn installed_plugin_entry(plugins_dir: &Path, name: &str) -> Option<PathBuf> {
    validate_name(name).ok()?;
    let dir = plugins_dir.join(name);
    if is_real_dir(&dir)
        && let Some(m) = read_manifest(&dir.join(MANIFEST_FILE))
    {
        let entry = dir.join(&m.entry);
        return is_real_file(&entry).then_some(entry);
    }
    let loose = plugins_dir.join(format!("{name}.mr"));
    is_real_file(&loose).then_some(loose)
}

/// Built-ins (as `(name, kind)`), then installed plugins and themes by kind and name.
#[must_use]
pub fn list_installed_extensions(
    plugins_dir: Option<&Path>,
    themes_dir: Option<&Path>,
    builtins: &[(&str, &str)],
) -> Vec<InstalledExtension> {
    let mut out: Vec<InstalledExtension> = builtins
        .iter()
        .map(|(name, kind)| InstalledExtension {
            name: (*name).to_owned(),
            kind: (*kind).to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: String::new(),
            author: "Zeile".to_owned(),
            source: "builtin".to_owned(),
            path: String::new(),
            builtin: true,
            enabled: true,
        })
        .collect();
    let mut user: Vec<InstalledExtension> = Vec::new();
    if let Some(dir) = plugins_dir {
        list_plugins(dir, &mut user);
    }
    if let Some(dir) = themes_dir {
        list_themes(dir, &mut user);
    }
    user.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    out.extend(user);
    out
}

fn sorted_entries(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(String, PathBuf)> = rd
        .filter_map(Result::ok)
        .take(4096)
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .filter(|(n, _)| !n.starts_with('.'))
        .collect();
    entries.sort();
    entries
}

fn list_plugins(dir: &Path, out: &mut Vec<InstalledExtension>) {
    let mut seen: Vec<String> = Vec::new();
    for (file, path) in sorted_entries(dir) {
        if is_real_dir(&path) {
            let Some(m) = read_manifest(&path.join(MANIFEST_FILE)) else {
                continue;
            };
            if m.kind != "plugin" || m.name != file {
                continue;
            }
            let source = read_source(&path.join(SOURCE_FILE), &m);
            seen.push(m.name.clone());
            out.push(from_manifest(m, source, &path));
        }
    }
    for (file, path) in sorted_entries(dir) {
        let Some(name) = file.strip_suffix(".mr") else {
            continue;
        };
        if is_real_file(&path) && validate_name(name).is_ok() && !seen.iter().any(|s| s == name) {
            out.push(local_extension(name, "plugin", &path));
        }
    }
}

fn list_themes(dir: &Path, out: &mut Vec<InstalledExtension>) {
    let manifests = dir.join(THEME_MANIFEST_DIR);
    for (file, path) in sorted_entries(dir) {
        let Some(name) = file.strip_suffix(".mr") else {
            continue;
        };
        if !is_real_file(&path) || validate_name(name).is_err() {
            continue;
        }
        let ext = match read_manifest(&manifests.join(format!("{name}.toml"))) {
            Some(m) if m.name == name && m.kind == "theme" => {
                let source = read_source(&manifests.join(format!("{name}.source")), &m);
                let mut ext = from_manifest(m, source, dir);
                ext.path = path.display().to_string();
                ext
            }
            _ => local_extension(name, "theme", &path),
        };
        out.push(ext);
    }
}

fn from_manifest(m: PluginManifest, source: String, root: &Path) -> InstalledExtension {
    InstalledExtension {
        path: root.join(&m.entry).display().to_string(),
        name: m.name,
        kind: m.kind,
        version: m.version,
        description: m.description,
        author: m.author,
        source,
        builtin: false,
        enabled: true,
    }
}

fn local_extension(name: &str, kind: &str, path: &Path) -> InstalledExtension {
    InstalledExtension {
        name: name.to_owned(),
        kind: kind.to_owned(),
        version: String::new(),
        description: String::new(),
        author: String::new(),
        source: "local".to_owned(),
        path: path.display().to_string(),
        builtin: false,
        enabled: true,
    }
}

fn read_manifest(path: &Path) -> Option<PluginManifest> {
    read_capped(path, MAX_MANIFEST_BYTES)
        .ok()
        .and_then(|s| parse_plugin_manifest(&s).ok())
}

fn read_source(path: &Path, m: &PluginManifest) -> String {
    read_capped(path, 4096)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| Some(m.repository.clone()).filter(|r| !r.is_empty()))
        .unwrap_or_else(|| "local".to_owned())
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn is_real_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// Reads a regular, non-symlink UTF-8 file of at most `max` bytes.
fn read_capped(path: &Path, max: u64) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > max {
        return Err(format!("{} is larger than {max} bytes", path.display()));
    }
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(max + 1).read_to_end(&mut buf))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if buf.len() as u64 > max {
        return Err(format!("{} is larger than {max} bytes", path.display()));
    }
    String::from_utf8(buf).map_err(|_| format!("{} is not UTF-8", path.display()))
}

/// A directory removed on drop unless disarmed.
struct Staging(Option<PathBuf>);

impl Staging {
    fn new(parent: &Path) -> Result<Self, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let path = parent.join(format!(
            ".staging-{}-{}-{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        Ok(Self(Some(path)))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or_else(|| Path::new(""))
    }

    /// Disarms cleanup and returns the path.
    fn keep(mut self) -> PathBuf {
        self.0.take().unwrap_or_default()
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}

/// A fetched and validated extension waiting in a staging directory.
struct Staged {
    staging: Staging,
    manifest: PluginManifest,
    entry_src: String,
    url: String,
}

/// Fetches `spec` into a fresh staging directory under `plugins_dir` and validates it:
/// manifest, entry file (no symbolic links on its path), and the reserved built-in
/// names. Nothing outside the staging directory changes.
fn fetch_and_validate(spec: &str, plugins_dir: &Path) -> Result<Staged, String> {
    let url = normalize_repo_spec(spec)?;
    std::fs::create_dir_all(plugins_dir)
        .map_err(|e| format!("create {}: {e}", plugins_dir.display()))?;
    let staging = Staging::new(plugins_dir)?;
    let local = Path::new(&url);
    if local.is_absolute() && is_real_file(local) {
        extract_bundle_to_staging(local, staging.path())?;
    } else if local.is_absolute() && is_real_dir(local) && !local.join(".git").exists() {
        if !is_real_file(&local.join(MANIFEST_FILE)) {
            return Err(format!(
                "{} is neither a git repository nor a directory with {MANIFEST_FILE}",
                local.display()
            ));
        }
        copy_tree(local, staging.path())?;
    } else {
        git_clone(&url, staging.path())?;
    }

    let manifest_path = staging.path().join(MANIFEST_FILE);
    let manifest = parse_plugin_manifest(
        &read_capped(&manifest_path, MAX_MANIFEST_BYTES)
            .map_err(|e| format!("repository has no valid {MANIFEST_FILE}: {e}"))?,
    )?;
    if is_reserved_builtin_name(&manifest.name) {
        return Err(format!(
            "`{}` is the name of a built-in plugin; rename the {} in its {MANIFEST_FILE}",
            manifest.name, manifest.kind
        ));
    }
    let entry_src = read_entry(staging.path(), &manifest.entry)?;
    if manifest.kind == "plugin" {
        let _ = std::fs::remove_dir_all(staging.path().join(".git"));
        sanitize_tree(staging.path())?;
    }
    Ok(Staged {
        staging,
        manifest,
        entry_src,
        url,
    })
}

/// Fetches `spec` (see [`normalize_repo_spec`]; a git repository, or a local directory
/// with a manifest and no `.git`), validates its manifest and entry file, and installs
/// it. Refuses to overwrite an installed extension of the same name and to take a
/// [`RESERVED_BUILTIN_NAMES`] name.
pub fn install_extension_from_git(
    spec: &str,
    plugins_dir: &Path,
    themes_dir: &Path,
) -> Result<InstalledExtension, String> {
    let staged = fetch_and_validate(spec, plugins_dir)?;
    if staged.manifest.kind == "theme" {
        let target = themes_dir.join(format!("{}.mr", staged.manifest.name));
        if std::fs::symlink_metadata(&target).is_ok() {
            return Err(format!(
                "theme `{}` is already installed; remove it first",
                staged.manifest.name
            ));
        }
        write_theme(&staged.manifest, &staged.entry_src, &staged.url, themes_dir)
    } else {
        install_plugin(staged, plugins_dir)
    }
}

/// Replaces installed plugin or theme `name` with a fresh fetch of `spec`.
///
/// The replacement is fetched and fully validated in a staging directory first; it
/// must declare the same `name` and `kind`. Only then is the old plugin directory moved
/// to a hidden backup, the new one moved into place, and the backup deleted (or moved
/// back if the swap fails). Themes are replaced with atomic renames. A failed fetch or
/// a broken manifest leaves the working install untouched.
pub fn update_extension_from_git(
    name: &str,
    spec: &str,
    plugins_dir: &Path,
    themes_dir: &Path,
) -> Result<InstalledExtension, String> {
    validate_name(name)?;
    if is_reserved_builtin_name(name) {
        return Err(format!("`{name}` is built in and updates with Zeile"));
    }
    let plugin_dir = plugins_dir.join(name);
    let theme_file = themes_dir.join(format!("{name}.mr"));
    let installed_kind = if is_real_dir(&plugin_dir) {
        "plugin"
    } else if is_real_file(&theme_file) {
        "theme"
    } else {
        return Err(format!(
            "no installed plugin or theme named `{name}`; install it first"
        ));
    };
    let staged = fetch_and_validate(spec, plugins_dir)?;
    if staged.manifest.name != name {
        return Err(format!(
            "`{spec}` provides `{}`, not `{name}`",
            staged.manifest.name
        ));
    }
    if staged.manifest.kind != installed_kind {
        return Err(format!(
            "`{spec}` provides a {}, but `{name}` is installed as a {installed_kind}",
            staged.manifest.kind
        ));
    }
    if installed_kind == "theme" {
        return write_theme(&staged.manifest, &staged.entry_src, &staged.url, themes_dir);
    }

    swap_plugin(staged, plugins_dir)
}

fn swap_plugin(staged: Staged, plugins_dir: &Path) -> Result<InstalledExtension, String> {
    let plugin_dir = plugins_dir.join(&staged.manifest.name);
    let Staged {
        mut staging,
        manifest,
        url,
        ..
    } = staged;
    write_source(staging.path(), &url)?;
    let backup = Staging::new(plugins_dir)?;
    std::fs::rename(&plugin_dir, backup.path())
        .map_err(|e| format!("move aside {}: {e}", plugin_dir.display()))?;
    if let Err(e) = std::fs::rename(staging.path(), &plugin_dir) {
        return match std::fs::rename(backup.path(), &plugin_dir) {
            Ok(()) => Err(format!("install into {}: {e}", plugin_dir.display())),
            Err(back) => {
                // Keep the backup on disk rather than lose the old install.
                let kept = backup.keep();
                Err(format!(
                    "install into {}: {e}; restoring the previous version also failed \
                     ({back}), it is kept at {}",
                    plugin_dir.display(),
                    kept.display()
                ))
            }
        };
    }
    staging.0 = None;
    // `backup` removes the old version on drop.
    drop(backup);
    Ok(from_manifest(manifest, url, &plugin_dir))
}

/// Copies regular files and directories from `src` into the new directory `dst`,
/// skipping symbolic links and special files and enforcing the install size limits.
fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf(), 0usize)];
    let (mut files, mut bytes) = (0usize, 0u64);
    let too_large = || {
        format!(
            "directory is too large (limit {MAX_INSTALL_FILES} files, {} MiB)",
            MAX_INSTALL_BYTES / (1024 * 1024)
        )
    };
    while let Some((from, to, depth)) = stack.pop() {
        if depth > 16 {
            return Err("directory nests too deeply".to_owned());
        }
        std::fs::create_dir(&to).map_err(|e| format!("create {}: {e}", to.display()))?;
        let rd = std::fs::read_dir(&from).map_err(|e| format!("{}: {e}", from.display()))?;
        for entry in rd {
            let entry = entry.map_err(|e| format!("{}: {e}", from.display()))?;
            let ft = entry.file_type().map_err(|e| e.to_string())?;
            let (src_path, dst_path) = (entry.path(), to.join(entry.file_name()));
            if ft.is_dir() {
                stack.push((src_path, dst_path, depth + 1));
            } else if ft.is_file() {
                files += 1;
                bytes += entry.metadata().map_or(0, |m| m.len());
                if files > MAX_INSTALL_FILES || bytes > MAX_INSTALL_BYTES {
                    return Err(too_large());
                }
                copy_regular_file(&src_path, &dst_path, MAX_INSTALL_BYTES)?;
            }
            // Symbolic links and special files are left behind.
        }
    }
    Ok(())
}

/// Copies at most `max` bytes of the regular file `from`, refusing anything that
/// turned into a symbolic link or special file since it was listed.
fn copy_regular_file(from: &Path, to: &Path, max: u64) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(from).map_err(|e| format!("{}: {e}", from.display()))?;
    if !meta.is_file() {
        return Ok(());
    }
    let mut input = std::fs::File::open(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|e| format!("create {}: {e}", to.display()))?;
    let copied = std::io::copy(&mut (&mut input).take(max + 1), &mut output)
        .map_err(|e| format!("copy {}: {e}", from.display()))?;
    if copied > max {
        return Err(format!("{} is larger than {max} bytes", from.display()));
    }
    Ok(())
}

/// Reads the entry file, refusing symbolic links anywhere on its path.
fn read_entry(root: &Path, entry: &str) -> Result<String, String> {
    let mut path = root.to_path_buf();
    for part in Path::new(entry).components() {
        path.push(part);
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|_| format!("entry `{entry}` does not exist in the repository"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("entry `{entry}` goes through a symbolic link"));
        }
    }
    read_capped(&path, MAX_ENTRY_BYTES)
}

fn write_source(dir: &Path, url: &str) -> Result<(), String> {
    std::fs::write(dir.join(SOURCE_FILE), format!("{url}\n"))
        .map_err(|e| format!("write source: {e}"))
}

fn install_plugin(staged: Staged, plugins_dir: &Path) -> Result<InstalledExtension, String> {
    let Staged {
        mut staging,
        manifest,
        url,
        ..
    } = staged;
    let target = plugins_dir.join(&manifest.name);
    if std::fs::symlink_metadata(&target).is_ok() {
        return Err(format!(
            "plugin `{}` is already installed; remove it first",
            manifest.name
        ));
    }
    write_source(staging.path(), &url)?;
    std::fs::rename(staging.path(), &target)
        .map_err(|e| format!("install into {}: {e}", target.display()))?;
    staging.0 = None;
    Ok(from_manifest(manifest, url, &target))
}

/// Writes `path` by renaming a hidden temporary file over it, so readers see the old
/// or the new contents, never a partial file.
fn write_atomic(path: &Path, contents: &str) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    std::fs::write(&tmp, contents).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("install {}: {e}", path.display())
    })
}

/// Writes (or atomically replaces) theme `manifest.name` and its manifest and source
/// records.
fn write_theme(
    manifest: &PluginManifest,
    source: &str,
    url: &str,
    themes_dir: &Path,
) -> Result<InstalledExtension, String> {
    let target = themes_dir.join(format!("{}.mr", manifest.name));
    let meta_dir = themes_dir.join(THEME_MANIFEST_DIR);
    std::fs::create_dir_all(&meta_dir)
        .map_err(|e| format!("create {}: {e}", meta_dir.display()))?;
    let manifest_toml = toml::to_string(manifest).map_err(|e| e.to_string())?;
    // The theme file goes last: until it lands, the old theme stays complete.
    write_atomic(
        &meta_dir.join(format!("{}.toml", manifest.name)),
        &manifest_toml,
    )?;
    write_atomic(
        &meta_dir.join(format!("{}.source", manifest.name)),
        &format!("{url}\n"),
    )?;
    write_atomic(&target, source)?;
    let mut ext = from_manifest(manifest.clone(), url.to_owned(), themes_dir);
    ext.path = target.display().to_string();
    Ok(ext)
}

/// Deletes symbolic links and enforces size limits in a fresh checkout.
fn sanitize_tree(root: &Path) -> Result<(), String> {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let (mut files, mut bytes) = (0usize, 0u64);
    while let Some((dir, depth)) = stack.pop() {
        if depth > 16 {
            return Err("repository nests directories too deeply".to_owned());
        }
        let rd = std::fs::read_dir(&dir).map_err(|e| e.to_string())?;
        for entry in rd.filter_map(Result::ok) {
            let path = entry.path();
            let ft = entry.file_type().map_err(|e| e.to_string())?;
            if ft.is_symlink() {
                std::fs::remove_file(&path).map_err(|e| e.to_string())?;
            } else if ft.is_dir() {
                stack.push((path, depth + 1));
            } else if ft.is_file() {
                files += 1;
                bytes += entry.metadata().map_or(0, |m| m.len());
                if files > MAX_INSTALL_FILES || bytes > MAX_INSTALL_BYTES {
                    return Err(format!(
                        "repository is too large (limit {MAX_INSTALL_FILES} files, {} MiB)",
                        MAX_INSTALL_BYTES / (1024 * 1024)
                    ));
                }
            } else {
                std::fs::remove_file(&path).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn git_clone(url: &str, dest: &Path) -> Result<(), String> {
    let mut child = Command::new("git")
        .args([
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "core.hooksPath=/dev/null",
            "clone",
            "--depth",
            "1",
            "--quiet",
            "--no-recurse-submodules",
            "--",
            url,
        ])
        .arg(dest)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let reader = child.stderr.take().map(|mut err| {
        std::thread::spawn(move || {
            let mut buf = String::new();
            let _ = err.by_ref().take(64 * 1024).read_to_string(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + CLONE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let stderr = reader.and_then(|h| h.join().ok()).unwrap_or_default();
    match status {
        Some(s) if s.success() => Ok(()),
        Some(_) => Err(format!("git clone failed: {}", stderr.trim())),
        None => Err(format!(
            "git clone timed out after {}s",
            CLONE_TIMEOUT.as_secs()
        )),
    }
}

/// Removes plugin and/or theme `name`. Returns what was removed, e.g.
/// `"removed plugin `x`"`.
pub fn remove_extension(
    name: &str,
    plugins_dir: &Path,
    themes_dir: &Path,
) -> Result<String, String> {
    validate_name(name)?;
    let mut removed: Vec<&str> = Vec::new();
    let remove_path = |p: &Path| -> Result<bool, String> {
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(p).map(|()| true),
            Ok(_) => std::fs::remove_file(p).map(|()| true),
            Err(_) => Ok(false),
        }
        .map_err(|e| format!("remove {}: {e}", p.display()))
    };
    let dir_removed = remove_path(&plugins_dir.join(name))?;
    let loose_removed = remove_path(&plugins_dir.join(format!("{name}.mr")))?;
    if dir_removed || loose_removed {
        removed.push("plugin");
    }
    if remove_path(&themes_dir.join(format!("{name}.mr")))? {
        removed.push("theme");
        let meta = themes_dir.join(THEME_MANIFEST_DIR);
        remove_path(&meta.join(format!("{name}.toml")))?;
        remove_path(&meta.join(format!("{name}.source")))?;
    }
    if removed.is_empty() {
        return Err(format!("no installed plugin or theme named `{name}`"));
    }
    Ok(format!("removed {} `{name}`", removed.join(" and ")))
}

fn title_case(name: &str) -> String {
    name.split(['_', '-'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn write_new_files(target_dir: &Path, files: &[(String, String)]) -> Result<Vec<PathBuf>, String> {
    for (rel, _) in files {
        let p = target_dir.join(rel);
        if std::fs::symlink_metadata(&p).is_ok() {
            return Err(format!("{} already exists", p.display()));
        }
    }
    let mut written = Vec::new();
    for (rel, body) in files {
        let p = target_dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        std::fs::write(&p, body).map_err(|e| format!("write {}: {e}", p.display()))?;
        written.push(p);
    }
    Ok(written)
}

/// Writes a new plugin project into `target_dir`: `zeile-plugin.toml`,
/// `src/<name>.mr` (the `init`/`update`/`view` ABI with Morrow `test` blocks), and
/// `README.md`. Refuses to overwrite existing files.
pub fn scaffold_plugin_project(target_dir: &Path, name: &str) -> Result<Vec<PathBuf>, String> {
    validate_name(name)?;
    if is_reserved_builtin_name(name) {
        return Err(format!(
            "Choose a different name. Zeile already has a built-in tool named `{name}`."
        ));
    }
    if name.contains('-') {
        return Err(format!(
            "plugin name `{name}` may only use a-z, 0-9, and `_`"
        ));
    }
    let title = title_case(name);
    let manifest = format!(
        "name = \"{name}\"\nkind = \"plugin\"\nversion = \"0.1.0\"\nentry = \"src/{name}.mr\"\n\
         description = \"{title}: a Zeile plugin\"\nauthor = \"\"\nrepository = \"\"\n"
    );
    let source = PLUGIN_TEMPLATE
        .replace("{{name}}", name)
        .replace("{{title}}", &title);
    let readme = format!(
        "# {title}\n\nA [Zeile](https://zeile.nheer.com/) plugin written in Morrow.\n\n\
         ## Develop\n\nEdit `src/{name}.mr`. The plugin exports `init`, `update` and `view`. \
         Run these commands from this directory to check the plugin and run its tests.\n\n\
         ```sh\nzeile plugin check src/{name}.mr\nzeile plugin test src/{name}.mr\n```\n\n\
         The tests use mocks for editor calls. In Zeile, open the Morrow tab in the Inspector to check unsaved edits.\n\n\
         ## Install\n\nRun `zeile plugin install .` here or `zeile plugin install <owner>/<repo>` from a published repository. \
         Then add `\"{name}\"` to `plugins` in `config.mr`.\n"
    );
    write_new_files(
        target_dir,
        &[
            (MANIFEST_FILE.to_owned(), manifest),
            (format!("src/{name}.mr"), source),
            ("README.md".to_owned(), readme),
        ],
    )
}

/// Writes a new theme project into `target_dir`: `zeile-plugin.toml`, `<name>.mr` (a
/// pure `pub fn theme() -> editor.ThemeDef` with Morrow `test` blocks), and
/// `README.md`. Refuses to overwrite existing files.
pub fn scaffold_theme_project(target_dir: &Path, name: &str) -> Result<Vec<PathBuf>, String> {
    validate_name(name)?;
    if is_reserved_builtin_name(name) {
        return Err(format!(
            "Choose a different name. Zeile already has a built-in tool named `{name}`."
        ));
    }
    let title = title_case(name);
    let manifest = format!(
        "name = \"{name}\"\nkind = \"theme\"\nversion = \"0.1.0\"\nentry = \"{name}.mr\"\n\
         description = \"{title}: a Zeile theme\"\nauthor = \"\"\nrepository = \"\"\n"
    );
    let source = THEME_TEMPLATE
        .replace("{{name}}", name)
        .replace("{{title}}", &title);
    let readme = format!(
        "# {title}\n\nA [Zeile](https://github.com/niklas-heer/zeile) theme.\n\n\
         ## Install\n\nThemes install with the plugin installer:\n\n\
         ```sh\nzeile plugin install <owner>/<repo>\n```\n\n\
         Before publishing, install straight from this directory with \
         `zeile plugin install ./path/to/{name}`.\n\n\
         Then set `theme: \"{name}\"` in `config.mr`.\n\n\
         ## Develop\n\nEdit the colors in `{name}.mr`. `theme()` must stay pure: it builds an \
         `editor.ThemeDef` and calls no `editor.*` function. Every color is a `#RRGGBB` string.\n"
    );
    write_new_files(
        target_dir,
        &[
            (MANIFEST_FILE.to_owned(), manifest),
            (format!("{name}.mr"), source),
            ("README.md".to_owned(), readme),
        ],
    )
}

/// Plugin scaffold; `{{name}}` and `{{title}}` are substituted.
pub const PLUGIN_TEMPLATE: &str = r#"import editor

/// {{title}}: a Zeile plugin.
///
/// Capabilities: reads the active buffer's path and line count. Zeile asks before a new
/// version gains capabilities, so add `editor.*` calls only when the plugin needs them.

record State {
    clicks: Int,
}

fn default_state() -> State {
    State(clicks: 0)
}

fn encode(st: State) -> editor.StateEnvelope {
    editor.StateEnvelope(version: 1, json: st.to_json())
}

fn decode(env: editor.StateEnvelope) -> State {
    let parsed: Result<State, String> = env.json.parse_json()
    match parsed {
        Ok(st) => st,
        Err(_) => default_state(),
    }
}

pub fn init() -> editor.StateEnvelope {
    encode(default_state())
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let st = decode(state)
    match ev {
        editor.Event::Action(a) => if a.name == "click" { encode(State(clicks: st.clicks + 1)) } else { encode(st) },
        _ => encode(st),
    }
}

fn styled(text: String, face: editor.Face) -> editor.GenLine {
    editor.GenLine(text: text, spans: [editor.Span(start: 0, end: text.byte_len(), face: face)])
}

fn click() -> editor.Action {
    editor.Action(name: "click")
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let st = decode(state)
    let path = editor.buffer_path()
    let file = if path.is_empty() { "no file" } else { path }
    editor.PluginView(
        title: "{{title}}",
        mode_name: "{{name}}",
        lines: [
            styled("{{title}}", editor.Face::Heading),
            editor.GenLine(text: "  File: " + file),
            editor.GenLine(text: "  Lines: " + editor.line_count().to_string()),
            editor.GenLine(text: "  Clicks: " + st.clicks.to_string(), action: Some(click())),
        ],
        keys: ["c": click()],
    )
}

test "init starts with zero clicks" {
    assert_eq(decode(init()).clicks, 0)
}

test "click actions count and other events keep the state" {
    let once = update(init(), editor.Event::Action(click()))
    assert_eq(decode(once).clicks, 1)
    assert_eq(update(once, editor.Event::Key("x")), once)
}

test "view shows the buffer path and line count" {
    mock editor.buffer_path = || "src/lib.rs"
    mock editor.line_count = || 42
    let v = view(init())
    assert_eq(v.title, "{{title}}")
    assert_eq(v.lines[1].text, "  File: src/lib.rs")
    assert_eq(v.lines[2].text, "  Lines: 42")
    assert_eq(v.keys.get("c"), Some(click()))
}
"#;

/// Theme scaffold; `{{name}}` and `{{title}}` are substituted.
pub const THEME_TEMPLATE: &str = r##"import editor

/// {{title}}: a Zeile theme.
///
/// `theme()` must stay pure: it builds a value and never calls an `editor.*` function.
/// Every color is a `#RRGGBB` string, and any field left out keeps Zeile's default.
/// Install it with `zeile plugin install <owner>/<repo>` (or a local directory path);
/// themes and plugins share one installer.

pub fn theme() -> editor.ThemeDef {
    editor.ThemeDef(
        name: "{{name}}",
        is_light: false,
        bg: "#14161b",
        bg_elevated: "#1c1f26",
        bg_panel: "#171a20",
        bg_selection: "#2b3445",
        border: "#2a2f3a",
        fg: "#e4e7ee",
        fg_muted: "#8b93a3",
        accent: "#7cc4ff",
        caret: "#ffd479",
        green: "#9bd88f",
        yellow: "#ffd479",
        red: "#ff7a85",
        blue: "#7cc4ff",
        purple: "#c9a2ff",
        cyan: "#7fe0d6",
        orange: "#ffad66",
    )
}

/// Whether `color` is a `#RRGGBB` hex string.
fn is_hex_color(color: String) -> Bool {
    if !color.starts_with("#") || color.byte_len() != 7 {
        return false
    }
    let digits = "0123456789abcdefABCDEF"
    for i in [1, 2, 3, 4, 5, 6] {
        let ok = match color.slice(i, i + 1) {
            Some(c) => digits.contains(c),
            None => false,
        }
        if !ok {
            return false
        }
    }
    true
}

test "the theme is named {{name}}" {
    assert_eq(theme().name, "{{name}}")
}

test "every color is a hex color" {
    let t = theme()
    let colors = [
        t.bg, t.bg_elevated, t.bg_panel, t.bg_selection, t.border, t.fg, t.fg_muted,
        t.accent, t.caret, t.green, t.yellow, t.red, t.blue, t.purple, t.cyan, t.orange,
    ]
    for c in colors {
        assert(is_hex_color(c))
    }
}
"##;

// ---------------------------------------------------------------------------------------
// Portable plugin bundles & local catalog discovery
// ---------------------------------------------------------------------------------------

/// One file stored inside a [`PluginBundle`].
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct BundleFile {
    /// Relative POSIX path inside the project (for example `"src/task_board.mr"`).
    pub path: String,
    /// Unencoded raw byte length.
    pub size: u64,
    /// Lowercase hex SHA-256 digest of the raw file bytes.
    pub sha256: String,
    /// `"utf8"` for valid NUL-free UTF-8 text, or `"base64"` for binary files.
    pub encoding: String,
    pub content: String,
}

/// A portable, self-contained, integrity-checked plugin or theme bundle.
///
/// The `capabilities` and `capability_summary` fields are informational previews recorded
/// at pack time. Zeile never trusts them for approval: when an installed plugin is loaded,
/// the host re-analyzes its Morrow source and asks the user directly.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PluginBundle {
    pub format: String,
    pub format_version: u32,
    pub zeile_version: String,
    pub manifest: PluginManifest,
    pub entry_sha256: String,
    pub bundle_sha256: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub capability_summary: Vec<String>,
    pub files: Vec<BundleFile>,
}

/// Options supplied by the caller when packing a project into a bundle.
#[derive(Debug, Clone, Default)]
pub struct PackOptions {
    /// Sorted reachable `editor.*` externs computed from the Morrow entry file (preview only).
    pub capabilities: Vec<String>,
    /// Plain-English capability group lines computed from the Morrow entry file (preview only).
    pub capability_summary: Vec<String>,
    /// Overwrite an existing output file.
    pub overwrite: bool,
}

/// Result of [`pack_extension`].
#[derive(Debug, Clone)]
pub struct PackedBundle {
    pub path: PathBuf,
    pub bundle: PluginBundle,
    pub raw_bytes: u64,
    pub bundle_bytes: u64,
}

/// Whether a discovered catalog item is a source project directory or a portable bundle.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum CatalogEntryFormat {
    Project,
    Bundle,
}

impl CatalogEntryFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Bundle => "bundle",
        }
    }
}

/// One local or shareable plugin/theme discovered by [`discover_local_catalog`].
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub name: String,
    pub kind: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub repository: String,
    pub entry: String,
    pub format: CatalogEntryFormat,
    pub path: PathBuf,
    pub entry_sha256: String,
    pub bundle_sha256: Option<String>,
    pub capabilities: Vec<String>,
    pub file_count: usize,
}

/// A non-fatal problem encountered while scanning a catalog root.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct CatalogWarning {
    pub path: PathBuf,
    pub message: String,
}

/// Result of scanning local paths for shareable projects and bundles.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogScanResult {
    pub entries: Vec<CatalogEntry>,
    pub warnings: Vec<CatalogWarning>,
    pub truncated: bool,
}

/// Whether `name` ends with [`BUNDLE_EXTENSION`].
#[must_use]
pub fn is_bundle_file_name(name: &str) -> bool {
    name.ends_with(BUNDLE_EXTENSION)
}

/// Default output filename for a packed bundle: `<name>-<version>.zeile-bundle.json`.
#[must_use]
pub fn default_bundle_filename(manifest: &PluginManifest) -> String {
    let version: String = manifest
        .version
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let version = if version.is_empty() {
        "0.0.0"
    } else {
        version.as_str()
    };
    format!("{}-{version}{BUNDLE_EXTENSION}", manifest.name)
}

/// Validates a project directory and reads its manifest and entry `.mr` source.
pub fn inspect_project_source(project_dir: &Path) -> Result<(PluginManifest, String), String> {
    if !is_real_dir(project_dir) {
        return Err(format!(
            "{} is not a local directory",
            project_dir.display()
        ));
    }
    let manifest_path = project_dir.join(MANIFEST_FILE);
    let manifest = parse_plugin_manifest(
        &read_capped(&manifest_path, MAX_MANIFEST_BYTES)
            .map_err(|e| format!("project has no valid {MANIFEST_FILE}: {e}"))?,
    )?;
    if is_reserved_builtin_name(&manifest.name) {
        return Err(format!(
            "`{}` is the name of a built-in plugin; rename the {} in its {MANIFEST_FILE}",
            manifest.name, manifest.kind
        ));
    }
    if contains_url_credentials(&manifest.repository) {
        return Err(format!(
            "refusing to pack `{MANIFEST_FILE}`: secret detected (URL with embedded credentials in repository)"
        ));
    }
    let entry_src = read_entry(project_dir, &manifest.entry)?;
    Ok((manifest, entry_src))
}

/// Packs a local plugin or theme project directory into a portable, integrity-checked
/// bundle at `output_path`.
///
/// Enforces manifest validity, reserved built-in names, size/file/depth limits, no
/// symbolic links, and no secrets (neither secret filenames nor embedded keys/tokens).
/// Output is deterministic: packing the same project yields the same bytes and digest.
pub fn pack_extension(
    project_dir: &Path,
    output_path: &Path,
    options: &PackOptions,
) -> Result<PackedBundle, String> {
    let (manifest, entry_src) = inspect_project_source(project_dir)?;
    if !options.overwrite && std::fs::symlink_metadata(output_path).is_ok() {
        return Err(format!(
            "{} already exists; pass --force to overwrite it",
            output_path.display()
        ));
    }
    let canonical_root = std::fs::canonicalize(project_dir)
        .map_err(|e| format!("{}: {e}", project_dir.display()))?;
    let skip_output = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .and_then(|p| std::fs::canonicalize(p).ok())
        .and_then(|parent| output_path.file_name().map(|name| parent.join(name)));

    let mut collected = Vec::new();
    let mut raw_bytes = 0u64;
    collect_pack_files(
        &canonical_root,
        &canonical_root,
        skip_output.as_deref(),
        0,
        &mut collected,
        &mut raw_bytes,
    )?;
    collected.sort_by(|a, b| a.path.cmp(&b.path));

    let entry_sha256 = sha256_hex(entry_src.as_bytes());
    let mut capabilities = options.capabilities.clone();
    capabilities.sort();
    capabilities.dedup();

    let mut bundle = PluginBundle {
        format: BUNDLE_FORMAT.to_owned(),
        format_version: BUNDLE_FORMAT_VERSION,
        zeile_version: env!("CARGO_PKG_VERSION").to_owned(),
        manifest,
        entry_sha256,
        bundle_sha256: String::new(),
        capabilities,
        capability_summary: options.capability_summary.clone(),
        files: collected,
    };
    bundle.bundle_sha256 = compute_bundle_sha256(&bundle);
    verify_bundle(&bundle)?;

    let mut json =
        serde_json::to_string_pretty(&bundle).map_err(|e| format!("serialize bundle: {e}"))?;
    json.push('\n');
    if json.len() as u64 > MAX_BUNDLE_BYTES {
        return Err(format!(
            "packed bundle is larger than {} MiB",
            MAX_BUNDLE_BYTES / (1024 * 1024)
        ));
    }
    if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    write_atomic_unique(output_path, &json)?;
    Ok(PackedBundle {
        path: output_path.to_path_buf(),
        bundle_bytes: json.len() as u64,
        raw_bytes,
        bundle,
    })
}

/// Reads a portable bundle file from disk and verifies its schema, manifest consistency,
/// file integrity, secret hygiene, and overall `bundle_sha256`.
pub fn read_and_verify_bundle(path: &Path) -> Result<PluginBundle, String> {
    let raw = read_capped(path, MAX_BUNDLE_BYTES)
        .map_err(|e| format!("not a valid Zeile plugin bundle: {e}"))?;
    parse_and_verify_bundle(&raw)
}

/// Parses and verifies a portable bundle JSON document.
pub fn parse_and_verify_bundle(json_src: &str) -> Result<PluginBundle, String> {
    let bundle: PluginBundle = serde_json::from_str(json_src)
        .map_err(|e| format!("not a valid Zeile plugin bundle: {e}"))?;
    verify_bundle(&bundle)?;
    Ok(bundle)
}

fn verify_bundle(bundle: &PluginBundle) -> Result<Vec<(String, Vec<u8>)>, String> {
    if bundle.format != BUNDLE_FORMAT {
        return Err(format!(
            "unsupported bundle format `{}` (expected `{BUNDLE_FORMAT}`)",
            bundle.format
        ));
    }
    if bundle.format_version != BUNDLE_FORMAT_VERSION {
        return Err(format!(
            "unsupported bundle version {} (expected {BUNDLE_FORMAT_VERSION})",
            bundle.format_version
        ));
    }
    validate_manifest_struct(&bundle.manifest)?;
    if is_reserved_builtin_name(&bundle.manifest.name) {
        return Err(format!(
            "`{}` is the name of a built-in plugin; rename the {} in its {MANIFEST_FILE}",
            bundle.manifest.name, bundle.manifest.kind
        ));
    }
    if contains_url_credentials(&bundle.manifest.repository) {
        return Err(
            "bundle rejected: secret detected (URL with embedded credentials in repository)"
                .to_owned(),
        );
    }
    if bundle.files.is_empty() {
        return Err("bundle contains no files".to_owned());
    }
    if bundle.files.len() > MAX_INSTALL_FILES {
        return Err(format!(
            "bundle is too large (limit {MAX_INSTALL_FILES} files, {} MiB)",
            MAX_INSTALL_BYTES / (1024 * 1024)
        ));
    }

    let mut decoded = Vec::with_capacity(bundle.files.len());
    let mut total_bytes = 0u64;
    let mut prev_path: Option<&str> = None;
    let mut manifest_bytes: Option<Vec<u8>> = None;
    let mut entry_bytes: Option<Vec<u8>> = None;

    for file in &bundle.files {
        validate_bundle_rel_path(&file.path)?;
        if let Some(prev) = prev_path
            && file.path.as_str() <= prev
        {
            return Err(format!(
                "bundle file list must be sorted with unique paths (at `{}`)",
                file.path
            ));
        }
        prev_path = Some(&file.path);
        check_secret_path(&file.path)?;

        let bytes = decode_bundle_file(file)?;
        if bytes.len() as u64 != file.size {
            return Err(format!(
                "integrity mismatch for `{}`: declared {} bytes, got {}",
                file.path,
                file.size,
                bytes.len()
            ));
        }
        total_bytes = total_bytes
            .checked_add(file.size)
            .ok_or_else(|| "bundle size overflow".to_owned())?;
        if total_bytes > MAX_INSTALL_BYTES {
            return Err(format!(
                "bundle is too large (limit {MAX_INSTALL_FILES} files, {} MiB)",
                MAX_INSTALL_BYTES / (1024 * 1024)
            ));
        }
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != file.sha256 {
            return Err(format!(
                "integrity mismatch for `{}`: sha256 does not match",
                file.path
            ));
        }
        if let Ok(text) = std::str::from_utf8(&bytes) {
            check_secret_content(&file.path, text)?;
        }
        if file.path == MANIFEST_FILE {
            manifest_bytes = Some(bytes.clone());
        }
        if file.path == bundle.manifest.entry {
            entry_bytes = Some(bytes.clone());
        }
        decoded.push((file.path.clone(), bytes));
    }

    let raw_manifest =
        manifest_bytes.ok_or_else(|| format!("bundle is missing `{MANIFEST_FILE}`"))?;
    if raw_manifest.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!(
            "`{MANIFEST_FILE}` is larger than {MAX_MANIFEST_BYTES} bytes"
        ));
    }
    let manifest_text = std::str::from_utf8(&raw_manifest)
        .map_err(|_| format!("`{MANIFEST_FILE}` is not UTF-8"))?;
    let parsed_manifest = parse_plugin_manifest(manifest_text)?;
    if parsed_manifest != bundle.manifest {
        return Err(format!(
            "bundle metadata does not match `{MANIFEST_FILE}` inside the bundle"
        ));
    }

    let raw_entry = entry_bytes
        .ok_or_else(|| format!("bundle is missing entry `{}`", bundle.manifest.entry))?;
    if raw_entry.len() as u64 > MAX_ENTRY_BYTES {
        return Err(format!(
            "entry `{}` is larger than {MAX_ENTRY_BYTES} bytes",
            bundle.manifest.entry
        ));
    }
    if std::str::from_utf8(&raw_entry).is_err() {
        return Err(format!("entry `{}` is not UTF-8", bundle.manifest.entry));
    }
    let actual_entry_sha = sha256_hex(&raw_entry);
    if actual_entry_sha != bundle.entry_sha256 {
        return Err("bundle integrity mismatch: entry_sha256 does not match".to_owned());
    }

    let actual_bundle_sha = compute_bundle_sha256(bundle);
    if actual_bundle_sha != bundle.bundle_sha256 {
        return Err("bundle integrity mismatch: bundle_sha256 does not match".to_owned());
    }
    Ok(decoded)
}

fn extract_bundle_to_staging(bundle_path: &Path, staging_dir: &Path) -> Result<(), String> {
    let raw = read_capped(bundle_path, MAX_BUNDLE_BYTES)
        .map_err(|e| format!("not a valid Zeile plugin bundle: {e}"))?;
    let bundle: PluginBundle =
        serde_json::from_str(&raw).map_err(|e| format!("not a valid Zeile plugin bundle: {e}"))?;
    extract_verified(&bundle, staging_dir)
}

fn extract_verified(bundle: &PluginBundle, staging_dir: &Path) -> Result<(), String> {
    let decoded = verify_bundle(bundle)?;
    std::fs::create_dir(staging_dir)
        .map_err(|e| format!("create {}: {e}", staging_dir.display()))?;
    for (rel, bytes) in decoded {
        let dest = staging_dir.join(&rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|e| format!("create {}: {e}", dest.display()))?;
        std::io::Write::write_all(&mut out, &bytes)
            .map_err(|e| format!("write {}: {e}", dest.display()))?;
    }
    Ok(())
}

/// A reviewed registry transaction. Validate and compile every source before
/// installing dependencies. Only the named root may replace an older version.
pub fn install_registry_plan(
    plan: &[&PluginBundle],
    plugins: &Path,
    update: bool,
    validate: impl Fn(&str, &str) -> Result<(), String>,
) -> Result<Vec<InstalledExtension>, String> {
    let root = *plan.last().ok_or("Empty registry plan")?;
    std::fs::create_dir_all(plugins).map_err(|e| e.to_string())?;
    let mut pending = Vec::new();
    for &bundle in plan {
        let manifest = &bundle.manifest;
        let name = &manifest.name;
        if manifest.kind != "plugin" {
            return Err("The registry accepts plugin bundles only".into());
        }
        let staging = Staging::new(plugins)?;
        extract_verified(bundle, staging.path())?;
        let entry_src = read_entry(staging.path(), &manifest.entry)?;
        validate(name, &entry_src)?;
        let url = format!(
            "registry:{name}@{}#{}",
            manifest.version, bundle.bundle_sha256
        );
        let target = plugins.join(name);
        let replace = update && name == &root.manifest.name;
        if plugins
            .join(format!("{name}.mr"))
            .symlink_metadata()
            .is_ok()
        {
            return Err(format!(
                "{name} has a standalone source file. Move it before installing."
            ));
        }
        if target.symlink_metadata().is_ok() {
            if !is_real_dir(&target) {
                return Err(format!("Invalid target for {name}"));
            }
            let old = read_capped(&target.join(SOURCE_FILE), 4096)?;
            let previous = old.trim();
            if !previous.starts_with(&format!("registry:{name}@")) {
                return Err(format!("{name} was installed outside the registry"));
            }
            // Hash all installed files, including untracked extras, before a swap.
            let (origin, fingerprint) =
                previous.split_once(' ').ok_or("Invalid registry receipt")?;
            if fingerprint != registry_fingerprint(&target)? {
                return Err(format!(
                    "{name} has local changes. Keep a copy and remove it before installing."
                ));
            }
            if origin == url {
                continue;
            }
            if !replace {
                return Err(format!("{name} has another version. Update it explicitly."));
            }
            let old_manifest =
                read_manifest(&target.join(MANIFEST_FILE)).ok_or("Missing plugin manifest")?;
            if registry_version(&old_manifest.version)? >= registry_version(&manifest.version)? {
                return Err(format!("Update requires a newer release of {name}"));
            }
        } else if replace {
            return Err(format!("{name} is not installed"));
        }
        let url = format!("{url} {}", registry_fingerprint(staging.path())?);
        pending.push((
            replace,
            Staged {
                staging,
                manifest: manifest.clone(),
                entry_src,
                url,
            },
        ));
    }
    let mut installed = Vec::<InstalledExtension>::new();
    for (replace, staged) in pending {
        let result = if replace {
            swap_plugin(staged, plugins)
        } else {
            install_plugin(staged, plugins)
        };
        match result {
            Ok(ext) => installed.push(ext),
            Err(err) => {
                // A swap can only be the last operation. Earlier steps added
                // new dependencies. Never delete files changed after install.
                for ext in &installed {
                    let path = plugins.join(&ext.name);
                    if let Ok(hash) = registry_fingerprint(&path)
                        && ext.source.ends_with(&format!(" {hash}"))
                    {
                        let _ = std::fs::remove_dir_all(path);
                    }
                }
                return Err(err);
            }
        }
    }
    Ok(installed)
}

/// Registry versions use three numeric components so 1.10 sorts after 1.9.
pub fn registry_version(version: &str) -> Result<[u32; 3], String> {
    let bad = || "Expected a numeric major.minor.patch version".to_owned();
    let mut parts = version.split('.');
    let mut result = [0; 3];
    for n in &mut result {
        let part = parts.next().ok_or_else(bad)?;
        *n = part.parse().map_err(|_| bad())?;
        if part != n.to_string() {
            return Err(bad());
        }
    }
    if parts.next().is_some() {
        return Err(bad());
    }
    Ok(result)
}

fn registry_fingerprint(root: &Path) -> Result<String, String> {
    let mut files = std::collections::BTreeMap::new();
    let mut todo = vec![root.to_path_buf()];
    let mut bytes = 0;
    while let Some(dir) = todo.pop() {
        for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let item = entry.map_err(|e| e.to_string())?;
            let path = item.path();
            let rel = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_str()
                .ok_or("Non-UTF8 file")?;
            if rel == SOURCE_FILE {
                continue;
            }
            let ty = item.file_type().map_err(|e| e.to_string())?;
            if ty.is_dir() {
                todo.push(path.clone());
                files.insert(rel.to_owned(), String::new());
            } else if ty.is_file() {
                let mut data = Vec::new();
                std::fs::File::open(&path)
                    .map_err(|e| e.to_string())?
                    .take(MAX_INSTALL_BYTES + 1)
                    .read_to_end(&mut data)
                    .map_err(|e| e.to_string())?;
                bytes += data.len() as u64;
                files.insert(rel.to_owned(), sha256_hex(&data));
            } else {
                return Err("Unexpected link or special file in plugin".into());
            }
            if files.len() > MAX_INSTALL_FILES * 17 || bytes > MAX_INSTALL_BYTES {
                return Err("Plugin too large".into());
            }
        }
    }
    Ok(sha256_hex(
        &serde_json::to_vec(&files).map_err(|e| e.to_string())?,
    ))
}

fn validate_manifest_struct(m: &PluginManifest) -> Result<(), String> {
    validate_name(&m.name)?;
    match m.kind.as_str() {
        "plugin" if m.name.contains('-') => {
            return Err(format!(
                "plugin name `{}` may only use a-z, 0-9, and `_`",
                m.name
            ));
        }
        "plugin" | "theme" => {}
        other => return Err(format!("unknown kind `{other}` (expected plugin or theme)")),
    }
    validate_entry(&m.entry)
}

fn validate_bundle_rel_path(rel: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("invalid bundle path `{rel}`: {why}"));
    if rel.is_empty() || rel.len() > 255 {
        return bad("must be 1-255 characters");
    }
    if rel.contains('\\')
        || rel.chars().any(char::is_control)
        || rel.contains(':')
        || rel.starts_with('/')
    {
        return bad("must be a relative `/` path");
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.len() > 17 {
        return bad("nests directories too deeply");
    }
    for part in &parts {
        if part.is_empty() || *part == "." || *part == ".." {
            return bad("must stay inside the bundle root");
        }
        if matches!(*part, ".git" | ".hg" | ".svn" | SOURCE_FILE) {
            return bad("contains a reserved metadata path");
        }
    }
    if !Path::new(rel)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return bad("must stay inside the bundle root");
    }
    Ok(())
}

fn is_skipped_pack_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | ".hg" | ".svn" | "target" | "node_modules" | ".zeile"
    ) || name.starts_with(".staging")
}

fn is_skipped_pack_file(name: &str) -> bool {
    matches!(name, ".DS_Store" | "Thumbs.db" | SOURCE_FILE) || is_bundle_file_name(name)
}

fn collect_pack_files(
    root: &Path,
    dir: &Path,
    skip_output: Option<&Path>,
    depth: usize,
    out: &mut Vec<BundleFile>,
    total_bytes: &mut u64,
) -> Result<(), String> {
    if depth > 16 {
        return Err("project nests directories too deeply".to_owned());
    }
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut entries = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("non-UTF-8 file name inside {}", dir.display()))?;
        entries.push((name, entry.path()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path) in entries {
        if skip_output.is_some_and(|skip| skip == path) {
            continue;
        }
        let meta =
            std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let ft = meta.file_type();
        let rel = path
            .strip_prefix(root)
            .map_err(|_| format!("{} escaped project root", path.display()))?;
        let rel_posix = path_to_posix(rel)?;

        if ft.is_dir() {
            if is_skipped_pack_dir(&name) {
                continue;
            }
            check_secret_dir_name(&rel_posix, &name)?;
            collect_pack_files(root, &path, skip_output, depth + 1, out, total_bytes)?;
        } else if ft.is_symlink() {
            if is_skipped_pack_dir(&name) || is_skipped_pack_file(&name) {
                continue;
            }
            return Err(format!(
                "refusing to pack symbolic link `{rel_posix}` (replace with a regular file)"
            ));
        } else if ft.is_file() {
            if is_skipped_pack_file(&name) {
                continue;
            }
            validate_bundle_rel_path(&rel_posix)?;
            check_secret_path(&rel_posix)?;
            if out.len() + 1 > MAX_INSTALL_FILES {
                return Err(format!(
                    "project is too large (limit {MAX_INSTALL_FILES} files, {} MiB)",
                    MAX_INSTALL_BYTES / (1024 * 1024)
                ));
            }
            let remaining = MAX_INSTALL_BYTES.saturating_sub(*total_bytes);
            let raw = read_bytes_capped(&path, remaining)?;
            *total_bytes += raw.len() as u64;
            let (encoding, content) = match std::str::from_utf8(&raw) {
                Ok(text) if !text.contains('\0') => {
                    check_secret_content(&rel_posix, text)?;
                    ("utf8".to_owned(), text.to_owned())
                }
                _ => ("base64".to_owned(), base64_encode(&raw)),
            };
            out.push(BundleFile {
                path: rel_posix,
                size: raw.len() as u64,
                sha256: sha256_hex(&raw),
                encoding,
                content,
            });
        } else {
            return Err(format!("refusing to pack special file `{rel_posix}`"));
        }
    }
    Ok(())
}

fn path_to_posix(rel: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(s) => {
                let s = s
                    .to_str()
                    .ok_or_else(|| format!("non-UTF-8 path `{}`", rel.display()))?;
                parts.push(s);
            }
            _ => return Err(format!("invalid relative path `{}`", rel.display())),
        }
    }
    Ok(parts.join("/"))
}

fn read_bytes_capped(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > max {
        return Err(format!(
            "project is too large (limit {MAX_INSTALL_FILES} files, {} MiB)",
            MAX_INSTALL_BYTES / (1024 * 1024)
        ));
    }
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(max + 1).read_to_end(&mut buf))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if buf.len() as u64 > max {
        return Err(format!(
            "project is too large (limit {MAX_INSTALL_FILES} files, {} MiB)",
            MAX_INSTALL_BYTES / (1024 * 1024)
        ));
    }
    Ok(buf)
}

fn decode_bundle_file(file: &BundleFile) -> Result<Vec<u8>, String> {
    match file.encoding.as_str() {
        "utf8" => Ok(file.content.as_bytes().to_vec()),
        "base64" => base64_decode(&file.content)
            .map_err(|e| format!("invalid base64 in `{}`: {e}", file.path)),
        other => Err(format!(
            "unsupported encoding `{other}` for `{}`",
            file.path
        )),
    }
}

fn compute_bundle_sha256(bundle: &PluginBundle) -> String {
    let mut payload = Vec::new();
    let mut push_field = |label: &str, value: &str| {
        payload.extend_from_slice(label.as_bytes());
        payload.push(b'=');
        payload.extend_from_slice(value.len().to_string().as_bytes());
        payload.push(b':');
        payload.extend_from_slice(value.as_bytes());
        payload.push(b'\n');
    };
    push_field("format", &bundle.format);
    push_field("format_version", &bundle.format_version.to_string());
    push_field("zeile_version", &bundle.zeile_version);
    for line in &bundle.capability_summary {
        push_field("capability_summary", line);
    }
    push_field("name", &bundle.manifest.name);
    push_field("kind", &bundle.manifest.kind);
    push_field("version", &bundle.manifest.version);
    push_field("entry", &bundle.manifest.entry);
    push_field("description", &bundle.manifest.description);
    push_field("author", &bundle.manifest.author);
    push_field("repository", &bundle.manifest.repository);
    push_field("entry_sha256", &bundle.entry_sha256);
    for cap in &bundle.capabilities {
        push_field("cap", cap);
    }
    for file in &bundle.files {
        push_field("file_path", &file.path);
        push_field("file_size", &file.size.to_string());
        push_field("file_sha256", &file.sha256);
    }
    sha256_hex(&payload)
}

fn write_atomic_unique(path: &Path, contents: &str) -> Result<(), String> {
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "bundle".to_owned());
    let n = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let tmp = path.with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()));
    std::fs::write(&tmp, contents).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("write {}: {e}", path.display())
    })
}

/// Refuses a shared text file whose path or contents look like a credential, with the
/// same rules `pack_extension` applies. Errors name the path and secret kind, never the
/// secret itself.
pub fn check_shareable_text(rel_path: &str, text: &str) -> Result<(), String> {
    check_secret_path(rel_path)?;
    check_secret_content(rel_path, text)
}

fn check_secret_dir_name(rel_path: &str, name: &str) -> Result<(), String> {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), ".ssh" | ".aws" | ".gnupg") {
        return Err(format!(
            "refusing to pack `{rel_path}`: secret detected (credential directory)"
        ));
    }
    Ok(())
}

fn check_secret_path(rel_path: &str) -> Result<(), String> {
    let parts: Vec<&str> = rel_path.split('/').collect();
    for dir in parts.iter().take(parts.len().saturating_sub(1)) {
        check_secret_dir_name(rel_path, dir)?;
    }
    let file = parts.last().copied().unwrap_or("");
    let lower = file.to_ascii_lowercase();
    let allowed_env_template = matches!(
        lower.as_str(),
        ".env.example" | ".env.sample" | ".env.template"
    );
    if lower == ".env" || (lower.starts_with(".env.") && !allowed_env_template) {
        return Err(format!(
            "refusing to pack `{rel_path}`: secret detected (environment secret file)"
        ));
    }
    if matches!(
        lower.as_str(),
        "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
            | ".npmrc"
            | ".netrc"
            | ".pypirc"
            | ".htpasswd"
            | "credentials.json"
            | "secrets.json"
            | "secrets.toml"
            | "secrets.yaml"
            | "secrets.yml"
            | "service-account.json"
    ) {
        return Err(format!(
            "refusing to pack `{rel_path}`: secret detected (credential file)"
        ));
    }
    if [".pem", ".key", ".p12", ".pfx", ".jks", ".kdbx"]
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        return Err(format!(
            "refusing to pack `{rel_path}`: secret detected (private key or keystore file)"
        ));
    }
    Ok(())
}

fn check_secret_content(rel_path: &str, text: &str) -> Result<(), String> {
    for line in text.lines() {
        if let Some(kind) = detect_secret_in_line(line) {
            return Err(format!(
                "refusing to pack `{rel_path}`: secret detected ({kind})"
            ));
        }
    }
    Ok(())
}

fn detect_secret_in_line(line: &str) -> Option<&'static str> {
    if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
        return Some("private key block");
    }
    if contains_url_credentials(line) {
        return Some("URL with embedded credentials");
    }
    struct TokenRule {
        prefix: &'static str,
        min_tail: usize,
        label: &'static str,
        char_ok: fn(u8) -> bool,
    }
    const TOKEN_RULES: &[TokenRule] = &[
        TokenRule {
            prefix: "github_pat_",
            min_tail: 20,
            label: "GitHub token",
            char_ok: is_token_ident,
        },
        TokenRule {
            prefix: "ghp_",
            min_tail: 20,
            label: "GitHub token",
            char_ok: is_token_ident,
        },
        TokenRule {
            prefix: "gho_",
            min_tail: 20,
            label: "GitHub token",
            char_ok: is_token_ident,
        },
        TokenRule {
            prefix: "ghu_",
            min_tail: 20,
            label: "GitHub token",
            char_ok: is_token_ident,
        },
        TokenRule {
            prefix: "ghs_",
            min_tail: 20,
            label: "GitHub token",
            char_ok: is_token_ident,
        },
        TokenRule {
            prefix: "ghr_",
            min_tail: 20,
            label: "GitHub token",
            char_ok: is_token_ident,
        },
        TokenRule {
            prefix: "sk-ant-",
            min_tail: 16,
            label: "Anthropic API key",
            char_ok: is_token_dash,
        },
        TokenRule {
            prefix: "sk-proj-",
            min_tail: 16,
            label: "OpenAI API key",
            char_ok: is_token_dash,
        },
        TokenRule {
            prefix: "sk_live_",
            min_tail: 16,
            label: "Stripe live key",
            char_ok: is_token_ident,
        },
        TokenRule {
            prefix: "rk_live_",
            min_tail: 16,
            label: "Stripe live key",
            char_ok: is_token_ident,
        },
        TokenRule {
            prefix: "glpat-",
            min_tail: 16,
            label: "GitLab token",
            char_ok: is_token_dash,
        },
        TokenRule {
            prefix: "xoxb-",
            min_tail: 12,
            label: "Slack token",
            char_ok: is_token_dash,
        },
        TokenRule {
            prefix: "xoxp-",
            min_tail: 12,
            label: "Slack token",
            char_ok: is_token_dash,
        },
        TokenRule {
            prefix: "xoxa-",
            min_tail: 12,
            label: "Slack token",
            char_ok: is_token_dash,
        },
        TokenRule {
            prefix: "xoxr-",
            min_tail: 12,
            label: "Slack token",
            char_ok: is_token_dash,
        },
        TokenRule {
            prefix: "xoxs-",
            min_tail: 12,
            label: "Slack token",
            char_ok: is_token_dash,
        },
        TokenRule {
            prefix: "AIza",
            min_tail: 35,
            label: "Google API key",
            char_ok: is_token_dash,
        },
        TokenRule {
            prefix: "AKIA",
            min_tail: 16,
            label: "AWS access key ID",
            char_ok: is_aws_key_char,
        },
    ];
    for rule in TOKEN_RULES {
        if has_prefixed_token(line, rule.prefix, rule.min_tail, rule.char_ok) {
            return Some(rule.label);
        }
    }
    None
}

fn is_token_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_token_dash(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_aws_key_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

fn has_prefixed_token(line: &str, prefix: &str, min_tail: usize, char_ok: fn(u8) -> bool) -> bool {
    let bytes = line.as_bytes();
    let mut start = 0;
    while let Some(rel) = line[start..].find(prefix) {
        let idx = start + rel;
        let boundary_before = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        if boundary_before {
            let tail = &bytes[idx + prefix.len()..];
            let count = tail.iter().take_while(|&&b| char_ok(b)).count();
            let boundary_after =
                prefix != "AKIA" || tail.get(count).is_none_or(|b| !b.is_ascii_alphanumeric());
            if count >= min_tail && boundary_after {
                return true;
            }
        }
        start = idx + prefix.len();
    }
    false
}

fn contains_url_credentials(text: &str) -> bool {
    for scheme in ["https://", "http://"] {
        let mut start = 0;
        while let Some(rel) = text[start..].find(scheme) {
            let after = &text[start + rel + scheme.len()..];
            let authority_end = after
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')')
                })
                .unwrap_or(after.len());
            let authority = &after[..authority_end];
            if let Some((userinfo, host)) = authority.split_once('@')
                && !host.is_empty()
                && let Some((user, pass)) = userinfo.split_once(':')
                && !user.is_empty()
                && !pass.is_empty()
            {
                return true;
            }
            start += rel + scheme.len();
        }
    }
    false
}

/// Scans local `roots` for valid Zeile plugin/theme project directories (with
/// `zeile-plugin.toml`) and portable bundles (`*.zeile-bundle.json`).
#[must_use]
pub fn discover_local_catalog(roots: &[PathBuf]) -> CatalogScanResult {
    let mut result = CatalogScanResult::default();
    let mut visited_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut seen_entries: BTreeSet<(CatalogEntryFormat, PathBuf)> = BTreeSet::new();
    let mut visited_count = 0usize;

    for root in roots {
        if result.entries.len() >= MAX_CATALOG_ENTRIES || visited_count >= MAX_CATALOG_VISITED {
            result.truncated = true;
            break;
        }
        let Ok(canonical) = std::fs::canonicalize(root) else {
            continue;
        };
        if is_real_file(&canonical) {
            inspect_catalog_bundle(&canonical, &mut seen_entries, &mut result);
        } else if is_real_dir(&canonical) {
            scan_catalog_dir(
                &canonical,
                0,
                &mut visited_dirs,
                &mut seen_entries,
                &mut visited_count,
                &mut result,
            );
        }
    }

    result.entries.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.format.cmp(&b.format))
            .then_with(|| a.path.cmp(&b.path))
    });
    result
}

fn is_skipped_catalog_dir(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "target" | "node_modules" | "build" | "scratch")
}

fn scan_catalog_dir(
    dir: &Path,
    depth: usize,
    visited_dirs: &mut BTreeSet<PathBuf>,
    seen_entries: &mut BTreeSet<(CatalogEntryFormat, PathBuf)>,
    visited_count: &mut usize,
    result: &mut CatalogScanResult,
) {
    if !visited_dirs.insert(dir.to_path_buf()) {
        return;
    }
    if result.entries.len() >= MAX_CATALOG_ENTRIES || *visited_count >= MAX_CATALOG_VISITED {
        result.truncated = true;
        return;
    }

    if is_real_file(&dir.join(MANIFEST_FILE)) {
        inspect_catalog_project(dir, seen_entries, result);
        return;
    }
    if depth >= MAX_CATALOG_DEPTH {
        return;
    }

    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<(String, PathBuf, bool, bool)> = Vec::new();
    for item in rd.filter_map(Result::ok) {
        *visited_count += 1;
        if *visited_count > MAX_CATALOG_VISITED {
            result.truncated = true;
            break;
        }
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        let Ok(ft) = item.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        children.push((name, item.path(), ft.is_dir(), ft.is_file()));
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path, is_dir, is_file) in children {
        if result.entries.len() >= MAX_CATALOG_ENTRIES {
            result.truncated = true;
            break;
        }
        if is_file && is_bundle_file_name(&name) {
            inspect_catalog_bundle(&path, seen_entries, result);
        } else if is_dir && !is_skipped_catalog_dir(&name) {
            scan_catalog_dir(
                &path,
                depth + 1,
                visited_dirs,
                seen_entries,
                visited_count,
                result,
            );
        }
    }
}

fn inspect_catalog_project(
    dir: &Path,
    seen: &mut BTreeSet<(CatalogEntryFormat, PathBuf)>,
    result: &mut CatalogScanResult,
) {
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !seen.insert((CatalogEntryFormat::Project, canonical.clone())) {
        return;
    }
    match inspect_project_source(&canonical) {
        Ok((manifest, entry_src)) => {
            result.entries.push(CatalogEntry {
                name: manifest.name,
                kind: manifest.kind,
                version: manifest.version,
                description: manifest.description,
                author: manifest.author,
                repository: manifest.repository,
                entry: manifest.entry,
                format: CatalogEntryFormat::Project,
                path: canonical,
                entry_sha256: sha256_hex(entry_src.as_bytes()),
                bundle_sha256: None,
                capabilities: Vec::new(),
                file_count: 0,
            });
        }
        Err(message) => {
            result.warnings.push(CatalogWarning {
                path: canonical,
                message,
            });
        }
    }
}

fn inspect_catalog_bundle(
    path: &Path,
    seen: &mut BTreeSet<(CatalogEntryFormat, PathBuf)>,
    result: &mut CatalogScanResult,
) {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !seen.insert((CatalogEntryFormat::Bundle, canonical.clone())) {
        return;
    }
    match read_and_verify_bundle(&canonical) {
        Ok(bundle) => {
            result.entries.push(CatalogEntry {
                name: bundle.manifest.name,
                kind: bundle.manifest.kind,
                version: bundle.manifest.version,
                description: bundle.manifest.description,
                author: bundle.manifest.author,
                repository: bundle.manifest.repository,
                entry: bundle.manifest.entry,
                format: CatalogEntryFormat::Bundle,
                path: canonical,
                entry_sha256: bundle.entry_sha256,
                bundle_sha256: Some(bundle.bundle_sha256),
                capabilities: bundle.capabilities,
                file_count: bundle.files.len(),
            });
        }
        Err(message) => {
            result.warnings.push(CatalogWarning {
                path: canonical,
                message,
            });
        }
    }
}

/// FIPS 180-4 SHA-256 as lowercase 64-character hex.
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn base64_encode(input: &[u8]) -> String {
    STANDARD.encode(input)
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    STANDARD.decode(input).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn manifest_validation() {
        let m = parse_plugin_manifest("name = \"word_count\"\nversion = \"1.2.0\"").unwrap();
        assert_eq!(m.kind, "plugin");
        assert_eq!(m.entry, "src/word_count.mr");
        assert_eq!(m.version, "1.2.0");
        let t = parse_plugin_manifest("name = \"dusk-mode\"\nkind = \"theme\"").unwrap();
        assert_eq!(t.entry, "dusk-mode.mr");

        for bad in [
            "kind = \"plugin\"",
            "name = \"Caps\"",
            "name = \"\"",
            "name = \"has space\"",
            "name = \"dash-plugin\"",
            "name = \"x\"\nkind = \"library\"",
            "name = \"x\"\nentry = \"../escape.mr\"",
            "name = \"x\"\nentry = \"/etc/x.mr\"",
            "name = \"x\"\nentry = \"src/x.rs\"",
            "name = \"x\"\nentry = \"src\\\\x.mr\"",
            "name = \"x\"\nentry = \"a/./b/../x.mr\"",
            "not toml =",
        ] {
            assert!(parse_plugin_manifest(bad).is_err(), "accepted: {bad}");
        }
        let long = format!("name = \"{}\"", "a".repeat(65));
        assert!(parse_plugin_manifest(&long).is_err());
    }

    #[test]
    fn repo_spec_normalization() {
        assert_eq!(
            normalize_repo_spec("ada/zeile-word-count").unwrap(),
            "https://github.com/ada/zeile-word-count.git"
        );
        assert_eq!(
            normalize_repo_spec(" ada/theme.git ").unwrap(),
            "https://github.com/ada/theme.git"
        );
        assert_eq!(
            normalize_repo_spec("https://codeberg.org/ada/x").unwrap(),
            "https://codeberg.org/ada/x"
        );
        let dir = TempDir::new("spec");
        let local = normalize_repo_spec(&dir.path().display().to_string()).unwrap();
        assert!(Path::new(&local).is_absolute());
    }

    #[test]
    fn repo_spec_rejects_injection() {
        for bad in [
            "--upload-pack=touch /tmp/pwned",
            "--upload-pack=x",
            "-c",
            "ext::sh -c touch% /tmp/pwned",
            "ext::sh",
            "fd::3",
            "http://example.com/a/b",
            "ssh://host/a",
            "file:///etc",
            "a/b/c",
            "owner/-repo",
            "../definitely-missing-dir-for-zeile",
            "",
            "owner/repo\nmore",
        ] {
            assert!(normalize_repo_spec(bad).is_err(), "accepted: {bad:?}");
        }
    }

    #[test]
    fn scaffolds_refuse_to_overwrite() {
        let dir = TempDir::new("scaffold");
        let files = scaffold_plugin_project(dir.path(), "word_count").unwrap();
        assert_eq!(files.len(), 3);
        let src = std::fs::read_to_string(dir.path().join("src/word_count.mr")).unwrap();
        assert!(src.contains("pub fn view(state: editor.StateEnvelope) -> editor.PluginView"));
        assert!(src.contains("mode_name: \"word_count\""));
        assert!(src.contains("test \""));
        assert!(!src.contains("{{"));
        let manifest = parse_plugin_manifest(&std::fs::read_to_string(&files[0]).unwrap()).unwrap();
        assert_eq!(manifest.entry, "src/word_count.mr");
        assert!(scaffold_plugin_project(dir.path(), "word_count").is_err());
        assert!(scaffold_plugin_project(dir.path(), "bad-name").is_err());

        let tdir = TempDir::new("scaffold-theme");
        scaffold_theme_project(tdir.path(), "dusk-mode").unwrap();
        let src = std::fs::read_to_string(tdir.path().join("dusk-mode.mr")).unwrap();
        assert!(src.contains("pub fn theme() -> editor.ThemeDef"));
        assert!(src.contains("name: \"dusk-mode\""));
        assert!(!src.contains("{{"));
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    fn make_repo(root: &Path) {
        git(root, &["init", "-q"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "init"]);
    }

    fn has_git() -> bool {
        Command::new("git").arg("--version").output().is_ok()
    }

    /// The canonical form an install records for a local source (macOS temp dirs live
    /// behind the `/var` -> `/private/var` symlink).
    fn canonical(path: impl AsRef<Path>) -> String {
        std::fs::canonicalize(path).unwrap().display().to_string()
    }

    #[test]
    fn install_list_remove_round_trip() {
        if !has_git() {
            return;
        }
        let work = TempDir::new("install");
        let plugins = work.path().join("plugins");
        let themes = work.path().join("themes");

        let plugin_repo = work.path().join("src-plugin");
        scaffold_plugin_project(&plugin_repo, "word_count").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", plugin_repo.join("leak")).unwrap();
        make_repo(&plugin_repo);

        let theme_repo = work.path().join("src-theme");
        scaffold_theme_project(&theme_repo, "dusk-mode").unwrap();
        make_repo(&theme_repo);

        let spec = plugin_repo.display().to_string();
        let p = install_extension_from_git(&spec, &plugins, &themes).unwrap();
        assert_eq!((p.name.as_str(), p.kind.as_str()), ("word_count", "plugin"));
        assert!(Path::new(&p.path).is_file());
        assert!(!plugins.join("word_count/.git").exists());
        assert!(std::fs::symlink_metadata(plugins.join("word_count/leak")).is_err());
        assert_eq!(
            installed_plugin_entry(&plugins, "word_count").as_deref(),
            Some(Path::new(&p.path))
        );
        assert!(install_extension_from_git(&spec, &plugins, &themes).is_err());

        let t = install_extension_from_git(&theme_repo.display().to_string(), &plugins, &themes)
            .unwrap();
        assert_eq!(t.kind, "theme");
        assert_eq!(Path::new(&t.path), themes.join("dusk-mode.mr"));

        std::fs::write(themes.join("handmade.mr"), "import editor\n").unwrap();
        let list = list_installed_extensions(
            Some(&plugins),
            Some(&themes),
            &[("outline", "plugin"), ("darkula", "theme")],
        );
        let names: Vec<(&str, &str, &str, bool)> = list
            .iter()
            .map(|e| {
                (
                    e.name.as_str(),
                    e.kind.as_str(),
                    e.source.as_str(),
                    e.builtin,
                )
            })
            .collect();
        assert_eq!(
            names,
            [
                ("outline", "plugin", "builtin", true),
                ("darkula", "theme", "builtin", true),
                ("word_count", "plugin", canonical(&spec).as_str(), false),
                ("dusk-mode", "theme", canonical(&theme_repo).as_str(), false),
                ("handmade", "theme", "local", false),
            ]
        );
        assert_eq!(list[2].version, "0.1.0");
        // No staging leftovers.
        assert!(
            std::fs::read_dir(&plugins)
                .unwrap()
                .filter_map(Result::ok)
                .all(|e| !e.file_name().to_string_lossy().starts_with(".staging"))
        );

        assert_eq!(
            remove_extension("word_count", &plugins, &themes).unwrap(),
            "removed plugin `word_count`"
        );
        assert_eq!(
            remove_extension("dusk-mode", &plugins, &themes).unwrap(),
            "removed theme `dusk-mode`"
        );
        assert!(remove_extension("dusk-mode", &plugins, &themes).is_err());
        assert!(remove_extension("../x", &plugins, &themes).is_err());
        let left = list_installed_extensions(Some(&plugins), Some(&themes), &[]);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].name, "handmade");
    }

    #[test]
    fn install_rejects_bad_repositories_and_cleans_up() {
        if !has_git() {
            return;
        }
        let work = TempDir::new("install-bad");
        let plugins = work.path().join("plugins");
        let themes = work.path().join("themes");

        let no_manifest = work.path().join("no-manifest");
        std::fs::create_dir_all(&no_manifest).unwrap();
        std::fs::write(no_manifest.join("x.mr"), "import editor\n").unwrap();
        make_repo(&no_manifest);
        let err = install_extension_from_git(&no_manifest.display().to_string(), &plugins, &themes)
            .unwrap_err();
        assert!(err.contains(MANIFEST_FILE), "{err}");

        #[cfg(unix)]
        {
            let linked = work.path().join("linked-entry");
            std::fs::create_dir_all(&linked).unwrap();
            std::fs::write(
                linked.join(MANIFEST_FILE),
                "name = \"sneaky\"\nentry = \"sneaky.mr\"\n",
            )
            .unwrap();
            std::os::unix::fs::symlink("/etc/hostname", linked.join("sneaky.mr")).unwrap();
            make_repo(&linked);
            let err = install_extension_from_git(&linked.display().to_string(), &plugins, &themes)
                .unwrap_err();
            assert!(err.contains("symbolic link"), "{err}");
        }

        assert!(install_extension_from_git("--upload-pack=x", &plugins, &themes).is_err());

        let reserved = work.path().join("reserved");
        std::fs::create_dir_all(&reserved).unwrap();
        std::fs::write(reserved.join(MANIFEST_FILE), "name = \"outline\"\n").unwrap();
        std::fs::create_dir_all(reserved.join("src")).unwrap();
        std::fs::write(reserved.join("src/outline.mr"), "import editor\n").unwrap();
        make_repo(&reserved);
        let err = install_extension_from_git(&reserved.display().to_string(), &plugins, &themes)
            .unwrap_err();
        assert!(err.contains("built-in"), "{err}");

        let leftovers = std::fs::read_dir(&plugins)
            .map(|rd| rd.filter_map(Result::ok).count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "failed installs leave nothing behind");
    }

    #[test]
    fn reserved_names_cover_every_builtin() {
        for name in RESERVED_BUILTIN_NAMES {
            assert!(validate_name(name).is_ok(), "{name}");
            assert!(is_reserved_builtin_name(name));
        }
        assert!(!is_reserved_builtin_name("word_count"));
        // Local installs check names too, without git.
        let work = TempDir::new("reserved-local");
        let src = work.path().join("wrapped");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join(MANIFEST_FILE),
            "name = \"wrapped\"\nkind = \"theme\"\n",
        )
        .unwrap();
        std::fs::write(src.join("wrapped.mr"), "import editor\n").unwrap();
        let err = install_extension_from_git(
            &src.display().to_string(),
            &work.path().join("plugins"),
            &work.path().join("themes"),
        )
        .unwrap_err();
        assert!(err.contains("built-in"), "{err}");
        assert!(!work.path().join("themes/wrapped.mr").exists());
    }

    fn no_staging_leftovers(dir: &Path) -> bool {
        std::fs::read_dir(dir).map_or(true, |rd| {
            rd.filter_map(Result::ok)
                .all(|e| !e.file_name().to_string_lossy().starts_with(".staging"))
        })
    }

    #[test]
    fn installs_a_scaffolded_local_directory_without_git() {
        let work = TempDir::new("install-local");
        let plugins = work.path().join("plugins");
        let themes = work.path().join("themes");

        let src = work.path().join("word-count");
        scaffold_plugin_project(&src, "word_count").unwrap();
        std::fs::write(src.join("notes.txt"), "kept\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/passwd", src.join("leak")).unwrap();
            std::os::unix::fs::symlink("/etc", src.join("src/etc")).unwrap();
        }
        let spec = src.display().to_string();
        let p = install_extension_from_git(&spec, &plugins, &themes).unwrap();
        assert_eq!((p.name.as_str(), p.kind.as_str()), ("word_count", "plugin"));
        let entry = installed_plugin_entry(&plugins, "word_count").unwrap();
        assert_eq!(
            std::fs::read_to_string(&entry).unwrap(),
            std::fs::read_to_string(src.join("src/word_count.mr")).unwrap()
        );
        assert!(plugins.join("word_count/notes.txt").is_file());
        assert!(std::fs::symlink_metadata(plugins.join("word_count/leak")).is_err());
        assert!(std::fs::symlink_metadata(plugins.join("word_count/src/etc")).is_err());
        let canonical = std::fs::canonicalize(&src).unwrap().display().to_string();
        assert_eq!(p.source, canonical);
        assert!(
            src.join(MANIFEST_FILE).is_file(),
            "the source is left alone"
        );

        let tsrc = work.path().join("dusk");
        scaffold_theme_project(&tsrc, "dusk").unwrap();
        let t = install_extension_from_git(&tsrc.display().to_string(), &plugins, &themes).unwrap();
        assert_eq!(Path::new(&t.path), themes.join("dusk.mr"));
        let readme = std::fs::read_to_string(tsrc.join("README.md")).unwrap();
        assert!(readme.contains("zeile plugin install"), "{readme}");
        assert!(!readme.contains("zeile theme install"));

        let empty = work.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let err = install_extension_from_git(&empty.display().to_string(), &plugins, &themes)
            .unwrap_err();
        assert!(err.contains(MANIFEST_FILE), "{err}");
        assert!(no_staging_leftovers(&plugins));
    }

    #[test]
    fn update_swaps_in_a_valid_version_and_keeps_the_old_one_otherwise() {
        let work = TempDir::new("update");
        let plugins = work.path().join("plugins");
        let themes = work.path().join("themes");
        let src = work.path().join("src-plugin");
        scaffold_plugin_project(&src, "word_count").unwrap();
        let spec = src.display().to_string();
        install_extension_from_git(&spec, &plugins, &themes).unwrap();
        let entry = plugins.join("word_count/src/word_count.mr");
        let v1 = std::fs::read_to_string(&entry).unwrap();

        // A failed fetch (a missing repository) keeps the working install.
        let missing = work.path().join("gone").display().to_string();
        assert!(update_extension_from_git("word_count", &missing, &plugins, &themes).is_err());
        assert!(
            update_extension_from_git(
                "word_count",
                "https://127.0.0.1:1/nobody/nothing",
                &plugins,
                &themes
            )
            .is_err()
        );
        assert_eq!(std::fs::read_to_string(&entry).unwrap(), v1);

        // A broken manifest keeps it too.
        std::fs::write(src.join(MANIFEST_FILE), "name = \"Bad Name\"\n").unwrap();
        assert!(update_extension_from_git("word_count", &spec, &plugins, &themes).is_err());
        assert_eq!(std::fs::read_to_string(&entry).unwrap(), v1);

        // A repository for another name is refused.
        let other = work.path().join("other");
        scaffold_plugin_project(&other, "other_thing").unwrap();
        let err = update_extension_from_git(
            "word_count",
            &other.display().to_string(),
            &plugins,
            &themes,
        )
        .unwrap_err();
        assert!(err.contains("other_thing"), "{err}");

        // A missing entry file is refused.
        std::fs::write(
            src.join(MANIFEST_FILE),
            "name = \"word_count\"\nversion = \"0.2.0\"\nentry = \"src/missing.mr\"\n",
        )
        .unwrap();
        assert!(update_extension_from_git("word_count", &spec, &plugins, &themes).is_err());
        assert_eq!(std::fs::read_to_string(&entry).unwrap(), v1);

        // A valid new version replaces the old one completely.
        std::fs::write(
            src.join(MANIFEST_FILE),
            "name = \"word_count\"\nversion = \"0.2.0\"\n",
        )
        .unwrap();
        std::fs::write(src.join("src/word_count.mr"), "import editor\n// v2\n").unwrap();
        std::fs::write(plugins.join("word_count/stale.txt"), "old").unwrap();
        let updated = update_extension_from_git("word_count", &spec, &plugins, &themes).unwrap();
        assert_eq!(updated.version, "0.2.0");
        assert!(std::fs::read_to_string(&entry).unwrap().contains("// v2"));
        assert!(!plugins.join("word_count/stale.txt").exists());
        let listed = list_installed_extensions(Some(&plugins), Some(&themes), &[]);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].version, "0.2.0");
        assert!(
            std::fs::read_dir(&plugins)
                .unwrap()
                .filter_map(Result::ok)
                .all(|e| !e.file_name().to_string_lossy().starts_with('.')),
            "no staging or backup directories remain"
        );

        // Themes update in place; plugins and themes cannot swap kinds.
        let tsrc = work.path().join("dusk");
        scaffold_theme_project(&tsrc, "dusk").unwrap();
        let tspec = tsrc.display().to_string();
        install_extension_from_git(&tspec, &plugins, &themes).unwrap();
        let theme_src = std::fs::read_to_string(tsrc.join("dusk.mr")).unwrap();
        std::fs::write(
            tsrc.join("dusk.mr"),
            theme_src.replace("#14161b", "#000000"),
        )
        .unwrap();
        std::fs::write(
            tsrc.join(MANIFEST_FILE),
            "name = \"dusk\"\nkind = \"theme\"\nversion = \"0.3.0\"\n",
        )
        .unwrap();
        let t = update_extension_from_git("dusk", &tspec, &plugins, &themes).unwrap();
        assert_eq!(t.version, "0.3.0");
        assert!(
            std::fs::read_to_string(themes.join("dusk.mr"))
                .unwrap()
                .contains("#000000")
        );
        let err = update_extension_from_git("word_count", &tspec, &plugins, &themes).unwrap_err();
        assert!(err.contains("dusk"), "{err}");

        assert!(update_extension_from_git("not_installed", &spec, &plugins, &themes).is_err());
        assert!(update_extension_from_git("outline", &spec, &plugins, &themes).is_err());
        assert!(no_staging_leftovers(&plugins));
    }

    #[test]
    fn update_from_a_git_repository_whose_new_clone_fails() {
        if !has_git() {
            return;
        }
        let work = TempDir::new("update-git");
        let plugins = work.path().join("plugins");
        let themes = work.path().join("themes");
        let repo = work.path().join("repo");
        scaffold_plugin_project(&repo, "word_count").unwrap();
        make_repo(&repo);
        let spec = repo.display().to_string();
        install_extension_from_git(&spec, &plugins, &themes).unwrap();
        let entry = plugins.join("word_count/src/word_count.mr");
        let v1 = std::fs::read_to_string(&entry).unwrap();

        // Corrupt the repository so `git clone` fails.
        std::fs::remove_dir_all(repo.join(".git/objects")).unwrap();
        std::fs::create_dir_all(repo.join(".git/objects")).unwrap();
        let err = update_extension_from_git("word_count", &spec, &plugins, &themes).unwrap_err();
        assert!(err.contains("git clone failed"), "{err}");
        assert_eq!(std::fs::read_to_string(&entry).unwrap(), v1);
        assert!(no_staging_leftovers(&plugins));
    }

    #[test]
    fn sha256_and_base64_match_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        for sample in [
            &b""[..],
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0, 1, 255, 128],
        ] {
            let enc = base64_encode(sample);
            assert_eq!(base64_decode(&enc).unwrap(), sample);
        }
        assert!(base64_decode("abc").is_err());
        assert!(base64_decode("ab=c").is_err());
        assert!(base64_decode("!!!!").is_err());
    }

    #[test]
    fn pack_and_install_bundle_round_trip_for_plugin_and_theme() {
        let work = TempDir::new("bundle-roundtrip");
        let plugins = work.path().join("plugins");
        let themes = work.path().join("themes");

        let src = work.path().join("word_count");
        scaffold_plugin_project(&src, "word_count").unwrap();
        let binary_bytes = vec![0x00, 0x89, 0x50, 0x4e, 0x47, 0xff];
        std::fs::create_dir_all(src.join("assets")).unwrap();
        std::fs::write(src.join("assets/icon.bin"), &binary_bytes).unwrap();
        // VCS and editor junk should be skipped cleanly.
        std::fs::create_dir_all(src.join(".git")).unwrap();
        std::fs::write(src.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(src.join(".DS_Store"), "junk").unwrap();

        let bundle_a = work.path().join("dist/a.zeile-bundle.json");
        let bundle_b = work.path().join("dist/b.zeile-bundle.json");
        let opts = PackOptions {
            capabilities: vec![
                "editor.line_count".to_owned(),
                "editor.buffer_path".to_owned(),
            ],
            capability_summary: vec!["Read the open file".to_owned()],
            overwrite: false,
        };
        let packed_a = pack_extension(&src, &bundle_a, &opts).unwrap();
        let packed_b = pack_extension(&src, &bundle_b, &opts).unwrap();
        assert_eq!(
            std::fs::read_to_string(&bundle_a).unwrap(),
            std::fs::read_to_string(&bundle_b).unwrap(),
            "packing the same project twice must be deterministic"
        );
        assert_eq!(packed_a.bundle.bundle_sha256, packed_b.bundle.bundle_sha256);
        assert_eq!(
            packed_a.bundle.capabilities,
            vec!["editor.buffer_path", "editor.line_count"]
        );
        assert!(
            packed_a
                .bundle
                .files
                .iter()
                .all(|f| !f.path.starts_with(".git") && f.path != ".DS_Store")
        );
        assert!(
            packed_a
                .bundle
                .files
                .iter()
                .any(|f| f.path == "assets/icon.bin" && f.encoding == "base64")
        );

        // Refuses overwrite without overwrite: true.
        assert!(pack_extension(&src, &bundle_a, &opts).is_err());
        let mut overwrite_opts = opts.clone();
        overwrite_opts.overwrite = true;
        pack_extension(&src, &bundle_a, &overwrite_opts).unwrap();

        // Install via the existing plugin install path.
        let installed =
            install_extension_from_git(&bundle_a.display().to_string(), &plugins, &themes).unwrap();
        assert_eq!(installed.name, "word_count");
        assert_eq!(installed.kind, "plugin");
        assert_eq!(installed.version, "0.1.0");
        assert_eq!(
            std::fs::read(plugins.join("word_count/assets/icon.bin")).unwrap(),
            binary_bytes
        );
        assert!(installed_plugin_entry(&plugins, "word_count").is_some());
        assert!(no_staging_leftovers(&plugins));

        // Update via a newer bundle version.
        std::fs::write(
            src.join(MANIFEST_FILE),
            "name = \"word_count\"\nkind = \"plugin\"\nversion = \"0.2.0\"\nentry = \"src/word_count.mr\"\n",
        )
        .unwrap();
        let bundle_v2 = work.path().join("dist/word_count-0.2.0.zeile-bundle.json");
        pack_extension(&src, &bundle_v2, &opts).unwrap();
        let updated = update_extension_from_git(
            "word_count",
            &bundle_v2.display().to_string(),
            &plugins,
            &themes,
        )
        .unwrap();
        assert_eq!(updated.version, "0.2.0");

        // Theme project pack and install round-trip.
        let theme_src = work.path().join("dusk-mode");
        scaffold_theme_project(&theme_src, "dusk-mode").unwrap();
        let theme_bundle = work.path().join("dist/dusk-mode-0.1.0.zeile-bundle.json");
        pack_extension(&theme_src, &theme_bundle, &PackOptions::default()).unwrap();
        let theme_ext =
            install_extension_from_git(&theme_bundle.display().to_string(), &plugins, &themes)
                .unwrap();
        assert_eq!(theme_ext.name, "dusk-mode");
        assert_eq!(theme_ext.kind, "theme");
        assert_eq!(Path::new(&theme_ext.path), themes.join("dusk-mode.mr"));
    }

    #[test]
    fn pack_rejects_secrets_symlinks_and_reserved_names() {
        let work = TempDir::new("pack-secrets");
        let out = work.path().join("out.zeile-bundle.json");
        let opts = PackOptions {
            overwrite: true,
            ..PackOptions::default()
        };

        // .env.example is allowed, .env is refused.
        let src = work.path().join("clean_plugin");
        scaffold_plugin_project(&src, "clean_plugin").unwrap();
        std::fs::write(src.join(".env.example"), "API_URL=https://example.com\n").unwrap();
        pack_extension(&src, &out, &opts).unwrap();

        std::fs::write(src.join(".env"), "SECRET=value\n").unwrap();
        let err = pack_extension(&src, &out, &opts).unwrap_err();
        assert!(err.contains("secret detected"), "{err}");
        assert!(!err.contains("SECRET=value"), "must not echo secret: {err}");
        std::fs::remove_file(src.join(".env")).unwrap();

        // Embedded token in source file is refused without leaking the token.
        let fake_gh = format!("ghp_{}", "a".repeat(36));
        std::fs::write(src.join("notes.txt"), format!("token = \"{fake_gh}\"\n")).unwrap();
        let err = pack_extension(&src, &out, &opts).unwrap_err();
        assert!(err.contains("GitHub token"), "{err}");
        assert!(!err.contains(&fake_gh), "must not echo secret: {err}");
        std::fs::remove_file(src.join("notes.txt")).unwrap();

        // Embedded private key block is refused.
        std::fs::write(
            src.join("notes.txt"),
            "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----\n",
        )
        .unwrap();
        let err = pack_extension(&src, &out, &opts).unwrap_err();
        assert!(err.contains("private key"), "{err}");
        std::fs::remove_file(src.join("notes.txt")).unwrap();

        // Embedded URL credentials in manifest.repository are refused.
        let original_manifest = std::fs::read_to_string(src.join(MANIFEST_FILE)).unwrap();
        std::fs::write(
            src.join(MANIFEST_FILE),
            original_manifest.replace(
                "repository = \"\"",
                "repository = \"https://alice:topsecret@github.com/alice/repo\"",
            ),
        )
        .unwrap();
        let err = pack_extension(&src, &out, &opts).unwrap_err();
        assert!(err.contains("embedded credentials"), "{err}");
        assert!(!err.contains("topsecret"), "{err}");
        std::fs::write(src.join(MANIFEST_FILE), &original_manifest).unwrap();

        // Symlink inside project is refused.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/passwd", src.join("leak.txt")).unwrap();
            let err = pack_extension(&src, &out, &opts).unwrap_err();
            assert!(err.contains("symbolic link"), "{err}");
            std::fs::remove_file(src.join("leak.txt")).unwrap();
        }
    }

    #[test]
    fn bundle_verification_rejects_tampering_and_path_traversal() {
        let work = TempDir::new("bundle-tamper");
        let plugins = work.path().join("plugins");
        let themes = work.path().join("themes");
        let src = work.path().join("alpha");
        scaffold_plugin_project(&src, "alpha").unwrap();
        let bundle_path = work.path().join("alpha-0.1.0.zeile-bundle.json");
        let packed = pack_extension(&src, &bundle_path, &PackOptions::default()).unwrap();

        // 1. Tampered file contents.
        let mut tampered = packed.bundle.clone();
        tampered.files[0].content.push_str("\n// tampered\n");
        let err = parse_and_verify_bundle(&serde_json::to_string(&tampered).unwrap()).unwrap_err();
        assert!(err.contains("integrity mismatch"), "{err}");

        // 2. Tampered bundle_sha256.
        let mut bad_digest = packed.bundle.clone();
        bad_digest.bundle_sha256 = "0".repeat(64);
        let err =
            parse_and_verify_bundle(&serde_json::to_string(&bad_digest).unwrap()).unwrap_err();
        assert!(err.contains("bundle_sha256"), "{err}");

        // 3. Manifest mismatch against zeile-plugin.toml inside files.
        let mut mismatch = packed.bundle.clone();
        mismatch.manifest.version = "9.9.9".to_owned();
        mismatch.bundle_sha256 = compute_bundle_sha256(&mismatch);
        let err = parse_and_verify_bundle(&serde_json::to_string(&mismatch).unwrap()).unwrap_err();
        assert!(err.contains(MANIFEST_FILE), "{err}");

        // 4. Path traversal attempt.
        let mut traversal = packed.bundle.clone();
        traversal.files.push(BundleFile {
            path: "../escape.txt".to_owned(),
            size: 2,
            sha256: sha256_hex(b"hi"),
            encoding: "utf8".to_owned(),
            content: "hi".to_owned(),
        });
        let err = parse_and_verify_bundle(&serde_json::to_string(&traversal).unwrap()).unwrap_err();
        assert!(
            err.contains("invalid bundle path") || err.contains("sorted"),
            "{err}"
        );

        // 5. Installing a tampered bundle fails cleanly without leaving staging dirs.
        let bad_path = work.path().join("bad.zeile-bundle.json");
        std::fs::write(&bad_path, serde_json::to_string(&bad_digest).unwrap()).unwrap();
        assert!(
            install_extension_from_git(&bad_path.display().to_string(), &plugins, &themes).is_err()
        );
        assert!(no_staging_leftovers(&plugins));
    }

    #[test]
    fn discover_local_catalog_finds_projects_and_bundles_and_reports_warnings() {
        let work = TempDir::new("catalog-scan");
        let alpha = work.path().join("examples/alpha");
        scaffold_plugin_project(&alpha, "alpha").unwrap();
        let beta = work.path().join("themes/beta-dark");
        scaffold_theme_project(&beta, "beta-dark").unwrap();

        let bundle_path = work.path().join("dist/alpha-0.1.0.zeile-bundle.json");
        pack_extension(&alpha, &bundle_path, &PackOptions::default()).unwrap();

        // Corrupt bundle produces a warning without aborting discovery.
        std::fs::write(
            work.path().join("dist/broken.zeile-bundle.json"),
            "{not json",
        )
        .unwrap();

        // Duplicate/overlapping roots do not duplicate entries.
        let scan = discover_local_catalog(&[work.path().to_path_buf(), alpha.clone()]);
        assert_eq!(scan.entries.len(), 3, "{scan:?}");
        assert_eq!(scan.warnings.len(), 1, "{scan:?}");
        assert!(
            scan.entries
                .iter()
                .any(|e| e.name == "alpha" && e.format == CatalogEntryFormat::Project)
        );
        assert!(scan.entries.iter().any(|e| e.name == "alpha"
            && e.format == CatalogEntryFormat::Bundle
            && e.bundle_sha256.is_some()));
        assert!(
            scan.entries
                .iter()
                .any(|e| e.name == "beta-dark" && e.kind == "theme")
        );
    }
}
