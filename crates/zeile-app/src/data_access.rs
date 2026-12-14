//! The user's `data-access.toml`: which workspace files and HTTPS addresses each plugin
//! may read through `editor.read_workspace_file` and `editor.fetch_https`.
//!
//! The file lives beside `config.mr`, never in a workspace, so a repository cannot grant
//! itself access. Approving a plugin's capability is not enough: a request must also match
//! an entry the user wrote here for that plugin. A missing file grants nothing.
//!
//! ```toml
//! [plugins.weather]
//! urls = ["https://api.open-meteo.com/v1/forecast", "https://status.example.com/api/"]
//! files = ["data/cities.json", "notes/weather/"]
//! ```
//!
//! An entry ending in `/` covers everything below it; any other entry names one file or
//! one URL path exactly (any query is allowed on an allowed URL path).

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path};

use serde::Deserialize;
use zeile_protocol::HttpsUrl;

/// File name beside `config.mr`.
pub(crate) const DATA_ACCESS_FILE: &str = "data-access.toml";
const MAX_FILE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct Grant {
    files: Vec<String>,
    urls: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DataAccess {
    grants: BTreeMap<String, (Grant, Vec<HttpsUrl>)>,
    /// Problems found while loading; bad entries are skipped, the rest apply.
    pub(crate) warnings: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    plugins: BTreeMap<String, RawGrant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGrant {
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    urls: Vec<String>,
}

impl DataAccess {
    /// `data-access.toml` beside `config_path`; nothing is granted without a config path.
    pub(crate) fn load_beside(config_path: Option<&Path>) -> Self {
        config_path
            .and_then(Path::parent)
            .map(|dir| Self::load(&dir.join(DATA_ACCESS_FILE)))
            .unwrap_or_default()
    }

    fn load(path: &Path) -> Self {
        let failed = |why: &str| Self {
            warnings: vec![format!("{}: {why}; granting nothing", path.display())],
            ..Self::default()
        };
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => return failed(&e.to_string()),
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return failed("not a regular file of at most 64 KiB");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o022 != 0 {
                return failed("writable by group or others");
            }
        }
        match std::fs::read_to_string(path) {
            Ok(src) => Self::parse(&src),
            Err(e) => failed(&e.to_string()),
        }
    }

    pub(crate) fn parse(src: &str) -> Self {
        let raw: RawFile = match toml::from_str(src) {
            Ok(raw) => raw,
            Err(e) => {
                return Self {
                    warnings: vec![format!("{DATA_ACCESS_FILE}: {e}")],
                    ..Self::default()
                };
            }
        };
        let mut out = Self::default();
        for (plugin, raw) in raw.plugins {
            let mut grant = Grant::default();
            let mut urls = Vec::new();
            for file in raw.files {
                match normalize_file_entry(&file) {
                    Some(entry) => grant.files.push(entry),
                    None => out.warnings.push(format!(
                        "{plugin}: file entry `{file}` must be a workspace-relative path without `..`"
                    )),
                }
            }
            for url in raw.urls {
                match HttpsUrl::parse(&url) {
                    Ok(parsed) if parsed.query.is_empty() => {
                        grant.urls.push(parsed.to_url());
                        urls.push(parsed);
                    }
                    Ok(_) => out
                        .warnings
                        .push(format!("{plugin}: URL entry `{url}` must not have a query")),
                    Err(e) => out
                        .warnings
                        .push(format!("{plugin}: URL entry `{url}`: {e}")),
                }
            }
            out.grants.insert(plugin, (grant, urls));
        }
        out
    }

    /// Whether `plugin` may read the normalized workspace-relative `path`.
    pub(crate) fn allows_file(&self, plugin: &str, path: &str) -> bool {
        let Some((grant, _)) = self.grants.get(plugin) else {
            return false;
        };
        let Some(path) = normalize_file_entry(path).filter(|p| !p.ends_with('/')) else {
            return false;
        };
        grant
            .files
            .iter()
            .any(|entry| match entry.strip_suffix('/') {
                Some(dir) => path != dir && Path::new(&path).starts_with(dir),
                None => *entry == path,
            })
    }

    /// Whether `plugin` may fetch `url`.
    pub(crate) fn allows_url(&self, plugin: &str, url: &HttpsUrl) -> bool {
        self.grants
            .get(plugin)
            .is_some_and(|(_, prefixes)| prefixes.iter().any(|p| url.is_under(p)))
    }

    /// Identifies `plugin`'s grant, so a reply is dropped when the user changed it.
    pub(crate) fn fingerprint(&self, plugin: &str) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.grants.get(plugin).map(|(g, _)| g).hash(&mut h);
        h.finish()
    }
}

/// A plain relative path with `/` separators; a trailing `/` (a folder entry) is kept.
fn normalize_file_entry(entry: &str) -> Option<String> {
    let folder = entry.ends_with('/');
    let mut parts = Vec::new();
    for c in Path::new(entry).components() {
        match c {
            Component::Normal(p) => parts.push(p.to_str()?),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut out = parts.join("/");
    if folder {
        out.push('/');
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"
[plugins.weather]
files = ["data/cities.json", "./notes/", "../etc/passwd", "/abs", "."]
urls = ["https://api.example.com/v1/", "https://status.example.com/health", "http://x.com/", "https://q.com/a?b=1"]
"#;

    #[test]
    fn grants_are_per_plugin_and_explicit() {
        let a = DataAccess::parse(SRC);
        assert_eq!(a.warnings.len(), 5, "{:?}", a.warnings);
        assert!(a.allows_file("weather", "data/cities.json"));
        assert!(a.allows_file("weather", "notes/a/b.md"));
        assert!(!a.allows_file("weather", "notes"));
        assert!(!a.allows_file("weather", "data/other.json"));
        assert!(!a.allows_file("weather", "notes/../secret"));
        assert!(!a.allows_file("other", "data/cities.json"));
        let url = |s| HttpsUrl::parse(s).unwrap();
        assert!(a.allows_url("weather", &url("https://api.example.com/v1/now?city=x")));
        assert!(a.allows_url("weather", &url("https://status.example.com/health")));
        assert!(!a.allows_url("weather", &url("https://status.example.com/health/x")));
        assert!(!a.allows_url("weather", &url("https://api.example.com/v2/")));
        assert!(!a.allows_url("other", &url("https://api.example.com/v1/now")));
        assert_ne!(a.fingerprint("weather"), a.fingerprint("other"));
        assert_ne!(
            a.fingerprint("weather"),
            DataAccess::parse("[plugins.weather]\nfiles = [\"data/\"]").fingerprint("weather")
        );
    }

    #[test]
    fn a_broken_or_missing_file_grants_nothing() {
        let bad = DataAccess::parse("[plugins.w]\nfiles = 3");
        assert_eq!(bad.warnings.len(), 1);
        assert!(!bad.allows_file("w", "a"));
        assert_eq!(DataAccess::load_beside(None), DataAccess::default());
        let dir = crate::test_dir("data-access-missing");
        assert_eq!(
            DataAccess::load_beside(Some(&dir.join("config.mr"))),
            DataAccess::default()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
