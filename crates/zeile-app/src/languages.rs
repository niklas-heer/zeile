//! User language settings from `<zeile config>/languages.toml`.
//!
//! The file maps file extensions to Zeile's built-in parsers and overrides the
//! language server started for a built-in language. It is read only from the user's
//! own config directory, next to `config.mr`: never from a project, a plugin, or any
//! other file Zeile did not get from the user. A server command must be an absolute
//! path to an executable; it runs directly, with no shell and no `PATH` lookup, and
//! [`zeile_services::lsp::verify_server_executable`] checks it again before every
//! start. See `docs/languages.md`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use zeile_core::LanguageId;
use zeile_services::lsp::{MAX_SERVER_ARG_LEN, MAX_SERVER_ARGS};

/// The file name, next to `config.mr`.
pub(crate) const LANGUAGES_FILE: &str = "languages.toml";

/// The largest `languages.toml` Zeile reads.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// Every built-in language, by the name `languages.toml` uses for it.
const LANGUAGES: [LanguageId; 12] = [
    LanguageId::Rust,
    LanguageId::Markdown,
    LanguageId::Org,
    LanguageId::Morrow,
    LanguageId::Json,
    LanguageId::Toml,
    LanguageId::Python,
    LanguageId::JavaScript,
    LanguageId::Bash,
    LanguageId::C,
    LanguageId::Go,
    LanguageId::Plain,
];

/// How the user wants a language's server started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ServerChoice {
    /// Never start a server for this language.
    Disabled,
    /// Start this absolute executable with these arguments.
    Command { command: PathBuf, args: Vec<String> },
}

/// The parsed `languages.toml`. The default is empty: built-in behavior.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LanguageSettings {
    /// Lowercase extension (without the dot) to built-in language.
    extensions: HashMap<String, LanguageId>,
    grammars: HashMap<String, zeile_services::syntax::LineGrammar>,
    servers: HashMap<LanguageId, ServerChoice>,
    /// Problems found while loading; bad entries are skipped, the rest apply.
    pub(crate) warnings: Vec<String>,
}

impl LanguageSettings {
    /// `languages.toml` next to `config_path`. With no config path (isolated runs,
    /// tests, headless renders) or no file, the built-in behavior stays.
    pub(crate) fn load_beside(config_path: Option<&Path>) -> Self {
        config_path
            .and_then(Path::parent)
            .map(|dir| Self::load(&dir.join(LANGUAGES_FILE)))
            .unwrap_or_default()
    }

