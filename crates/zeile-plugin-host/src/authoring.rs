//! Plugin authoring checks: compile an unsaved Morrow plugin buffer against the editor
//! interface and report diagnostics, capabilities, and (on request) inline test results.
//!
//! # API
//!
//! ```
//! use zeile_plugin_host::authoring::check_source;
//!
//! let report = check_source("import editor\n", false);
//! assert!(!report.ok); // `init`, `update`, and `view` are missing
//! for message in &report.messages {
//!     // `line` and `column` are zero-based; `column` is a UTF-8 byte offset in the row.
//!     let _ = (message.line, message.column, &message.text, message.error);
//! }
//! ```
//!
//! [`check_source`] takes the buffer text, never a path, so it works on unsaved edits. It
//! always returns a report and never panics or returns `Err`. [`PreviewSession`] runs the
//! same unsaved text as a live plugin inside a sandbox; see [Sandboxed preview](#sandboxed-preview).
//!
//! # What a check does
//!
//! 1. Compiles `source` as module `main` against the embedded `editor` interface
//!    (`plugins/editor.mr`, ABI [`zeile_protocol::ABI_VERSION`]) with `test` blocks
//!    included, so test bodies are type-checked even when they are not run.
//! 2. Reports every compiler error and warning with its location.
//! 3. Checks the plugin contract: the `init`, `update`, and `view` exports exist, and no
//!    reachable host call is outside the `editor` ABI.
//! 4. Reports the capabilities the plugin would ask the user to approve, one message per
//!    capability group, over the `init`, `update`, `view`, `work`, and `migrate` exports.
//! 5. With `run_tests`, runs the `test` blocks and reports one message per test.
//!
//! # Messages
//!
//! - `error: true` messages make [`AuthoringReport::ok`] false: compiler errors, contract
//!   violations, and failed tests.
//! - `error: false` messages are informational: compiler warnings (prefixed `warning`),
//!   capability lines (prefixed `capability:`), passed tests, and notes.
//! - `line` and `column` are zero-based and refer to `source`. `column` is a UTF-8 byte
//!   offset within the row, matching Zeile's internal positions. Both are `None` when the
//!   message has no position in `source`: capability lines, missing exports, and
//!   diagnostics inside the `editor` interface or `std`.
//! - A failed test points at the innermost stack frame inside `source`; a test that failed
//!   without one (an `assume` that discarded it) points at its `test` declaration.
//! - `text` may span several lines for failed property tests (the minimized arguments
//!   follow the first line). Show the first line where space is tight.
//!
//! # Constraints
//!
//! - No plugin is loaded, activated, approved, or hot reloaded, and the capability
//!   lockfile is not read or written. The report describes the buffer only.
//! - Tests run only when `run_tests` is true. They run in Morrow's sandboxed test runner:
//!   a host call answers from the test's own `mock`, and an unmocked host call fails the
//!   test. No `editor.*` call reaches Zeile, the file system, git, or the terminal.
//! - Each test run gets the default plugin budget ([`PluginLimits::default`]): 2,000,000
//!   fuel, 32 MiB, call depth 128. A property test runs Morrow's bounded sample of 16
//!   generated cases plus shrinking of the first failure.
//! - At most [`MAX_AUTHORING_TESTS`] tests run; the rest are skipped with a note.
//! - Sources above [`MAX_AUTHORING_SOURCE_BYTES`] are refused without compiling. Morrow
//!   reports at most 64 diagnostics per compile.
//! - The check is synchronous and CPU-bound. A compile-only check of a built-in-sized
//!   plugin takes milliseconds; a test run is bounded by fuel, not wall-clock time.
//!
//! # Recommendations for callers
//!
//! - Call from a background worker and tag the reply with `(buffer_id, revision)`, like
//!   every other worker reply, so a stale report is dropped.
//! - Check on idle or save with `run_tests: false`; run tests from an explicit command.
//! - Treat the capability lines as a preview. The approval prompt stays authoritative,
//!   because it compares against what the user already approved.
//! - Shared modules (`import shared.<name>`) resolve only through
//!   [`check_source_with_modules`] and [`PreviewSession::start_with_modules`]; the plain
//!   entry points see none. See `docs/modules.md`.
//! - This checks plugins. `config.mr` and theme files have their own pure-export rules
//!   ([`zeile_protocol::eval_config`], [`crate::themes::load_theme_source`]) and would
//!   report missing plugin exports here.

//!
//! # Sandboxed preview
//!
//! ```
//! use zeile_plugin_host::authoring::PreviewSession;
//! use zeile_plugin_host::{HostSnapshot, PluginBrokerPolicy};
//! use zeile_protocol::{Action, PluginEvent};
//!
//! # let source = zeile_protocol::builtin_plugin_source("outline").unwrap();
//! let (snap, policy) = (HostSnapshot::default(), PluginBrokerPolicy::default());
//! let mut preview = PreviewSession::start(source).unwrap();
//! let _view = preview.render(&snap, &policy).unwrap();
//! let step = preview.dispatch(PluginEvent::Action(Action::new("click")), &snap, &policy);
//! // `step.effects` lists what the plugin asked the editor to do. None of it happened.
//! assert!(step.error.is_none());
//! ```
//!
//! A [`PreviewSession`] is one unsaved source compiled and running against its own private
//! state. It is the real plugin loop (`init`, `update`, `view`, `work`, `migrate`) with the
//! real budget and broker, minus everything that leaves the session:
//!
//! - It is not registered with a [`crate::PluginSupervisor`]. Nothing is installed,
//!   activated, hot reloaded, or recorded in the replay ring.
//! - The capability lockfile is not read, written, or consulted. A preview needs no
//!   approval because it cannot act: see the next point.
//! - Every write the plugin makes is answered like an approved write (the plugin sees
//!   `true` when the broker policy would admit it), captured, and returned as a
//!   [`PreviewEffect`]. The session never applies one and has no way to. Toasts are
//!   captured the same way. `editor.request_work` runs the session's own `work` export and
//!   feeds the reply back as `Event::WorkDone`, as the editor would.
//! - Reads answer from the [`HostDataProvider`] the caller passes. Pass
//!   `HostSnapshot::default()` for a preview that sees no editor data at all.
//! - A trap, a cancelled run, or an undecodable result leaves the state as it was.
//!
//! A session is `Send`: compile and start it on a worker, then drive it where the snapshot
//! lives. When the draft changes, start a new session and call
//! [`PreviewSession::carry_state`] to keep the user's place.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use morrow::{
    Analysis, CompileOptions, Diagnostic, FuzzOptions, Program, Severity, SourceSet, Span, Trap,
    compile_with_sources,
};
use zeile_core::Keymap;
use zeile_protocol::{
    CapabilitySummary, CompiledModule, Extensions, HostCodec, ModuleProvider, NoModules,
    PLUGIN_EXPORTS, PluginEvent, PluginView, REQUIRED_PLUGIN_EXPORTS, ROOT_MODULE, StateEnvelope,
    UiToast, WorkReply, WorkRequest, decode_view, resolve_shared,
};

