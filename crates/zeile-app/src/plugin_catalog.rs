//! Local plugin catalog discovery and portable bundle packing for the headless CLI.
//!
//! - `zeile plugin catalog [PATH] [--query TEXT] [--kind plugin|theme] [--json]`
//!   discovers local project directories (`zeile-plugin.toml`) and portable bundles
//!   (`*.zeile-bundle.json`), including bundled examples out of the box.
//! - `zeile plugin pack [PATH] [--out FILE | --dir DIR] [--force] [--json]`
//!   validates the Morrow source (compiling, checking contracts/purity, and running
//!   plugin tests), checks for secrets, and writes a deterministic, integrity-checked
//!   bundle installable with `zeile plugin install`.
//!
//! Neither command makes network requests or modifies `plugins.lock.json`: installed
//! plugins still go through Zeile's standard capability approval prompt when enabled.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use zeile_services::{
    CatalogEntry, PackOptions, default_bundle_filename, discover_local_catalog,
    inspect_project_source, list_installed_extensions, pack_extension,
};

use crate::cli::{CliEnv, Failure, Report, resolve};
use crate::studio::tilde;

/// `zeile plugin catalog [PATH] [--query TEXT] [--kind plugin|theme] [--json]`.
pub(crate) fn plugin_catalog(
    env: &CliEnv,
    path: Option<&str>,
    query: Option<&str>,
    kind: Option<&str>,
) -> Result<Report, Failure> {
    let kind_filter = match kind.map(str::trim).filter(|k| !k.is_empty()) {
        None => None,
        Some(k) if k.eq_ignore_ascii_case("plugin") => Some("plugin"),
        Some(k) if k.eq_ignore_ascii_case("theme") => Some("theme"),
        Some(other) => {
            return Err(Failure::Usage(format!(
                "unknown kind `{other}` (expected plugin or theme)"
            )));
        }
    };

    let roots = match path {
        Some(spec) => {
            let resolved = resolve(env, Path::new(spec));
            if !resolved.exists() {
                return Err(Failure::Failed(format!(
                    "{}: no such file or directory",
                    resolved.display()
                )));
            }
            vec![resolved]
        }
        None => default_catalog_roots(env),
    };

    let scan = discover_local_catalog(&roots);
    let installed =
        list_installed_extensions(env.plugins_dir.as_deref(), env.themes_dir.as_deref(), &[]);
    let installed_keys: BTreeSet<(String, String)> =
        installed.into_iter().map(|e| (e.name, e.kind)).collect();

    let canonical_cwd = std::fs::canonicalize(&env.cwd).unwrap_or_else(|_| env.cwd.clone());
    let tokens: Vec<String> = query
        .unwrap_or("")
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();

    let total = scan.entries.len();
    let mut rows = Vec::new();
    let mut text = String::new();
    let mut installed_matches = 0usize;

    for entry in &scan.entries {
        if let Some(expected) = kind_filter
            && entry.kind != expected
        {
            continue;
        }
        let install_spec = format_install_spec(&entry.path, &canonical_cwd);
        let display_path = format_display_path(&entry.path, &canonical_cwd);
        if !matches_query(entry, &install_spec, &tokens) {
            continue;
        }
        let is_installed = installed_keys.contains(&(entry.name.clone(), entry.kind.clone()));
        if is_installed {
            installed_matches += 1;
        }
        let mark = if is_installed { "●" } else { "○" };
        let _ = writeln!(
            text,
            "{mark} {:<20} {:<7} {:<9} {:<8} {display_path}",
            entry.name,
            entry.kind,
            entry.version,
            entry.format.as_str(),
        );
        if !entry.description.is_empty() {
            let _ = writeln!(text, "  {}", entry.description);
        }
        rows.push(json!({
            "name": entry.name,
            "kind": entry.kind,
            "version": entry.version,
            "format": entry.format.as_str(),
            "description": entry.description,
            "author": entry.author,
            "repository": entry.repository,
            "entry": entry.entry,
            "path": entry.path.display().to_string(),
            "install_spec": install_spec,
            "entry_sha256": entry.entry_sha256,
            "bundle_sha256": entry.bundle_sha256,
            "capabilities": entry.capabilities,
            "file_count": entry.file_count,
            "installed": is_installed,
        }));
    }

    let warnings: Vec<Value> = scan
        .warnings
        .iter()
        .map(|w| {
            let _ = writeln!(text, "warning: {}: {}", tilde(&w.path), w.message);
            json!({
                "path": w.path.display().to_string(),
                "message": w.message,
            })
        })
        .collect();

    if rows.is_empty() {
        if tokens.is_empty() && kind_filter.is_none() {
            text.push_str("No local plugin projects or bundles found.\n");
        } else {
            text.push_str("No matching plugins or themes in the local catalog.\n");
        }
    } else {
        let _ = writeln!(
            text,
            "\n{} in catalog ({installed_matches} installed). ● installed  ○ available",
            rows.len()
        );
        text.push_str(
            "Install with `zeile plugin install <path>`, or bundle with `zeile plugin pack <path>`.\n",
        );
    }

    let root_strings: Vec<String> = roots.iter().map(|r| r.display().to_string()).collect();
    Ok(Report::ok(
        json!({
            "ok": true,
            "roots": root_strings,
            "query": query.map(str::trim).filter(|q| !q.is_empty()),
            "kind": kind_filter,
            "count": rows.len(),
            "total": total,
            "truncated": scan.truncated,
            "entries": rows,
            "warnings": warnings,
        }),
        text,
    ))
}

