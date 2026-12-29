//! Standalone custom theme files: `~/.config/zeile/themes/*.mr`.
//!
//! Each file exports `pub fn theme() -> editor.ThemeDef`. Theme files must be pure like
//! `config.mr`: `morrow::export_reaches(program, "theme")` must be empty, so a theme can
//! never read the buffer or call any other `editor.*` extern. Evaluation runs under
//! [`theme_limits`], far below a plugin's budget, and the result must pass
//! `ThemeDef::validate` (a `[a-z0-9_-]` name, `#RRGGBB` colors and a `style` whose parts and
//! properties exist).
//!
//! Reading is bounded: at most [`MAX_THEME_FILES`] files per directory, each opened once
//! and read through a [`MAX_THEME_FILE_BYTES`] cap. Symbolic links are rejected rather
//! than followed, so a theme directory cannot reach files outside it (or into `/proc`).
//!
//! Loading never stops at the first bad file. [`load_themes_dir`] returns every theme that
//! loaded plus a [`ThemeLoadError`] per file that did not, so the Inspector can show the
//! exact compile error, impurity, trap, or bad color next to the file's path.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use morrow::Limits;
use zeile_protocol::{ThemeDef, eval_theme};

use crate::config::default_config_path;

/// Fuel for one `theme()` evaluation. Building one record costs a few hundred.
pub const THEME_FUEL: u64 = 100_000;

/// Memory for one `theme()` evaluation.
pub const THEME_MEMORY_BYTES: u64 = 2 * 1024 * 1024;

/// Largest theme file read, so a stray huge file in the directory is skipped quickly.
pub const MAX_THEME_FILE_BYTES: u64 = 256 * 1024;

/// Most `*.mr` files loaded from one themes directory; the rest are reported and skipped.
pub const MAX_THEME_FILES: usize = 64;

/// Longest theme name, in characters.
pub const MAX_THEME_NAME_CHARS: usize = zeile_protocol::MAX_THEME_NAME_CHARS;

/// Most directory entries examined when scanning a themes directory, so a directory
/// with a huge number of unrelated files cannot stall startup.
pub const MAX_THEME_DIR_ENTRIES: usize = 4096;

/// The strict limits theme files run under.
pub const fn theme_limits() -> Limits {
    Limits {
        fuel: THEME_FUEL,
        memory_bytes: THEME_MEMORY_BYTES,
        call_depth: 32,
    }
}

/// A theme file that loaded cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedTheme {
    pub path: PathBuf,
    pub theme: ThemeDef,
}

/// A theme file that failed to load, with the rendered reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeLoadError {
    pub path: PathBuf,
    pub message: String,
}

/// Result of loading a theme directory: every good theme and every failure.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeLoadReport {
    /// Loaded themes, ordered by file name.
    pub themes: Vec<LoadedTheme>,
    /// Failed files, ordered by file name.
    pub errors: Vec<ThemeLoadError>,
}

impl ThemeLoadReport {
    /// The loaded theme called `name`.
    pub fn theme(&self, name: &str) -> Option<&ThemeDef> {
        self.themes
            .iter()
            .find(|t| t.theme.name == name)
            .map(|t| &t.theme)
    }

    /// Names of every loaded theme, in file-name order.
    pub fn names(&self) -> Vec<&str> {
        self.themes.iter().map(|t| t.theme.name.as_str()).collect()
    }
}

/// `$XDG_CONFIG_HOME/zeile/themes`, else `$HOME/.config/zeile/themes`.
pub fn default_themes_dir() -> Option<PathBuf> {
    default_config_path().and_then(|p| p.parent().map(|dir| dir.join("themes")))
}

/// Compile `source` against `editor.mr`, require `theme()` to be pure, evaluate it under
/// [`theme_limits`], and validate the result.
pub fn load_theme_source(source: &str) -> Result<ThemeDef, String> {
    eval_theme(source, theme_limits()).map_err(|e| e.to_string())
}

/// Read and load one theme file.
///
/// The path must be a regular file, not a symbolic link. It is opened once and read
/// through a [`MAX_THEME_FILE_BYTES`] cap before any UTF-8 decoding or compilation, and
/// the loaded theme's name must be at most [`MAX_THEME_NAME_CHARS`] characters.
pub fn load_theme_file(path: &Path) -> Result<ThemeDef, String> {
    let source = read_theme_source(path)?;
    let theme = load_theme_source(&source)?;
    let name_chars = theme.name.chars().count();
    if name_chars > MAX_THEME_NAME_CHARS {
        return Err(format!(
            "theme name is {name_chars} characters; names are limited to {MAX_THEME_NAME_CHARS}"
        ));
    }
    Ok(theme)
}