    /// Reads `path`; a missing file gives the defaults without a warning.
    pub(crate) fn load(path: &Path) -> Self {
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => return Self::failed(path, &e.to_string()),
        };
        if !meta.is_file() {
            return Self::failed(path, "not a regular file");
        }
        if meta.len() > MAX_FILE_BYTES {
            return Self::failed(path, "larger than 64 KiB");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o022 != 0 {
                return Self::failed(path, "writable by group or others; ignored");
            }
        }
        match std::fs::read_to_string(path) {
            Ok(src) => Self::parse(&src),
            Err(e) => Self::failed(path, &e.to_string()),
        }
    }

    fn failed(path: &Path, why: &str) -> Self {
        Self {
            warnings: vec![format!("{}: {why}", path.display())],
            ..Self::default()
        }
    }

    /// Parses the file's text. Unknown keys and invalid entries become warnings.
    pub(crate) fn parse(src: &str) -> Self {
        let mut out = Self::default();
        let table: toml::Table = match src.parse() {
            Ok(t) => t,
            Err(e) => {
                let e: toml::de::Error = e;
                out.warn(format!("{LANGUAGES_FILE}: {}", e.message().trim()));
                return out;
            }
        };
        for (key, value) in &table {
            match key.as_str() {
                "grammars" => {
                    if let Some(entries) = value.as_table() {
                        for (ext, rule) in entries {
                            let Some(key) = normalize_extension(ext) else {
                                out.warn(format!("invalid grammar extension {ext}"));
                                continue;
                            };
                            let Some(tokens) = rule.get("tokens").and_then(|v| v.as_str()) else {
                                out.warn(format!("grammar {ext} needs tokens"));
                                continue;
                            };
                            if out.grammars.len() >= 16
                                || rule.as_table().is_none_or(|t| {
                                    t.iter().any(|(k, v)| {
                                        !matches!(k.as_str(), "tokens" | "symbol") || !v.is_str()
                                    })
                                })
                            {
                                out.warn(format!("invalid grammar {ext} or too many grammars"));
                                continue;
                            }
                            match zeile_services::syntax::LineGrammar::compile(
                                tokens,
                                rule.get("symbol").and_then(|v| v.as_str()),
                            ) {
                                Ok(g) => {
                                    out.grammars.insert(key, g);
                                }
                                Err(e) => out.warn(format!("grammar {ext}: {e}")),
                            }
                        }
                    } else {
                        out.warn("expected [grammars] table".into())
                    }
                }
                "extensions" => match value.as_table() {
                    Some(t) => out.parse_extensions(t),
                    None => out.warn("[extensions] must be a table".to_owned()),
                },
                "servers" => match value.as_table() {
                    Some(t) => out.parse_servers(t),
                    None => out.warn("[servers] must be a table".to_owned()),
                },
                other => out.warn(format!("unknown key `{other}`")),
            }
        }
        out
    }

    pub(crate) fn grammar(&self, path: &Path) -> Option<zeile_services::syntax::LineGrammar> {
        self.grammars
            .get(&normalize_extension(path.extension()?.to_str()?)?)
            .cloned()
    }
    fn warn(&mut self, message: String) {
        self.warnings.push(message);
    }

    fn parse_extensions(&mut self, table: &toml::Table) {
        for (ext, value) in table {
            let Some(name) = value.as_str() else {
                self.warn(format!("extensions.{ext}: expected a language name"));
                continue;
            };
            let Some(language) = language_named(name) else {
                self.warn(format!("extensions.{ext}: unknown language `{name}`"));
                continue;
            };
            let Some(ext) = normalize_extension(ext) else {
                self.warn(format!(
                    "extensions.{ext}: an extension is 1-32 letters, digits, `_`, `-`, or `+`"
                ));
                continue;
            };
            self.extensions.insert(ext, language);
        }
    }

    fn parse_servers(&mut self, table: &toml::Table) {
        for (name, value) in table {
            let Some(language) = language_named(name) else {
                self.warn(format!("servers.{name}: unknown language"));
                continue;
            };
            if language == LanguageId::Plain {
                self.warn(format!("servers.{name}: plain text takes no server"));
                continue;
            }
            match parse_server(value) {
                Ok(choice) => {
                    self.servers.insert(language, choice);
                }
                Err(e) => self.warn(format!("servers.{name}: {e}")),
            }
        }
    }

    /// The language a file at `path` opens with, when an extension mapping names one.
    pub(crate) fn language_for_path(&self, path: &Path) -> Option<LanguageId> {
        if self.extensions.is_empty() {
            return None;
        }
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        self.extensions.get(&ext).copied()
    }

    /// The user's server choice for `language`; `None` keeps the built-in default.
    pub(crate) fn server(&self, language: LanguageId) -> Option<&ServerChoice> {
        self.servers.get(&language)
    }
}

/// A built-in language by its `languages.toml` name: [`LanguageId::name`], or `plain`.
fn language_named(name: &str) -> Option<LanguageId> {
    let name = name.trim().to_ascii_lowercase();
    if name == "plain" {
        return Some(LanguageId::Plain);
    }
    LANGUAGES.into_iter().find(|l| l.name() == name)
}

/// `ext` lowercased without a leading dot, when it is a plain extension.
fn normalize_extension(ext: &str) -> Option<String> {
    let ext = ext.strip_prefix('.').unwrap_or(ext).to_ascii_lowercase();
    let ok = (1..=32).contains(&ext.len())
        && ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'));
    ok.then_some(ext)
}

