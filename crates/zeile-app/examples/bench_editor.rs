#![forbid(unsafe_code)]
//! Reproducible cross-editor performance benchmark suite for Zeile.
//!
//! Covers core editing on 100k-line buffers, undo/redo, modal navigation,
//! UTF-8/grapheme/UTF-16 operations, on-disk document load, large Markdown and
//! Org parsing and viewport projection, workspace indexing/fuzzy/grep search,
//! Tree-sitter parsing/incremental edits/highlights, live `rust_snippet`
//! extraction, headless Rune UI layout, and what one frame of the assembled editor
//! costs with plugins, diagnostics, diffs and agent threads loaded.
//!
//! Run with:
//!   cargo run --release -p zeile-app --example bench_editor
//!   cargo run --release -p zeile-app --example bench_editor -- --quick --json

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, CommandId, DocumentText, Edit, KeyInput,
    LanguageId, LineEnding, LineIdx, Mode, ProjectionKind, Revision, SelectionSet, TextDocument,
    TextEncoding, Transaction, Workspace,
};
use zeile_display::{
    BufferDecorations, CalendarDate, DisplayFace, MarkdownOptions, Projection, ProjectionOptions,
    RowKind, parse_markdown_document, parse_org_document,
};
use zeile_protocol::style::MAX_STYLE_RULES;
use zeile_protocol::{Part, Prop, Rgba, StyleRule, StyleSheet, StyleTable, TokenTable, UiDocument};
use zeile_services::syntax::{
    RUST_SNIPPET_MAX_LINE_BYTES, RUST_SNIPPET_MAX_LINES, RustSnippet, rust_snippet,
};
use zeile_services::{FileIndex, SyntaxEngine, SyntaxTokenKind, workspace_grep};
use zeile_ui_rune::{
    CapabilityPrompt, ChromeInfo, ConflictBanner, EditorHost, LaunchSpec, SidebarPanel, SimpleHost,
    StyleLayer, StyleOwner, StyleStack, UiCommand, UiOverlay, UiWaker,
};

/// The editor binary's own modules, so the frame benchmarks drive the real `Controller`.
/// The binary has no library to link against: a module added to `src/main.rs` and used by
/// the controller belongs in this list too.
#[allow(dead_code, unused_imports)]
#[path = "../src"]
mod app {
    pub(crate) mod advice;
    pub(crate) mod agents;
    pub(crate) mod appearance;
    pub(crate) mod authoring;
    pub(crate) mod cli;
    pub(crate) mod controller;
    pub(crate) mod convert;
    pub(crate) mod data_access;
    pub(crate) mod environments;
    pub(crate) mod extensions;
    pub(crate) mod gallery;
    pub(crate) mod git_workbench;
    pub(crate) mod inspector;
    pub(crate) mod languages;
    pub(crate) mod live;
    pub(crate) mod live_notes;
    pub(crate) mod notes;
    pub(crate) mod overlay;
    pub(crate) mod panels;
    pub(crate) mod plugin_catalog;
    pub(crate) mod plugin_editing;
    pub(crate) mod plugin_storage;
    pub(crate) mod plugins;
    pub(crate) mod popup;
    pub(crate) mod projections;
    pub(crate) mod registry;
    pub(crate) mod replacements;
    pub(crate) mod reviews;
    pub(crate) mod scenes;
    pub(crate) mod session;
    pub(crate) mod settings;
    pub(crate) mod shell;
    pub(crate) mod studio;
    pub(crate) mod styles;
    pub(crate) mod syntax_queries;
    pub(crate) mod templates;
    pub(crate) mod themes;
}
// Their `crate::` paths resolve here.
use app::*;

const SCHEMA_VERSION: u32 = 1;
const LINES_100K: usize = 100_000;
const VIEWPORT_ROWS: usize = 60;

// ----- CLI and configuration ------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BenchMode {
    Quick,
    Default,
}

impl BenchMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Default => "default",
        }
    }
}

#[derive(Debug, Clone)]
struct CliConfig {
    mode: BenchMode,
    filter: Option<String>,
    list_only: bool,
    json_stdout: bool,
    out_path: Option<PathBuf>,
    warmups_override: Option<usize>,
    samples_override: Option<usize>,
    run_ui: bool,
    require_ui: bool,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            mode: BenchMode::Default,
            filter: None,
            list_only: false,
            json_stdout: false,
            out_path: None,
            warmups_override: None,
            samples_override: None,
            run_ui: true,
            require_ui: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ScaleConfig {
    warmups: usize,
    samples: usize,
    ui_warmups: usize,
    ui_samples: usize,
    utf8_lines: usize,
    markdown_lines: usize,
    org_lines: usize,
    syntax_lines: usize,
    snippet_lines: usize,
    search_files: usize,
}

impl ScaleConfig {
    fn from_cli(cli: &CliConfig) -> Self {
        let mut cfg = match cli.mode {
            BenchMode::Default => Self {
                warmups: 3,
                samples: 15,
                ui_warmups: 5,
                ui_samples: 20,
                utf8_lines: 20_000,
                markdown_lines: 10_000,
                org_lines: 10_000,
                syntax_lines: 10_000,
                snippet_lines: 4_000,
                search_files: 400,
            },
            BenchMode::Quick => Self {
                warmups: 1,
                samples: 3,
                ui_warmups: 2,
                ui_samples: 6,
                utf8_lines: 4_000,
                markdown_lines: 2_500,
                org_lines: 2_500,
                syntax_lines: 2_000,
                snippet_lines: 1_000,
                search_files: 80,
            },
        };
        if let Some(w) = cli.warmups_override {
            cfg.warmups = w;
            cfg.ui_warmups = w;
        }
        if let Some(s) = cli.samples_override {
            cfg.samples = s.max(1);
            cfg.ui_samples = s.max(1);
        }
        cfg
    }
}

const USAGE: &str = "\
usage: cargo run --release -p zeile-app --example bench_editor -- [OPTIONS]

Options:
  --mode <quick|default>   Preset scale and sample count (default: default)
  --quick                  Shorthand for --mode quick
  --filter <SUBSTRING>     Run only benchmarks whose name contains SUBSTRING
  --list                   List benchmark names and exit
  --json                   Write machine-readable JSON report to stdout
  --out <PATH>             Write machine-readable JSON report to PATH
  --warmups <N>            Override warmup iterations per benchmark
  --samples <N>            Override measured samples per benchmark (>= 1)
  --no-ui                  Skip headless Rune UI layout benchmarks
  --require-ui             Exit non-zero if a UI layout benchmark is skipped
  -h, --help               Print this help
";

fn parse_cli() -> Result<CliConfig, String> {
    let mut cfg = CliConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "--quick" => cfg.mode = BenchMode::Quick,
            "--mode" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--mode requires 'quick' or 'default'".to_owned())?;
                cfg.mode = match value.as_str() {
                    "quick" => BenchMode::Quick,
                    "default" => BenchMode::Default,
                    other => {
                        return Err(format!(
                            "unknown --mode '{other}'; expected 'quick' or 'default'"
                        ));
                    }
                };
            }
            "--filter" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--filter requires a substring".to_owned())?;
                cfg.filter = Some(value);
            }
            "--list" => cfg.list_only = true,
            "--json" => cfg.json_stdout = true,
            "--out" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--out requires a file path".to_owned())?;
                cfg.out_path = Some(PathBuf::from(value));
            }
            "--warmups" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--warmups requires a non-negative integer".to_owned())?;
                cfg.warmups_override = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| format!("invalid --warmups '{value}'"))?,
                );
            }
            "--samples" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--samples requires a positive integer".to_owned())?;
                let parsed = value
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --samples '{value}'"))?;
                if parsed == 0 {
                    return Err("--samples must be >= 1".to_owned());
                }
                cfg.samples_override = Some(parsed);
            }
            "--no-ui" => cfg.run_ui = false,
            "--require-ui" => cfg.require_ui = true,
            other => return Err(format!("unknown argument '{other}'\n\n{USAGE}")),
        }
    }
    Ok(cfg)
}

// ----- JSON report types ----------------------------------------------------

#[derive(Debug, Serialize)]
struct BenchReport {
    schema_version: u32,
    editor: &'static str,
    editor_version: &'static str,
    mode: &'static str,
    build_profile: &'static str,
    os: &'static str,
    arch: &'static str,
    timestamp_unix_s: u64,
    defaults: ReportDefaults,
    summary: ReportSummary,
    benchmarks: Vec<BenchResult>,
}

#[derive(Debug, Serialize)]
struct ReportDefaults {
    warmups: usize,
    samples: usize,
    ui_warmups: usize,
    ui_samples: usize,
}

#[derive(Debug, Serialize)]
struct ReportSummary {
    total: usize,
    passed: usize,
    skipped: usize,
    total_wall_ms: f64,
}

#[derive(Debug, Serialize)]
struct BenchResult {
    name: String,
    category: String,
    description: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    skip_reason: Option<String>,
    warmups: usize,
    samples: usize,
    workload: WorkloadSize,
    #[serde(skip_serializing_if = "Option::is_none")]
    timing_ms: Option<TimingStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    throughput: Option<ThroughputStats>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    samples_ms: Vec<f64>,
    assertions: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct WorkloadSize {
    #[serde(skip_serializing_if = "Option::is_none")]
    lines: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ops: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    viewport_rows: Option<usize>,
    detail: String,
}

#[derive(Debug, Clone, Serialize)]
struct TimingStats {
    min: f64,
    p50: f64,
    mean: f64,
    p95: f64,
    max: f64,
}

#[derive(Debug, Clone, Serialize)]
struct ThroughputStats {
    #[serde(skip_serializing_if = "Option::is_none")]
    ops_per_sec: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mib_per_sec: Option<f64>,
}

// ----- Timing and statistics helpers ----------------------------------------

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    assert!(
        !sorted.is_empty(),
        "percentile requires at least one sample"
    );
    if sorted.len() == 1 {
        return sorted[0];
    }
    #[allow(clippy::cast_precision_loss)]
    let rank = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let lo = rank.floor() as usize;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let hi = rank.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        #[allow(clippy::cast_precision_loss)]
        let frac = rank - lo as f64;
        sorted[lo] + (sorted[hi] - sorted[lo]) * frac
    }
}

fn compute_stats(
    raw_samples: &[Duration],
    workload: &WorkloadSize,
) -> (TimingStats, ThroughputStats, Vec<f64>) {
    assert!(!raw_samples.is_empty(), "benchmark produced zero samples");
    let samples_ms: Vec<f64> = raw_samples
        .iter()
        .map(|d| d.as_secs_f64() * 1000.0)
        .collect();
    let mut sorted = samples_ms.clone();
    sorted.sort_by(f64::total_cmp);
    #[allow(clippy::cast_precision_loss)]
    let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
    let p50 = percentile(&sorted, 0.50);
    let p95 = percentile(&sorted, 0.95);
    let timing = TimingStats {
        min: round3(sorted[0]),
        p50: round3(p50),
        mean: round3(mean),
        p95: round3(p95),
        max: round3(*sorted.last().expect("non-empty")),
    };
    let p50_secs = (p50 / 1000.0).max(1e-9);
    #[allow(clippy::cast_precision_loss)]
    let ops_per_sec = workload
        .ops
        .filter(|&ops| ops > 0)
        .map(|ops| round3(ops as f64 / p50_secs));
    #[allow(clippy::cast_precision_loss)]
    let mib_per_sec = workload
        .bytes
        .filter(|&bytes| bytes > 0)
        .map(|bytes| round3((bytes as f64 / (1024.0 * 1024.0)) / p50_secs));
    let throughput = ThroughputStats {
        ops_per_sec,
        mib_per_sec,
    };
    let rounded_samples = samples_ms.into_iter().map(round3).collect();
    (timing, throughput, rounded_samples)
}

struct BenchMeta<'a> {
    name: &'a str,
    category: &'a str,
    description: &'a str,
    warmups: usize,
    samples: usize,
    workload: WorkloadSize,
    assertions: Vec<String>,
}

fn measure_samples<T, Setup, Run, Verify>(
    meta: BenchMeta<'_>,
    mut setup: Setup,
    mut run: Run,
    mut verify: Verify,
) -> BenchResult
where
    Setup: FnMut() -> T,
    Run: FnMut(&mut T),
    Verify: FnMut(&T),
{
    for _ in 0..meta.warmups {
        let mut state = setup();
        run(&mut state);
        verify(&state);
    }
    let mut durations = Vec::with_capacity(meta.samples);
    for _ in 0..meta.samples {
        let mut state = setup();
        let start = Instant::now();
        run(&mut state);
        durations.push(start.elapsed());
        verify(&state);
    }
    let (timing, throughput, samples_ms) = compute_stats(&durations, &meta.workload);
    BenchResult {
        name: meta.name.to_owned(),
        category: meta.category.to_owned(),
        description: meta.description.to_owned(),
        status: "ok",
        skip_reason: None,
        warmups: meta.warmups,
        samples: meta.samples,
        workload: meta.workload,
        timing_ms: Some(timing),
        throughput: Some(throughput),
        samples_ms,
        assertions: meta.assertions,
    }
}

fn skipped_result(
    name: &str,
    category: &str,
    description: &str,
    warmups: usize,
    samples: usize,
    workload: WorkloadSize,
    reason: String,
) -> BenchResult {
    BenchResult {
        name: name.to_owned(),
        category: category.to_owned(),
        description: description.to_owned(),
        status: "skipped",
        skip_reason: Some(reason),
        warmups,
        samples,
        workload,
        timing_ms: None,
        throughput: None,
        samples_ms: Vec::new(),
        assertions: Vec::new(),
    }
}

// ----- Isolated disposable temp directory -----------------------------------

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("zeile-bench-{}-{label}-{n}", std::process::id()));
            // The PID can be reused after a crash. Only clean up a directory
            // this run created successfully.
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create isolated benchmark temp dir: {e}"),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, rel: &str, content: &[u8]) -> PathBuf {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create fixture parent dir");
        }
        fs::write(&full, content).expect("write fixture file");
        full
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// ----- Deterministic fixture generators -------------------------------------

/// Generates a syntactically valid Rust file with `target_lines` authored lines
/// (no extra blank trailing line, so `DocumentText::line_count() == target_lines`).
/// Places a known free function `bench_target_free` and a qualified method
/// `BenchService::compute_delta` near the 70% mark for `rust_snippet` lookups.
fn generate_rust_source(target_lines: usize) -> String {
    assert!(
        target_lines >= 40,
        "Rust fixture requires at least 40 lines"
    );
    let mut lines: Vec<String> = Vec::with_capacity(target_lines);
    lines.push("//! Synthetic deterministic Rust benchmark fixture.".to_owned());
    lines.push("pub struct BenchService { pub offset: usize, pub scale: u64 }".to_owned());

    let anchor_at = (target_lines * 7) / 10;
    let mut fn_id = 0usize;
    let mut anchored = false;

    while lines.len() + 18 <= target_lines {
        if !anchored && lines.len() >= anchor_at {
            lines.push("/// Known free function target for rust_snippet.".to_owned());
            lines.push("pub fn bench_target_free(input: &[u64], scale: u64) -> u64 {".to_owned());
            lines.push("    let mut acc: u64 = 0;".to_owned());
            lines.push("    for (idx, value) in input.iter().enumerate() {".to_owned());
            lines.push("        let weighted = value.wrapping_mul(scale);".to_owned());
            lines.push("        acc = acc.wrapping_add(weighted ^ (idx as u64));".to_owned());
            lines.push("    }".to_owned());
            lines.push("    acc".to_owned());
            lines.push("}".to_owned());
            lines.push("impl BenchService {".to_owned());
            lines.push("    pub fn compute_delta(&mut self, step: usize) -> usize {".to_owned());
            lines.push("        let next = self.offset.saturating_add(step);".to_owned());
            lines.push("        self.offset = next;".to_owned());
            lines.push("        next".to_owned());
            lines.push("    }".to_owned());
            lines.push("}".to_owned());
            anchored = true;
            continue;
        }
        lines.push(format!(
            "pub fn compute_block_{fn_id}(x: u64, y: u64) -> u64 {{"
        ));
        lines.push(format!("    let base = x.wrapping_add({fn_id});"));
        lines.push("    let mixed = (base ^ y).wrapping_mul(31);".to_owned());
        lines.push("    if mixed % 2 == 0 {".to_owned());
        lines.push("        mixed.wrapping_add(7)".to_owned());
        lines.push("    } else {".to_owned());
        lines.push("        mixed.wrapping_sub(3)".to_owned());
        lines.push("    }".to_owned());
        lines.push("}".to_owned());
        fn_id += 1;
    }

    while lines.len() < target_lines {
        let idx = lines.len();
        lines.push(format!("const TAIL_VALUE_{idx}: usize = {idx};"));
    }
    lines.join("\n")
}