use crate::bridge::{HostDataProvider, HostSnapshot, PluginBrokerPolicy, QueuedWrite, WriteAccess};
use crate::overrides::{KeyReview, advised_command, review_keys};
use crate::runner::{ExecutionSession, PluginLimits, RunOutput};

/// Largest source [`check_source`] compiles, in bytes.
pub const MAX_AUTHORING_SOURCE_BYTES: usize = 1024 * 1024;

/// Most `test` blocks one [`check_source`] call runs.
pub const MAX_AUTHORING_TESTS: usize = 256;

/// What an [`AuthoringMessage`] is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MessageKind {
    /// Capability lines and remarks about the check itself.
    #[default]
    Note,
    Warning,
    /// A compiler error or a contract violation.
    Error,
    TestPassed,
    TestFailed,
}

/// One line of an [`AuthoringReport`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthoringMessage {
    /// Zero-based row in the checked source, when the message has a position in it.
    pub line: Option<usize>,
    /// Zero-based UTF-8 byte offset within `line`.
    pub column: Option<usize>,
    pub text: String,
    /// The message makes the report not `ok`; otherwise it is a warning or a note.
    pub error: bool,
    pub kind: MessageKind,
}

/// One opt-in switch in the checked draft. The byte range covers only the literal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftToggle {
    pub label: String,
    pub value: bool,
    pub start: usize,
}

/// Read declarations from the compiler so strings, comments and imports never
/// become source edits. Only a literal can be replaced without losing code.
fn draft_toggles(analysis: &Analysis, source: &str) -> Vec<DraftToggle> {
    let Some(module) = analysis.module_named(ROOT_MODULE) else {
        return vec![];
    };
    module
        .symbols
        .iter()
        .filter(|s| s.kind == morrow::SymbolKind::Const)
        .filter_map(|s| {
            let label = s
                .doc
                .as_deref()?
                .lines()
                .last()?
                .trim()
                .strip_prefix("@toggle ")?
                .trim();
            if label.is_empty() || label.chars().count() > 48 || label.chars().any(char::is_control)
            {
                return None;
            }
            let end = usize::try_from(s.full_span.end).ok()?;
            let decl = source.get(usize::try_from(s.def_span.end).ok()?..end)?;
            let (_, rhs) = decl.split_once('=')?;
            let literal = rhs.trim();
            let value = literal.parse::<bool>().ok()?;
            Some(DraftToggle {
                label: label.to_owned(),
                value,
                start: end - rhs.trim_start().len(),
            })
        })
        .take(8)
        .collect()
}

/// Result of [`check_source`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthoringReport {
    /// The source compiles, meets the plugin contract, and no test that ran failed.
    pub ok: bool,
    /// One line for a status bar or toast.
    pub summary: String,
    /// Compiler diagnostics in source order, then contract and capability lines, then
    /// test results in declaration order.
    pub messages: Vec<AuthoringMessage>,
    /// Zero unless tests were requested and the source compiled.
    pub tests_passed: usize,
    pub tests_failed: usize,
    pub toggles: Vec<DraftToggle>,
}

/// Check an unsaved plugin source. See the [module documentation](self) for the contract.
///
/// `import shared.<name>` never resolves here; use [`check_source_with_modules`].
pub fn check_source(source: &str, run_tests: bool) -> AuthoringReport {
    check_source_with_modules(source, run_tests, &NoModules)
}

/// [`check_source`] where the plugin may `import shared.<name>` from `modules` (normally a
/// [`zeile_protocol::SharedModuleDir`] over `~/.config/zeile/modules`, the same directory
/// [`crate::PluginSupervisor::set_shared_modules_dir`] uses). Diagnostics inside a shared
/// module are reported without a position, naming the module. Capability lines cover what
/// the plugin reaches through shared helpers.
pub fn check_source_with_modules(
    source: &str,
    run_tests: bool,
    modules: &dyn ModuleProvider,
) -> AuthoringReport {
    check_source_over(source, run_tests, modules, KeysOver::Anyone)
}

/// Which keymap the `keys` of a plugin are tried on.
#[derive(Clone, Copy, Debug)]
pub enum KeysOver<'a> {
    /// The plugin is for whoever installs it. Keys that no keymap takes are an error, and
    /// those that only some take a warning.
    Anyone,
    /// The same, and keys that the keymap of this person does not take are an error.
    Person(&'a Keymap),
    /// Not here: the editor lays them on what is there when the module runs, and says so.
    Running,
}

/// [`check_source_with_modules`] with a say in what the `keys` of the plugin are tried on.
pub fn check_source_over(
    source: &str,
    run_tests: bool,
    modules: &dyn ModuleProvider,
    keys: KeysOver<'_>,
) -> AuthoringReport {
    // A compiler bug must not take the editor down while the user is mid-edit.
    catch_unwind(AssertUnwindSafe(|| check(source, run_tests, modules, keys))).unwrap_or_else(
        |_| failure("internal error: the Morrow toolchain panicked while checking this source"),
    )
}

fn failure(text: &str) -> AuthoringReport {
    AuthoringReport {
        ok: false,
        summary: text.to_owned(),
        messages: vec![note(text, true)],
        tests_passed: 0,
        tests_failed: 0,
        toggles: Vec::new(),
    }
}

fn note(text: impl Into<String>, error: bool) -> AuthoringMessage {
    AuthoringMessage {
        line: None,
        column: None,
        text: text.into(),
        error,
        kind: if error {
            MessageKind::Error
        } else {
            MessageKind::Note
        },
    }
}

fn check(
    source: &str,
    run_tests: bool,
    modules: &dyn ModuleProvider,
    keys: KeysOver<'_>,
) -> AuthoringReport {
    check_and_compile(source, run_tests, modules, keys).0
}