/// `zeile plugin pack [PATH] [--out FILE | --dir DIR] [--force] [--json]`.
pub(crate) fn plugin_pack(
    env: &CliEnv,
    path: Option<&str>,
    out: Option<&Path>,
    dir: Option<&Path>,
    force: bool,
) -> Result<Report, Failure> {
    if out.is_some() && dir.is_some() {
        return Err(Failure::Usage(
            "pass either --out or --dir, not both".to_owned(),
        ));
    }
    let project_dir = resolve(env, Path::new(path.unwrap_or(".")));
    let (manifest, entry_src) = inspect_project_source(&project_dir)?;

    let (capabilities, capability_summary, tests_passed) =
        validate_project_morrow(&manifest.name, &manifest.kind, &entry_src)?;

    let output_path = if let Some(out_file) = out {
        resolve(env, out_file)
    } else if let Some(out_dir) = dir {
        resolve(env, out_dir).join(default_bundle_filename(&manifest))
    } else {
        env.cwd.join(default_bundle_filename(&manifest))
    };

    let packed = pack_extension(
        &project_dir,
        &output_path,
        &PackOptions {
            capabilities,
            capability_summary,
            overwrite: force,
        },
    )?;

    let canonical_cwd = std::fs::canonicalize(&env.cwd).unwrap_or_else(|_| env.cwd.clone());
    let canonical_out = std::fs::canonicalize(&packed.path).unwrap_or_else(|_| packed.path.clone());
    let install_spec = format_install_spec(&canonical_out, &canonical_cwd);
    let display_out = format_display_path(&canonical_out, &canonical_cwd);

    let checks_line = if packed.bundle.manifest.kind == "theme" {
        "pure theme validated".to_owned()
    } else {
        format!(
            "{tests_passed} tests passed · {} host functions",
            packed.bundle.capabilities.len()
        )
    };
    let approval = if manifest.kind == "plugin" {
        "Zeile asks for approval when you enable a new plugin.\n"
    } else {
        ""
    };
    let text = format!(
        "Packed {} `{}` {}\n  bundle  {display_out}\n  files   {} ({} bytes)\n  sha256  {}\n  checks  {checks_line}\n\n\
         Install with `zeile plugin install {install_spec}`.\n\
         {approval}",
        packed.bundle.manifest.kind,
        packed.bundle.manifest.name,
        packed.bundle.manifest.version,
        packed.bundle.files.len(),
        packed.raw_bytes,
        packed.bundle.bundle_sha256,
    );

    Ok(Report::ok(
        json!({
            "ok": true,
            "name": packed.bundle.manifest.name,
            "kind": packed.bundle.manifest.kind,
            "version": packed.bundle.manifest.version,
            "format": packed.bundle.format,
            "format_version": packed.bundle.format_version,
            "path": packed.path.display().to_string(),
            "install_spec": install_spec,
            "files": packed.bundle.files.len(),
            "raw_bytes": packed.raw_bytes,
            "bundle_bytes": packed.bundle_bytes,
            "entry_sha256": packed.bundle.entry_sha256,
            "bundle_sha256": packed.bundle.bundle_sha256,
            "capabilities": packed.bundle.capabilities,
            "capability_summary": packed.bundle.capability_summary,
            "tests_passed": tests_passed,
        }),
        text,
    ))
}