/// Generates a dense multilingual UTF-8 fixture with ASCII, German umlauts,
/// CJK, Cyrillic, Arabic, combining diacritics, ZWJ family emoji, and flag emoji.
fn generate_utf8_source(target_lines: usize, crlf: bool) -> String {
    let sep = if crlf { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(target_lines * 110);
    for i in 0..target_lines {
        if i > 0 {
            out.push_str(sep);
        }
        let _ = write!(
            out,
            "line_{i:05}: Größe Übersicht cafe\u{0301} 日本語 性能测试 редактор محرر 👨‍👩‍👧‍👦 🇩🇪 end"
        );
    }
    out
}

struct MarkdownFixture {
    text: String,
    table_line: usize,
    embed_line: usize,
}

fn generate_markdown_source(target_lines: usize) -> MarkdownFixture {
    let mut lines: Vec<String> = Vec::with_capacity(target_lines + 32);
    lines.push("# Zeile Rich Markdown Benchmark".to_owned());
    lines.push(String::new());
    let mut table_line = 0usize;
    let mut embed_line = 0usize;
    let mut section = 0usize;

    while lines.len() < target_lines {
        lines.push(format!(
            "## Section {section}: Live Projection #perf #zeile"
        ));
        lines.push(String::new());
        lines.push(format!(
            "Paragraph {section} mixes **bold**, *italic*, `inline_code`, [docs](https://example.com/{section}), and [[note-{section}]] links."
        ));
        lines.push(String::new());
        lines.push("- [x] Verified rope byte offsets".to_owned());
        lines.push("- [ ] Measure cached viewport projection".to_owned());
        lines.push(String::new());
        if table_line == 0 {
            table_line = lines.len();
        }
        lines.push("| Metric | Baseline | Target |".to_owned());
        lines.push("| ------ | -------- | ------ |".to_owned());
        lines.push(format!("| Section {section} | 1.2ms | 0.8ms |"));
        lines.push("| Frame | 16.6ms | 8.3ms |".to_owned());
        lines.push(String::new());
        if embed_line == 0 {
            embed_line = lines.len();
        }
        lines.push("![[src/lib.rs#bench_target_free]]".to_owned());
        lines.push(String::new());
        lines.push("```rust".to_owned());
        lines.push(format!(
            "fn section_{section}(n: usize) -> usize {{ n + 1 }}"
        ));
        lines.push("```".to_owned());
        lines.push(String::new());
        if section.is_multiple_of(4) {
            lines.push("```mermaid".to_owned());
            lines.push("flowchart LR".to_owned());
            lines.push("  Edit --> Project --> Layout".to_owned());
            lines.push("```".to_owned());
            lines.push(String::new());
        }
        lines.push("> Source text remains the single editable source of truth.".to_owned());
        lines.push(String::new());
        section += 1;
    }
    lines.truncate(target_lines);
    MarkdownFixture {
        text: lines.join("\n"),
        table_line,
        embed_line,
    }
}

struct OrgFixture {
    text: String,
    table_line: usize,
}

fn generate_org_source(target_lines: usize) -> OrgFixture {
    let mut lines: Vec<String> = Vec::with_capacity(target_lines + 32);
    lines.push("#+TITLE: Zeile Org-mode Performance Fixture".to_owned());
    lines.push("#+AUTHOR: Bench".to_owned());
    lines.push(String::new());
    let mut table_line = 0usize;
    let mut idx = 0usize;

    while lines.len() < target_lines {
        lines.push(format!("* TODO [#A] Milestone {idx} :perf:core:"));
        lines.push("  SCHEDULED: <2026-12-20 Sun> DEADLINE: <2026-12-24 Thu>".to_owned());
        lines.push(format!(
            "  Notes for *milestone {idx}* with /italic/, =code=, and [[https://example.com/{idx}][spec]]."
        ));
        lines.push(format!("** DONE Subtask {idx}A [2/2] :bench:"));
        lines.push("   - [X] Build deterministic fixture".to_owned());
        lines.push("   - [X] Assert viewport invariants".to_owned());
        lines.push(format!("** TODO Subtask {idx}B [1/2] :ui:"));
        lines.push("   - [X] Measure cold parse".to_owned());
        lines.push("   - [ ] Measure cached projection".to_owned());
        if table_line == 0 {
            table_line = lines.len();
        }
        lines.push("| Stage | Cost | Status |".to_owned());
        lines.push("|-------+------+--------|".to_owned());
        lines.push(format!("| Parse {idx} | low | ok |"));
        lines.push("#+BEGIN_SRC rust".to_owned());
        lines.push(format!("let org_item_{idx} = {idx} * 2;"));
        lines.push("#+END_SRC".to_owned());
        lines.push(String::new());
        idx += 1;
    }
    lines.truncate(target_lines);
    OrgFixture {
        text: lines.join("\n"),
        table_line,
    }
}

struct SearchWorkspace {
    _dir: TempDir,
    root: PathBuf,
    expected_indexed_files: usize,
    expected_grep_hits: usize,
    total_bytes: usize,
}

fn build_search_workspace(file_count: usize) -> SearchWorkspace {
    let dir = TempDir::new("search-ws");
    dir.write(".gitignore", b"ignored/\n*.log\n");
    dir.write(
        "ignored/hidden_match.rs",
        b"const BENCH_NEEDLE_9999: u32 = 1;\n",
    );
    dir.write("build.log", b"BENCH_NEEDLE_8888 should be ignored\n");
    dir.write("blob.bin", b"BENCH_NEEDLE_7777\0binary\x01\x02");

    let mut total_bytes = 0usize;
    let mut expected_grep_hits = 0usize;
    for i in 0..file_count {
        let module = i % 20;
        let (ext, rel) = match i % 4 {
            0 => ("rs", format!("src/mod_{module:02}/worker_{i:04}.rs")),
            1 => ("rs", format!("src/mod_{module:02}/syntax_engine_{i:04}.rs")),
            2 => ("md", format!("notes/area_{module:02}/guide_{i:04}.md")),
            _ => ("org", format!("plans/area_{module:02}/roadmap_{i:04}.org")),
        };
        let mut content = String::with_capacity(2048);
        let _ = writeln!(content, "// Fixture file {i} ({ext})");
        for line in 0..40 {
            if line == 17 && i % 5 == 0 {
                let _ = writeln!(
                    content,
                    "pub const MARKER_{i}: &str = \"BENCH_NEEDLE_{i:04}\";"
                );
                expected_grep_hits += 1;
            } else {
                let _ = writeln!(
                    content,
                    "fn helper_{i}_{line}(val: usize) -> usize {{ val.wrapping_add({line}) }}"
                );
            }
        }
        total_bytes += content.len();
        dir.write(&rel, content.as_bytes());
    }
    // `.gitignore` + `blob.bin` + `file_count` generated files are walked by FileIndex.
    let expected_indexed_files = file_count + 2;
    let root = dir.path().to_path_buf();
    SearchWorkspace {
        _dir: dir,
        root,
        expected_indexed_files,
        expected_grep_hits,
        total_bytes,
    }
}

// ----- Headless Rune UI layout host -----------------------------------------

struct BenchUiHost {
    inner: SimpleHost,
    style_layers: Vec<StyleLayer>,
    style_rev: u64,
    polled_style_rev: u64,
    frame_times: Arc<Mutex<Vec<Duration>>>,
    last_tick: Option<Instant>,
    last_now: Option<f64>,
    step_count: usize,
    mode: UiStepMode,
}

#[derive(Clone, Copy)]
enum UiStepMode {
    CodeScroll,
    MarkdownStep,
    Static,
}

impl BenchUiHost {
    fn new(inner: SimpleHost, frame_times: Arc<Mutex<Vec<Duration>>>, mode: UiStepMode) -> Self {
        Self {
            inner,
            style_layers: Vec::new(),
            style_rev: 0,
            polled_style_rev: 0,
            frame_times,
            last_tick: None,
            last_now: None,
            step_count: 0,
            mode,
        }
    }

    fn with_style(mut self, sheet: StyleSheet) -> Self {
        self.style_layers = vec![StyleLayer {
            owner: StyleOwner::Config,
            sheet: Arc::new(sheet),
        }];
        self.style_rev = 1;
        self
    }

    fn set_style(&mut self, sheet: StyleSheet) {
        self.style_layers = vec![StyleLayer {
            owner: StyleOwner::Config,
            sheet: Arc::new(sheet),
        }];
        self.style_rev += 1;
    }
}

impl EditorHost for BenchUiHost {
    fn style(&self) -> StyleStack<'_> {
        StyleStack {
            rev: self.style_rev,
            layers: &self.style_layers,
        }
    }
    fn workspace(&self) -> &Workspace {
        self.inner.workspace()
    }
    fn decorations(&self, buffer: BufferId) -> Option<&BufferDecorations> {
        self.inner.decorations(buffer)
    }
    fn version(&self) -> u64 {
        self.inner.version()
    }
    fn chrome(&self) -> ChromeInfo {
        self.inner.chrome()
    }
    fn overlay(&self) -> Option<&UiOverlay> {
        self.inner.overlay()
    }
    fn sidebar(&self) -> &[SidebarPanel] {
        self.inner.sidebar()
    }
    fn panel_document(&self, buffer: BufferId) -> Option<&UiDocument> {
        self.inner.panel_document(buffer)
    }
    fn capability_prompt(&self) -> Option<&CapabilityPrompt> {
        self.inner.capability_prompt()
    }
    fn conflict(&self) -> Option<&ConflictBanner> {
        self.inner.conflict()
    }
    fn setup(&mut self, waker: UiWaker) {
        self.inner.setup(waker);
    }
    fn poll(&mut self, now_secs: f64) -> bool {
        if matches!(self.mode, UiStepMode::Static) {
            let style_changed = self.polled_style_rev != self.style_rev;
            self.polled_style_rev = self.style_rev;
            return self.inner.poll(now_secs) || style_changed;
        }
        // Rune may run a follow-up poll within the same virtual timestamp; only
        // record one elapsed duration per advancing frame.
        let is_new_frame = self
            .last_now
            .is_none_or(|prev| (now_secs - prev).abs() > 1e-9);
        if !is_new_frame {
            return false;
        }
        let now = Instant::now();
        if let Some(prev) = self.last_tick.replace(now)
            && let Ok(mut times) = self.frame_times.lock()
        {
            times.push(now.saturating_duration_since(prev));
        }
        self.last_now = Some(now_secs);
        self.step_count += 1;

        // Mutate the workspace each frame so Rune actually rebuilds and lays out
        // the visible editor rows rather than short-circuiting on an idle frame.
        let ws = self.inner.workspace_mut();
        match self.mode {
            UiStepMode::CodeScroll => {
                if self.step_count.is_multiple_of(2) {
                    ws.execute_command(CommandId::PageDown);
                } else {
                    ws.execute_command(CommandId::MoveDown);
                }
            }
            UiStepMode::MarkdownStep => {
                for _ in 0..3 {
                    ws.execute_command(CommandId::MoveDown);
                }
            }
            UiStepMode::Static => {}
        }
        true
    }
    fn handle_key(&mut self, key: KeyInput) -> bool {
        self.inner.handle_key(key)
    }
    fn ime_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) {
        self.inner.ime_preedit(text, cursor);
    }
    fn ime_commit(&mut self, text: &str) {
        self.inner.ime_commit(text);
    }
    fn command(&mut self, command: UiCommand) {
        self.inner.command(command);
    }
    fn apply_scene(&mut self, name: &str) {
        self.inner.apply_scene(name);
    }
}

fn inspect_tree_elements(tree_json: &serde_json::Value) -> (usize, usize, usize) {
    let Some(elements) = tree_json
        .get("elements")
        .and_then(serde_json::Value::as_array)
    else {
        return (0, 0, 0);
    };
    let mut row_nodes = 0usize;
    let mut non_empty_rows = 0usize;
    for el in elements {
        if let Some(key) = el.get("key").and_then(serde_json::Value::as_str)
            && key.starts_with("p1r")
        {
            row_nodes += 1;
            let has_area = el
                .get("rect")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|r| {
                    r.get(2).and_then(serde_json::Value::as_f64).unwrap_or(0.0) > 0.0
                        && r.get(3).and_then(serde_json::Value::as_f64).unwrap_or(0.0) > 0.0
                });
            if has_area {
                non_empty_rows += 1;
            }
        }
    }
    (elements.len(), row_nodes, non_empty_rows)
}

struct UiBenchSpec<'a> {
    name: &'a str,
    description: &'a str,
    text: &'a str,
    filename: &'a str,
    projection: ProjectionKind,
    step_mode: UiStepMode,
    style: Option<StyleSheet>,
    warmups: usize,
    samples: usize,
    max_virtualized_rows: usize,
}

fn run_ui_layout_bench(spec: &UiBenchSpec<'_>) -> BenchResult {
    let name = spec.name;
    let description = spec.description;
    let text = spec.text;
    let filename = spec.filename;
    let projection = spec.projection;
    let step_mode = spec.step_mode;
    let warmups = spec.warmups;
    let samples = spec.samples;
    let max_virtualized_rows = spec.max_virtualized_rows;
    let line_count = text.lines().count();
    let workload = WorkloadSize {
        lines: Some(line_count),
        bytes: Some(text.len()),
        ops: Some(1),
        files: None,
        viewport_rows: Some(VIEWPORT_ROWS),
        detail: format!(
            "1280x800 headless Rune frame (view + layout + render), {line_count} lines"
        ),
    };

    let tmp = TempDir::new(name);
    let tree_path = tmp.path().join("tree.json");
    // Frame 0 initializes; frames 1..=warmups warm caches; frames
    // warmups+1..=warmups+samples are measured; +1 trailing frame dumps tree JSON
    // outside the measured inter-poll intervals.
    let total_frames = warmups + samples + 2;

    let mut doc_text = DocumentText::from(text);
    doc_text.set_path(Some(tmp.path().join(filename)));
    let mut ws = Workspace::new();
    ws.open_document(TextDocument::new(doc_text));
    ws.active_pane_mut().projection = projection;

    let frame_times = Arc::new(Mutex::new(Vec::with_capacity(total_frames)));
    let mut host = BenchUiHost::new(SimpleHost::new(ws), Arc::clone(&frame_times), step_mode);
    if let Some(sheet) = spec.style.clone() {
        host = host.with_style(sheet);
    }
    let launch = LaunchSpec {
        title: "Zeile Bench",
        size: (1280.0, 800.0),
        scenes: Vec::new(),
        rune_args: Some(vec![
            "--tree".to_owned(),
            tree_path.to_string_lossy().into_owned(),
            "--frames".to_owned(),
            total_frames.to_string(),
            "--fps".to_owned(),
            "60".to_owned(),
            "--size".to_owned(),
            "1280x800".to_owned(),
            "--scale".to_owned(),
            "1".to_owned(),
        ]),
    };

    if let Err(err) = zeile_ui_rune::try_run(Box::new(host), launch) {
        return skipped_result(
            name,
            "ui_layout",
            description,
            warmups,
            samples,
            workload,
            format!("headless Rune unavailable: {err}"),
        );
    }

    // Verify the laid-out element tree dumped by Rune.
    let tree_raw = fs::read_to_string(&tree_path).expect("read Rune headless tree JSON");
    let tree_json: serde_json::Value =
        serde_json::from_str(&tree_raw).expect("parse Rune headless tree JSON");
    let (total_nodes, row_nodes, non_empty_rows) = inspect_tree_elements(&tree_json);
    assert!(
        total_nodes > 10,
        "{name}: expected laid-out element tree, got {total_nodes} elements"
    );
    assert!(
        row_nodes > 0 && non_empty_rows > 0,
        "{name}: expected visible editor rows (`p1r*`) with non-zero rects, got {row_nodes} ({non_empty_rows} sized)"
    );
    assert!(
        row_nodes <= max_virtualized_rows,
        "{name}: viewport virtualization broken: {row_nodes} rows > {max_virtualized_rows}"
    );

    let recorded = frame_times.lock().expect("lock frame times").clone();
    // Drop the initial frame + warmup frames, keep `samples` steady-state frames.
    let drop_prefix = warmups.min(recorded.len().saturating_sub(1));
    let measured: Vec<Duration> = recorded
        .into_iter()
        .skip(drop_prefix)
        .take(samples)
        .collect();
    assert!(
        !measured.is_empty(),
        "{name}: Rune headless loop produced no measured frames"
    );

    let (timing, throughput, samples_ms) = compute_stats(&measured, &workload);
    BenchResult {
        name: name.to_owned(),
        category: "ui_layout".to_owned(),
        description: description.to_owned(),
        status: "ok",
        skip_reason: None,
        warmups: drop_prefix,
        samples: measured.len(),
        workload,
        timing_ms: Some(timing),
        throughput: Some(throughput),
        samples_ms,
        assertions: vec![
            format!("tree_nodes={total_nodes} > 10"),
            format!("visible_rows={row_nodes} in 1..={max_virtualized_rows} (virtualized)"),
        ],
    }
}