/// [`check_source_with_modules`], also handing back the compiled program, `test` blocks
/// included, so a caller that goes on to run the source need not compile it again.
pub(crate) fn check_and_compile(
    source: &str,
    run_tests: bool,
    modules: &dyn ModuleProvider,
    keys: KeysOver<'_>,
) -> (AuthoringReport, Option<(Arc<Program>, SourceSet)>) {
    if source.len() > MAX_AUTHORING_SOURCE_BYTES {
        let report = failure(&format!(
            "source is {} bytes; plugin checks accept at most {MAX_AUTHORING_SOURCE_BYTES}",
            source.len()
        ));
        return (report, None);
    }
    let sources = match zeile_protocol::source_set(source) {
        Ok(sources) => sources,
        Err(error) => return (failure(&error.to_string()), None),
    };
    let sources = match zeile_protocol::modules::resolve_shared_sources(sources, modules) {
        Ok(sources) => sources,
        Err(error) => {
            let messages: Vec<_> = error
                .diagnostics()
                .iter()
                .map(|d| diagnostic_message(d, error.sources(), source))
                .collect();
            let summary = messages.iter().find(|m| m.error).map_or_else(
                || "Could not resolve imports".to_owned(),
                |m| m.text.clone(),
            );
            let report = AuthoringReport {
                messages,
                summary,
                ..AuthoringReport::default()
            };
            return (report, None);
        }
    };
    let options = CompileOptions {
        include_tests: true,
        ..CompileOptions::default()
    };

    // `analyze` keeps warnings and test spans, which a successful compile drops.
    let analysis = morrow::analyze(&sources, ROOT_MODULE, &options);
    let compiled = compile_with_sources(&sources, ROOT_MODULE, &options);
    // A compile stops at the errors that cause the others, and `analyze` goes on. Both sort
    // by position, so what the compile says goes first.
    let causes = compiled.as_ref().err().map_or(&[][..], |e| e.diagnostics());
    let mut diagnostics = causes.to_vec();
    for diagnostic in &analysis.diagnostics {
        if !causes.contains(diagnostic) {
            diagnostics.push(diagnostic.clone());
        }
    }

    let mut report = AuthoringReport::default();
    let mut shared: Vec<_> = sources
        .files()
        .iter()
        .map(|f| f.name.as_str())
        .filter(|name| name.starts_with("shared."))
        .collect();
    shared.sort_unstable();
    if !shared.is_empty() {
        report.messages.push(note(
            format!("uses shared modules: {}", shared.join(", ")),
            false,
        ));
    }
    for diagnostic in &diagnostics {
        report
            .messages
            .push(diagnostic_message(diagnostic, &sources, source));
    }

    let mut capabilities = None;
    let mut tests_skipped = 0;
    if let Ok((program, _)) = &compiled
        && !has_errors(&report)
    {
        report.toggles = draft_toggles(&analysis, source);
        let extensions = match zeile_protocol::sources::plugin_extensions(program) {
            Ok(extensions) => Some(extensions),
            Err(error) => {
                report.messages.push(note(error.to_string(), true));
                None
            }
        };
        let summary = contract_messages(program, extensions.as_ref(), &mut report.messages);
        if let Some(extensions) = &extensions {
            check_overrides(extensions, keys, &mut report.messages);
        }
        if run_tests && !has_errors(&report) {
            tests_skipped = run_inline_tests(program, &analysis, source, &mut report);
        }
        capabilities = Some(summary);
    }

    report.ok = !has_errors(&report);
    report.summary = summarize(&report, capabilities.as_ref(), run_tests, tests_skipped);
    (report, compiled.ok())
}

fn has_errors(report: &AuthoringReport) -> bool {
    report.messages.iter().any(|message| message.error)
}

/// Zero-based row and byte column of `offset` in `text` (clamped to its length).
fn row_and_column(text: &str, offset: usize) -> (usize, usize) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text.as_bytes()[..offset];
    let row = before.iter().filter(|&&byte| byte == b'\n').count();
    let line_start = before
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |newline| newline + 1);
    (row, offset - line_start)
}

/// Position of `span` in the checked source, or the name of the other module it is in.
fn locate(span: Span, sources: &SourceSet, source: &str) -> Result<(usize, usize), String> {
    match sources.get_by_id(span.source) {
        Some(file) if file.name == ROOT_MODULE => Ok(row_and_column(
            source,
            usize::try_from(span.start).unwrap_or(usize::MAX),
        )),
        Some(file) => Err(file.name.clone()),
        None => Err("std".to_owned()),
    }
}

fn diagnostic_message(
    diagnostic: &Diagnostic,
    sources: &SourceSet,
    source: &str,
) -> AuthoringMessage {
    let error = diagnostic.severity == Severity::Error;
    let kind = if error {
        MessageKind::Error
    } else {
        MessageKind::Warning
    };
    let mut text = if error {
        format!("{}: {}", diagnostic.code, diagnostic.message)
    } else {
        format!("warning {}: {}", diagnostic.code, diagnostic.message)
    };
    if let Some(label) = diagnostic
        .label
        .as_deref()
        .filter(|label| !label.is_empty())
    {
        text.push_str(&format!(" ({label})"));
    }
    for note in &diagnostic.notes {
        text.push_str(&format!("; note: {note}"));
    }
    if let Some(hint) = &diagnostic.hint {
        text.push_str(&format!("; hint: {hint}"));
    }
    match locate(diagnostic.span, sources, source) {
        Ok((line, column)) => AuthoringMessage {
            line: Some(line),
            column: Some(column),
            text,
            error,
            kind,
        },
        Err(module) => AuthoringMessage {
            kind,
            ..note(format!("{text} (in module `{module}`)"), error)
        },
    }
}

/// Check the plugin contract of a compiled program and describe its capabilities.
fn contract_messages(
    program: &Program,
    extensions: Option<&Extensions>,
    messages: &mut Vec<AuthoringMessage>,
) -> CapabilitySummary {
    for export in REQUIRED_PLUGIN_EXPORTS {
        if program.find_export(export).is_none() {
            messages.push(note(
                format!("missing export `{export}`: a plugin must define `pub fn {export}`"),
                true,
            ));
        }
    }
    if let Err(message) = crate::popup::check_export(program) {
        // It only matters to someone who wants to draw a popup with it.
        messages.push(note(message, false));
    }
    let summary = match extensions {
        Some(ext) => CapabilitySummary::for_plugin(program, PLUGIN_EXPORTS, ext),
        None => CapabilitySummary::for_exports(program, PLUGIN_EXPORTS),
    };
    for name in &summary.unknown {
        messages.push(note(
            format!(
                "unknown host call `{name}`: Zeile refuses plugins that call outside the `editor` interface"
            ),
            true,
        ));
    }
    let known = CapabilitySummary {
        unknown: Default::default(),
        ..summary.clone()
    };
    for line in known.describe() {
        messages.push(note(format!("capability: {line}"), false));
    }
    summary
}

/// Report keys and advice that the editor would not put in force.
fn check_overrides(
    extensions: &Extensions,
    keys: KeysOver<'_>,
    messages: &mut Vec<AuthoringMessage>,
) {
    let keys = match keys {
        KeysOver::Anyone => review_keys(extensions, None),
        KeysOver::Person(keymap) => review_keys(extensions, Some(keymap)),
        KeysOver::Running => KeyReview::default(),
    };
    for why in keys.refused {
        messages.push(note(
            format!("Zeile would use none of the `keys`, because of {why}"),
            true,
        ));
    }
    for why in keys.elsewhere {
        messages.push(AuthoringMessage {
            kind: MessageKind::Warning,
            ..note(
                format!("warning keys: Zeile would use none of them in these keymaps: {why}"),
                false,
            )
        });
    }
    for advice in &extensions.advice {
        if let Err(why) = advised_command(advice) {
            messages.push(note(format!("advice: {why}"), true));
        }
    }
}