/// Opens `path` once, refusing symlinks and non-files, and reads at most
/// [`MAX_THEME_FILE_BYTES`] of UTF-8.
fn read_theme_source(path: &Path) -> Result<String, String> {
    let link_meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if link_meta.file_type().is_symlink() {
        return Err("theme files may not be symbolic links".to_owned());
    }
    if !link_meta.is_file() {
        return Err("not a regular file".to_owned());
    }
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || !same_inode(&link_meta, &meta) {
        return Err("file changed while it was being opened".to_owned());
    }
    if meta.len() > MAX_THEME_FILE_BYTES {
        return Err(too_large(meta.len()));
    }
    // The file may still grow after `metadata`, so the read itself is capped too.
    let bytes = read_capped(file)?;
    String::from_utf8(bytes).map_err(|e| format!("not valid UTF-8: {e}"))
}

fn too_large(size: u64) -> String {
    format!("file is {size} bytes; theme files are limited to {MAX_THEME_FILE_BYTES}")
}

/// Reads at most `MAX_THEME_FILE_BYTES + 1` bytes and rejects anything over the cap.
fn read_capped(reader: impl Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_THEME_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let read = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if read > MAX_THEME_FILE_BYTES {
        return Err(too_large(read));
    }
    Ok(bytes)
}

/// True when both metadata describe the same file, so the path was not swapped for
/// another (for example a symlink) between the check and the open.
#[cfg(unix)]
fn same_inode(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_inode(_: &std::fs::Metadata, _: &std::fs::Metadata) -> bool {
    true
}

/// Load every `*.mr` file in `dir` (not recursive), in file-name order.
///
/// A missing directory is an empty report, not an error. When two files define the same
/// theme name, the first file wins and the second is reported as an error. Only the first
/// [`MAX_THEME_FILES`] files by name are loaded; the rest are reported as one error on
/// the directory. Symbolic links are reported, never followed.
pub fn load_themes_dir(dir: &Path) -> ThemeLoadReport {
    let mut report = ThemeLoadReport::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return report,
        Err(e) => {
            report.errors.push(ThemeLoadError {
                path: dir.to_owned(),
                message: e.to_string(),
            });
            return report;
        }
    };
    let mut scanned = 0;
    let mut truncated_scan = false;
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        scanned += 1;
        if scanned > MAX_THEME_DIR_ENTRIES {
            truncated_scan = true;
            break;
        }
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "mr") {
            continue;
        }
        // `DirEntry::file_type` does not follow symlinks: keep files and links (links are
        // reported by `load_theme_file`), skip directories and other special files.
        if entry
            .file_type()
            .is_ok_and(|t| t.is_file() || t.is_symlink())
        {
            paths.push(path);
        }
    }
    paths.sort();
    if paths.len() > MAX_THEME_FILES {
        let skipped = paths.len() - MAX_THEME_FILES;
        paths.truncate(MAX_THEME_FILES);
        report.errors.push(ThemeLoadError {
            path: dir.to_owned(),
            message: format!(
                "{skipped} theme file(s) skipped; at most {MAX_THEME_FILES} are loaded per directory"
            ),
        });
    }
    if truncated_scan {
        report.errors.push(ThemeLoadError {
            path: dir.to_owned(),
            message: format!(
                "directory has more than {MAX_THEME_DIR_ENTRIES} entries; the rest were not scanned"
            ),
        });
    }

    let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();
    for path in paths {
        match load_theme_file(&path) {
            Ok(theme) => {
                if let Some(first) = seen.get(&theme.name) {
                    report.errors.push(ThemeLoadError {
                        message: format!(
                            "theme `{}` is already defined by {}",
                            theme.name,
                            first.display()
                        ),
                        path,
                    });
                } else {
                    seen.insert(theme.name.clone(), path.clone());
                    report.themes.push(LoadedTheme { path, theme });
                }
            }
            Err(message) => report.errors.push(ThemeLoadError { path, message }),
        }
    }
    report
}