// ----- Individual benchmark implementations ---------------------------------

fn bench_load_100k_rust(scale: ScaleConfig, rust_100k: &str) -> BenchResult {
    let dir = TempDir::new("load-100k");
    let file_path = dir.write("large_100k.rs", rust_100k.as_bytes());
    let expected_bytes = rust_100k.len();
    let workload = WorkloadSize {
        lines: Some(LINES_100K),
        bytes: Some(expected_bytes),
        ops: Some(1),
        files: Some(1),
        viewport_rows: None,
        detail: "DocumentText::load + TextDocument::open on 100k-line Rust file (warm OS cache)"
            .to_owned(),
    };
    measure_samples(
        BenchMeta {
            name: "load_100k_rust",
            category: "load",
            description: "Load a 100,000-line Rust file from disk into a rope with fingerprinting",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                format!("line_count == {LINES_100K}"),
                format!("len_bytes == {expected_bytes}"),
                "encoding == Utf8, line_ending == Lf, !is_modified".to_owned(),
            ],
        },
        || None::<TextDocument>,
        |slot| {
            let doc = TextDocument::open(&file_path).expect("open 100k rust fixture");
            *slot = Some(black_box(doc));
        },
        |slot| {
            let doc = slot.as_ref().expect("loaded doc");
            assert_eq!(doc.text().line_count(), LINES_100K);
            assert_eq!(doc.text().len_bytes(), expected_bytes);
            assert_eq!(doc.text().encoding(), TextEncoding::Utf8);
            assert_eq!(doc.text().line_ending(), LineEnding::Lf);
            assert_eq!(doc.language(), LanguageId::Rust);
            assert!(doc.text().disk_fingerprint().is_some());
            assert!(!doc.is_modified());
        },
    )
}

fn bench_load_utf8_crlf_bom(scale: ScaleConfig) -> BenchResult {
    let dir = TempDir::new("load-utf8");
    let body = generate_utf8_source(scale.utf8_lines, true);
    let mut raw = Vec::with_capacity(body.len() + 3);
    raw.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    raw.extend_from_slice(body.as_bytes());
    let file_path = dir.write("multilingual_bom.txt", &raw);
    let expected_bytes = body.len();
    let workload = WorkloadSize {
        lines: Some(scale.utf8_lines),
        bytes: Some(raw.len()),
        ops: Some(1),
        files: Some(1),
        viewport_rows: None,
        detail: "DocumentText::load on UTF-8 BOM + CRLF multilingual fixture".to_owned(),
    };
    measure_samples(
        BenchMeta {
            name: "load_utf8_crlf_bom",
            category: "load",
            description: "Decode and load a UTF-8 BOM + CRLF multilingual document from disk",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                format!("line_count == {}", scale.utf8_lines),
                "encoding == Utf8Bom, line_ending == CrLf".to_owned(),
            ],
        },
        || None::<DocumentText>,
        |slot| {
            let doc = DocumentText::load(&file_path).expect("load utf8 bom fixture");
            *slot = Some(black_box(doc));
        },
        |slot| {
            let doc = slot.as_ref().expect("loaded utf8 doc");
            assert_eq!(doc.line_count(), scale.utf8_lines);
            assert_eq!(doc.len_bytes(), expected_bytes);
            assert_eq!(doc.encoding(), TextEncoding::Utf8Bom);
            assert_eq!(doc.line_ending(), LineEnding::CrLf);
        },
    )
}

fn bench_edit_100k_multi_1000(scale: ScaleConfig, rust_100k_doc: &TextDocument) -> BenchResult {
    let edit_count = 1_000usize;
    let stride = LINES_100K / edit_count;
    let base_bytes = rust_100k_doc.text().len_bytes();
    let mut edits = Vec::with_capacity(edit_count);
    let mut net_delta: isize = 0;
    for i in 0..edit_count {
        let line = LineIdx(i * stride);
        let start = rust_100k_doc.text().line_start_byte(line);
        let end = rust_100k_doc.text().line_end_byte(line);
        let old_len = end.0 - start.0;
        let replacement = format!("// multi-edit-{i:04}: updated benchmark line");
        #[allow(clippy::cast_possible_wrap)]
        {
            net_delta += replacement.len() as isize - old_len as isize;
        }
        edits.push(Edit::new(start, end, replacement));
    }
    let changes = ChangeSet::new(edits).expect("valid non-overlapping multi-edit");
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_wrap)]
    let expected_bytes = (base_bytes as isize + net_delta) as usize;
    let initial_sel = SelectionSet::single(ByteOffset(0));

    let workload = WorkloadSize {
        lines: Some(LINES_100K),
        bytes: Some(base_bytes),
        ops: Some(edit_count),
        files: None,
        viewport_rows: None,
        detail: "1,000 non-overlapping length-changing edits in one atomic transaction".to_owned(),
    };

    measure_samples(
        BenchMeta {
            name: "edit_100k_multi_1000",
            category: "edit",
            description: "Apply 1,000 distributed edits across a 100k-line buffer in one transaction",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                format!("line_count == {LINES_100K}"),
                format!("syntax_edits == {edit_count}"),
                format!("len_bytes == {expected_bytes}"),
            ],
        },
        || (rust_100k_doc.clone(), 0usize),
        |(doc, ts_edits)| {
            let tx = Transaction::new(changes.clone());
            let applied = doc
                .apply_transaction(&tx, &initial_sel)
                .expect("apply 1000-edit transaction");
            *ts_edits = black_box(applied.syntax_edits.len());
        },
        |(doc, ts_edits)| {
            assert_eq!(doc.text().line_count(), LINES_100K);
            assert_eq!(doc.text().len_bytes(), expected_bytes);
            assert_eq!(*ts_edits, edit_count);
            assert_eq!(doc.revision(), Revision(1));
            assert_eq!(
                doc.text().line_text_without_newline(LineIdx(0)),
                "// multi-edit-0000: updated benchmark line"
            );
            assert_eq!(
                doc.text()
                    .line_text_without_newline(LineIdx((edit_count - 1) * stride)),
                format!(
                    "// multi-edit-{:04}: updated benchmark line",
                    edit_count - 1
                )
            );
        },
    )
}

fn bench_edit_100k_typing_burst(scale: ScaleConfig, rust_100k_doc: &TextDocument) -> BenchResult {
    let steps = 200usize;
    let mid_line = LineIdx(LINES_100K / 2);
    let insert_at = rust_100k_doc.text().line_start_byte(mid_line);
    let base_bytes = rust_100k_doc.text().len_bytes();
    let token = "x";
    let expected_bytes = base_bytes + steps * token.len();
    let workload = WorkloadSize {
        lines: Some(LINES_100K),
        bytes: Some(base_bytes),
        ops: Some(steps),
        files: None,
        viewport_rows: None,
        detail: "200 sequential single-byte typing transactions at line 50,000".to_owned(),
    };

    measure_samples(
        BenchMeta {
            name: "edit_100k_typing_burst",
            category: "edit",
            description: "Apply 200 sequential typing transactions in the middle of a 100k-line buffer",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                format!("revision == {steps}"),
                format!("len_bytes == {expected_bytes}"),
            ],
        },
        || (rust_100k_doc.clone(), insert_at),
        |(doc, cursor)| {
            let mut pos = *cursor;
            for _ in 0..steps {
                let cs = ChangeSet::new(vec![Edit::insert(pos, token)]).expect("insert edit");
                let sel = SelectionSet::single(pos);
                let applied = doc
                    .apply_transaction(&Transaction::new(cs), &sel)
                    .expect("typing step");
                pos = ByteOffset(pos.0 + token.len());
                black_box(applied.revision);
            }
            *cursor = pos;
        },
        |(doc, cursor)| {
            assert_eq!(doc.revision(), Revision(steps as u64));
            assert_eq!(doc.text().len_bytes(), expected_bytes);
            assert_eq!(cursor.0, insert_at.0 + steps);
            assert!(
                doc.text()
                    .line_text_without_newline(mid_line)
                    .starts_with(&"x".repeat(steps))
            );
        },
    )
}

fn bench_undo_redo_100k(scale: ScaleConfig, rust_100k_doc: &TextDocument) -> BenchResult {
    let tx_count = 100usize;
    let initial_hash = rust_100k_doc.text().content_hash();
    let initial_bytes = rust_100k_doc.text().len_bytes();

    // Prepare a 100k-line document with 100 recorded multi-line transactions.
    let mut prepared = rust_100k_doc.clone();
    let sel = SelectionSet::single(ByteOffset(0));
    for step in 0..tx_count {
        let line_a = LineIdx(step * 450);
        let line_b = LineIdx(50_000 + step * 450);
        let pos_a = prepared.text().line_start_byte(line_a);
        let pos_b = prepared.text().line_start_byte(line_b);
        let cs = ChangeSet::new(vec![
            Edit::insert(pos_a, format!("/*u{step:03}*/")),
            Edit::insert(pos_b, format!("/*v{step:03}*/")),
        ])
        .expect("undo fixture edit");
        prepared
            .apply_transaction(&Transaction::new(cs), &sel)
            .expect("record history step");
    }
    let edited_hash = prepared.text().content_hash();
    let edited_bytes = prepared.text().len_bytes();
    assert_ne!(initial_hash, edited_hash);

    let workload = WorkloadSize {
        lines: Some(LINES_100K),
        bytes: Some(edited_bytes),
        ops: Some(tx_count * 2),
        files: None,
        viewport_rows: None,
        detail: "100 full undos back to initial hash + 100 full redos back to edited hash"
            .to_owned(),
    };

    measure_samples(
        BenchMeta {
            name: "undo_redo_100k",
            category: "history",
            description: "Undo 100 multi-edit transactions and redo all 100 on a 100k-line buffer",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                "after 100 undos: content_hash == initial_hash".to_owned(),
                "after 100 redos: content_hash == edited_hash".to_owned(),
            ],
        },
        || (prepared.clone(), 0u64, 0usize),
        |(doc, undone_hash, undone_bytes)| {
            for _ in 0..tx_count {
                let replay = doc.undo().expect("undo ok");
                assert!(replay.is_some());
            }
            *undone_hash = doc.text().content_hash();
            *undone_bytes = doc.text().len_bytes();
            for _ in 0..tx_count {
                let replay = doc.redo().expect("redo ok");
                assert!(replay.is_some());
            }
            black_box(doc.revision());
        },
        |(doc, undone_hash, undone_bytes)| {
            assert_eq!(*undone_hash, initial_hash);
            assert_eq!(*undone_bytes, initial_bytes);
            assert_eq!(doc.text().content_hash(), edited_hash);
            assert_eq!(doc.text().len_bytes(), edited_bytes);
            assert_eq!(doc.text().line_count(), LINES_100K);
        },
    )
}

fn bench_nav_100k_modal(scale: ScaleConfig, rust_100k_doc: &TextDocument) -> BenchResult {
    let base_bytes = rust_100k_doc.text().len_bytes();
    let mut base_ws = Workspace::new();
    base_ws.open_document(rust_100k_doc.clone());
    base_ws.set_viewport_lines(VIEWPORT_ROWS);

    // Deterministic navigation sequence: 2 + 20 + 10 + 100 + 50 + 50 + 25 + 3 = 260 modal commands.
    let mut script = Vec::with_capacity(260);
    script.push(CommandId::DocEnd);
    script.push(CommandId::DocStart);
    for _ in 0..20 {
        script.push(CommandId::PageDown);
    }
    for _ in 0..10 {
        script.push(CommandId::PageUp);
    }
    for _ in 0..100 {
        script.push(CommandId::MoveDown);
    }
    for _ in 0..50 {
        script.push(CommandId::MoveUp);
    }
    for _ in 0..50 {
        script.push(CommandId::WordForward);
    }
    for _ in 0..25 {
        script.push(CommandId::WordBackward);
    }
    script.push(CommandId::LineEnd);
    script.push(CommandId::LineStart);
    script.push(CommandId::MatchBracket);
    let op_count = script.len();

    let workload = WorkloadSize {
        lines: Some(LINES_100K),
        bytes: Some(base_bytes),
        ops: Some(op_count),
        files: None,
        viewport_rows: Some(VIEWPORT_ROWS),
        detail: "260 modal commands (DocEnd/DocStart/Page/Line/Word/Bracket) on 100k lines"
            .to_owned(),
    };

    measure_samples(
        BenchMeta {
            name: "nav_100k_modal",
            category: "navigation",
            description: "Execute 260 modal navigation commands across a 100k-line workspace buffer",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                "DocEnd reaches final lines of 100k buffer".to_owned(),
                "final cursor lies on a valid char boundary inside buffer".to_owned(),
            ],
        },
        || (base_ws.clone(), 0usize),
        |(ws, end_line_seen)| {
            for (idx, cmd) in script.iter().enumerate() {
                ws.execute_command(cmd.clone());
                if idx == 0 {
                    let text = ws.active_text().expect("active text");
                    let head = ws.selections().primary().cursor(text);
                    *end_line_seen = text.byte_to_line(head).0;
                }
            }
            black_box(ws.selections().primary().head);
        },
        |(ws, end_line_seen)| {
            let text = ws.active_text().expect("active text");
            let pos = ws.selections().primary().cursor(text);
            assert!(
                *end_line_seen >= LINES_100K - 2,
                "DocEnd should reach end of 100k buffer, got line {end_line_seen}"
            );
            assert!(pos.0 <= text.len_bytes());
            assert!(text.is_char_boundary(pos));
            assert_eq!(ws.mode(), Mode::Normal);
        },
    )
}

fn bench_utf8_grapheme_and_utf16(scale: ScaleConfig) -> BenchResult {
    let source = generate_utf8_source(scale.utf8_lines, false);
    let base_doc = DocumentText::from(source.as_str());
    let sample_lines = 400usize.min(scale.utf8_lines);
    let stride = (scale.utf8_lines / sample_lines).max(1);
    let edit_lines = 50usize.min(scale.utf8_lines);

    // Precompute operations count: grapheme steps + snap checks + utf16 roundtrips + edits.
    let mut target_offsets = Vec::with_capacity(sample_lines);
    for i in 0..sample_lines {
        let line = LineIdx((i * stride).min(scale.utf8_lines - 1));
        target_offsets.push(base_doc.line_start_byte(line));
    }

    let ops_per_sample = sample_lines * 16 + edit_lines;
    let workload = WorkloadSize {
        lines: Some(scale.utf8_lines),
        bytes: Some(base_doc.len_bytes()),
        ops: Some(ops_per_sample),
        files: None,
        viewport_rows: None,
        detail: "grapheme fwd/bwd stepping, mid-codepoint snap, UTF-16 round-trips, emoji edits"
            .to_owned(),
    };

    measure_samples(
        BenchMeta {
            name: "utf8_grapheme_and_utf16",
            category: "utf8",
            description: "Step graphemes, snap offsets, convert UTF-8/UTF-16, and edit dense multilingual text",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                "prev_grapheme(next_grapheme(off)) == off across ZWJ/combining/CJK".to_owned(),
                "utf16_to_byte(byte_to_utf16(off)) == off round-trip exact".to_owned(),
                "multi-byte emoji edits preserve valid UTF-8 boundaries".to_owned(),
            ],
        },
        || (base_doc.clone(), 0usize),
        |(doc, checked)| {
            let mut count = 0usize;
            for &line_start in &target_offsets {
                let mut cur = line_start;
                for _ in 0..12 {
                    let next = doc.next_grapheme(cur);
                    if next == cur {
                        break;
                    }
                    let back = doc.prev_grapheme(next);
                    assert_eq!(back, cur, "grapheme forward/backward symmetry failed");
                    // Probe mid-byte snap when grapheme spans multiple bytes.
                    if next.0 > cur.0 + 1 {
                        let snapped = doc.snap(ByteOffset(cur.0 + 1));
                        assert!(doc.is_char_boundary(snapped));
                        assert!(snapped <= ByteOffset(cur.0 + 1));
                    }
                    let u16_pos = doc.byte_to_utf16(next);
                    let rt = doc.utf16_to_byte(u16_pos);
                    assert_eq!(rt, next, "UTF-16 round-trip mismatch");
                    cur = next;
                    count += 1;
                }
            }
            // Apply multi-byte UTF-8 edits (emoji + combining accent + CJK).
            let mut edits = Vec::with_capacity(edit_lines);
            for i in 0..edit_lines {
                let at = doc.line_start_byte(LineIdx(i * stride));
                edits.push(Edit::insert(at, "🦀e\u{0301}日本"));
            }
            let cs = ChangeSet::new(edits).expect("utf8 edits");
            let ts = cs.apply(doc).expect("apply utf8 edits");
            *checked = black_box(count + ts.len());
        },
        |(doc, checked)| {
            assert!(*checked > sample_lines);
            assert!(
                doc.line_text_without_newline(LineIdx(0))
                    .starts_with("🦀e\u{0301}日本")
            );
            assert_eq!(doc.line_count(), scale.utf8_lines);
        },
    )
}