/// Run the `test` blocks of `program`; returns how many were skipped over the cap.
fn run_inline_tests(
    program: &Program,
    analysis: &Analysis,
    source: &str,
    report: &mut AuthoringReport,
) -> usize {
    let total = program.tests.len();
    if total == 0 {
        report.messages.push(note("no `test` blocks to run", false));
        return 0;
    }
    let skipped = total.saturating_sub(MAX_AUTHORING_TESTS);
    let limited;
    let program = if skipped > 0 {
        let mut copy = program.clone();
        copy.tests.truncate(MAX_AUTHORING_TESTS);
        limited = copy;
        &limited
    } else {
        program
    };

    let declarations: Vec<(&str, Span)> = analysis
        .modules
        .iter()
        .filter(|module| module.module_name == ROOT_MODULE)
        .flat_map(|module| &module.tests)
        .map(|test| (test.name.as_str(), test.span))
        .collect();
    let declared_at = |name: &str| {
        declarations
            .iter()
            .find(|(declared, _)| *declared == name)
            .map(|(_, span)| row_and_column(source, usize::try_from(span.start).unwrap_or(0)))
    };

    let limits = PluginLimits::default().total_limits;
    let results = morrow::run_tests_with(program, limits, &FuzzOptions::sample());
    report.tests_passed = results.passed;
    report.tests_failed = results.failed;
    for case in &results.results {
        let declaration = declared_at(&case.name);
        let (position, text) = if case.passed {
            (declaration, format!("test \"{}\" passed", case.name))
        } else {
            let mut text = format!("test \"{}\" failed", case.name);
            let mut position = declaration;
            if let Some(trap) = &case.trap {
                text.push_str(&format!(": {}: {}", trap.kind, trap.message));
                position = trap_position(trap, source).or(declaration);
            }
            if let Some(failure) = case.fuzz.as_ref().and_then(|fuzz| fuzz.failure.as_ref()) {
                text.push_str(&format!(
                    "\nminimized arguments: {} (seed {}, case {})",
                    failure.minimized_json, failure.seed, failure.case_index
                ));
            }
            (position, text)
        };
        report.messages.push(AuthoringMessage {
            line: position.map(|(line, _)| line),
            column: position.map(|(_, column)| column),
            text,
            error: !case.passed,
            kind: if case.passed {
                MessageKind::TestPassed
            } else {
                MessageKind::TestFailed
            },
        });
    }
    if skipped > 0 {
        report.messages.push(note(
            format!("ran the first {MAX_AUTHORING_TESTS} of {total} tests; {skipped} skipped"),
            false,
        ));
    }
    skipped
}

/// Innermost frame of `trap` inside the checked source. Morrow frames carry a 1-based line
/// and a 1-based column counted in Unicode scalars.
fn trap_position(trap: &Trap, source: &str) -> Option<(usize, usize)> {
    let frame = trap
        .frames
        .iter()
        .find(|frame| frame.module.as_deref() == Some(ROOT_MODULE) && frame.line > 0)?;
    let row = usize::try_from(frame.line).ok()?.checked_sub(1)?;
    let line = source.split('\n').nth(row)?;
    let scalars = usize::try_from(frame.col).ok()?.saturating_sub(1);
    let column = line
        .char_indices()
        .nth(scalars)
        .map_or(line.len(), |(byte, _)| byte);
    Some((row, column))
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

fn summarize(
    report: &AuthoringReport,
    capabilities: Option<&CapabilitySummary>,
    run_tests: bool,
    tests_skipped: usize,
) -> String {
    let warnings = report
        .messages
        .iter()
        .filter(|message| !message.error && message.text.starts_with("warning "))
        .count();
    let errors = report
        .messages
        .iter()
        .filter(|message| message.error)
        .count()
        .saturating_sub(report.tests_failed);

    let mut parts = Vec::new();
    if errors > 0 {
        parts.push(plural(errors, "error"));
    } else {
        parts.push("Compiles".to_owned());
    }
    if warnings > 0 {
        parts.push(plural(warnings, "warning"));
    }
    if let Some(summary) = capabilities {
        if summary.is_pure() {
            parts.push("no editor access".to_owned());
        } else {
            let titles: Vec<&str> = summary.kinds.iter().map(|kind| kind.title()).collect();
            parts.push(format!("needs: {}", titles.join(", ")));
        }
    }
    let tests_ran = report.tests_passed + report.tests_failed;
    if tests_ran > 0 {
        let mut tests = format!("tests: {} passed", report.tests_passed);
        if report.tests_failed > 0 {
            tests.push_str(&format!(", {} failed", report.tests_failed));
        }
        if tests_skipped > 0 {
            tests.push_str(&format!(", {tests_skipped} skipped"));
        }
        parts.push(tests);
    } else if run_tests && errors == 0 {
        parts.push("no tests".to_owned());
    } else if run_tests {
        parts.push("tests not run".to_owned());
    }
    parts.join(" · ")
}

// ---------------------------------------------------------------------------------------
// Sandboxed preview
// ---------------------------------------------------------------------------------------

/// Most `work` requests one [`PreviewSession::dispatch`] runs before it stops the chain.
pub const MAX_PREVIEW_WORK_ITEMS: usize = 8;

/// Most captured writes one [`PreviewStep`] lists; the rest are counted in
/// [`PreviewStep::effects_dropped`].
pub const MAX_PREVIEW_EFFECTS: usize = 32;

/// A write the previewed plugin asked for. It was captured, never applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewEffect {
    /// The host function, such as `editor.git_commit`.
    pub extern_name: &'static str,
    /// The decoded call, such as `GitCommit { message: "wip" }`.
    pub detail: String,
}

/// What one [`PreviewSession::dispatch`] did inside the sandbox.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewStep {
    /// The rendered trap or decode error of the run that failed. The state is then the
    /// one before that run.
    pub error: Option<String>,
    /// Writes the plugin made, in call order. None was applied.
    pub effects: Vec<PreviewEffect>,
    /// Writes past [`MAX_PREVIEW_EFFECTS`].
    pub effects_dropped: usize,
    /// Toasts the plugin emitted. None was shown.
    pub toasts: Vec<UiToast>,
    /// Calls the broker policy refused (the plugin saw `false`), and notes about work the
    /// sandbox did not run.
    pub refused: Vec<String>,
    /// Fuel used by every run of this step together.
    pub fuel_used: u64,
    /// Exports run: the `update`, plus each `work` and its `update`.
    pub runs: usize,
}

/// One unsaved plugin source running in a sandbox. See the
/// [module documentation](self#sandboxed-preview) for what it can and cannot do.
#[derive(Clone, Debug)]
pub struct PreviewSession {
    runner: ExecutionSession,
    module: CompiledModule,
    capabilities: CapabilitySummary,
    limits: PluginLimits,
    initial: StateEnvelope,
    state: StateEnvelope,
    view: Option<PluginView>,
}

impl PreviewSession {
    /// Compile `source` as a plugin and run its `init` (no editor data, writes refused).
    ///
    /// Fails with the rendered compiler diagnostics, a missing required export, a host
    /// call outside the `editor` interface, or a failed `init`. Never panics.
    pub fn start(source: &str) -> Result<Self, String> {
        Self::start_with_modules(source, &NoModules)
    }