fn parse_server(value: &toml::Value) -> Result<ServerChoice, String> {
    let table = value
        .as_table()
        .ok_or("expected a table with `command` and `args`, or `enabled = false`")?;
    for key in table.keys() {
        if !matches!(key.as_str(), "command" | "args" | "enabled") {
            return Err(format!("unknown key `{key}`"));
        }
    }
    match table.get("enabled") {
        None => {}
        Some(toml::Value::Boolean(false)) => {
            if table.contains_key("command") || table.contains_key("args") {
                return Err("`enabled = false` takes no command or args".to_owned());
            }
            return Ok(ServerChoice::Disabled);
        }
        Some(toml::Value::Boolean(true)) => {}
        Some(_) => return Err("`enabled` must be true or false".to_owned()),
    }
    let command = table
        .get("command")
        .ok_or("missing `command`")?
        .as_str()
        .ok_or("`command` must be a string")?;
    let command = PathBuf::from(command);
    if !command.is_absolute() {
        return Err(format!(
            "`command` must be an absolute path, not `{}`",
            command.display()
        ));
    }
    let args = match table.get("args") {
        None => Vec::new(),
        Some(v) => {
            let list = v.as_array().ok_or("`args` must be a list of strings")?;
            if list.len() > MAX_SERVER_ARGS {
                return Err(format!("more than {MAX_SERVER_ARGS} `args`"));
            }
            list.iter()
                .map(|a| {
                    a.as_str()
                        .filter(|s| s.len() <= MAX_SERVER_ARG_LEN && !s.contains('\0'))
                        .map(str::to_owned)
                        .ok_or("`args` must be short strings without NUL")
                })
                .collect::<Result<Vec<_>, _>>()?
        }
    };
    Ok(ServerChoice::Command { command, args })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_and_no_config_path_keep_defaults() {
        assert_eq!(
            LanguageSettings::load_beside(None),
            LanguageSettings::default()
        );
        let dir = crate::test_dir("languages-missing");
        let s = LanguageSettings::load_beside(Some(&dir.join("config.mr")));
        assert_eq!(s, LanguageSettings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extensions_map_to_built_in_parsers() {
        let s = LanguageSettings::parse(
            r#"
            [extensions]
            tsx = "javascript"
            ".Jsonl" = "json"
            conf = "plain"
            mdx = "Markdown"
            "#,
        );
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(
            s.language_for_path(Path::new("ui/App.TSX")),
            Some(LanguageId::JavaScript)
        );
        assert_eq!(
            s.language_for_path(Path::new("log.jsonl")),
            Some(LanguageId::Json)
        );
        assert_eq!(
            s.language_for_path(Path::new("x.conf")),
            Some(LanguageId::Plain)
        );
        assert_eq!(
            s.language_for_path(Path::new("a.mdx")),
            Some(LanguageId::Markdown)
        );
        assert_eq!(s.language_for_path(Path::new("main.rs")), None);
        assert_eq!(s.language_for_path(Path::new("Makefile")), None);
    }

    #[test]
    fn grammar_config_is_per_extension() {
        let settings = LanguageSettings::parse(
            "[grammars.log]\ntokens='(?<keyword>INFO)'\n[grammars.bad]\ntokens='(?<wrong>oops)'",
        );
        assert!(settings.grammar(Path::new("x.LOG")).is_some());
        assert_eq!(settings.warnings.len(), 1);
    }
    #[test]
    fn bad_entries_warn_and_the_rest_apply() {
        let s = LanguageSettings::parse(
            r#"
            colour = "red"
            [extensions]
            tsx = "typescript"
            "a.b" = "rust"
            ok = "rust"
            num = 3
            [servers.python]
            command = "pyright-langserver"
            [servers.plain]
            command = "/bin/true"
            [servers.cobol]
            enabled = false
            [servers.go]
            command = "/usr/bin/gopls"
            env = { GOFLAGS = "x" }
            [servers.bash]
            enabled = false
            command = "/bin/sh"
            [servers.rust]
            command = "/opt/ra/rust-analyzer"
            args = ["--log", 1]
            "#,
        );
        assert_eq!(
            s.language_for_path(Path::new("x.ok")),
            Some(LanguageId::Rust)
        );
        assert_eq!(s.extensions.len(), 1);
        assert!(s.servers.is_empty(), "{:?}", s.servers);
        let all = s.warnings.join("\n");
        for needle in [
            "unknown key `colour`",
            "unknown language `typescript`",
            "extensions.a.b",
            "extensions.num",
            "servers.python: `command` must be an absolute path",
            "servers.plain",
            "servers.cobol: unknown language",
            "servers.go: unknown key `env`",
            "servers.bash",
            "servers.rust: `args`",
        ] {
            assert!(all.contains(needle), "missing {needle:?} in:\n{all}");
        }
    }

    #[test]
    fn servers_override_or_disable_by_language() {
        let s = LanguageSettings::parse(
            r#"
            [servers.rust]
            command = "/opt/ra/rust-analyzer"
            [servers.python]
            command = "/home/me/.local/bin/basedpyright-langserver"
            args = ["--stdio"]
            [servers.c]
            enabled = false
            "#,
        );
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(
            s.server(LanguageId::Rust),
            Some(&ServerChoice::Command {
                command: "/opt/ra/rust-analyzer".into(),
                args: Vec::new()
            })
        );
        assert_eq!(
            s.server(LanguageId::Python),
            Some(&ServerChoice::Command {
                command: "/home/me/.local/bin/basedpyright-langserver".into(),
                args: vec!["--stdio".to_owned()]
            })
        );
        assert_eq!(s.server(LanguageId::C), Some(&ServerChoice::Disabled));
        assert_eq!(s.server(LanguageId::Go), None);
    }

    #[test]
    fn syntax_errors_fall_back_to_defaults() {
        let s = LanguageSettings::parse("[extensions\n");
        assert!(s.extensions.is_empty() && s.servers.is_empty());
        assert_eq!(s.warnings.len(), 1);
        assert!(s.warnings[0].starts_with(LANGUAGES_FILE));
    }

    #[cfg(unix)]
    #[test]
    fn shared_writable_file_is_ignored() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_dir("languages-perm");
        let path = dir.join(LANGUAGES_FILE);
        std::fs::write(&path, "[extensions]\ntsx = \"javascript\"\n").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let s = LanguageSettings::load_beside(Some(&dir.join("config.mr")));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(
            s.language_for_path(Path::new("a.tsx")),
            Some(LanguageId::JavaScript)
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).expect("chmod");
        let s = LanguageSettings::load_beside(Some(&dir.join("config.mr")));
        assert_eq!(s.language_for_path(Path::new("a.tsx")), None);
        assert!(s.warnings[0].contains("writable by group or others"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, unix))]
mod controller_tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use zeile_core::LanguageId;

    use crate::controller::{Controller, ControllerOptions};

    /// A controller whose user config dir holds `languages` as `languages.toml`.
    fn controller(dir: &Path, languages: &str, lsp: bool) -> Controller {
        let config = dir.join("config");
        std::fs::create_dir_all(&config).expect("config dir");
        let file = config.join(super::LANGUAGES_FILE);
        std::fs::write(&file, languages).expect("write languages.toml");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let root = dir.join("ws");
        std::fs::create_dir_all(&root).expect("ws");
        Controller::new(ControllerOptions {
            config_path: Some(config.join("config.mr")),
            lsp,
            ..ControllerOptions::isolated(root)
        })
    }

    /// A stand-in server that reads its input until Zeile closes it.
    fn fake_server(dir: &Path) -> PathBuf {
        let exe = dir.join("fake-ls");
        std::fs::write(&exe, "#!/bin/sh\nexec cat >/dev/null\n").expect("write");
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        exe
    }

    #[test]
    fn opened_files_use_the_mapped_parser() {
        let dir = crate::test_dir("languages-open");
        let mut c = controller(
            &dir,
            "[extensions]\ntsx = \"javascript\"\nrs = \"plain\"\n",
            false,
        );
        let tsx = dir.join("ws/App.tsx");
        std::fs::write(&tsx, "const a = <b/>;\n").expect("write");
        let id = c.open_path(&tsx).expect("open");
        assert_eq!(c.text_doc(id).unwrap().language(), LanguageId::JavaScript);
        let rs = dir.join("ws/main.rs");
        std::fs::write(&rs, "fn main() {}\n").expect("write");
        let id = c.open_path(&rs).expect("open");
        assert_eq!(c.text_doc(id).unwrap().language(), LanguageId::Plain);
        let scratch = c.open_scratch("draft", "const value = 2;", LanguageId::Plain);
        c.ws.active_document_mut()
            .unwrap()
            .save_as(dir.join("ws/draft.tsx"))
            .unwrap();
        c.sync();
        assert_eq!(
            c.text_doc(scratch).unwrap().language(),
            LanguageId::JavaScript
        );
        // An explicit language is kept.
        let id = c.open_text(&dir.join("ws/x.tsx"), "{}", LanguageId::Json);
        assert_eq!(c.text_doc(id).unwrap().language(), LanguageId::Json);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_configured_server_starts_instead_of_the_default() {
        let dir = crate::test_dir("languages-server");
        let exe = fake_server(&dir);
        let mut c = controller(
            &dir,
            &format!(
                "[servers.rust]\ncommand = \"{}\"\nargs = [\"--stdio\"]\n[servers.go]\nenabled = false\n",
                exe.display()
            ),
            true,
        );
        let rs = dir.join("ws/main.rs");
        std::fs::write(&rs, "fn main() {}\n").expect("write");
        c.open_path(&rs).expect("open");
        let config = c
            .hub
            .lsp(LanguageId::Rust)
            .expect("server started")
            .config();
        assert_eq!(config.command, exe.to_str().unwrap());
        assert_eq!(config.args, ["--stdio"]);
        let go = dir.join("ws/main.go");
        std::fs::write(&go, "package main\n").expect("write");
        c.open_path(&go).expect("open");
        assert!(c.hub.lsp(LanguageId::Go).is_none(), "disabled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsafe_server_and_offline_controller_start_nothing() {
        let dir = crate::test_dir("languages-unsafe");
        let exe = fake_server(&dir);
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o777)).expect("chmod");
        let toml = format!("[servers.rust]\ncommand = \"{}\"\n", exe.display());
        let mut c = controller(&dir, &toml, true);
        let rs = dir.join("ws/main.rs");
        std::fs::write(&rs, "fn main() {}\n").expect("write");
        c.open_path(&rs).expect("open");
        assert!(
            c.hub.lsp(LanguageId::Rust).is_none(),
            "world-writable refused"
        );

        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        // Isolated controllers (no `lsp`) never start servers, even a configured one.
        let mut c = controller(&dir, &toml, false);
        c.open_path(&rs).expect("open");
        assert!(c.hub.lsp(LanguageId::Rust).is_none(), "isolated");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