fn bench_markdown_parse_and_viewport(scale: ScaleConfig, fixture: &MarkdownFixture) -> BenchResult {
    let mut doc_text = DocumentText::from(fixture.text.as_str());
    doc_text.set_path(Some(PathBuf::from("bench_notes.md")));
    let buffer = BufferKind::Text(TextDocument::new(doc_text));
    let decorations = BufferDecorations::default();
    let sels = SelectionSet::single(ByteOffset(0));
    let opts = ProjectionOptions {
        markdown: Some(MarkdownOptions::RICH),
        ..ProjectionOptions::default()
    };

    let workload = WorkloadSize {
        lines: Some(scale.markdown_lines),
        bytes: Some(fixture.text.len()),
        ops: Some(VIEWPORT_ROWS),
        files: None,
        viewport_rows: Some(VIEWPORT_ROWS),
        detail: "cold parse_markdown_document + rich Projection + 60-row viewport materialization"
            .to_owned(),
    };

    measure_samples(
        BenchMeta {
            name: "markdown_parse_and_viewport",
            category: "markdown",
            description: "Parse a large Markdown document and materialize a 60-row rich viewport",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                "rich row_count < source line_count (islands collapsed)".to_owned(),
                "viewport yields 60 valid RowSpecs".to_owned(),
            ],
        },
        || (0usize, 0usize, 0usize),
        |(row_count, island_count, built_rows)| {
            let text = buffer.text().expect("markdown text");
            let parsed = parse_markdown_document(text);
            let proj = Projection::with_parsed_markdown(
                &buffer,
                ProjectionKind::MarkdownRich,
                &sels,
                &[],
                &decorations,
                None,
                opts,
                &parsed,
            );
            let mid = proj.row_count() / 2;
            let rows: Vec<_> = proj.rows(mid..mid + VIEWPORT_ROWS).collect();
            *row_count = proj.row_count();
            *island_count = proj.islands().len();
            *built_rows = black_box(rows.len());
        },
        |(row_count, island_count, built_rows)| {
            assert!(*island_count > 0, "expected collapsed Markdown islands");
            assert!(
                *row_count < scale.markdown_lines,
                "expected rich projection to collapse islands ({row_count} < {})",
                scale.markdown_lines
            );
            assert_eq!(*built_rows, VIEWPORT_ROWS);
        },
    )
}

fn bench_markdown_viewport_cached(scale: ScaleConfig, fixture: &MarkdownFixture) -> BenchResult {
    let mut doc_text = DocumentText::from(fixture.text.as_str());
    doc_text.set_path(Some(PathBuf::from("bench_notes.md")));
    let parsed = parse_markdown_document(&doc_text);
    let table_offset = doc_text.line_start_byte(LineIdx(fixture.table_line));
    let embed_offset = doc_text.line_start_byte(LineIdx(fixture.embed_line));
    let mid_offset = doc_text.line_start_byte(LineIdx(scale.markdown_lines / 2));
    let end_offset = doc_text.line_start_byte(LineIdx(scale.markdown_lines.saturating_sub(5)));
    let cursor_positions = [
        ByteOffset(0),
        table_offset,
        embed_offset,
        mid_offset,
        end_offset,
    ];
    let buffer = BufferKind::Text(TextDocument::new(doc_text));
    let decorations = BufferDecorations::default();
    let opts = ProjectionOptions {
        markdown: Some(MarkdownOptions::RICH),
        ..ProjectionOptions::default()
    };

    let workload = WorkloadSize {
        lines: Some(scale.markdown_lines),
        bytes: Some(fixture.text.len()),
        ops: Some(cursor_positions.len() * VIEWPORT_ROWS),
        files: None,
        viewport_rows: Some(VIEWPORT_ROWS),
        detail:
            "5 cached-parse Projection rebuilds (including table/embed reveal) + 60-row viewports"
                .to_owned(),
    };

    measure_samples(
        BenchMeta {
            name: "markdown_viewport_cached",
            category: "markdown",
            description: "Rebuild rich Markdown viewport across 5 cursor moves reusing cached ParsedMarkdown",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                "moving caret onto table reveals collapsed rows (row_count increases)".to_owned(),
                "all 5 viewports materialize valid RowSpecs".to_owned(),
            ],
        },
        || (0usize, 0usize, 0usize),
        |(collapsed_rows, revealed_rows, total_built)| {
            let mut built = 0usize;
            for (idx, &pos) in cursor_positions.iter().enumerate() {
                let sels = SelectionSet::single(pos);
                let proj = Projection::with_parsed_markdown(
                    &buffer,
                    ProjectionKind::MarkdownRich,
                    &sels,
                    &[],
                    &decorations,
                    None,
                    opts,
                    &parsed,
                );
                if idx == 0 {
                    *collapsed_rows = proj.row_count();
                } else if idx == 1 {
                    *revealed_rows = proj.row_count();
                }
                let start = proj.row_for_byte(pos).saturating_sub(5);
                for row in proj.rows(start..start + VIEWPORT_ROWS) {
                    black_box(&row.text);
                    built += 1;
                }
            }
            *total_built = built;
        },
        |(collapsed_rows, revealed_rows, total_built)| {
            assert!(
                *revealed_rows > *collapsed_rows,
                "caret on table should reveal collapsed rows ({revealed_rows} > {collapsed_rows})"
            );
            assert!(*total_built >= cursor_positions.len() * 5);
        },
    )
}

fn bench_org_parse_and_viewport(scale: ScaleConfig, fixture: &OrgFixture) -> BenchResult {
    let mut doc_text = DocumentText::from(fixture.text.as_str());
    doc_text.set_path(Some(PathBuf::from("roadmap.org")));
    let buffer = BufferKind::Text(TextDocument::new(doc_text));
    let decorations = BufferDecorations::default();
    let sels = SelectionSet::single(ByteOffset(0));
    let today = CalendarDate::new(2026, 12, 13).expect("valid date");
    let opts = ProjectionOptions {
        markdown: Some(MarkdownOptions::RICH),
        ..ProjectionOptions::default()
    };

    let workload = WorkloadSize {
        lines: Some(scale.org_lines),
        bytes: Some(fixture.text.len()),
        ops: Some(VIEWPORT_ROWS),
        files: None,
        viewport_rows: Some(VIEWPORT_ROWS),
        detail: "cold parse_org_document + rich Org Projection + 60-row viewport materialization"
            .to_owned(),
    };

    measure_samples(
        BenchMeta {
            name: "org_parse_and_viewport",
            category: "org",
            description: "Parse a large Org-mode document and materialize a 60-row rich viewport",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                "headings > 0 and rich Org islands collapsed".to_owned(),
                "viewport yields 60 valid RowSpecs".to_owned(),
            ],
        },
        || (0usize, 0usize, 0usize),
        |(headings, row_count, built_rows)| {
            let text = buffer.text().expect("org text");
            let parsed = parse_org_document(text);
            *headings = parsed.headings().len();
            let proj = Projection::with_parsed_org(
                &buffer,
                ProjectionKind::OrgRich,
                &sels,
                &[],
                &decorations,
                None,
                opts,
                &parsed,
            )
            .with_today(today);
            let mid = proj.row_count() / 2;
            let rows: Vec<_> = proj.rows(mid..mid + VIEWPORT_ROWS).collect();
            *row_count = proj.row_count();
            *built_rows = black_box(rows.len());
        },
        |(headings, row_count, built_rows)| {
            assert!(*headings > 0, "expected parsed Org headings");
            assert!(
                *row_count < scale.org_lines,
                "expected rich Org projection to collapse tables/blocks ({row_count} < {})",
                scale.org_lines
            );
            assert_eq!(*built_rows, VIEWPORT_ROWS);
        },
    )
}

fn bench_org_viewport_cached(scale: ScaleConfig, fixture: &OrgFixture) -> BenchResult {
    let mut doc_text = DocumentText::from(fixture.text.as_str());
    doc_text.set_path(Some(PathBuf::from("roadmap.org")));
    let parsed = parse_org_document(&doc_text);
    let table_offset = doc_text.line_start_byte(LineIdx(fixture.table_line));
    let mid_offset = doc_text.line_start_byte(LineIdx(scale.org_lines / 2));
    let end_offset = doc_text.line_start_byte(LineIdx(scale.org_lines.saturating_sub(5)));
    let cursor_positions = [ByteOffset(0), table_offset, mid_offset, end_offset];
    let buffer = BufferKind::Text(TextDocument::new(doc_text));
    let decorations = BufferDecorations::default();
    let today = CalendarDate::new(2026, 12, 13).expect("valid date");
    let opts = ProjectionOptions {
        markdown: Some(MarkdownOptions::RICH),
        ..ProjectionOptions::default()
    };

    let workload = WorkloadSize {
        lines: Some(scale.org_lines),
        bytes: Some(fixture.text.len()),
        ops: Some(cursor_positions.len() * VIEWPORT_ROWS),
        files: None,
        viewport_rows: Some(VIEWPORT_ROWS),
        detail: "4 cached-parse Org Projection rebuilds + 60-row viewport materializations"
            .to_owned(),
    };

    measure_samples(
        BenchMeta {
            name: "org_viewport_cached",
            category: "org",
            description: "Rebuild rich Org viewport across 4 cursor moves reusing cached ParsedOrg",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                "heading rows carry MarkdownHeading kind".to_owned(),
                "table reveal increases row_count".to_owned(),
            ],
        },
        || (0usize, 0usize, false),
        |(collapsed_rows, revealed_rows, saw_heading)| {
            for (idx, &pos) in cursor_positions.iter().enumerate() {
                let sels = SelectionSet::single(pos);
                let proj = Projection::with_parsed_org(
                    &buffer,
                    ProjectionKind::OrgRich,
                    &sels,
                    &[],
                    &decorations,
                    None,
                    opts,
                    &parsed,
                )
                .with_today(today);
                if idx == 0 {
                    *collapsed_rows = proj.row_count();
                } else if idx == 1 {
                    *revealed_rows = proj.row_count();
                }
                let start = proj.row_for_byte(pos).saturating_sub(5);
                for row in proj.rows(start..start + VIEWPORT_ROWS) {
                    if matches!(row.kind, RowKind::MarkdownHeading(_)) {
                        *saw_heading = true;
                    }
                    black_box(&row.text);
                }
            }
        },
        |(collapsed_rows, revealed_rows, saw_heading)| {
            assert!(*saw_heading, "expected Org heading row in viewport");
            assert!(
                *revealed_rows > *collapsed_rows,
                "caret on Org table should reveal rows ({revealed_rows} > {collapsed_rows})"
            );
        },
    )
}

fn bench_search_suite(scale: ScaleConfig, ws: &SearchWorkspace) -> Vec<BenchResult> {
    let mut results = Vec::new();

    // 1. FileIndex::build
    let index_workload = WorkloadSize {
        lines: None,
        bytes: Some(ws.total_bytes),
        ops: Some(ws.expected_indexed_files),
        files: Some(ws.expected_indexed_files),
        viewport_rows: None,
        detail: format!(
            "FileIndex::build over {} isolated files (with .gitignore filtering)",
            ws.expected_indexed_files
        ),
    };
    results.push(measure_samples(
        BenchMeta {
            name: "search_file_index_build",
            category: "search",
            description: "Walk and index an isolated workspace directory respecting .gitignore",
            warmups: scale.warmups,
            samples: scale.samples,
            workload: index_workload,
            assertions: vec![
                format!("indexed_files == {}", ws.expected_indexed_files),
                "ignored/ and *.log excluded".to_owned(),
            ],
        },
        || None::<FileIndex>,
        |slot| {
            *slot = Some(black_box(FileIndex::build(&ws.root)));
        },
        |slot| {
            let idx = slot.as_ref().expect("built index");
            assert_eq!(idx.len(), ws.expected_indexed_files);
            assert!(!idx.truncated());
            assert!(
                !idx.rel_paths()
                    .any(|p| p.starts_with("ignored/") || p.ends_with(".log"))
            );
        },
    ));

    // 2. FileIndex::fuzzy_filter across 20 realistic queries
    let index = FileIndex::build(&ws.root);
    let queries = [
        "syntax",
        "worker",
        "mod_05/work",
        "guide",
        "roadmap",
        "syneng",
        "area_03",
        "src/mod_01",
        "rs",
        "md",
        "org",
        "0004",
        "0012",
        "mod_11/syn",
        "plans/area",
        "notes/area",
        "work00",
        "guide_00",
        "road",
        "zzzznomatch",
    ];
    let fuzzy_workload = WorkloadSize {
        lines: None,
        bytes: None,
        ops: Some(queries.len()),
        files: Some(index.len()),
        viewport_rows: None,
        detail: format!(
            "{} nucleo fuzzy_filter queries over {} paths",
            queries.len(),
            index.len()
        ),
    };
    results.push(measure_samples(
        BenchMeta {
            name: "search_fuzzy_filter",
            category: "search",
            description: "Run 20 nucleo fuzzy file-picker queries over the workspace index",
            warmups: scale.warmups,
            samples: scale.samples,
            workload: fuzzy_workload,
            assertions: vec![
                "scores sorted descending per query".to_owned(),
                "non-matching query returns 0 hits".to_owned(),
            ],
        },
        || (0usize, 0usize),
        |(total_hits, nomatch_hits)| {
            let mut sum = 0usize;
            for &q in &queries {
                let hits = index.fuzzy_filter(q, 25);
                assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));
                if q == "zzzznomatch" {
                    *nomatch_hits = hits.len();
                }
                sum += hits.len();
            }
            *total_hits = black_box(sum);
        },
        |(total_hits, nomatch_hits)| {
            assert!(*total_hits > 0);
            assert_eq!(*nomatch_hits, 0);
        },
    ));

    // 3. workspace_grep
    let grep_workload = WorkloadSize {
        lines: None,
        bytes: Some(ws.total_bytes),
        ops: Some(ws.expected_grep_hits),
        files: Some(ws.expected_indexed_files),
        viewport_rows: None,
        detail: format!(
            "regex workspace_grep across {} files expecting {} hits (skips binary & ignored)",
            ws.expected_indexed_files, ws.expected_grep_hits
        ),
    };
    results.push(measure_samples(
        BenchMeta {
            name: "search_workspace_grep",
            category: "search",
            description: "Regex grep across an isolated workspace tree skipping binaries and ignored files",
            warmups: scale.warmups,
            samples: scale.samples,
            workload: grep_workload,
            assertions: vec![
                format!("hits == {}", ws.expected_grep_hits),
                "every match slice matches regex needle".to_owned(),
            ],
        },
        Vec::new,
        |hits| {
            *hits = black_box(
                workspace_grep(&ws.root, r"BENCH_NEEDLE_\d{4}", 10_000).expect("workspace grep"),
            );
        },
        |hits| {
            assert_eq!(hits.len(), ws.expected_grep_hits);
            for h in hits {
                let matched = &h.line_text[h.match_start..h.match_end];
                assert!(matched.starts_with("BENCH_NEEDLE_"));
                assert_eq!(h.line, 18);
                assert_eq!(h.col, h.match_start);
            }
        },
    ));

    results
}