    /// [`Self::start`] where the draft may `import shared.<name>` from `modules`. The
    /// shared modules compile into the sandboxed program; their writes are captured like
    /// the draft's own.
    pub fn start_with_modules(source: &str, modules: &dyn ModuleProvider) -> Result<Self, String> {
        // A compiler bug must not take the editor down while the user is mid-edit.
        catch_unwind(AssertUnwindSafe(|| Self::start_checked(source, modules))).unwrap_or_else(
            |_| {
                Err(
                    "internal error: the Morrow toolchain panicked while starting the preview"
                        .into(),
                )
            },
        )
    }

    fn start_checked(source: &str, modules: &dyn ModuleProvider) -> Result<Self, String> {
        if source.len() > MAX_AUTHORING_SOURCE_BYTES {
            return Err(format!(
                "source is {} bytes; previews accept at most {MAX_AUTHORING_SOURCE_BYTES}",
                source.len()
            ));
        }
        let module = resolve_shared(source, modules)
            .and_then(|resolved| resolved.compile_plugin(false))
            .map_err(|error| error.to_string())?;
        let capabilities = CapabilitySummary::for_module(&module, PLUGIN_EXPORTS);
        if !capabilities.unknown.is_empty() {
            let names: Vec<&str> = capabilities.unknown.iter().map(String::as_str).collect();
            return Err(format!(
                "plugin calls unknown host functions: {}",
                names.join(", ")
            ));
        }
        let limits = PluginLimits::default();
        let mut runner = ExecutionSession::default();
        let out = runner.run(
            &module,
            "init",
            &[],
            &HostSnapshot::default(),
            &PluginBrokerPolicy::default(),
            &limits,
            WriteAccess::Denied,
            morrow::TranscriptCapture::Never,
        );
        let initial = decode_state("init", out)?;
        Ok(Self {
            runner,
            module,
            capabilities,
            limits,
            state: initial.clone(),
            initial,
            view: None,
        })
    }

    /// Declarations available only in the sandbox. Never register the draft.
    pub fn extensions(&self) -> &zeile_protocol::Extensions {
        &self.module.extensions
    }

    /// What the plugin would ask the user to approve if it were installed.
    pub const fn capabilities(&self) -> &CapabilitySummary {
        &self.capabilities
    }

    /// The sandbox state. It lives in this session only.
    pub const fn state(&self) -> &StateEnvelope {
        &self.state
    }

    /// The view of the last successful [`Self::render`].
    pub const fn view(&self) -> Option<&PluginView> {
        self.view.as_ref()
    }

    /// Whether the state differs from the one `init` returned.
    pub fn is_modified(&self) -> bool {
        self.state != self.initial
    }

    /// Go back to the state `init` returned.
    pub fn reset(&mut self) {
        self.state = self.initial.clone();
        self.view = None;
    }

    /// Rewind a local draft checkpoint. The host has restored exactly the
    /// checkpoint's source, so running a migration again would corrupt state.
    pub fn rewind(&mut self, checkpoint: Option<&StateEnvelope>) {
        self.reset();
        if let Some(state) = checkpoint {
            self.state = state.clone();
        }
    }

    /// Continue from `previous`, the state of the session this one replaces, the way a hot
    /// reload would: through `migrate(previous)` when the source exports it, unchanged
    /// otherwise. On failure the state stays as it was.
    pub fn carry_state(&mut self, previous: &StateEnvelope) -> Result<(), String> {
        let state = if self.module.program.find_export("migrate").is_some() {
            let out = self.runner.run(
                &self.module,
                "migrate",
                &[previous.to_host_value()],
                &HostSnapshot::default(),
                &PluginBrokerPolicy::default(),
                &self.limits,
                WriteAccess::Denied,
                morrow::TranscriptCapture::Never,
            );
            decode_state("migrate", out)?
        } else {
            previous.clone()
        };
        self.state = state;
        self.view = None;
        Ok(())
    }

    /// Run `view(state)` against `snap` (writes refused) and keep the result. On failure
    /// the previous view stays available through [`Self::view`].
    pub fn render(
        &mut self,
        snap: &dyn HostDataProvider,
        policy: &PluginBrokerPolicy,
    ) -> Result<&PluginView, String> {
        let out = self.runner.run(
            &self.module,
            "view",
            &[self.state.to_host_value()],
            snap,
            policy,
            &self.limits,
            WriteAccess::Denied,
            morrow::TranscriptCapture::Never,
        );
        let view = out
            .result
            .map_err(|error| error.rendered)
            .and_then(|value| decode_view(&value).map_err(|error| format!("view: {error}")))?;
        Ok(self.view.insert(view))
    }

    /// Run `update(state, event)` and the work it requests, all inside the sandbox.
    ///
    /// Writes are checked against `policy` exactly as for an installed plugin, so the
    /// plugin takes the branch it would really take, and are then returned in the step
    /// instead of being applied. Call [`Self::render`] afterwards to see the new state.
    pub fn dispatch(
        &mut self,
        event: PluginEvent,
        snap: &dyn HostDataProvider,
        policy: &PluginBrokerPolicy,
    ) -> PreviewStep {
        let mut step = PreviewStep::default();
        let mut queue = VecDeque::new();
        self.update(&event, snap, policy, &mut step, &mut queue);
        let mut ran = 0;
        while step.error.is_none()
            && let Some(request) = queue.pop_front()
        {
            if ran >= MAX_PREVIEW_WORK_ITEMS {
                step.refused.push(format!(
                    "stopped after {MAX_PREVIEW_WORK_ITEMS} work items ({} not run)",
                    queue.len() + 1
                ));
                break;
            }
            ran += 1;
            if let Some(reply) = self.work(&request, snap, policy, &mut step, &mut queue) {
                let done = PluginEvent::WorkDone {
                    id: reply.id,
                    payload_json: reply.payload_json,
                };
                self.update(&done, snap, policy, &mut step, &mut queue);
            }
        }
        step
    }

    fn update(
        &mut self,
        event: &PluginEvent,
        snap: &dyn HostDataProvider,
        policy: &PluginBrokerPolicy,
        step: &mut PreviewStep,
        queue: &mut VecDeque<WorkRequest>,
    ) {
        let args = [self.state.to_host_value(), event.to_host_value()];
        let out = self.run_capturing("update", &args, snap, policy, step, queue);
        match decode_state("update", out) {
            Ok(state) => self.state = state,
            Err(error) => step.error = Some(error),
        }
    }

    fn work(
        &mut self,
        request: &WorkRequest,
        snap: &dyn HostDataProvider,
        policy: &PluginBrokerPolicy,
        step: &mut PreviewStep,
        queue: &mut VecDeque<WorkRequest>,
    ) -> Option<WorkReply> {
        if self.module.program.find_export("work").is_none() {
            step.refused.push(format!(
                "work `{}` was requested, but the plugin has no `work` export",
                request.id
            ));
            return None;
        }
        let args = [request.to_host_value()];
        let out = self.run_capturing("work", &args, snap, policy, step, queue);
        let reply = out
            .result
            .map_err(|error| error.rendered)
            .and_then(|value| {
                WorkReply::from_host_value(&value).map_err(|error| format!("work: {error}"))
            });
        match reply {
            Ok(reply) => Some(reply),
            Err(error) => {
                step.error = Some(error);
                None
            }
        }
    }