/// Compiles and validates the entry `.mr` source before packing.
pub(crate) fn validate_project_morrow(
    name: &str,
    kind: &str,
    entry_src: &str,
) -> Result<(Vec<String>, Vec<String>, usize), Failure> {
    if kind == "theme" {
        let theme = zeile_plugin_host::load_theme_source(entry_src)
            .map_err(|e| Failure::Failed(format!("cannot pack theme `{name}`: {e}")))?;
        if theme.name != name {
            return Err(Failure::Failed(format!(
                "cannot pack theme `{name}`: `theme()` returned name `{}` (must match `zeile-plugin.toml`)",
                theme.name
            )));
        }
        return Ok((Vec::new(), Vec::new(), 0));
    }

    // Never consult the author's private modules when building a portable bundle.
    struct PortableBundle;
    impl zeile_protocol::ModuleProvider for PortableBundle {
        fn read_module(&self, name: &str) -> Result<Option<String>, zeile_protocol::ProtocolError> {
            Err(zeile_protocol::ProtocolError::Compile(format!(
                "Portable bundles need a self-contained entry file. Move the helpers from shared.{name} into the plugin before packing it."
            )))
        }
    }
    let report =
        zeile_plugin_host::authoring::check_source_with_modules(entry_src, true, &PortableBundle);
    if !report.ok {
        let mut details = String::new();
        for msg in report.messages.iter().filter(|m| m.error) {
            if let Some(line) = msg.line {
                let _ = writeln!(
                    details,
                    "  line {}:{}: {}",
                    line + 1,
                    msg.column.map_or(1, |c| c + 1),
                    msg.text
                );
            } else {
                let _ = writeln!(details, "  {}", msg.text);
            }
        }
        return Err(Failure::Failed(format!(
            "cannot pack plugin `{name}`: {}\n{}",
            report.summary,
            details.trim_end()
        )));
    }

    let compiled = zeile_protocol::compile_plugin(entry_src, false)
        .map_err(|e| Failure::Failed(format!("cannot pack plugin `{name}`: {e}")))?;
    let diff = zeile_plugin_host::diff_plugin_programs(None, &compiled.program);
    if !diff.contract_errors.is_empty() {
        return Err(Failure::Failed(format!(
            "cannot pack plugin `{name}`: {}",
            diff.contract_errors.join("; ")
        )));
    }
    Ok((diff.added_externs, diff.added_lines, report.tests_passed))
}

/// Default local discovery roots: `env.cwd`, plus bundled example directories when
/// running against the real system (extracted release archives, installed packages, or a
/// source checkout). Overlapping roots are deduplicated.
pub(crate) fn default_catalog_roots(env: &CliEnv) -> Vec<PathBuf> {
    let executable = env.system.then(std::env::current_exe).and_then(Result::ok);
    catalog_roots(env, executable.as_deref())
}