fn bench_syntax_suite(scale: ScaleConfig) -> Vec<BenchResult> {
    let rust_src = generate_rust_source(scale.syntax_lines);
    let doc = DocumentText::from(rust_src.as_str());
    let buf_id = BufferId(1);
    let mut results = Vec::new();

    // 1. Cold full Tree-sitter parse
    let parse_workload = WorkloadSize {
        lines: Some(scale.syntax_lines),
        bytes: Some(doc.len_bytes()),
        ops: Some(1),
        files: None,
        viewport_rows: None,
        detail: format!(
            "full Tree-sitter Rust parse of {} lines",
            scale.syntax_lines
        ),
    };
    results.push(measure_samples(
        BenchMeta {
            name: "syntax_parse_rust",
            category: "syntax",
            description: "Full Tree-sitter Rust parse from rope chunks",
            warmups: scale.warmups,
            samples: scale.samples,
            workload: parse_workload,
            assertions: vec!["SyntaxEngine::has_tree == true".to_owned()],
        },
        SyntaxEngine::new,
        |engine| {
            engine.parse(buf_id, LanguageId::Rust, Revision(1), &doc);
            black_box(engine.has_tree(buf_id));
        },
        |engine| {
            assert!(engine.has_tree(buf_id));
            assert_eq!(engine.revision(buf_id), Some(Revision(1)));
        },
    ));

    // 2. Incremental edit + Tree-sitter reparse + 60-line viewport highlight
    let mid_line = scale.syntax_lines / 2;
    let inc_workload = WorkloadSize {
        lines: Some(scale.syntax_lines),
        bytes: Some(doc.len_bytes()),
        ops: Some(1),
        files: None,
        viewport_rows: Some(VIEWPORT_ROWS),
        detail: "1 single-line edit + SyntaxEngine::apply_edits + 60-line viewport highlight"
            .to_owned(),
    };
    results.push(measure_samples(
        BenchMeta {
            name: "syntax_incremental_edit_rust",
            category: "syntax",
            description: "Incremental Tree-sitter reparse after a mid-file edit plus 60-line viewport highlight",
            warmups: scale.warmups,
            samples: scale.samples,
            workload: inc_workload,
            assertions: vec![
                "incremental apply_edits returns true and advances revision".to_owned(),
                "highlighted spans lie on valid UTF-8 boundaries".to_owned(),
            ],
        },
        || {
            let mut engine = SyntaxEngine::new();
            let d = doc.clone();
            engine.parse(buf_id, LanguageId::Rust, Revision(1), &d);
            (engine, d, BTreeMap::new())
        },
        |(engine, d, spans)| {
            let at = d.line_start_byte(LineIdx(mid_line));
            let cs = ChangeSet::new(vec![Edit::insert(at, "/*inc*/")]).expect("inc edit");
            let ts_edits = cs.apply(d).expect("apply inc edit");
            let ok = engine.apply_edits(buf_id, Revision(2), &ts_edits, d);
            assert!(ok);
            let vp_start = mid_line.saturating_sub(10);
            *spans =
                black_box(engine.highlight_range(buf_id, d, vp_start..vp_start + VIEWPORT_ROWS));
        },
        |(engine, d, spans)| {
            assert_eq!(engine.revision(buf_id), Some(Revision(2)));
            assert!(!spans.is_empty());
            for (&line, line_spans) in spans {
                let text = d.line_text_without_newline(LineIdx(line));
                for sp in line_spans {
                    assert!(sp.start_byte < sp.end_byte && sp.end_byte <= text.len());
                    assert!(text.is_char_boundary(sp.start_byte));
                    assert!(text.is_char_boundary(sp.end_byte));
                }
            }
        },
    ));

    // 3. Pure viewport highlighting across top, middle, and bottom viewports
    let mut parsed_engine = SyntaxEngine::new();
    parsed_engine.parse(buf_id, LanguageId::Rust, Revision(1), &doc);
    let viewports = [
        0..VIEWPORT_ROWS,
        (scale.syntax_lines / 2)..(scale.syntax_lines / 2 + VIEWPORT_ROWS),
        scale.syntax_lines.saturating_sub(VIEWPORT_ROWS)..scale.syntax_lines,
    ];
    let hl_workload = WorkloadSize {
        lines: Some(scale.syntax_lines),
        bytes: Some(doc.len_bytes()),
        ops: Some(viewports.len() * VIEWPORT_ROWS),
        files: None,
        viewport_rows: Some(VIEWPORT_ROWS),
        detail: "3x 60-line viewport highlight_range queries (top, middle, bottom)".to_owned(),
    };
    results.push(measure_samples(
        BenchMeta {
            name: "syntax_highlight_viewport_rust",
            category: "syntax",
            description: "Highlight top, middle, and bottom 60-line viewports from a cached Rust tree",
            warmups: scale.warmups,
            samples: scale.samples,
            workload: hl_workload,
            assertions: vec![
                "non-empty spans in all 3 viewports".to_owned(),
                "keyword and function token kinds present".to_owned(),
            ],
        },
        || (0usize, false, false),
        |(span_total, saw_kw, saw_fn)| {
            let mut total = 0usize;
            for vp in &viewports {
                let map = parsed_engine.highlight_range(buf_id, &doc, vp.clone());
                assert!(!map.is_empty(), "viewport {vp:?} produced no spans");
                for line_spans in map.values() {
                    total += line_spans.len();
                    for sp in line_spans {
                        if sp.kind == SyntaxTokenKind::Keyword {
                            *saw_kw = true;
                        }
                        if sp.kind == SyntaxTokenKind::Function {
                            *saw_fn = true;
                        }
                    }
                }
            }
            *span_total = black_box(total);
        },
        |(span_total, saw_kw, saw_fn)| {
            assert!(*span_total > 100);
            assert!(*saw_kw, "expected Keyword tokens");
            assert!(*saw_fn, "expected Function tokens");
        },
    ));

    results
}

/// Preserves the `rust_snippet` benchmark name for live-note Rust symbol embeds.
fn bench_rust_snippet(scale: ScaleConfig) -> BenchResult {
    let rust_src = generate_rust_source(scale.snippet_lines);
    let doc = DocumentText::from(rust_src.as_str());
    let symbols = ["bench_target_free", "BenchService::compute_delta"];
    let workload = WorkloadSize {
        lines: Some(scale.snippet_lines),
        bytes: Some(doc.len_bytes()),
        ops: Some(symbols.len()),
        files: None,
        viewport_rows: Some(RUST_SNIPPET_MAX_LINES),
        detail: format!(
            "rust_snippet for free fn and qualified impl method in {} lines",
            scale.snippet_lines
        ),
    };

    measure_samples(
        BenchMeta {
            name: "rust_snippet",
            category: "snippets",
            description: "Extract and highlight live-note Rust snippets (free function and qualified impl method)",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec![
                "free fn bench_target_free and method BenchService::compute_delta resolved"
                    .to_owned(),
                "lines.len() == spans.len() <= RUST_SNIPPET_MAX_LINES and char-boundary aligned"
                    .to_owned(),
            ],
        },
        || (None::<RustSnippet>, None::<RustSnippet>),
        |(free_slot, method_slot)| {
            let s0 = rust_snippet(&doc, symbols[0]).expect("extract free rust_snippet");
            let s1 = rust_snippet(&doc, symbols[1]).expect("extract method rust_snippet");
            *free_slot = Some(black_box(s0));
            *method_slot = Some(black_box(s1));
        },
        |(free_slot, method_slot)| {
            for (label, sn, expected_sig) in [
                (
                    "free",
                    free_slot.as_ref().expect("free snippet"),
                    "pub fn bench_target_free(",
                ),
                (
                    "method",
                    method_slot.as_ref().expect("method snippet"),
                    "pub fn compute_delta(",
                ),
            ] {
                assert!(sn.line > 0, "{label}: expected non-zero start line");
                assert!(!sn.lines.is_empty() && sn.lines.len() <= RUST_SNIPPET_MAX_LINES);
                assert_eq!(sn.lines.len(), sn.spans.len());
                assert!(
                    sn.lines[0].starts_with(expected_sig),
                    "{label}: unexpected first line {:?}",
                    sn.lines[0]
                );
                for (line, spans) in sn.lines.iter().zip(&sn.spans) {
                    assert!(line.len() <= RUST_SNIPPET_MAX_LINE_BYTES);
                    for sp in spans {
                        assert!(sp.start_byte < sp.end_byte && sp.end_byte <= line.len());
                        assert!(line.is_char_boundary(sp.start_byte));
                        assert!(line.is_char_boundary(sp.end_byte));
                    }
                }
                assert!(
                    sn.spans[0]
                        .iter()
                        .any(|sp| sp.kind == SyntaxTokenKind::Keyword)
                );
                assert!(
                    sn.spans[0]
                        .iter()
                        .any(|sp| sp.kind == SyntaxTokenKind::Function)
                );
            }
        },
    )
}

// ----- Whole-editor frames --------------------------------------------------

const FRAME_BUFFERS: usize = 20;
const FRAME_DIAGNOSTICS: usize = 50;
const FRAME_DIFFS: usize = 36;
const FRAME_THREADS: usize = 12;
/// Frames per sample, so one sample is long enough to time.
const FRAMES: usize = 50;

/// What one group of installed plugins reads, as the body of its `label()`.
const FRAME_PLUGINS: &[(&str, usize, &str, &str)] = &[
    (
        "ruler",
        6,
        "editor.line_count, editor.cursor_line",
        "editor.cursor_line().to_string() + \"/\" + editor.line_count().to_string()",
    ),
    (
        "problems",
        4,
        "editor.diagnostics_json",
        "\"problems \" + editor.diagnostics_json().byte_len().to_string()",
    ),
    (
        "changes",
        4,
        "editor.git_status_json, editor.git_diff_json",
        "\"changes \" + (editor.git_status_json().byte_len() + editor.git_diff_json(\"src/file_0.rs\").byte_len()).to_string()",
    ),
    (
        "crew",
        3,
        "editor.agent_threads_json",
        "\"crew \" + editor.agent_threads_json().byte_len().to_string()",
    ),
    ("badge", 3, "", "\"ready\""),
];

fn frame_plugin(id: &str, uses: &str, label: &str) -> String {
    let (kind, uses) = match uses {
        "" => ("pure fn", String::new()),
        some => ("fn", format!(" uses [{some}]")),
    };
    format!(
        r#"import editor
pub pure fn extensions() -> editor.Extensions {{ editor.Extensions(live: true) }}
pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}
pub {kind} view(state: editor.StateEnvelope) -> editor.PluginView{uses} {{
    editor.PluginView(title: "{id}", surfaces: [
        editor.Surface(slot: "status", node: editor.UiNode(
            id: "{id}", kind: editor.NodeKind::Badge, text: {label},
        )),
    ])
}}
"#
    )
}

/// The assembled editor with a working day's load. The services run as in the real editor,
/// but [`FrameEditor::settle`] waits for their first replies before anything is timed.
struct FrameEditor {
    c: app::controller::Controller,
    dir: TempDir,
    plugins: Vec<String>,
    /// Advances the caret so a "moved" frame really differs from the one before.
    step: usize,
}

impl FrameEditor {
    fn new(label: &str) -> Self {
        let dir = TempDir::new(label);
        let root = fs::canonicalize(dir.path()).expect("canonical bench root");
        for sub in ["src", "plugins", "themes"] {
            fs::create_dir_all(root.join(sub)).expect("create bench dirs");
        }
        let mut c = app::controller::Controller::new(app::controller::ControllerOptions {
            plugin_dir: Some(root.join("plugins")),
            themes_dir: Some(root.join("themes")),
            ..app::controller::ControllerOptions::isolated(&root)
        });
        let source = generate_rust_source(400);
        for i in 0..FRAME_BUFFERS {
            let path = root.join(format!("src/file_{i}.rs"));
            fs::write(&path, &source).expect("write bench source");
            c.open_path(&path).expect("open bench source");
        }
        let mut plugins = Vec::new();
        for (group, count, uses, label) in FRAME_PLUGINS {
            for i in 0..*count {
                let name = format!("{group}_{i}");
                let source = frame_plugin(&name, uses, label);
                Self::install(&mut c, &root, &name, &source);
                plugins.push(name);
            }
        }
        let mut editor = Self {
            c,
            dir,
            plugins,
            step: 0,
        };
        editor.settle();
        editor.load_host_data(&root);
        // The panels someone keeps open next to the code.
        for name in ["diagnostics", "git_status", "agent_studio"] {
            editor.c.open_plugin_buffer(name);
        }
        let first = root.join("src/file_0.rs");
        editor.c.open_path(&first).expect("focus the first file");
        editor.settle();
        editor
    }

    fn install(c: &mut app::controller::Controller, root: &Path, name: &str, source: &str) {
        let path = root.join(format!("plugins/{name}.mr"));
        fs::write(&path, source).expect("write bench plugin");
        c.plugins
            .load_from_file(name, &path)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        if !c.plugins.plugin(name).is_some_and(|p| p.is_runnable()) {
            c.plugins.approve_plugin(name).expect("approve plugin");
        }
    }

    fn add_plugin(&mut self, name: &str, source: &str) {
        let root = fs::canonicalize(self.dir.path()).expect("canonical bench root");
        Self::install(&mut self.c, &root, name, source);
        self.plugins.push(name.to_owned());
    }