/// [`load_themes_dir`] on [`default_themes_dir`]; empty when no config directory is known.
pub fn load_default_themes() -> ThemeLoadReport {
    default_themes_dir()
        .map(|dir| load_themes_dir(&dir))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let path = std::env::temp_dir()
                .join(format!("zeile-themes-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn theme_source(name: &str) -> String {
        format!(
            "import editor\npub fn theme() -> editor.ThemeDef {{ editor.ThemeDef(name: \"{name}\") }}\n"
        )
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_theme_files_are_rejected() {
        let dir = TempDir::new("symlink");
        let outside = TempDir::new("symlink-target");
        let target = outside.0.join("real.mr");
        std::fs::write(&target, theme_source("linked")).expect("write target");
        let link = dir.0.join("linked.mr");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        std::os::unix::fs::symlink("/proc/self/environ", dir.0.join("proc.mr")).expect("symlink");

        let error = load_theme_file(&link).unwrap_err();
        assert!(error.contains("symbolic link"), "{error}");

        let report = load_themes_dir(&dir.0);
        assert!(report.themes.is_empty(), "{:?}", report.themes);
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
        assert!(
            report
                .errors
                .iter()
                .all(|e| e.message.contains("symbolic link")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn oversized_theme_files_are_rejected_by_a_bounded_read() {
        let dir = TempDir::new("oversized");
        let path = dir.0.join("big.mr");
        let mut source = theme_source("big");
        let limit = usize::try_from(MAX_THEME_FILE_BYTES).expect("fits");
        source.push_str(&"/".repeat(limit + 1 - source.len()));
        assert_eq!(source.len(), limit + 1);
        std::fs::write(&path, &source).expect("write");
        let error = load_theme_file(&path).unwrap_err();
        assert!(error.contains("limited to"), "{error}");

        // A reader that keeps producing bytes (a file growing after `metadata`) stops
        // one byte past the cap instead of reading everything.
        let endless = std::io::repeat(b'/');
        let error = read_capped(endless).unwrap_err();
        assert!(
            error.contains(&format!("{} bytes", MAX_THEME_FILE_BYTES + 1)),
            "{error}"
        );
        let exact = std::io::repeat(b'/').take(MAX_THEME_FILE_BYTES);
        assert_eq!(read_capped(exact).map(|b| b.len()), Ok(limit));

        std::fs::write(&path, theme_source("small")).expect("write");
        assert_eq!(
            load_theme_file(&path).map(|t| t.name),
            Ok("small".to_owned())
        );
    }

    #[test]
    fn non_utf8_theme_files_are_rejected() {
        let dir = TempDir::new("utf8");
        let path = dir.0.join("bad.mr");
        std::fs::write(&path, [0xff, 0xfe, 0x00]).expect("write");
        let error = load_theme_file(&path).unwrap_err();
        assert!(error.contains("UTF-8"), "{error}");
    }

    #[test]
    fn long_theme_names_are_rejected() {
        let dir = TempDir::new("long-name");
        let path = dir.0.join("long.mr");
        let name = "a".repeat(MAX_THEME_NAME_CHARS + 1);
        std::fs::write(&path, theme_source(&name)).expect("write");
        let error = load_theme_file(&path).unwrap_err();
        assert!(error.contains("names are limited"), "{error}");

        let name = "a".repeat(MAX_THEME_NAME_CHARS);
        std::fs::write(&path, theme_source(&name)).expect("write");
        assert!(load_theme_file(&path).is_ok());
    }

    #[test]
    fn theme_directories_load_at_most_the_file_cap() {
        let dir = TempDir::new("cap");
        let total = MAX_THEME_FILES + 6;
        for i in 0..total {
            std::fs::write(
                dir.0.join(format!("t{i:03}.mr")),
                theme_source(&format!("t{i:03}")),
            )
            .expect("write");
        }
        std::fs::create_dir(dir.0.join("nested.mr")).expect("a directory is not a theme");

        let report = load_themes_dir(&dir.0);
        assert_eq!(report.themes.len(), MAX_THEME_FILES);
        assert_eq!(report.themes[0].theme.name, "t000");
        assert_eq!(
            report.themes.last().map(|t| t.theme.name.as_str()),
            Some("t063"),
            "the first files by name load"
        );
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert_eq!(report.errors[0].path, dir.0);
        assert!(
            report.errors[0].message.contains("6 theme file(s) skipped"),
            "{}",
            report.errors[0].message
        );
    }
}