fn catalog_roots(env: &CliEnv, executable: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = vec![env.cwd.clone()];
    if let Some(exe) = executable {
        // macOS can return the shell link rather than the app executable.
        let exe = exe.canonicalize().unwrap_or_else(|_| exe.to_owned());
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join("examples"));
            if let Some(parent) = exe_dir.parent() {
                candidates.push(parent.join("share").join("zeile").join("examples"));
                if exe_dir.ends_with("MacOS") {
                    candidates.push(parent.join("Resources/examples"));
                }
            }
        }
        // A Cargo build may be under target/<profile> or nested more deeply
        // (test binaries and cross builds). Only look next to its target directory.
        if let Some(root) = exe
            .ancestors()
            .find(|p| p.ends_with("target"))
            .and_then(Path::parent)
            && root.join("crates/zeile-app/Cargo.toml").is_file()
        {
            candidates.push(root.join("examples"));
        }
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        let Ok(canonical) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !canonical.is_dir() {
            continue;
        }
        if roots
            .iter()
            .any(|existing| existing == &canonical || canonical.starts_with(existing))
        {
            continue;
        }
        roots.push(canonical);
    }
    roots
}

fn format_install_spec(path: &Path, canonical_cwd: &Path) -> String {
    if path == canonical_cwd {
        return ".".to_owned();
    }
    if let Ok(rel) = path.strip_prefix(canonical_cwd) {
        return format!("./{}", rel.display());
    }
    path.display().to_string()
}

fn format_display_path(path: &Path, canonical_cwd: &Path) -> String {
    if path == canonical_cwd {
        return ".".to_owned();
    }
    if let Ok(rel) = path.strip_prefix(canonical_cwd) {
        return format!("./{}", rel.display());
    }
    tilde(path)
}