    /// Run a writing export and move what it queued into `step`. Nothing leaves the
    /// session: writes become [`PreviewEffect`]s and requested work goes to `queue`.
    fn run_capturing(
        &mut self,
        export: &str,
        args: &[morrow::HostValue],
        snap: &dyn HostDataProvider,
        policy: &PluginBrokerPolicy,
        step: &mut PreviewStep,
        queue: &mut VecDeque<WorkRequest>,
    ) -> RunOutput {
        let mut out = self.runner.run(
            &self.module,
            export,
            args,
            snap,
            policy,
            &self.limits,
            WriteAccess::Transactional,
            morrow::TranscriptCapture::Never,
        );
        step.runs += 1;
        step.fuel_used = step.fuel_used.saturating_add(out.telemetry.fuel_used);
        for write in std::mem::take(&mut out.writes) {
            match write {
                QueuedWrite::RequestWork(request) => queue.push_back(request),
                _ if step.effects.len() >= MAX_PREVIEW_EFFECTS => step.effects_dropped += 1,
                write => step.effects.push(PreviewEffect {
                    extern_name: write.extern_name(),
                    detail: format!("{write:?}"),
                }),
            }
        }
        step.toasts.append(&mut out.toasts);
        step.refused
            .extend(out.rejected.iter().map(ToString::to_string));
        out
    }
}

fn decode_state(export: &str, out: RunOutput) -> Result<StateEnvelope, String> {
    out.result
        .map_err(|error| error.rendered)
        .and_then(|value| {
            StateEnvelope::from_host_value(&value).map_err(|error| format!("{export}: {error}"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLUGIN: &str = r#"import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.git_commit("wip")
    state
}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: editor.buffer_path(), mode_name: "g")
}
"#;

    fn with_tests(tests: &str) -> String {
        format!("{PLUGIN}\n{tests}")
    }

    fn row_of(source: &str, needle: &str) -> usize {
        source
            .lines()
            .position(|line| line.contains(needle))
            .unwrap()
    }

    fn errors(report: &AuthoringReport) -> Vec<&AuthoringMessage> {
        report.messages.iter().filter(|m| m.error).collect()
    }

    #[test]
    fn switches_target_only_annotated_literal_constants() {
        let src = with_tests(
            r#"
// Grüße 日本
/// @toggle Dark themes only
const DARK_ONLY: Bool = false // leave this comment
const OTHER = true
/// @toggle Text
const TEXT = "true"
/// @toggle Next
const NEXT = true
"#,
        )
        .replace('\n', "\r\n");
        let report = check_source(&src, false);
        assert!(report.ok, "{report:?}");
        assert_eq!(report.toggles.len(), 2, "{report:?}");
        let dark = &report.toggles[0];
        assert_eq!(dark.label, "Dark themes only");
        assert!(!dark.value && src[dark.start..].starts_with("false //"));
        let next = &report.toggles[1];
        assert!(next.value && src[next.start..].starts_with("true"));
        let many = (0..10)
            .map(|i| format!("/// @toggle Option {i}\nconst FLAG_{i} = false\n"))
            .collect::<String>();
        let bounded = check_source(&with_tests(&many), false);
        assert_eq!(bounded.toggles.len(), 8);
        assert_eq!(bounded.toggles.last().unwrap().label, "Option 7");
    }

    #[test]
    fn valid_plugin_reports_capabilities_without_running_tests() {
        let source = with_tests("test \"would fail\" {\n    assert_eq(1, 2)\n}\n");
        let report = check_source(&source, false);

        assert!(report.ok, "{report:#?}");
        assert_eq!((report.tests_passed, report.tests_failed), (0, 0));
        assert!(
            report
                .messages
                .iter()
                .all(|m| !m.text.contains("would fail"))
        );
        let capabilities: Vec<&str> = report
            .messages
            .iter()
            .filter(|m| m.text.starts_with("capability: "))
            .map(|m| m.text.as_str())
            .collect();
        assert!(capabilities.iter().any(|c| c.contains("editor.git_commit")));
        assert!(
            capabilities
                .iter()
                .any(|c| c.contains("editor.buffer_path"))
        );
        assert!(
            report.summary.starts_with("Compiles · needs: "),
            "{}",
            report.summary
        );
    }

    #[test]
    fn compile_errors_carry_zero_based_rows_and_byte_columns() {
        // `ä` is two bytes, so the byte column differs from the character column.
        let source = PLUGIN.replace(
            "    state\n",
            "    let _ = editor.git_commit(\"ä\" + missing_name)\n    state\n",
        );
        let report = check_source(&source, true);

        assert!(!report.ok);
        assert_eq!((report.tests_passed, report.tests_failed), (0, 0));
        let errors = errors(&report);
        assert!(!errors.is_empty(), "{report:#?}");
        let row = row_of(&source, "missing_name");
        let line = source.lines().nth(row).unwrap();
        let error = errors
            .iter()
            .find(|m| m.line == Some(row))
            .unwrap_or_else(|| panic!("no error on row {row}: {report:#?}"));
        assert_eq!(error.column, line.find("missing_name"), "{error:?}");
        assert_ne!(
            error.column,
            Some(line.chars().take_while(|&c| c != 'm').count())
        );
        assert!(report.summary.contains("error"), "{}", report.summary);
        assert!(
            report.summary.contains("tests not run"),
            "{}",
            report.summary
        );
        // Capabilities are only described for a program that compiled.
        assert!(
            report
                .messages
                .iter()
                .all(|m| !m.text.starts_with("capability"))
        );
    }

    #[test]
    fn test_bodies_are_type_checked_even_when_not_run() {
        let source = with_tests("test \"typo\" {\n    assert_eq(undefined_name, 2)\n}\n");
        let report = check_source(&source, false);

        assert!(!report.ok);
        let row = row_of(&source, "undefined_name");
        assert!(
            errors(&report).iter().any(|m| m.line == Some(row)),
            "{report:#?}"
        );
    }

    #[test]
    fn missing_required_exports_are_errors() {
        let report = check_source("import editor\npub fn helper() -> Int { 1 }\n", false);

        assert!(!report.ok);
        let text: String = errors(&report).iter().map(|m| m.text.as_str()).collect();
        for export in REQUIRED_PLUGIN_EXPORTS {
            assert!(
                text.contains(export),
                "no error names `{export}`: {report:#?}"
            );
        }
    }

    #[test]
    fn requested_tests_run_against_mocks_and_locate_failures() {
        let source = with_tests(
            r#"test "passes with a mock" {
    mock editor.buffer_path = || "notes.md"
    assert_eq(view(init()).title, "notes.md")
}

test "fails an assertion" {
    assert_eq(1 + 1, 3)
}

test "needs the host" {
    let _ = view(init())
}
"#,
        );
        let report = check_source(&source, true);

        assert!(!report.ok);
        assert_eq!(
            (report.tests_passed, report.tests_failed),
            (1, 2),
            "{report:#?}"
        );
        let message = |name: &str| {
            report
                .messages
                .iter()
                .find(|m| m.text.contains(name))
                .unwrap_or_else(|| panic!("no message for {name}: {report:#?}"))
        };
        let passed = message("passes with a mock");
        assert!(!passed.error);
        assert_eq!(
            passed.line,
            Some(row_of(&source, "test \"passes with a mock\""))
        );

        let failed = message("fails an assertion");
        assert!(failed.error);
        assert_eq!(failed.line, Some(row_of(&source, "assert_eq(1 + 1, 3)")));
        assert!(failed.column.is_some());

        // An unmocked host call fails the test instead of reaching a real host.
        let unmocked = message("needs the host");
        assert!(unmocked.error);
        assert!(unmocked.text.contains("buffer_path"), "{unmocked:?}");
        assert!(
            report.summary.contains("tests: 1 passed, 2 failed"),
            "{}",
            report.summary
        );
    }

    #[test]
    fn runaway_tests_stop_at_the_plugin_budget() {
        let source = with_tests(
            "fn spin(n: Int) -> Int { spin(n + 1) + 1 }\n\ntest \"never ends\" {\n    assert_eq(spin(0), 0)\n}\n",
        );
        let report = check_source(&source, true);

        assert_eq!(
            (report.tests_passed, report.tests_failed),
            (0, 1),
            "{report:#?}"
        );
        assert!(!report.ok);
    }

    #[test]
    fn a_plugin_without_tests_stays_ok_when_tests_are_requested() {
        let report = check_source(PLUGIN, true);

        assert!(report.ok, "{report:#?}");
        assert!(
            report
                .messages
                .iter()
                .any(|m| m.text.contains("no `test` blocks"))
        );
        assert!(report.summary.ends_with("no tests"), "{}", report.summary);
    }

    #[test]
    fn broken_input_yields_a_report_instead_of_a_panic() {
        let oversized = "/".repeat(MAX_AUTHORING_SOURCE_BYTES + 1);
        let deep = format!(
            "pub fn f() -> Int {{ {}1{} }}",
            "(".repeat(5000),
            ")".repeat(5000)
        );
        let truncated = &PLUGIN[..PLUGIN.len() / 2];
        let inputs = [
            "",
            "\0\0\0",
            "pub fn init( -> {",
            "import editor\npub fn init() -> editor.StateEnvelope { \"unterminated",
            "test \"🙂",
            "}}}}))))",
            truncated,
            deep.as_str(),
            oversized.as_str(),
        ];
        for input in inputs {
            for run_tests in [false, true] {
                let report = check_source(input, run_tests);
                assert!(!report.ok, "accepted {:?}", &input[..input.len().min(40)]);
                assert!(!report.summary.is_empty());
                assert!(report.messages.iter().any(|m| m.error));
                assert_eq!((report.tests_passed, report.tests_failed), (0, 0));
                for message in &report.messages {
                    if let (Some(line), Some(column)) = (message.line, message.column) {
                        let row = input.split('\n').nth(line).expect("row inside the source");
                        assert!(column <= row.len(), "{message:?}");
                    }
                }
            }
        }
    }

    const COUNTER: &str = r#"import editor

fn spin(n: Int) -> Int { spin(n + 1) + 1 }

fn bump(state: editor.StateEnvelope) -> editor.StateEnvelope {
    editor.StateEnvelope(version: state.version + 1, json: state.json)
}

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "fresh") }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => if a.name == "commit" {
            let ok = editor.git_commit(a.text_arg)
            let _ = editor.set_status("committing")
            let _ = editor.notify("info", "Committed", "", "")
            editor.StateEnvelope(version: state.version + 1, json: if ok { "accepted" } else { "refused" })
        } else if a.name == "spin" {
            let _ = spin(0)
            bump(state)
        } else if a.name == "fetch" {
            let _ = editor.request_work(editor.WorkRequest(id: "job", kind: "fetch"))
            bump(state)
        } else {
            bump(state)
        },
        editor.Event::WorkDone(id, payload) => editor.StateEnvelope(version: state.version + 10, json: id + "=" + payload),
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let _ = editor.set_status("from view")
    editor.PluginView(
        title: "v" + state.version.to_string() + " " + state.json + " @" + editor.buffer_path(),
        mode_name: "counter",
    )
}
"#;

    const WORKER: &str = r#"