    fn load_host_data(&mut self, root: &Path) {
        let files = 10;
        for f in 0..files {
            self.publish_diagnostics(root, f, FRAME_DIAGNOSTICS / files);
        }
        for i in 0..FRAME_DIFFS {
            let path = format!("src/file_{i}.rs");
            self.c.git_status.push(zeile_protocol::GitStatusEntry {
                path: path.clone(),
                staged: false,
                unstaged: true,
                status: zeile_protocol::GitFileStatus::Modified,
            });
            let lines = (0..40).map(|l| format!("+    let changed_{l} = compute({i}, {l});"));
            self.c.git_diffs.insert((path, false), lines.collect());
        }
        for t in 0..FRAME_THREADS {
            self.c.agents.insert(zeile_services::AgentThread {
                id: format!("thread-{t}"),
                title: format!("Task {t}"),
                project_path: root.to_path_buf(),
                provider_id: "claude".into(),
                status: zeile_services::ThreadStatus::Working,
                turns: (0..16)
                    .map(|n| zeile_services::AgentTurn {
                        id: format!("turn-{n}"),
                        role: if n % 2 == 0 { "user" } else { "assistant" }.into(),
                        text: "The parser keeps the last good tree and retries. ".repeat(20),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            });
        }
        self.c.parts_changed(&app::plugins::Part::ALL);
    }

    fn publish_diagnostics(&mut self, root: &Path, file: usize, count: usize) {
        let (path, items) = Self::diagnostics(root, file, count);
        self.c.set_diagnostics(path, items);
    }

    fn diagnostics(
        root: &Path,
        file: usize,
        count: usize,
    ) -> (PathBuf, Vec<zeile_services::LspDiagnosticItem>) {
        let path = root.join(format!("src/file_{file}.rs"));
        let items = (0..count)
            .map(|line| zeile_services::LspDiagnosticItem {
                path: path.display().to_string(),
                line,
                col: 0,
                end_line: line,
                end_col: 4,
                severity: "warning".into(),
                message: format!("unused variable: `value_{line}`"),
                source: "rustc".into(),
            })
            .collect();
        (path, items)
    }

    /// Polls until no service answered for a while.
    fn settle(&mut self) {
        let mut quiet = 0;
        for _ in 0..2_000 {
            quiet = if self.frame() { 0 } else { quiet + 1 };
            if quiet > 60 {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// One frame. Time stands still, so the once-a-second chores never fall into a sample.
    fn frame(&mut self) -> bool {
        self.c.poll(1.0)
    }

    fn move_caret(&mut self) {
        self.step += 1;
        self.c.goto(self.step % 300, 0);
    }

    fn runs(&self, group: &str) -> u64 {
        self.plugins
            .iter()
            .filter(|n| n.starts_with(group))
            .filter_map(|n| self.c.plugins.plugin(n))
            .map(|p| p.run_count)
            .sum()
    }

    fn label(&self, plugin: &str) -> String {
        self.c
            .surface_items()
            .iter()
            .find(|i| i.node.id == plugin)
            .map(|i| i.node.text.clone())
            .unwrap_or_default()
    }
}

/// Times `FRAMES` calls of `step` per sample on one long-lived editor.
fn frame_bench(
    scale: ScaleConfig,
    editor: &mut FrameEditor,
    name: &str,
    description: &str,
    assertion: &str,
    mut step: impl FnMut(&mut FrameEditor),
) -> BenchResult {
    measure_samples(
        BenchMeta {
            name,
            category: "frame",
            description,
            warmups: scale.warmups,
            samples: scale.samples,
            workload: WorkloadSize {
                ops: Some(FRAMES),
                files: Some(FRAME_BUFFERS),
                detail: format!(
                    "{FRAMES} frames, {FRAME_BUFFERS} buffers, {} plugins, {FRAME_DIAGNOSTICS} diagnostics, {FRAME_DIFFS} diffs, {FRAME_THREADS} agent threads",
                    editor.plugins.len()
                ),
                ..WorkloadSize::default()
            },
            assertions: vec![assertion.to_owned()],
        },
        || (),
        |()| {
            for _ in 0..FRAMES {
                step(editor);
            }
        },
        |()| {},
    )
}

/// Steps in for one key and leaves the other alone. It reads what a real one would, and runs
/// the command.
const ADVICE_PLUGIN: &str = r#"import editor
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(advice: [
        editor.Advice(command: "move_down", kind: editor.AdviceKind::Instead, action: "down"),
        editor.Advice(command: "move_up", kind: editor.AdviceKind::Instead, action: "up"),
    ])
}
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    if let editor.Event::Action(a) = ev {
        let line = editor.line_text(editor.cursor_line()).unwrap_or("")
        if line.trim() != "" || a.name != "" {
            let _ = editor.call_original()
        }
    }
    state
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView() }
"#;

/// One key press each, without the frame that follows it.
fn bench_keys(cli: &CliConfig, scale: ScaleConfig) -> Vec<BenchResult> {
    let mut out = Vec::new();
    let mut e = FrameEditor::new("keys");
    e.add_plugin("advice_0", ADVICE_PLUGIN);
    e.settle();
    e.c.goto(100, 0);
    let mut there = false;
    let mut press = |e: &mut FrameEditor, keys: [char; 2]| {
        there = !there;
        let key = keys[usize::from(!there)];
        assert!(e.c.handle_key(zeile_core::KeyInput::char(key)));
    };
    if matches_filter(cli, "key_unadvised") {
        let before = e.runs("advice");
        out.push(frame_bench(
            scale,
            &mut e,
            "key_unadvised",
            "Press a key whose command nobody advises",
            "no plugin runs",
            |e| press(e, ['l', 'h']),
        ));
        assert_eq!(e.runs("advice"), before, "a key ran advice it has not");
    }
    if matches_filter(cli, "key_advised") {
        let before = e.runs("advice");
        out.push(frame_bench(
            scale,
            &mut e,
            "key_advised",
            "Press a key whose command a plugin stands in for and then runs",
            "the action runs once for every key",
            |e| press(e, ['j', 'k']),
        ));
        assert!(e.runs("advice") >= before + FRAMES as u64, "advice ran");
        assert!(e.c.plugins.advice_enabled("advice_0"), "it kept its limits");
    }
    out
}

const FRAME_BENCHMARKS: &[&str] = &[
    "frame_idle",
    "frame_idle_inspector",
    "frame_cursor_move",
    "key_unadvised",
    "key_advised",
    "frame_diagnostics_reply",
    "frame_diagnostics_burst",
    "frame_agent_delta",
    "plugin_snapshots",
    "extension_listing",
    "hot_reload_touched_file",
];

fn bench_frame_suite(cli: &CliConfig, scale: ScaleConfig) -> Vec<BenchResult> {
    let mut out = Vec::new();
    let mut e = FrameEditor::new("frame");
    let root = fs::canonicalize(e.dir.path()).expect("canonical bench root");
    assert!(
        e.label("problems_0").len() > "problems 0".len(),
        "plugins see the diagnostics"
    );

    if matches_filter(cli, "frame_idle") {
        let before = e.runs("");
        out.push(frame_bench(
            scale,
            &mut e,
            "frame_idle",
            "Poll the editor while nothing happens",
            "no plugin runs on an unchanged frame",
            |e| {
                black_box(e.frame());
            },
        ));
        assert_eq!(e.runs(""), before, "an idle frame ran a plugin");
    }
    if matches_filter(cli, "frame_cursor_move") {
        out.push(frame_bench(
            scale,
            &mut e,
            "frame_cursor_move",
            "Move the caret one line, then poll",
            "the ruler plugins show the new line after every move",
            |e| {
                e.move_caret();
                e.frame();
                let line = e.step % 300;
                assert!(e.label("ruler_0").starts_with(&format!("{line}/")));
            },
        ));
    }
    // On its own editor: a plugin with advice would count in the frames above and below.
    if matches_filter(cli, "key_unadvised") || matches_filter(cli, "key_advised") {
        out.extend(bench_keys(cli, scale));
    }
    if matches_filter(cli, "frame_diagnostics_reply") {
        let mut n = 0;
        out.push(frame_bench(
            scale,
            &mut e,
            "frame_diagnostics_reply",
            "The language server publishes one file's diagnostics, then poll",
            "the problems plugins show the new diagnostics after every reply",
            |e| {
                let before = e.label("problems_0");
                n += 1;
                e.publish_diagnostics(&root, 3, 5 + n % 2);
                e.frame();
                assert_ne!(e.label("problems_0"), before);
            },
        ));
    }
    if matches_filter(cli, "frame_diagnostics_burst") {
        let mut n = 0;
        out.push(frame_bench(
            scale,
            &mut e,
            "frame_diagnostics_burst",
            "The language server publishes ten files at once, then poll",
            "the open diagnostics panel shows the new count after every burst",
            |e| {
                n += 1;
                let replies = (0..10)
                    .map(|file| {
                        let (path, items) = FrameEditor::diagnostics(&root, file, 4 + n % 2);
                        zeile_services::ServiceReply::Lsp {
                            language: LanguageId::Rust,
                            server_gen: 0,
                            event: zeile_services::LspEvent::Diagnostics {
                                path: path.display().to_string(),
                                items,
                            },
                        }
                    })
                    .collect();
                e.c.apply_replies(replies);
                e.frame();
                let title = &e.c.plugins.view("diagnostics").expect("panel").lines[0].text;
                assert!(
                    title.contains(&format!("{} warnings", 10 * (4 + n % 2))),
                    "{title}"
                );
            },
        ));
    }
    if matches_filter(cli, "frame_agent_delta") {
        out.push(frame_bench(
            scale,
            &mut e,
            "frame_agent_delta",
            "One streamed piece of agent text, then poll",
            "the crew plugins show the longer turn after every piece",
            |e| {
                let before = e.label("crew_0");
                // Streams go to a turn of bounded length, or late samples measure a longer text.
                if let Some(turn) = e.c.agents.threads[0].turns.last_mut() {
                    turn.text.truncate(100);
                }
                let piece = "word ".repeat(1 + e.step % 7);
                e.step += 1;
                e.c.on_agent_stream("thread-11", zeile_services::AgentStreamEvent::Delta(piece));
                e.frame();
                assert_ne!(e.label("crew_0"), before);
            },
        ));
    }
    if matches_filter(cli, "plugin_snapshots") {
        let names = e.plugins.clone();
        let mut i = 0;
        out.push(frame_bench(
            scale,
            &mut e,
            "plugin_snapshots",
            "Build the host data one plugin run reads, in turn for each installed plugin",
            "a plugin's snapshot holds what it can read",
            |e| {
                let name = &names[i % names.len()];
                i += 1;
                let snap = black_box(e.c.plugin_snapshot(name));
                if name.starts_with("problems") {
                    assert!(snap.diagnostics_json.len() > 2);
                }
            },
        ));
    }
    if matches_filter(cli, "extension_listing") {
        out.push(frame_bench(
            scale,
            &mut e,
            "extension_listing",
            "List installed plugins and themes for the plugin manager",
            "every installed plugin is listed",
            |e| assert!(e.c.plugin_registry().len() >= e.plugins.len()),
        ));
    }
    if matches_filter(cli, "frame_idle_inspector") {
        e.c.open_inspector(None);
        out.push(frame_bench(
            scale,
            &mut e,
            "frame_idle_inspector",
            "Poll the editor while nothing happens and the inspector is open",
            "the inspector stays open",
            |e| {
                e.frame();
                assert!(e.c.inspector_open());
            },
        ));
    }
    if matches_filter(cli, "hot_reload_touched_file") {
        let path = root.join("plugins/ruler_0.mr");
        let source = fs::read_to_string(&path).expect("read bench plugin");
        let mut n = 0;
        e.c.check_hot_reload();
        let mut result = frame_bench(
            ScaleConfig {
                samples: scale.samples.min(5),
                warmups: 1,
                ..scale
            },
            &mut e,
            "hot_reload_touched_file",
            "Notice that one plugin's source changed on disk and reload it",
            "the changed plugin runs its new source, the others keep theirs",
            |e| {
                n += 1;
                fs::write(&path, format!("{source}// {n}\n")).expect("change bench plugin");
                let before = e.c.plugins.plugin("ruler_0").expect("plugin").generation;
                let other = e.c.plugins.plugin("ruler_1").expect("plugin").generation;
                e.c.check_hot_reload();
                let after = e.c.plugins.plugin("ruler_0").expect("plugin").generation;
                assert_eq!(after, before + 1);
                assert_eq!(
                    e.c.plugins.plugin("ruler_1").expect("plugin").generation,
                    other
                );
            },
        );
        result.warmups = 1;
        out.push(result);
    }
    out
}

// ----- Live sessions --------------------------------------------------------

const LIVE_BENCHMARKS: &[&str] = &[
    "live_put_small",
    "live_put_small_frame",
    "live_put_500_lines",
    "live_put_500_lines_frame",
    "live_typing_frame",
];
/// A display at 120 Hz.
const LIVE_FRAME: Duration = Duration::from_micros(8_333);

/// A panel that reads the open file, padded with `rows` working functions of seven lines
/// that all end up in the view.
const DOCK_BENCHMARKS: &[&str] = &[
    "docks_stacked",
    "docks_tabs",
    "docks_folded",
    "docks_settings",
];

/// Whole drawn frames with four long panels docked on the right.
fn bench_dock_suite(cli: &CliConfig, scale: ScaleConfig) -> Vec<BenchResult> {
    const ROWS: usize = 1_000;
    const DRAWN: usize = 20;
    let cases = [
        ("docks_stacked", "all in view", (1440.0, 900.0), false),
        (
            "docks_tabs",
            "one in front, three tabs",
            (900.0, 600.0),
            false,
        ),
        ("docks_folded", "all in the bar", (600.0, 600.0), false),
        (
            "docks_settings",
            "Settings fill the window",
            (900.0, 600.0),
            true,
        ),
    ];
    let mut out = Vec::new();
    for (name, detail, size, settings) in cases {
        if !matches_filter(cli, name) {
            continue;
        }
        let mut e = FrameEditor::new(name);
        let mut config = e.c.config.config().clone();
        for i in 0..4 {
            let plugin = format!("long_{i}");
            let path = e.dir.path().join(format!("plugins/{plugin}.mr"));
            let source = format!(
                r#"import editor
pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {{
    let mut rows: List<editor.UiNode> = []
    for i in 0..{ROWS} {{
        rows.push(editor.UiNode(id: "row_" + i.to_string(), kind: editor.NodeKind::ListItem,
            text: "Row " + i.to_string(), action: Some(editor.Action(name: "open"))))
    }}
    editor.PluginView(title: "{plugin}", panel: editor.list_panel("sidebar", rows))
}}
"#
            );
            fs::write(&path, source).expect("write bench panel");
            e.c.plugins
                .load_from_file(&plugin, &path)
                .unwrap_or_else(|e| panic!("{plugin}: {e}"));
            if !e.c.plugins.plugin(&plugin).is_some_and(|p| p.is_runnable()) {
                e.c.plugins.approve_plugin(&plugin).expect("approve panel");
            }
            let right = zeile_protocol::SidebarSide::Right;
            config.layout.panels.insert(plugin, right);
        }
        config.minimal_chrome = false;
        assert!(e.c.use_config(&config));
        e.c.sidebar.clear();
        e.c.sidebar_plugin = None;
        e.c.refresh_open_plugins();
        assert_eq!(e.c.open_panels().len(), 4, "every panel is docked");
        if settings {
            e.c.command(UiCommand::RunCommand(CommandId::OpenSettings));
            assert!(e.c.settings_view().is_some());
        }
        let FrameEditor { c, dir, .. } = e;
        let mut rt = zeile_ui_rune::build_app(Box::new(c), LaunchSpec::default())
            .headless_runtime(size, Default::default());
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        let mut step = 0;
        out.push(measure_samples(
            BenchMeta {
                name,
                category: "docks",
                description: "Move the caret, then draw a frame beside four docked panels",
                warmups: scale.warmups,
                samples: scale.samples,
                workload: WorkloadSize {
                    ops: Some(DRAWN),
                    files: Some(FRAME_BUFFERS),
                    detail: format!("{DRAWN} frames, 4 panels of {ROWS} rows, {detail}"),
                    ..WorkloadSize::default()
                },
                assertions: vec!["the last frame shows the new caret line".into()],
            },
            || (),
            |()| {
                for _ in 0..DRAWN {
                    step += 1;
                    let host = rt.state.host_as_mut::<app::controller::Controller>();
                    host.expect("the editor").goto(step % 300, 0);
                    rt.frame(1.0 / 60.0);
                }
            },
            |()| {},
        ));
        let shown = rt.elements().into_iter().filter_map(|e| e.text);
        let shown: Vec<_> = shown.filter(|text| text.contains("Ln ")).collect();
        let line = format!("Ln {}:", step % 300 + 1);
        assert!(shown.iter().any(|t| t.contains(&line)), "{line} {shown:?}");
        drop(dir);
    }
    out
}

fn live_module(title: &str, rows: usize) -> String {
    let mut source = String::from(
        r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope(json: "0") }
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => editor.StateEnvelope(json: a.name),
        _ => state,
    }
}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.line_count] {
    let mut rows: List<editor.UiNode> = []
    rows.push(editor.UiNode(id: "lines", kind: editor.NodeKind::Metric, text: "Lines",
        detail: editor.line_count().to_string()))
"#,
    );
    for i in 0..rows {
        source.push_str(&format!("    rows.push(row_{i}(state.json))\n"));
    }
    source.push_str(&format!(
        "    editor.PluginView(title: \"{title}\", panel: editor.list_panel(\"sidebar\", rows))\n}}\n"
    ));
    for i in 0..rows {
        source.push_str(&format!(
            r#"pure fn row_{i}(chosen: String) -> editor.UiNode {{
    let id = "row_{i}"
    let count = if chosen == id {{ 100 }} else {{ {i} }}
    editor.UiNode(id: id, kind: editor.NodeKind::ListItem, text: "Row " + count.to_string(),
        face: if chosen == id {{ editor.Face::Accent }} else {{ editor.Face::Muted }}, action: Some(editor.Action(name: id)))
}}
"#
        ));
    }
    source
}

/// Someone types into a file on a 120 Hz display while an agent changes a panel.
struct LiveBench {
    editor: FrameEditor,
    client: zeile_services::live::LiveClient,
}

impl LiveBench {
    fn new() -> Self {
        use zeile_protocol::live::{LIVE_PROTOCOL, LiveRequest, LiveScope};
        use zeile_ui_rune::{LiveCmd, UiCommand};

        let mut editor = FrameEditor::new("live");
        let dir = editor.dir.path().join("run");
        fs::create_dir_all(&dir).expect("create live dir");
        editor.c.start_live(&dir).expect("offer live sessions");
        let socket = zeile_services::live::live_instances(&dir)[0].socket.clone();
        let mut client = zeile_services::live::LiveClient::connect(&socket).expect("connect");
        let hello = client
            .send(LiveRequest::Hello {
                protocol: LIVE_PROTOCOL,
                client: "Bench".into(),
                token: None,
                code: Some("GR7K".into()),
            })
            .expect("say hello");
        let id = loop {
            editor.frame();
            if let Some(grant) = editor.c.live().and_then(|ui| ui.grant.clone()) {
                break grant.id;
            }
        };
        let scope = LiveScope::Interface;
        editor
            .c
            .command(UiCommand::Live(LiveCmd::Grant { id, scope }));
        client.wait(hello, Duration::from_secs(5)).expect("welcome");
        Self { editor, client }
    }

    /// Types one letter and polls, as one frame does. Returns what that took and waits for
    /// the next refresh of the display.
    fn frame(&mut self) -> Duration {
        let begun = Instant::now();
        self.editor.c.handle_key(KeyInput::char('x'));
        self.editor.frame();
        if let Some(id) = self
            .editor
            .c
            .live()
            .and_then(|ui| ui.layout_request.as_ref().map(|r| r.id))
        {
            self.editor.c.live_layout(id, Vec::new());
        }
        let took = begun.elapsed();
        std::thread::sleep(LIVE_FRAME.saturating_sub(took));
        took
    }

    /// Puts a new version and types until it is on screen. Returns how long that took and
    /// the longest frame meanwhile.
    fn put(&mut self, rows: usize, n: usize, base: Option<u64>) -> (Duration, Duration) {
        use zeile_protocol::live::{LiveAnswer, LivePlace, LiveRequest};
        let title = format!("Version {n}");
        let begun = Instant::now();
        let id = self
            .client
            .send(LiveRequest::Put {
                name: format!("rows_{rows}"),
                source: live_module(&title, rows),
                base,
                place: Some(LivePlace::Right),
                reset: false,
                dry_run: false,
                note: title.clone(),
            })
            .expect("put");
        let mut longest = Duration::ZERO;
        let visible = loop {
            longest = longest.max(self.frame());
            let name = format!("live_rows_{rows}");
            let shown = self.editor.c.dock_panel(&name);
            if shown.is_some_and(|panel| panel.title == title) {
                break begun.elapsed();
            }
            if begun.elapsed() > Duration::from_secs(20) {
                panic!("{:?}", self.client.wait(id, LIVE_FRAME));
            }
        };
        // The frames that follow the swap belong to the change too.
        for _ in 0..5 {
            longest = longest.max(self.frame());
        }
        let answer = self
            .client
            .wait(id, Duration::from_secs(5))
            .expect("answer");
        assert!(matches!(answer, LiveAnswer::Module(m) if m.generation == base.unwrap_or(0) + 1));
        (visible, longest)
    }
}