fn matches_query(entry: &CatalogEntry, install_spec: &str, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let haystack = [
        entry.name.as_str(),
        entry.kind.as_str(),
        entry.version.as_str(),
        entry.description.as_str(),
        entry.author.as_str(),
        entry.repository.as_str(),
        entry.format.as_str(),
        install_spec,
    ]
    .join("\n")
    .to_ascii_lowercase();
    let caps: Vec<String> = entry
        .capabilities
        .iter()
        .map(|c| c.to_ascii_lowercase())
        .collect();
    tokens
        .iter()
        .all(|tok| haystack.contains(tok) || caps.iter().any(|c| c.contains(tok)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir;

    fn test_env(dir: &Path) -> CliEnv {
        let config = dir.join("config").join("zeile");
        CliEnv {
            cwd: dir.to_path_buf(),
            config_path: Some(config.join("config.mr")),
            plugins_dir: Some(config.join("plugins")),
            themes_dir: Some(config.join("themes")),
            stats_path: Some(dir.join("data").join("stats.db")),
            storage_dir: Some(dir.join("data/plugin-storage")),
            system: false,
        }
    }

    #[test]
    #[cfg(unix)]
    fn cli_links_find_the_bundled_examples() {
        let dir = test_dir("linked-catalog");
        let cwd = dir.join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let link = dir.join("zeile");
        for (bin, examples) in [
            (
                "Zeile.app/Contents/MacOS",
                "Zeile.app/Contents/Resources/examples",
            ),
            ("bin", "share/zeile/examples"),
            ("archive", "archive/examples"),
        ] {
            let exe = dir.join(bin).join("zeile");
            let resources = dir.join(examples);
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::create_dir_all(&resources).unwrap();
            std::fs::write(&exe, "").unwrap();
            std::os::unix::fs::symlink(&exe, &link).unwrap();
            assert!(
                catalog_roots(&test_env(&cwd), Some(&link))
                    .contains(&resources.canonicalize().unwrap())
            );
            std::fs::remove_file(&link).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn run_cli(env: &CliEnv, args: &[&str]) -> (i32, String, String) {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = crate::cli::run_with(env, &args, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn run_cli_json(env: &CliEnv, args: &[&str]) -> Value {
        let (code, out, err) = run_cli(env, args);
        assert_eq!(code, 0, "{args:?}: {err}");
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?} JSON: {e}\n{out}"))
    }

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("workspace root")
            .to_path_buf()
    }

    #[test]
    fn bundled_projects_pass_inline_tests_with_the_packaging_limits() {
        // A scene can render successfully even when a command exceeds the VM budget.
        for name in ["pulse", "structural_editing", "drawing", "task_board"] {
            let path = repo_root().join("examples").join(name);
            let (manifest, source) = inspect_project_source(&path).unwrap();
            assert_eq!(manifest.name, name);
            let (_, _, passed) = validate_project_morrow(name, &manifest.kind, &source)
                .unwrap_or_else(|(Failure::Failed(msg) | Failure::Usage(msg))| panic!("{msg}"));
            assert!(passed > 0, "no inline tests ran for {name}");
        }
    }

    #[test]
    fn cli_registry_resolves_pins_and_preserves_local_edits() {
        let dir = test_dir("registry-cli");
        let env = test_env(&dir);
        let pack = |name: &str, version: &str| {
            let project = dir.join(name);
            std::fs::create_dir_all(project.join("src")).unwrap();
            std::fs::write(
                project.join("zeile-plugin.toml"),
                format!("name = {name:?}\nversion = {version:?}\nentry = \"src/plugin.mr\"\n"),
            )
            .unwrap();
            std::fs::write(
                project.join("src/plugin.mr"),
                include_str!("../../../plugins/zeile_files.mr"),
            )
            .unwrap();
            let report = run_cli_json(
                &env,
                &["plugin", "pack", name, "--dir", "dist", "--force", "--json"],
            );
            serde_json::from_slice::<Value>(
                &std::fs::read(report["path"].as_str().unwrap()).unwrap(),
            )
            .unwrap()
        };
        let helper = pack("helper", "0.1.0");
        let one = pack("panel", "1.2.0");
        let two = pack("panel", "1.10.0");
        let index = dir.join("v1.json");
        let save = |data: Value| std::fs::write(&index, data.to_string()).unwrap();
        let install = ["plugin", "install", "@panel@1.2.0", "--dir", ".", "--json"];
        let plugins = env.plugins_dir.as_ref().unwrap();
        save(
            json!([{"bundle":one,"requires":{"helper":"0.1.0"}},{"bundle":helper,"requires":{"panel":"1.2.0"}}]),
        );
        assert!(run_cli(&env, &install).2.contains("Cyclic"));
        let mut bad = one.clone();
        bad["bundle_sha256"] = json!("0".repeat(64));
        save(json!([{"bundle":bad,"requires":{"helper":"0.1.0"}},{"bundle":helper}]));
        assert_ne!(run_cli(&env, &install).0, 0);
        assert!(!plugins.join("helper").exists());
        save(
            json!([{"bundle":one,"requires":{"helper":"0.1.0"}},{"bundle":helper},{"bundle":two}]),
        );
        let listed = run_cli_json(
            &env,
            &["plugin", "registry", "--dir", ".", "-q", "panel", "--json"],
        );
        assert_eq!(listed["entries"][0]["version"], "1.10.0");
        assert_eq!(
            run_cli_json(&env, &install)["installed"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(run_cli_json(&env, &install)["installed"], json!([]));
        let update = ["plugin", "update", "panel", "--dir", ".", "--json"];
        let note = plugins.join("panel/local.txt");
        std::fs::write(&note, "my changes").unwrap();
        assert!(run_cli(&env, &update).2.contains("local changes"));
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "my changes");
        std::fs::remove_file(note).unwrap();
        assert_eq!(
            run_cli_json(&env, &update)["installed"][0]["version"],
            "1.10.0"
        );
        assert_ne!(run_cli(&env, &install).0, 0);
    }

    #[test]
    fn cli_catalog_discovers_included_task_board_and_filters_queries() {
        let dir = test_dir("catalog-example");
        let mut env = test_env(&dir);
        // Out-of-the-box system discovery finds included examples even from an empty cwd.
        env.system = true;
        let roots = default_catalog_roots(&env);
        let examples = std::fs::canonicalize(repo_root().join("examples")).unwrap();
        assert!(roots.contains(&examples), "roots: {roots:?}");

        let v = run_cli_json(&env, &["plugin", "catalog", "--json"]);
        let entries = v["entries"].as_array().unwrap();
        let board = entries
            .iter()
            .find(|e| e["name"] == "task_board")
            .unwrap_or_else(|| panic!("expected task_board in catalog: {v}"));
        assert_eq!(board["kind"], "plugin");
        assert_eq!(board["format"], "project");
        assert_eq!(board["installed"], false);
        let expected_sha = zeile_plugin_host::source_sha256(
            &std::fs::read_to_string(repo_root().join("examples/task_board/src/task_board.mr"))
                .unwrap(),
        );
        assert_eq!(board["entry_sha256"], expected_sha);

        // Multi-token search matches description + name; non-matching query returns empty.
        let filtered = run_cli_json(
            &env,
            &[
                "plugin",
                "catalog",
                "--query",
                "markdown checkbox",
                "--json",
            ],
        );
        assert_eq!(filtered["count"], 1);
        assert_eq!(filtered["entries"][0]["name"], "task_board");

        let miss = run_cli_json(&env, &["plugin", "catalog", "-q", "nonexistent", "--json"]);
        assert_eq!(miss["count"], 0);

        let themes_only = run_cli_json(&env, &["plugin", "catalog", "--kind", "theme", "--json"]);
        assert!(
            themes_only["entries"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["kind"] == "theme")
        );

        let (code, _, err) = run_cli(&env, &["plugin", "catalog", "--kind", "bogus"]);
        assert_eq!(code, 2, "{err}");
    }

    #[test]
    fn cli_pack_and_install_task_board_keeps_capability_approval_required() {
        let dir = test_dir("pack-install-board");
        let env = test_env(&dir);
        let board_dir = repo_root().join("examples/task_board");
        let dist = dir.join("dist");

        let packed = run_cli_json(
            &env,
            &[
                "plugin",
                "pack",
                &board_dir.display().to_string(),
                "--dir",
                &dist.display().to_string(),
                "--json",
            ],
        );
        assert_eq!(packed["ok"], true);
        assert_eq!(packed["name"], "task_board");
        assert_eq!(packed["kind"], "plugin");
        assert_eq!(packed["format"], "zeile-plugin-bundle");
        assert_eq!(packed["format_version"], 1);
        assert!(packed["tests_passed"].as_u64().unwrap() > 0);
        assert!(!packed["capabilities"].as_array().unwrap().is_empty());
        assert_eq!(packed["bundle_sha256"].as_str().unwrap().len(), 64);

        let bundle_path = PathBuf::from(packed["path"].as_str().unwrap());
        assert!(bundle_path.is_file());

        // Catalog discovers the packed bundle and shows it as not yet installed.
        let before = run_cli_json(&env, &["plugin", "catalog", "dist", "--json"]);
        assert_eq!(before["count"], 1);
        assert_eq!(before["entries"][0]["format"], "bundle");
        assert_eq!(before["entries"][0]["installed"], false);
        assert_eq!(
            before["entries"][0]["bundle_sha256"],
            packed["bundle_sha256"]
        );

        // Install via the existing `zeile plugin install` path using the relative bundle spec.
        let install_spec = packed["install_spec"].as_str().unwrap();
        let installed = run_cli_json(&env, &["plugin", "install", install_spec, "--json"]);
        assert_eq!(installed["ok"], true);
        assert_eq!(installed["installed"]["name"], "task_board");

        let after = run_cli_json(&env, &["plugin", "catalog", "dist", "--json"]);
        assert_eq!(after["entries"][0]["installed"], true);

        // Installing a packed bundle MUST NOT bypass capability approval.
        let entry = zeile_services::installed_plugin_entry(
            env.plugins_dir.as_deref().unwrap(),
            "task_board",
        )
        .expect("installed task_board entry");
        let mut sup = zeile_plugin_host::PluginSupervisor::new(
            zeile_plugin_host::CapabilityLockfile::new(),
            zeile_plugin_host::PluginBrokerPolicy::for_workspace(&dir),
        );
        let status = sup.load_from_file("task_board", &entry).unwrap();
        let loaded = sup.plugin("task_board").unwrap();
        assert!(
            !loaded.is_runnable(),
            "packed plugin must still require explicit user capability approval"
        );
        assert!(
            matches!(status, zeile_plugin_host::PluginStatus::PendingApproval(_)),
            "expected PendingApproval, got {status:?}"
        );
    }

    #[test]
    fn cli_pack_rejects_failing_tests_secrets_and_theme_mismatch_and_packs_valid_theme() {
        let dir = test_dir("pack-validation");
        let env = test_env(&dir);

        // Scaffold a fresh plugin and verify it packs cleanly.
        let _ = run_cli_json(&env, &["init", "plugin", "counter", "--json"]);
        let out_file = dir.join("counter.zeile-bundle.json");
        let packed = run_cli_json(
            &env,
            &[
                "plugin",
                "pack",
                "counter",
                "--out",
                &out_file.display().to_string(),
                "--json",
            ],
        );
        assert_eq!(packed["name"], "counter");
        assert!(out_file.is_file());

        // Refuses overwrite without --force.
        let (code, _, err) = run_cli(
            &env,
            &[
                "plugin",
                "pack",
                "counter",
                "-o",
                &out_file.display().to_string(),
            ],
        );
        assert_eq!(code, 1);
        assert!(err.contains("--force"), "{err}");

        // Rejects a failing Morrow inline test.
        let mr_path = dir.join("counter/src/counter.mr");
        let original_mr = std::fs::read_to_string(&mr_path).unwrap();
        std::fs::write(
            &mr_path,
            original_mr.replace(
                "assert_eq(decode(init()).clicks, 0)",
                "assert_eq(decode(init()).clicks, 99)",
            ),
        )
        .unwrap();
        let (code, _, err) = run_cli(
            &env,
            &[
                "plugin",
                "pack",
                "counter",
                "-o",
                "broken.zeile-bundle.json",
            ],
        );
        assert_eq!(code, 1);
        assert!(err.contains("cannot pack plugin `counter`"), "{err}");
        assert!(!dir.join("broken.zeile-bundle.json").exists());
        std::fs::write(&mr_path, &original_mr).unwrap();

        // Rejects secrets in the project directory without printing the secret value.
        let fake_key = format!("sk-ant-{}", "x".repeat(24));
        std::fs::write(dir.join("counter/README.md"), format!("key = {fake_key}\n")).unwrap();
        let (code, _, err) = run_cli(
            &env,
            &[
                "plugin",
                "pack",
                "counter",
                "-o",
                "secret.zeile-bundle.json",
            ],
        );
        assert_eq!(code, 1);
        assert!(err.contains("secret detected"), "{err}");
        assert!(!err.contains(&fake_key), "secret leaked in error: {err}");
        assert!(!dir.join("secret.zeile-bundle.json").exists());

        // Valid theme packs and installs cleanly; mismatched theme name is refused.
        let _ = run_cli_json(&env, &["init", "theme", "amber-dusk", "--json"]);
        let theme_packed = run_cli_json(&env, &["plugin", "pack", "amber-dusk", "--json"]);
        assert_eq!(theme_packed["kind"], "theme");
        assert_eq!(theme_packed["capabilities"], json!([]));
        let theme_bundle = theme_packed["install_spec"].as_str().unwrap();
        let theme_installed = run_cli_json(&env, &["plugin", "install", theme_bundle, "--json"]);
        assert_eq!(theme_installed["installed"]["kind"], "theme");

        let theme_mr = dir.join("amber-dusk/amber-dusk.mr");
        let original_theme = std::fs::read_to_string(&theme_mr).unwrap();
        std::fs::write(
            &theme_mr,
            original_theme.replace("name: \"amber-dusk\"", "name: \"other\""),
        )
        .unwrap();
        let (code, _, err) = run_cli(&env, &["plugin", "pack", "amber-dusk", "--force"]);
        assert_eq!(code, 1);
        assert!(err.contains("must match `zeile-plugin.toml`"), "{err}");
    }
}