pub fn work(req: editor.WorkRequest) -> editor.WorkReply {
    let _ = editor.git_stage("notes.md")
    editor.WorkReply(id: req.id, ok: true, payload_json: req.kind)
}
"#;

    fn action(name: &str) -> PluginEvent {
        PluginEvent::Action(zeile_protocol::Action::new(name).with_text("wip"))
    }

    fn snapshot(path: &str) -> HostSnapshot {
        HostSnapshot {
            buffer_path: path.to_owned(),
            ..HostSnapshot::default()
        }
    }

    #[test]
    fn a_preview_runs_real_actions_against_its_own_state_and_applies_no_write() {
        let policy = PluginBrokerPolicy::default();
        let snap = snapshot("notes.md");
        let mut preview = PreviewSession::start(COUNTER).unwrap();
        assert!(!preview.capabilities().is_pure());
        assert!(!preview.is_modified());
        // `view` reads the editor through the snapshot, and its write is refused.
        assert_eq!(
            preview.render(&snap, &policy).unwrap().title,
            "v1 fresh @notes.md"
        );

        let step = preview.dispatch(action("commit"), &snap, &policy);

        assert_eq!(step.error, None, "{step:#?}");
        // The plugin saw the commit accepted, as it would once approved...
        assert_eq!(preview.state().json, "accepted");
        assert!(preview.is_modified());
        // ...and all it produced is a description of what it asked for.
        let names: Vec<&str> = step.effects.iter().map(|e| e.extern_name).collect();
        assert_eq!(names, ["editor.git_commit", "editor.set_status"]);
        assert!(step.effects[0].detail.contains("wip"), "{step:#?}");
        assert_eq!(step.toasts.len(), 1);
        assert_eq!((step.runs, step.effects_dropped), (1, 0));
        assert!(step.fuel_used > 0);
        assert_eq!(
            preview.render(&snap, &policy).unwrap().title,
            "v2 accepted @notes.md"
        );

        // A write the broker policy would refuse is refused in the preview too.
        let refused = preview.dispatch(
            PluginEvent::Action(zeile_protocol::Action::new("commit")),
            &snap,
            &policy,
        );
        assert_eq!(preview.state().json, "refused");
        assert!(!refused.refused.is_empty(), "{refused:#?}");
        assert!(
            refused
                .effects
                .iter()
                .all(|e| e.extern_name != "editor.git_commit")
        );

        preview.reset();
        assert!(!preview.is_modified());
        assert!(preview.view().is_none());
    }

    #[test]
    fn a_failed_action_keeps_the_state_and_reports_the_trap() {
        let policy = PluginBrokerPolicy::default();
        let snap = HostSnapshot::default();
        let mut preview = PreviewSession::start(COUNTER).unwrap();
        let _ = preview.dispatch(action("anything"), &snap, &policy);
        let before = preview.state().clone();

        let step = preview.dispatch(action("spin"), &snap, &policy);

        assert!(step.error.is_some(), "{step:#?}");
        assert!(step.effects.is_empty() && step.toasts.is_empty());
        assert_eq!(preview.state(), &before);
        assert!(preview.render(&snap, &policy).is_ok());
    }

    #[test]
    fn requested_work_runs_inside_the_sandbox() {
        let policy = PluginBrokerPolicy::default();
        let snap = HostSnapshot::default();
        let source = format!("{COUNTER}{WORKER}");
        let mut preview = PreviewSession::start(&source).unwrap();

        let step = preview.dispatch(action("fetch"), &snap, &policy);

        assert_eq!(step.error, None, "{step:#?}");
        // update, work, update(WorkDone)
        assert_eq!(step.runs, 3);
        assert_eq!(preview.state().version, 12);
        assert_eq!(preview.state().json, "job=fetch");
        let names: Vec<&str> = step.effects.iter().map(|e| e.extern_name).collect();
        assert_eq!(names, ["editor.git_stage"]);

        // Without a `work` export the request is reported, not silently dropped.
        let mut plain = PreviewSession::start(COUNTER).unwrap();
        let step = plain.dispatch(action("fetch"), &snap, &policy);
        assert_eq!(step.error, None);
        assert_eq!(plain.state().version, 2);
        assert!(step.refused.iter().any(|r| r.contains("no `work` export")));
    }

    #[test]
    fn an_edited_draft_continues_from_the_previous_state() {
        let policy = PluginBrokerPolicy::default();
        let snap = HostSnapshot::default();
        let mut old = PreviewSession::start(COUNTER).unwrap();
        let _ = old.dispatch(action("anything"), &snap, &policy);
        assert_eq!(old.state().version, 2);

        // Without `migrate` the state is taken over as it is.
        let edited = COUNTER.replace("mode_name: \"counter\"", "mode_name: \"edited\"");
        let mut next = PreviewSession::start(&edited).unwrap();
        next.carry_state(old.state()).unwrap();
        assert_eq!(next.state(), old.state());
        assert_eq!(next.render(&snap, &policy).unwrap().mode_name, "edited");

        // With `migrate` the new source decides.
        let migrating = format!(
            "{COUNTER}\npub fn migrate(old: editor.StateEnvelope) -> editor.StateEnvelope {{\n    editor.StateEnvelope(version: old.version + 100, json: \"migrated\")\n}}\n"
        );
        let mut next = PreviewSession::start(&migrating).unwrap();
        next.carry_state(old.state()).unwrap();
        assert_eq!(next.state().version, 102);
        assert_eq!(next.state().json, "migrated");

        // A failing `migrate` leaves the fresh state in place.
        let broken = format!(
            "{COUNTER}\npub fn migrate(old: editor.StateEnvelope) -> editor.StateEnvelope {{\n    let _ = spin(0)\n    old\n}}\n"
        );
        let mut next = PreviewSession::start(&broken).unwrap();
        assert!(next.carry_state(old.state()).is_err());
        assert!(!next.is_modified());
    }

    #[test]
    fn a_draft_that_cannot_run_starts_no_preview() {
        let oversized = "/".repeat(MAX_AUTHORING_SOURCE_BYTES + 1);
        let traps_in_init = COUNTER.replace(
            "editor.StateEnvelope(version: 1, json: \"fresh\") }",
            "let _ = spin(0)\n    editor.StateEnvelope(version: 1, json: \"fresh\") }",
        );
        assert_ne!(traps_in_init, COUNTER);
        let inputs = [
            "",
            "pub fn init( -> {",
            "import editor\npub fn helper() -> Int { 1 }\n",
            &PLUGIN[..PLUGIN.len() / 2],
            oversized.as_str(),
            traps_in_init.as_str(),
        ];
        for input in inputs {
            let error = PreviewSession::start(input).err();
            assert!(
                error.as_ref().is_some_and(|e| !e.is_empty()),
                "started {:?}",
                &input[..input.len().min(40)]
            );
        }
    }

    #[test]
    fn a_session_can_move_to_another_thread() {
        fn assert_send<T: Send>() {}
        assert_send::<PreviewSession>();
    }

    #[test]
    fn positions_are_zero_based_byte_offsets() {
        assert_eq!(row_and_column("", 0), (0, 0));
        assert_eq!(row_and_column("ab\ncd", 1), (0, 1));
        assert_eq!(row_and_column("ab\ncd", 3), (1, 0));
        assert_eq!(row_and_column("ä\nöx", 5), (1, 2));
        assert_eq!(row_and_column("ab", 99), (0, 2));
    }

    const SHARED_PLUGIN: &str = r#"import editor