fn bench_live_suite(cli: &CliConfig, scale: ScaleConfig) -> Vec<BenchResult> {
    let mut live = LiveBench::new();
    let mut out = Vec::new();
    live.editor.c.handle_key(KeyInput::char('i'));
    let mut report = |name: &str, description: &str, durations: &[Duration], lines: usize| {
        if !matches_filter(cli, name) {
            return;
        }
        let workload = WorkloadSize {
            lines: Some(lines),
            files: Some(FRAME_BUFFERS),
            detail: "one letter typed in every frame of a loaded editor at 120 Hz".into(),
            ..WorkloadSize::default()
        };
        let (timing, throughput, samples_ms) = compute_stats(durations, &workload);
        out.push(BenchResult {
            name: name.to_owned(),
            category: "live".into(),
            description: description.to_owned(),
            status: "ok",
            skip_reason: None,
            warmups: scale.warmups,
            samples: durations.len(),
            workload,
            timing_ms: Some(timing),
            throughput: Some(throughput),
            samples_ms,
            assertions: vec!["every version appears while the document changes".into()],
        });
    };
    for (name, rows) in [("live_put_small", 1), ("live_put_500_lines", 70)] {
        let lines = live_module("Version 0", rows).lines().count();
        let mut runs = Vec::new();
        for n in 0..scale.warmups + scale.samples {
            let base = u64::try_from(n).ok().filter(|n| *n > 0);
            let run = live.put(rows, n, base);
            if n >= scale.warmups {
                runs.push(run);
            }
        }
        let (visible, longest): (Vec<_>, Vec<_>) = runs.into_iter().unzip();
        report(name, "From sending a module to seeing it", &visible, lines);
        report(
            &format!("{name}_frame"),
            "The longest frame while a module changes",
            &longest,
            lines,
        );
    }
    let quiet: Vec<_> = (0..scale.samples)
        .map(|_| (0..20).map(|_| live.frame()).max().unwrap_or_default())
        .collect();
    report(
        "live_typing_frame",
        "The longest of twenty frames of typing without a change",
        &quiet,
        0,
    );
    out
}

/// Builds a full text-area style sheet covering every text-area part.
fn full_text_style_sheet() -> StyleSheet {
    let r = |part: &str, state: &str| StyleRule {
        part: part.to_owned(),
        state: state.to_owned(),
        ..StyleRule::default()
    };
    let sheet = StyleSheet {
        tokens: [
            ("accent", "#7aa2f7"),
            ("brand", "$accent"),
            ("caret_ink", "#ff9e64"),
            ("row_tint", "$accent/15"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into(),
        rules: vec![
            StyleRule {
                bg: "#12151f".into(),
                fg: "#dce2ef".into(),
                ..r("editor", "focused")
            },
            StyleRule {
                bg: "#10121a".into(),
                fg: "#9aa2b4".into(),
                ..r("editor", "inactive")
            },
            StyleRule {
                pad_x: 8,
                spacing: 4,
                ..r("editor.text", "")
            },
            StyleRule {
                bg: "$row_tint".into(),
                ..r("editor.current_line", "focused")
            },
            StyleRule {
                bg: "#181d2b".into(),
                ..r("editor.current_line", "inactive")
            },
            StyleRule {
                bg: "#2b426b".into(),
                ..r("editor.selection", "focused")
            },
            StyleRule {
                bg: "#21304d".into(),
                ..r("editor.selection", "inactive")
            },
            StyleRule {
                fg: "#101218".into(),
                bg: "#e0af68".into(),
                ..r("editor.search_match", "")
            },
            StyleRule {
                bg: "$accent/30".into(),
                ..r("editor.bracket", "")
            },
            StyleRule {
                bg: "$caret_ink".into(),
                radius: 2,
                motion_ms: 0,
                ..r("editor.caret", "")
            },
            StyleRule {
                shape: "block".into(),
                fg: "#0f1117".into(),
                ..r("editor.caret", "normal")
            },
            StyleRule {
                shape: "bar".into(),
                width: 2,
                ..r("editor.caret", "insert")
            },
            StyleRule {
                shape: "underline".into(),
                width: 2,
                ..r("editor.caret", "select")
            },
            StyleRule {
                shape: "hollow".into(),
                width: 2,
                opacity: 60,
                ..r("editor.caret", "inactive")
            },
            StyleRule {
                fg: "#677089".into(),
                bg: "#11141e".into(),
                border: "#232837".into(),
                border_width: 1,
                width: 60,
                pad_x: 4,
                ..r("editor.gutter", "")
            },
            StyleRule {
                fg: "$brand".into(),
                weight: 700,
                ..r("editor.gutter", "selected")
            },
            StyleRule {
                fg: "#4e5568".into(),
                ..r("editor.gutter", "inactive")
            },
            StyleRule {
                bg: "#222736".into(),
                width: 1,
                ..r("editor.indent_guide", "")
            },
            StyleRule {
                bg: "$brand/55".into(),
                width: 2,
                ..r("editor.indent_guide", "selected")
            },
            StyleRule {
                bg: "#0f121b".into(),
                width: 12,
                ..r("editor.ruler", "")
            },
            StyleRule {
                fg: "#dce2ef".into(),
                width: 700,
                pad_x: 40,
                size: 16,
                ..r("editor.prose", "")
            },
            StyleRule {
                fg: "#bb9af7".into(),
                weight: 600,
                ..r("syntax.keyword", "")
            },
            StyleRule {
                fg: "#2ac3de".into(),
                ..r("syntax.type", "")
            },
            StyleRule {
                fg: "#7aa2f7".into(),
                ..r("syntax.function", "")
            },
            StyleRule {
                fg: "#9ece6a".into(),
                ..r("syntax.string", "")
            },
            StyleRule {
                fg: "#636d83".into(),
                italic: 1,
                ..r("syntax.comment", "")
            },
            StyleRule {
                fg: "#ff9e64".into(),
                ..r("syntax.number", "")
            },
            StyleRule {
                fg: "#7dcfff".into(),
                ..r("syntax.macro", "")
            },
            StyleRule {
                fg: "#e0af68".into(),
                ..r("syntax.attribute", "")
            },
            StyleRule {
                fg: "#89ddff".into(),
                ..r("syntax.operator", "")
            },
            StyleRule {
                fg: "#f4f6fb".into(),
                weight: 700,
                ..r("markup.heading1", "")
            },
            StyleRule {
                fg: "#dce2ef".into(),
                bg: "#1d2230".into(),
                ..r("markup.code", "")
            },
            StyleRule {
                fg: "#7aa2f7".into(),
                underline: 1,
                ..r("markup.link", "")
            },
            StyleRule {
                fg: "#73daca".into(),
                bg: "#162b26".into(),
                ..r("diff.added", "")
            },
            StyleRule {
                fg: "#f7768e".into(),
                bg: "#341923".into(),
                ..r("diff.removed", "")
            },
            StyleRule {
                fg: "#e0af68".into(),
                bg: "#2f2618".into(),
                ..r("diff.changed", "")
            },
            StyleRule {
                fg: "#f7768e".into(),
                ..r("diagnostic.error", "")
            },
            StyleRule {
                fg: "#e0af68".into(),
                ..r("diagnostic.warning", "")
            },
            StyleRule {
                fg: "#7dcfff".into(),
                ..r("diagnostic.info", "")
            },
            StyleRule {
                fg: "#8b93a8".into(),
                ..r("diagnostic.hint", "")
            },
            StyleRule {
                fg: "#d8dee9".into(),
                bg: "#141822".into(),
                pad_x: 16,
                pad_y: 8,
                ..r("terminal", "")
            },
        ],
    };
    assert_eq!(sheet.validate(), Ok(()), "bench style sheet must be valid");
    sheet
}

/// Resolves 4 stacked style layers with 256 rules each (1024 rules total) plus token chains.
fn bench_style_resolve(scale: ScaleConfig) -> BenchResult {
    const LAYERS: usize = 4;
    let targets: Vec<(Part, Option<zeile_protocol::PartState>)> = Part::ALL
        .iter()
        .flat_map(|&part| {
            std::iter::once((part, None))
                .chain(part.states().iter().copied().map(move |s| (part, Some(s))))
        })
        .collect();
    let sheets: Vec<StyleSheet> = (0..LAYERS)
        .map(|layer| {
            let mut tokens = BTreeMap::new();
            tokens.insert(
                format!("layer_{layer}_base"),
                format!(
                    "#{:02x}{:02x}{:02x}",
                    40 + layer * 40,
                    120 + layer * 20,
                    210
                ),
            );
            tokens.insert(
                format!("layer_{layer}_soft"),
                format!("$layer_{layer}_base/60"),
            );
            let mut rules = Vec::with_capacity(MAX_STYLE_RULES);
            for i in 0..MAX_STYLE_RULES {
                let (part, state) = targets[(i + layer * 17) % targets.len()];
                let mut rule = StyleRule {
                    part: part.id().to_owned(),
                    state: state.map_or_else(String::new, |s| s.id().to_owned()),
                    ..StyleRule::default()
                };
                for &prop in part.props() {
                    match prop {
                        Prop::Fg => rule.fg = format!("$layer_{layer}_base"),
                        Prop::Bg => rule.bg = format!("$layer_{layer}_soft"),
                        Prop::Border => rule.border = "$accent".into(),
                        Prop::BorderWidth => rule.border_width = 1,
                        Prop::Radius => rule.radius = (i % 8) as i64,
                        Prop::Weight => rule.weight = 400 + ((i % 4) * 100) as i64,
                        Prop::Width => rule.width = 2 + (i % 16) as i64,
                        Prop::PadX => rule.pad_x = (i % 12) as i64,
                        Prop::Spacing => rule.spacing = (i % 10) as i64,
                        _ => {}
                    }
                }
                rules.push(rule);
            }
            let sheet = StyleSheet { tokens, rules };
            assert_eq!(sheet.validate(), Ok(()), "layer {layer} must validate");
            sheet
        })
        .collect();
    let layer_refs: Vec<&StyleSheet> = sheets.iter().collect();
    let base = zeile_ui_rune::ThemePalette::dark();
    let theme_color = |name: &str| {
        match name {
            "bg" => Some(base.bg),
            "surface" => Some(base.surface),
            "text" => Some(base.text),
            "accent" => Some(base.accent),
            "caret" => Some(base.caret),
            _ => None,
        }
        .map(Rgba::from_rgb)
    };
    let workload = WorkloadSize {
        ops: Some(LAYERS * MAX_STYLE_RULES),
        detail: format!("{LAYERS} layers x {MAX_STYLE_RULES} rules + tokens"),
        ..WorkloadSize::default()
    };
    measure_samples(
        BenchMeta {
            name: "style_resolve",
            category: "style",
            description: "Resolve 4 style layers with 256 rules each into a StyleTable",
            warmups: scale.warmups,
            samples: scale.samples,
            workload,
            assertions: vec!["TokenTable and StyleTable resolve with zero errors".into()],
        },
        || None::<(TokenTable, StyleTable, usize)>,
        |slot| {
            let (tokens, t_errs) = TokenTable::resolve(&layer_refs, &theme_color);
            let lookup = |name: &str| tokens.get(name).or_else(|| theme_color(name));
            let (table, s_errs) = StyleTable::resolve(&layer_refs, &lookup);
            *slot = Some(black_box((tokens, table, t_errs.len() + s_errs.len())));
        },
        |slot| {
            let (_, table, errs) = slot.as_ref().expect("resolved");
            assert_eq!(*errs, 0);
            assert!(table.touches(Part::SyntaxKeyword));
        },
    )
}

/// One rule changed in the active style sheet, then the next headless Rune frame.
fn bench_style_change_frame(scale: ScaleConfig, rust_100k: &str) -> BenchResult {
    let line_count = rust_100k.lines().count();
    let mut doc_text = DocumentText::from(rust_100k);
    doc_text.set_path(Some(PathBuf::from("bench_100k.rs")));
    let mut ws = Workspace::new();
    ws.open_document(TextDocument::new(doc_text));
    ws.active_pane_mut().projection = ProjectionKind::Code;

    let base_sheet = full_text_style_sheet();
    let host = BenchUiHost::new(
        SimpleHost::new(ws),
        Arc::new(Mutex::new(Vec::new())),
        UiStepMode::Static,
    )
    .with_style(base_sheet.clone());
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime((1280.0, 800.0), Default::default());
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }

    let mut toggle = 0usize;
    let workload = WorkloadSize {
        lines: Some(line_count),
        bytes: Some(rust_100k.len()),
        ops: Some(1),
        files: None,
        viewport_rows: Some(VIEWPORT_ROWS),
        detail: "mutate one style rule, bump style rev, render next 1280x800 frame".into(),
    };
    let mut last_w = 64_i64;
    let res = measure_samples(
        BenchMeta {
            name: "style_change_frame",
            category: "style",
            description: "Change one rule in the active style sheet and render the next frame",
            warmups: scale.ui_warmups,
            samples: scale.ui_samples,
            workload,
            assertions: vec!["the updated gutter width takes effect on the next frame".into()],
        },
        || {
            toggle += 1;
            let width = if toggle.is_multiple_of(2) { 64 } else { 88 };
            let mut sheet = base_sheet.clone();
            sheet.patch(&StyleSheet {
                rules: vec![StyleRule {
                    part: "editor.gutter".into(),
                    width,
                    ..StyleRule::default()
                }],
                ..StyleSheet::default()
            });
            (width, Some(sheet))
        },
        |(width, sheet)| {
            last_w = *width;
            rt.state
                .host_as_mut::<BenchUiHost>()
                .expect("bench host")
                .set_style(sheet.take().expect("prepared sheet"));
            rt.frame(1.0 / 60.0);
        },
        |_| {},
    );
    let txt = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("row-txt-1-0"))
        .expect("first row laid out");
    assert!(
        txt.rect[0] >= last_w as f32,
        "row text x {} reflects gutter width {last_w}",
        txt.rect[0]
    );
    res
}

/// A frame that shows another page of a completion list: drawn natively, and by a plugin.
/// The third measures the plugin alone.
fn bench_popup_suite(cli: &CliConfig, scale: ScaleConfig) -> Vec<BenchResult> {
    const ROWS: usize = 200;
    let item = |i: usize| zeile_protocol::PopupItem {
        label: format!("suggestion_{i}"),
        detail: format!("fn(usize) -> Option<Item{i}>"),
        kind: "function".into(),
        ..Default::default()
    };
    let workload = |detail: &str| WorkloadSize {
        lines: Some(ROWS),
        ops: Some(1),
        detail: detail.into(),
        ..WorkloadSize::default()
    };
    let mut out = Vec::new();
    for (name, replaced) in [
        ("popup_completion_native", false),
        ("popup_completion_replaced", true),
        ("popup_completion_run", true),
    ] {
        if !matches_filter(cli, name) {
            continue;
        }
        let mut e = FrameEditor::new(name);
        if replaced {
            let path = e.dir.path().join("plugins/calm_popups.mr");
            let source = include_str!("../../../examples/calm_popups/src/calm_popups.mr");
            fs::write(&path, source).expect("write the popup plugin");
            let plugins = &mut e.c.plugins;
            plugins.load_from_file("calm_popups", &path).expect("load");
            if !plugins
                .plugin("calm_popups")
                .is_some_and(|p| p.is_runnable())
            {
                plugins.approve_plugin("calm_popups").expect("approve");
            }
            let mut config = e.c.config.config().clone();
            let to = "calm_popups".to_owned();
            config.replacements.insert("completion".into(), to);
            assert!(e.c.use_config(&config));
        }
        let meta = |description, detail: &str| BenchMeta {
            name,
            category: "popup",
            description,
            warmups: scale.warmups,
            samples: scale.samples.max(60),
            workload: workload(detail),
            assertions: vec!["the popup shows the new page".into()],
        };
        let mut step = 0;
        if name == "popup_completion_run" {
            out.push(measure_samples(
                meta("A plugin draws a page of 14 suggestions", "the run alone"),
                || (),
                |()| {
                    step += 1;
                    let data = zeile_protocol::PopupData {
                        surface: "completion".into(),
                        items: (step..step + 14).map(item).collect(),
                        selected: 3,
                        first: step,
                        total: ROWS,
                        ..Default::default()
                    };
                    assert!(e.c.draw_popup(&data).is_some(), "the plugin drew it");
                },
                |()| {},
            ));
            continue;
        }
        let items = (0..ROWS)
            .map(item)
            .map(|i| zeile_services::LspCompletionItem {
                insert_text: i.label.clone(),
                label: i.label,
                detail: Some(i.detail),
                kind: i.kind,
                text_edit: None,
                additional_text_edits: Vec::new(),
            });
        let buffer = e.c.ws.active_buffer_id();
        let revision = e.c.ws.active_document().expect("a text").revision();
        let list = overlay::OverlayState::completion(items.collect(), buffer, revision);
        e.c.set_overlay(list);
        let FrameEditor { c, dir, .. } = e;
        let mut rt = zeile_ui_rune::build_app(Box::new(c), LaunchSpec::default())
            .headless_runtime((1440.0, 900.0), Default::default());
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        out.push(measure_samples(
            meta(
                "Move down in a list of suggestions and draw the frame",
                "one key and one frame",
            ),
            || (),
            |()| {
                step += 1;
                rt.key(rune::KeyEvent {
                    key: rune::Key::Down,
                    mods: rune::Mods::default(),
                });
                rt.frame(1.0 / 60.0);
            },
            |()| {},
        ));
        let drawn = rt.elements().into_iter().any(|e| {
            e.text
                .is_some_and(|t| t == format!("{} of {ROWS}", step % ROWS + 1))
        });
        assert_eq!(drawn, replaced, "who draws the list");
        drop(rt);
        drop(dir);
    }
    out
}

