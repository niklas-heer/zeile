//! A single bounded registry response. Never follow URLs supplied by a package.
//! Dependencies name exact versions of companion plugins, never host libraries.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::cli::{CliEnv, Failure, Report, resolve};
use serde::Deserialize;
use serde_json::json;
use zeile_services::plugin_manager::{
    PluginBundle, install_registry_plan, registry_version, validate_name,
};

const URL: &str = "https://zeile.nheer.com/registry/v1.json";
const MAX: u64 = 8 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    bundle: PluginBundle,
    #[serde(default)]
    requires: BTreeMap<String, String>,
}

fn read_registry(env: &CliEnv, local: Option<&Path>) -> Result<String, String> {
    let mut raw = String::new();
    if let Some(dir) = local {
        let path = resolve(env, dir).join("v1.json");
        std::fs::File::open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .take(MAX + 1)
            .read_to_string(&mut raw)
            .map_err(|e| e.to_string())?;
    } else {
        if !env.system {
            return Err("Supply a registry directory".into());
        }
        let mut child = Command::new("/usr/bin/curl")
            .args([
                "-q",
                "--fail",
                "--silent",
                "--proto",
                "=https",
                "--max-time",
                "15",
                "--connect-timeout",
                "5",
                URL,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let read = child
            .stdout
            .take()
            .unwrap()
            .take(MAX + 1)
            .read_to_string(&mut raw);
        if read.is_err() || raw.len() as u64 > MAX {
            let _ = child.kill();
        }
        if !child.wait().map_err(|e| e.to_string())?.success() || read.is_err() {
            return Err("Could not load the Zeile registry. Use --dir with a local copy.".into());
        }
    }
    if raw.len() as u64 > MAX {
        return Err("Registry exceeds 8 MiB".into());
    }
    Ok(raw)
}

type Version = [u32; 3];
type Index = BTreeMap<String, BTreeMap<Version, Entry>>;

fn parse(raw: &str) -> Result<Index, String> {
    let entries: Vec<Entry> = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    if entries.is_empty() || entries.len() > 256 {
        return Err("Expected 1 to 256 releases".into());
    }
    let mut index = Index::new();
    for entry in entries {
        let m = &entry.bundle.manifest;
        validate_name(&m.name)?;
        if m.kind != "plugin"
            || entry.requires.len() > 16
            || m.description.chars().any(char::is_control)
        {
            return Err(format!("Invalid registry metadata for {}", m.name));
        }
        let version = registry_version(&m.version)?;
        if index
            .entry(m.name.clone())
            .or_default()
            .insert(version, entry)
            .is_some()
        {
            return Err("Duplicate registry version".into());
        }
    }
    Ok(index)
}

fn plan<'a>(index: &'a Index, spec: &str) -> Result<Vec<&'a PluginBundle>, String> {
    fn visit<'a>(
        index: &'a Index,
        name: &str,
        version: Option<Version>,
        visiting: &mut BTreeSet<String>,
        out: &mut Vec<&'a PluginBundle>,
    ) -> Result<(), String> {
        validate_name(name)?;
        if visiting.len() >= 16 || !visiting.insert(name.into()) {
            return Err(format!("Cyclic or deep dependency at {name}"));
        }
        let entry = index
            .get(name)
            .and_then(|versions| match version {
                Some(v) => versions.get(&v),
                None => versions.last_key_value().map(|(_, e)| e),
            })
            .ok_or_else(|| format!("No matching release of {name}"))?;
        if let Some(known) = out.iter().find(|b| b.manifest.name == name) {
            if known.manifest.version != entry.bundle.manifest.version {
                return Err(format!("Conflicting pins for {name}"));
            }
        } else {
            for (dep, pin) in &entry.requires {
                visit(index, dep, Some(registry_version(pin)?), visiting, out)?;
            }
            if out.len() >= 16 {
                return Err("Install plan exceeds 16 plugins".into());
            }
            out.push(&entry.bundle);
        }
        visiting.remove(name);
        Ok(())
    }
    let (name, version) = match spec.split_once('@') {
        Some((name, v)) => (name, Some(registry_version(v)?)),
        None => (spec, None),
    };
    let mut result = Vec::new();
    visit(index, name, version, &mut BTreeSet::new(), &mut result)?;
    Ok(result)
}

pub(crate) fn command(
    env: &CliEnv,
    dir: Option<&Path>,
    query: Option<&str>,
    spec: Option<&str>,
    update: bool,
) -> Result<Report, Failure> {
    let index = parse(&read_registry(env, dir)?)?;
    let Some(spec) = spec else {
        let mut text = String::new();
        let mut entries = Vec::new();
        for (name, versions) in &index {
            let release = versions.last_key_value().unwrap().1;
            let m = &release.bundle.manifest;
            let haystack = format!("{name} {}", m.description).to_lowercase();
            if !query
                .unwrap_or_default()
                .split_whitespace()
                .all(|q| haystack.contains(&q.to_lowercase()))
            {
                continue;
            }
            let _ = writeln!(text, "{name}@{}  {}", m.version, m.description);
            entries.push(json!({"name":name,"version":m.version,"description":m.description,"requires":release.requires,
                "versions":versions.values().map(|v|&v.bundle.manifest.version).collect::<Vec<_>>(),
                "sha256":release.bundle.bundle_sha256}));
        }
        if entries.is_empty() {
            text.push_str("No matching plugins.\n");
        }
        return Ok(Report::ok(
            json!({"ok":true,"count":entries.len(),"entries":entries}),
            text,
        ));
    };
    let plugins = env
        .plugins_dir
        .as_deref()
        .ok_or("Missing plugin directory")
        .map_err(str::to_string)?;
    let plan = plan(&index, spec)?;
    let installed = install_registry_plan(&plan, plugins, update, |name, src| {
        crate::plugin_catalog::validate_project_morrow(name, "plugin", src)
            .map(|_| ())
            .map_err(|e| match e {
                Failure::Usage(s) | Failure::Failed(s) => s,
            })
    })?;
    let mut text = String::new();
    for ext in &installed {
        let _ = writeln!(text, "Installed {}@{}", ext.name, ext.version);
    }
    if installed.is_empty() {
        text.push_str("Already installed at the requested versions.\n");
    }
    text.push_str(
        "Enable each plugin you want in config.mr and review its permissions in Zeile.\n",
    );
    Ok(Report::ok(json!({"ok":true,"installed":installed}), text))
}
