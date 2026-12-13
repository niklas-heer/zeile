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

/// How long `git clone` may run.
pub const CLONE_TIMEOUT: Duration = Duration::from_secs(120);

/// Names of Zeile's built-in plugins, which no installed plugin or theme may take.
pub const RESERVED_BUILTIN_NAMES: [&str; 15] = [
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
            Ok(p) if p.is_dir() => Ok(p.display().to_string()),
            _ => reject("no such local directory"),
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
    if local.is_absolute() && is_real_dir(local) && !local.join(".git").exists() {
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
}