// ----- Display helper for human output --------------------------------------

fn format_workload_short(w: &WorkloadSize) -> String {
    let mut parts = Vec::new();
    if let Some(lines) = w.lines {
        parts.push(format!("{lines}L"));
    }
    if let Some(files) = w.files {
        parts.push(format!("{files}F"));
    }
    if let Some(bytes) = w.bytes {
        #[allow(clippy::cast_precision_loss)]
        if bytes >= 1024 * 1024 {
            parts.push(format!("{:.1}MiB", bytes as f64 / (1024.0 * 1024.0)));
        } else if bytes >= 1024 {
            parts.push(format!("{:.0}KiB", bytes as f64 / 1024.0));
        } else {
            parts.push(format!("{bytes}B"));
        }
    }
    if let Some(ops) = w.ops {
        parts.push(format!("{ops}ops"));
    }
    parts.join(" / ")
}

fn print_human_table(report: &BenchReport) {
    println!(
        "Zeile Benchmark Suite v{} (mode={}, profile={}, {}/{})",
        report.editor_version, report.mode, report.build_profile, report.os, report.arch
    );
    if report.build_profile == "debug" {
        println!(
            "NOTE: debug build detected; run with --release for cross-editor performance numbers."
        );
    }
    println!();
    println!(
        "{:<32} {:<10} {:>9} {:>9} {:>9}  {:<30} STATUS",
        "BENCHMARK", "CATEGORY", "p50 (ms)", "p95 (ms)", "mean(ms)", "WORKLOAD"
    );
    println!("{}", "-".repeat(118));
    for b in &report.benchmarks {
        let wl = format_workload_short(&b.workload);
        if let Some(t) = &b.timing_ms {
            println!(
                "{:<32} {:<10} {:>9.3} {:>9.3} {:>9.3}  {:<30} ok (n={})",
                b.name, b.category, t.p50, t.p95, t.mean, wl, b.samples
            );
        } else {
            let reason = b.skip_reason.as_deref().unwrap_or("skipped");
            println!(
                "{:<32} {:<10} {:>9} {:>9} {:>9}  {:<30} SKIP: {reason}",
                b.name, b.category, "-", "-", "-", wl
            );
        }
    }
    println!("{}", "-".repeat(118));
    println!(
        "Summary: {} passed, {} skipped, {} total in {:.1} ms wall",
        report.summary.passed,
        report.summary.skipped,
        report.summary.total,
        report.summary.total_wall_ms
    );
}

// ----- Benchmark registry and main ------------------------------------------

const ALL_BENCHMARKS: &[(&str, &str)] = &[
    ("load_100k_rust", "load"),
    ("load_utf8_crlf_bom", "load"),
    ("edit_100k_multi_1000", "edit"),
    ("edit_100k_typing_burst", "edit"),
    ("undo_redo_100k", "history"),
    ("nav_100k_modal", "navigation"),
    ("utf8_grapheme_and_utf16", "utf8"),
    ("markdown_parse_and_viewport", "markdown"),
    ("markdown_viewport_cached", "markdown"),
    ("org_parse_and_viewport", "org"),
    ("org_viewport_cached", "org"),
    ("search_file_index_build", "search"),
    ("search_fuzzy_filter", "search"),
    ("search_workspace_grep", "search"),
    ("syntax_parse_rust", "syntax"),
    ("syntax_incremental_edit_rust", "syntax"),
    ("syntax_highlight_viewport_rust", "syntax"),
    ("rust_snippet", "snippets"),
    ("frame_idle", "frame"),
    ("frame_idle_inspector", "frame"),
    ("frame_cursor_move", "frame"),
    ("key_unadvised", "frame"),
    ("key_advised", "frame"),
    ("frame_diagnostics_reply", "frame"),
    ("frame_diagnostics_burst", "frame"),
    ("frame_agent_delta", "frame"),
    ("plugin_snapshots", "frame"),
    ("extension_listing", "frame"),
    ("hot_reload_touched_file", "frame"),
    ("docks_stacked", "docks"),
    ("docks_tabs", "docks"),
    ("docks_folded", "docks"),
    ("docks_settings", "docks"),
    ("live_put_small", "live"),
    ("live_put_small_frame", "live"),
    ("live_put_500_lines", "live"),
    ("live_put_500_lines_frame", "live"),
    ("live_typing_frame", "live"),
    ("style_resolve", "style"),
    ("style_change_frame", "style"),
    ("popup_completion_replaced", "popup"),
    ("popup_completion_run", "popup"),
    ("popup_completion_native", "popup"),
    ("ui_layout_code_100k", "ui_layout"),
    ("ui_layout_code_styled", "ui_layout"),
    ("ui_layout_markdown_rich", "ui_layout"),
];

fn matches_filter(cli: &CliConfig, name: &str) -> bool {
    cli.filter
        .as_deref()
        .is_none_or(|needle| name.contains(needle))
}

fn main() {
    let cli = match parse_cli() {
        Ok(cfg) => cfg,
        Err(msg) => {
            eprintln!("bench_editor: {msg}");
            std::process::exit(2);
        }
    };

    if cli.list_only {
        for (name, category) in ALL_BENCHMARKS {
            if matches_filter(&cli, name) {
                println!("{name:<32} [{category}]");
            }
        }
        return;
    }

    let scale = ScaleConfig::from_cli(&cli);
    let suite_start = Instant::now();
    let mut results: Vec<BenchResult> = Vec::new();

    // Shared 100k-line Rust source generated once if any 100k benchmark is selected.
    let needs_rust_100k = [
        "load_100k_rust",
        "edit_100k_multi_1000",
        "edit_100k_typing_burst",
        "undo_redo_100k",
        "nav_100k_modal",
        "style_change_frame",
        "ui_layout_code_100k",
        "ui_layout_code_styled",
    ]
    .iter()
    .any(|name| matches_filter(&cli, name));

    let rust_100k_text = needs_rust_100k.then(|| generate_rust_source(LINES_100K));
    let rust_100k_doc = rust_100k_text.as_deref().map(|src| {
        let mut t = DocumentText::from(src);
        t.set_path(Some(PathBuf::from("bench_100k.rs")));
        TextDocument::new(t)
    });

    if matches_filter(&cli, "load_100k_rust") {
        results.push(bench_load_100k_rust(
            scale,
            rust_100k_text.as_deref().expect("100k text"),
        ));
    }
    if matches_filter(&cli, "load_utf8_crlf_bom") {
        results.push(bench_load_utf8_crlf_bom(scale));
    }
    if matches_filter(&cli, "edit_100k_multi_1000") {
        results.push(bench_edit_100k_multi_1000(
            scale,
            rust_100k_doc.as_ref().expect("100k doc"),
        ));
    }
    if matches_filter(&cli, "edit_100k_typing_burst") {
        results.push(bench_edit_100k_typing_burst(
            scale,
            rust_100k_doc.as_ref().expect("100k doc"),
        ));
    }
    if matches_filter(&cli, "undo_redo_100k") {
        results.push(bench_undo_redo_100k(
            scale,
            rust_100k_doc.as_ref().expect("100k doc"),
        ));
    }
    if matches_filter(&cli, "nav_100k_modal") {
        results.push(bench_nav_100k_modal(
            scale,
            rust_100k_doc.as_ref().expect("100k doc"),
        ));
    }
    if matches_filter(&cli, "utf8_grapheme_and_utf16") {
        results.push(bench_utf8_grapheme_and_utf16(scale));
    }

    let needs_markdown = [
        "markdown_parse_and_viewport",
        "markdown_viewport_cached",
        "ui_layout_markdown_rich",
    ]
    .iter()
    .any(|name| matches_filter(&cli, name));
    let md_fixture = needs_markdown.then(|| generate_markdown_source(scale.markdown_lines));

    if matches_filter(&cli, "markdown_parse_and_viewport") {
        results.push(bench_markdown_parse_and_viewport(
            scale,
            md_fixture.as_ref().expect("markdown fixture"),
        ));
    }
    if matches_filter(&cli, "markdown_viewport_cached") {
        results.push(bench_markdown_viewport_cached(
            scale,
            md_fixture.as_ref().expect("markdown fixture"),
        ));
    }

    let needs_org = ["org_parse_and_viewport", "org_viewport_cached"]
        .iter()
        .any(|name| matches_filter(&cli, name));
    let org_fixture = needs_org.then(|| generate_org_source(scale.org_lines));

    if matches_filter(&cli, "org_parse_and_viewport") {
        results.push(bench_org_parse_and_viewport(
            scale,
            org_fixture.as_ref().expect("org fixture"),
        ));
    }
    if matches_filter(&cli, "org_viewport_cached") {
        results.push(bench_org_viewport_cached(
            scale,
            org_fixture.as_ref().expect("org fixture"),
        ));
    }

    let needs_search = [
        "search_file_index_build",
        "search_fuzzy_filter",
        "search_workspace_grep",
    ]
    .iter()
    .any(|name| matches_filter(&cli, name));
    if needs_search {
        let search_ws = build_search_workspace(scale.search_files);
        for res in bench_search_suite(scale, &search_ws) {
            if matches_filter(&cli, &res.name) {
                results.push(res);
            }
        }
    }

    let needs_syntax = [
        "syntax_parse_rust",
        "syntax_incremental_edit_rust",
        "syntax_highlight_viewport_rust",
    ]
    .iter()
    .any(|name| matches_filter(&cli, name));
    if needs_syntax {
        for res in bench_syntax_suite(scale) {
            if matches_filter(&cli, &res.name) {
                results.push(res);
            }
        }
    }

    if matches_filter(&cli, "rust_snippet") {
        results.push(bench_rust_snippet(scale));
    }

    if FRAME_BENCHMARKS.iter().any(|n| matches_filter(&cli, n)) {
        results.extend(bench_frame_suite(&cli, scale));
    }

    if DOCK_BENCHMARKS.iter().any(|n| matches_filter(&cli, n)) {
        results.extend(bench_dock_suite(&cli, scale));
    }

    if LIVE_BENCHMARKS.iter().any(|n| matches_filter(&cli, n)) {
        results.extend(bench_live_suite(&cli, scale));
    }

    if matches_filter(&cli, "style_resolve") {
        results.push(bench_style_resolve(scale));
    }

    if matches_filter(&cli, "style_change_frame") {
        if cli.run_ui {
            results.push(bench_style_change_frame(
                scale,
                rust_100k_text.as_deref().expect("100k text"),
            ));
        } else {
            results.push(skipped_result(
                "style_change_frame",
                "style",
                "Change one rule in the active style sheet and render the next frame",
                scale.ui_warmups,
                scale.ui_samples,
                WorkloadSize {
                    lines: Some(LINES_100K),
                    bytes: Some(rust_100k_text.as_deref().map_or(0, str::len)),
                    ops: Some(1),
                    files: None,
                    viewport_rows: Some(VIEWPORT_ROWS),
                    detail: "skipped by --no-ui".to_owned(),
                },
                "disabled via --no-ui".to_owned(),
            ));
        }
    }

    if ["replaced", "run", "native"]
        .iter()
        .any(|n| matches_filter(&cli, &format!("popup_completion_{n}")))
    {
        results.extend(bench_popup_suite(&cli, scale));
    }

    if matches_filter(&cli, "ui_layout_code_100k") {
        if cli.run_ui {
            results.push(run_ui_layout_bench(&UiBenchSpec {
                name: "ui_layout_code_100k",
                description: "Headless Rune UI layout and frame render on a 100k-line Rust buffer",
                text: rust_100k_text.as_deref().expect("100k text"),
                filename: "bench_100k.rs",
                projection: ProjectionKind::Code,
                step_mode: UiStepMode::CodeScroll,
                style: None,
                warmups: scale.ui_warmups,
                samples: scale.ui_samples,
                max_virtualized_rows: 500,
            }));
        } else {
            results.push(skipped_result(
                "ui_layout_code_100k",
                "ui_layout",
                "Headless Rune UI layout and frame render on a 100k-line Rust buffer",
                scale.ui_warmups,
                scale.ui_samples,
                WorkloadSize {
                    lines: Some(LINES_100K),
                    bytes: Some(rust_100k_text.as_deref().map_or(0, str::len)),
                    ops: Some(1),
                    files: None,
                    viewport_rows: Some(VIEWPORT_ROWS),
                    detail: "skipped by --no-ui".to_owned(),
                },
                "disabled via --no-ui".to_owned(),
            ));
        }
    }

    if matches_filter(&cli, "ui_layout_code_styled") {
        if cli.run_ui {
            results.push(run_ui_layout_bench(&UiBenchSpec {
                name: "ui_layout_code_styled",
                description: "Headless Rune UI layout and frame render on a 100k-line Rust buffer with a full style sheet",
                text: rust_100k_text.as_deref().expect("100k text"),
                filename: "bench_100k.rs",
                projection: ProjectionKind::Code,
                step_mode: UiStepMode::CodeScroll,
                style: Some(full_text_style_sheet()),
                warmups: scale.ui_warmups,
                samples: scale.ui_samples,
                max_virtualized_rows: 500,
            }));
        } else {
            results.push(skipped_result(
                "ui_layout_code_styled",
                "ui_layout",
                "Headless Rune UI layout and frame render on a 100k-line Rust buffer with a full style sheet",
                scale.ui_warmups,
                scale.ui_samples,
                WorkloadSize {
                    lines: Some(LINES_100K),
                    bytes: Some(rust_100k_text.as_deref().map_or(0, str::len)),
                    ops: Some(1),
                    files: None,
                    viewport_rows: Some(VIEWPORT_ROWS),
                    detail: "skipped by --no-ui".to_owned(),
                },
                "disabled via --no-ui".to_owned(),
            ));
        }
    }

    if matches_filter(&cli, "ui_layout_markdown_rich") {
        let md_text = &md_fixture.as_ref().expect("markdown fixture").text;
        if cli.run_ui {
            results.push(run_ui_layout_bench(&UiBenchSpec {
                name: "ui_layout_markdown_rich",
                description: "Headless Rune UI layout and frame render on a large rich Markdown buffer",
                text: md_text,
                filename: "bench_notes.md",
                projection: ProjectionKind::MarkdownRich,
                step_mode: UiStepMode::MarkdownStep,
                style: None,
                warmups: scale.ui_warmups,
                samples: scale.ui_samples,
                max_virtualized_rows: 500,
            }));
        } else {
            results.push(skipped_result(
                "ui_layout_markdown_rich",
                "ui_layout",
                "Headless Rune UI layout and frame render on a large rich Markdown buffer",
                scale.ui_warmups,
                scale.ui_samples,
                WorkloadSize {
                    lines: Some(scale.markdown_lines),
                    bytes: Some(md_text.len()),
                    ops: Some(1),
                    files: None,
                    viewport_rows: Some(VIEWPORT_ROWS),
                    detail: "skipped by --no-ui".to_owned(),
                },
                "disabled via --no-ui".to_owned(),
            ));
        }
    }

    // Keep DisplayFace referenced cleanly if syntax-to-display decoration tests expand later.
    let _ = DisplayFace::Plain;

    let passed = results.iter().filter(|r| r.status == "ok").count();
    let skipped = results.iter().filter(|r| r.status == "skipped").count();
    let timestamp_unix_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    let report = BenchReport {
        schema_version: SCHEMA_VERSION,
        editor: "zeile",
        editor_version: env!("CARGO_PKG_VERSION"),
        mode: cli.mode.as_str(),
        build_profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        timestamp_unix_s,
        defaults: ReportDefaults {
            warmups: scale.warmups,
            samples: scale.samples,
            ui_warmups: scale.ui_warmups,
            ui_samples: scale.ui_samples,
        },
        summary: ReportSummary {
            total: results.len(),
            passed,
            skipped,
            total_wall_ms: round3(suite_start.elapsed().as_secs_f64() * 1000.0),
        },
        benchmarks: results,
    };

    if let Some(out_path) = &cli.out_path {
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).expect("create JSON output parent dir");
        }
        let json = serde_json::to_string_pretty(&report).expect("serialize benchmark report");
        fs::write(out_path, format!("{json}\n")).expect("write JSON benchmark report");
    }

    if cli.json_stdout {
        let json = serde_json::to_string_pretty(&report).expect("serialize benchmark report");
        println!("{json}");
    } else {
        print_human_table(&report);
    }

    if cli.require_ui
        && report
            .benchmarks
            .iter()
            .any(|b| b.category == "ui_layout" && b.status == "skipped")
    {
        eprintln!("bench_editor: --require-ui was set, but a UI layout benchmark was skipped");
        std::process::exit(1);
    }
}