import shared.panel as panel

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub fn view(state: editor.StateEnvelope) -> editor.PluginView { panel.titled() }
"#;

    const PANEL: &str = "import editor\npub fn titled() -> editor.PluginView { editor.PluginView(title: editor.buffer_path()) }\n";

    #[test]
    fn checks_resolve_shared_modules_and_report_their_capabilities() {
        let modules = zeile_protocol::InMemoryModules::default().with("panel", PANEL);
        let report = check_source_with_modules(SHARED_PLUGIN, false, &modules);
        assert!(report.ok, "{report:?}");
        let texts: Vec<&str> = report.messages.iter().map(|m| m.text.as_str()).collect();
        assert!(
            texts.contains(&"uses shared modules: shared.panel"),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.starts_with("capability:")),
            "{texts:?}"
        );

        let plain = check_source(SHARED_PLUGIN, false);
        assert!(!plain.ok);
        assert_eq!(
            errors(&plain)[0].line,
            Some(row_of(SHARED_PLUGIN, "import shared.panel"))
        );
        assert!(
            plain.summary.contains("no shared module `shared.panel`"),
            "{plain:?}"
        );

        let broken = zeile_protocol::InMemoryModules::default().with(
            "panel",
            "import editor\npub fn titled() -> editor.PluginView { 1 }\n",
        );
        let report = check_source_with_modules(SHARED_PLUGIN, false, &broken);
        assert!(!report.ok);
        let error = report.messages.iter().find(|m| m.error).unwrap();
        assert!(
            error.line.is_none() && error.text.contains("in module `shared.panel`"),
            "{error:?}"
        );
    }

    #[test]
    fn previews_run_shared_components_in_the_sandbox() {
        let modules = zeile_protocol::InMemoryModules::default().with("panel", PANEL);
        assert!(PreviewSession::start(SHARED_PLUGIN).is_err());
        let mut preview = PreviewSession::start_with_modules(SHARED_PLUGIN, &modules).unwrap();
        let view = preview
            .render(&HostSnapshot::default(), &PluginBrokerPolicy::default())
            .unwrap();
        assert_eq!(view.title, "");
    }
}
