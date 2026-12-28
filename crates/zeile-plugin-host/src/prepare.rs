//! Preparing a plugin change away from the UI thread.
//!
//! [`PluginSupervisor`](crate::PluginSupervisor) hands out a [`PrepareJob`], a worker turns
//! it into a [`Prepared`] generation with [`prepare`], and the supervisor commits that
//! generation with a few checks and a pointer swap. Installed plugins, file reloads,
//! approvals and live modules all go through here, so they cannot drift apart.
//!
//! A job is a value: it holds copies of everything it was based on and never touches the
//! supervisor. That is why a failure at any step leaves the running generation alone, and
//! why a commit can tell whether the world moved on in the meantime.
//!
//! Everything here is `Send` (`morrow::Session` owns its VM and shares nothing). Compiling
//! recurses with the nesting of the source, so give the worker an 8 MiB stack.

use std::cell::RefCell;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use std::collections::{BTreeMap, BTreeSet};

use zeile_protocol::live::{
    LiveDiagnostic, LiveError, LiveErrorCode, LiveHealth, LiveModule, LivePlace, LiveRule,
    LiveScope, LiveTiming,
};
use zeile_protocol::{
    CapabilityKind, CapabilitySummary, CompiledModule, HostCodec, InMemoryModules, ModuleProvider,
    PLUGIN_EXPORTS, PluginView, ProtocolError, ROOT_MODULE, ResolvedSource, SHARED_NAMESPACE,
    SharedModuleDir, StateEnvelope, builtin_plugin_source, capability_of, compile_builtin_plugin,
    decode_view, resolve_shared, shared_imports,
};

use crate::authoring::{AuthoringReport, MessageKind, check_and_compile};
use crate::bridge::{HostSnapshot, PluginBrokerPolicy, WriteAccess};
use crate::capabilities::{ApprovedPlugin, CapabilityLockfile, source_sha256};
use crate::kept::KeptFile;
use crate::outline::{clip, outline_view};
use crate::popup;
use crate::runner::{ExecutionSession, LoggedRun, PluginLimits};

/// Diagnostics one reply carries, and the longest message among them. A reply is a single
/// bounded line of JSON.
const MAX_DIAGNOSTICS: usize = 100;
const MAX_MESSAGE_BYTES: usize = 4 * 1024;
/// Longest state a reply carries.
const MAX_REPORTED_STATE_BYTES: usize = 64 * 1024;

/// A compiled plugin version and what it can reach.
#[derive(Debug, Clone)]
pub(crate) struct Compiled {
    pub(crate) module: CompiledModule,
    pub(crate) sha256: String,
    pub(crate) capabilities: CapabilitySummary,
    pub(crate) shared_modules: Vec<String>,
}

impl Compiled {
    /// The plugin's own text, as it was compiled.
    pub(crate) fn source(&self) -> &str {
        root_source(&self.module)
    }
}

pub(crate) fn root_source(module: &CompiledModule) -> &str {
    module
        .sources
        .get_by_name(ROOT_MODULE)
        .map_or("", |file| file.text.as_str())
}

/// The shared modules `module` was compiled with, whatever the files say now.
pub(crate) fn compiled_shared_modules(module: &CompiledModule) -> InMemoryModules {
    let prefix = format!("{SHARED_NAMESPACE}.");
    InMemoryModules(
        module
            .sources
            .files()
            .iter()
            .filter_map(|file| {
                let name = file.name.strip_prefix(&prefix)?;
                Some((name.to_owned(), file.text.clone()))
            })
            .collect(),
    )
}

/// What a job saw of the plugin it changes. `edits` counts changes of the running or the
/// waiting version and `state_rev` changes of the state; `instance` tells a plugin apart
/// from an earlier one of the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Basis {
    pub(crate) instance: u64,
    pub(crate) edits: u64,
    pub(crate) state_rev: u64,
}

#[derive(Debug, Clone)]
pub(crate) enum JobSource {
    /// Read this file on the worker.
    File(PathBuf),
    /// An embedded built-in, compiled once per process.
    Embedded(String),
    Text(String),
    /// Compiled before: run it again without compiling.
    Ready(Box<Ready>),
}

/// The part of a prepared change that outlives a commit it lost to a newer state.
#[derive(Debug, Clone)]
pub(crate) struct Ready {
    pub(crate) compiled: Compiled,
    pub(crate) files: Vec<FileStamp>,
    /// The file of the kept plugin a live module is about to stand in for.
    pub(crate) kept: Option<FileStamp>,
    pub(crate) diagnostics: Vec<LiveDiagnostic>,
    pub(crate) compile_us: u64,
}

/// Who decides whether the compiled source may run.
#[derive(Debug, Clone)]
pub(crate) enum Approval {
    /// The lockfile entry of an installed plugin.
    Lockfile(Option<ApprovedPlugin>),
    /// The person approved exactly this compiled version.
    Person,
    /// The session's scope, plus what the person approved for this module and keys that did
    /// nothing before.
    Live {
        scope: LiveScope,
        granted: BTreeSet<String>,
        free_keys: BTreeSet<String>,
    },
}

/// Where the new generation's state comes from.
#[derive(Debug, Clone)]
pub(crate) enum Start {
    Init,
    /// Through `migrate` when the source changed and exports it. Running it again for the
    /// source that produced the state would corrupt the state.
    Carry {
        state: StateEnvelope,
        sha256: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum JobKind {
    Installed {
        /// First-party plugins never resolve shared modules.
        builtin: bool,
        /// Source hashes that need no work: the running one and the last denied one.
        settled: Vec<String>,
    },
    Live(LiveTarget),
}

#[derive(Debug, Clone)]
pub(crate) struct LiveTarget {
    pub(crate) session: String,
    pub(crate) scope: LiveScope,
    /// The newest generation the change was written against, running or waiting.
    pub(crate) base: Option<u64>,
    /// Starts the waiting generation the person just approved.
    pub(crate) approved: bool,
    /// The person wrote it, so an earlier no of theirs does not refuse it unasked.
    pub(crate) by_person: bool,
    /// What the module read before and `session` may not read. Only a version that uses all
    /// of it, and so asks the person, goes on from there.
    pub(crate) unread: CapabilitySummary,
    /// The kept plugin the module will stand in for. Set while the module runs nothing.
    pub(crate) over: Option<KeptFile>,
    /// Where the module goes, as far as known: some places need the person's yes.
    pub(crate) place: Option<Box<LivePlace>>,
}

/// A plugin change to compile, check, start and render. Built by the supervisor, run by
/// [`prepare`].
#[derive(Debug, Clone)]
pub struct PrepareJob {
    pub(crate) name: String,
    pub(crate) kind: JobKind,
    pub(crate) source: JobSource,
    pub(crate) shared: Option<SharedModuleDir>,
    pub(crate) approval: Approval,
    pub(crate) start: Start,
    pub(crate) basis: Option<Basis>,
    /// What the first `view` reads. Without one the view is left to the app.
    pub(crate) snapshot: Option<HostSnapshot>,
    pub(crate) policy: PluginBrokerPolicy,
    pub(crate) limits: PluginLimits,
    pub(crate) record_all_runs: bool,
}

impl PrepareJob {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn is_live(&self) -> bool {
        matches!(self.kind, JobKind::Live(_))
    }

    /// Say where a live module will go, so that a dry run tells what the place asks for.
    #[must_use]
    pub fn placed(mut self, place: LivePlace) -> Self {
        if let JobKind::Live(target) = &mut self.kind {
            target.place = Some(Box::new(place));
        }
        self
    }

    /// Render the first `view` against `snapshot`; a view that fails then fails the whole
    /// change. Live jobs always have one. Use it to give a repeated job a newer snapshot.
    #[must_use]
    pub fn with_snapshot(mut self, snapshot: HostSnapshot) -> Self {
        self.snapshot = Some(snapshot);
        self
    }

    /// Leave `free_keys` (such as `"keys:g x"` from [`zeile_protocol::key_reach`]) out of
    /// a live module's approval prompt, because those keys did nothing before. They stay
    /// recorded in the module's capabilities.
    #[must_use]
    pub fn with_free_keys(mut self, free_keys: BTreeSet<String>) -> Self {
        if let Approval::Live {
            free_keys: current, ..
        } = &mut self.approval
        {
            *current = free_keys;
        }
        self
    }
}

/// A generation that compiled and, unless it waits for approval, started and rendered.
#[derive(Debug)]
pub struct Prepared {
    pub(crate) job: PrepareJob,
    /// `None` when the source on disk is the one already running.
    pub(crate) ready: Option<Ready>,
    /// `None` when the module needs approval first. Nothing ran then.
    pub(crate) started: Option<Started>,
}

#[derive(Debug)]
pub(crate) struct Started {
    pub(crate) session: ExecutionSession,
    pub(crate) state: StateEnvelope,
    pub(crate) view: Option<PluginView>,
    pub(crate) outline: String,
    pub(crate) runs: Vec<LoggedRun>,
    pub(crate) view_us: u64,
    pub(crate) fuel: u64,
}

impl Prepared {
    pub fn name(&self) -> &str {
        &self.job.name
    }

    pub const fn is_live(&self) -> bool {
        self.job.is_live()
    }

    /// Hold a live change to `scope`, which its session has by now.
    #[must_use]
    pub fn under(mut self, scope: LiveScope) -> Self {
        if let JobKind::Live(target) = &mut self.job.kind {
            target.scope = scope;
        }
        self
    }

    /// The keys the change binds, as its declaration writes them.
    pub fn bound_keys(&self) -> &BTreeMap<String, String> {
        static NONE: BTreeMap<String, String> = BTreeMap::new();
        self.ready
            .as_ref()
            .map_or(&NONE, |ready| &ready.compiled.module.extensions.keys)
    }

    /// As [`PrepareJob::with_free_keys`], once it is known which keys the change binds.
    #[must_use]
    pub fn with_free_keys(mut self, free_keys: BTreeSet<String>) -> Self {
        self.job = self.job.with_free_keys(free_keys);
        self
    }

    /// The module compiled but may not run until the person approves what it reaches.
    pub const fn needs_approval(&self) -> bool {
        self.ready.is_some() && self.started.is_none()
    }

    /// The first rendered view.
    pub fn view(&self) -> Option<&PluginView> {
        self.started.as_ref()?.view.as_ref()
    }

    /// The answer to a `dry_run`: what committing this would show. Drop the prepared
    /// change afterwards; nothing was registered anywhere.
    pub fn dry_run_report(&self) -> LiveModule {
        let base = match &self.job.kind {
            JobKind::Live(target) => target.base,
            JobKind::Installed { .. } => None,
        };
        let health = if self.needs_approval() {
            LiveHealth::NeedsApproval {
                permissions: self.asks().describe(),
                previous: base,
            }
        } else {
            LiveHealth::Checked
        };
        self.report(base.unwrap_or(0), health, LivePlace::default(), 0)
    }

    /// What the person still has to approve.
    pub(crate) fn asks(&self) -> CapabilitySummary {
        match (&self.job.approval, &self.ready) {
            (
                Approval::Live {
                    scope,
                    granted,
                    free_keys,
                },
                Some(ready),
            ) => live_asks(*scope, granted, free_keys, &ready.compiled.capabilities),
            _ => CapabilitySummary::default(),
        }
    }

    pub(crate) fn report(
        &self,
        generation: u64,
        health: LiveHealth,
        place: LivePlace,
        swap_us: u64,
    ) -> LiveModule {
        let ready = self.ready.as_ref();
        let started = self.started.as_ref();
        LiveModule {
            name: self.job.name.clone(),
            generation,
            health,
            place,
            view: started.map(|s| s.outline.clone()).unwrap_or_default(),
            layout: Vec::new(),
            state: started
                .map(|s| reported_state(&s.state))
                .unwrap_or_default(),
            diagnostics: ready.map(|r| r.diagnostics.clone()).unwrap_or_default(),
            effects: Vec::new(),
            timing: LiveTiming {
                compile_us: ready.map_or(0, |r| r.compile_us),
                swap_us,
                view_us: started.map_or(0, |s| s.view_us),
                fuel: started.map_or(0, |s| s.fuel),
            },
            picture: None,
        }
    }

    /// The same change against a newer state, without compiling again.
    pub(crate) fn into_job(
        self,
        start: Start,
        basis: Option<Basis>,
        approval: Approval,
    ) -> PrepareJob {
        let mut job = self.job;
        if let Some(ready) = self.ready {
            job.source = JobSource::Ready(Box::new(ready));
        }
        job.start = start;
        job.basis = basis;
        job.approval = approval;
        job
    }
}

pub(crate) fn reported_state(state: &StateEnvelope) -> String {
    clip(&state.json, MAX_REPORTED_STATE_BYTES)
}

/// How far a failed change got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Read,
    Resolve,
    Compile,
    Run,
}

/// Why a change could not be prepared. The running version was not touched.
///
/// Pass it to [`PluginSupervisor::prepare_failed`](crate::PluginSupervisor::prepare_failed),
/// which keeps the bookkeeping an installed plugin or an approved module needs.
#[derive(Debug)]
pub struct PrepareError {
    pub(crate) name: String,
    pub(crate) kind: JobKind,
    pub(crate) basis: Option<Basis>,
    pub(crate) stage: Stage,
    pub(crate) code: LiveErrorCode,
    pub(crate) message: String,
    pub(crate) diagnostics: Vec<LiveDiagnostic>,
    pub(crate) sha256: String,
    pub(crate) shared_modules: Vec<String>,
    /// Set when the source compiled and something after that failed.
    pub(crate) compiled: Option<Compiled>,
    pub(crate) runs: Vec<LoggedRun>,
}

impl PrepareError {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn is_live(&self) -> bool {
        matches!(self.kind, JobKind::Live(_))
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// The error as a client sees it.
    pub fn to_live_error(&self) -> LiveError {
        LiveError {
            code: self.code,
            message: clip(&self.message, 2 * MAX_MESSAGE_BYTES),
            diagnostics: self.diagnostics.clone(),
            current: None,
        }
    }
}

impl fmt::Display for PrepareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PrepareError {}

/// What a file looked like before it was read. A commit compares it again, so a change that
/// lands between reading and committing is never missed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStamp {
    path: PathBuf,
    seen: Option<(Option<SystemTime>, u64)>,
}

impl FileStamp {
    fn of(path: PathBuf) -> Self {
        let seen = std::fs::metadata(&path)
            .ok()
            .map(|meta| (meta.modified().ok(), meta.len()));
        Self { path, seen }
    }

    pub(crate) fn is_current(&self) -> bool {
        Self::of(self.path.clone()) == *self
    }
}

/// Reads shared modules and remembers which files they came from.
struct StampedModules<'a> {
    dir: Option<&'a SharedModuleDir>,
    files: RefCell<Vec<FileStamp>>,
}

impl ModuleProvider for StampedModules<'_> {
    fn read_module(&self, name: &str) -> Result<Option<String>, ProtocolError> {
        let Some(dir) = self.dir else {
            return Ok(None);
        };
        self.files
            .borrow_mut()
            .push(FileStamp::of(dir.path().join(format!("{name}.mr"))));
        dir.read_module(name)
    }
}

/// `shared.<name>` modules `source` imports directly, for plugins that failed to resolve.
pub(crate) fn direct_shared_modules(source: &str) -> Vec<String> {
    let names: BTreeSet<String> = shared_imports(source)
        .into_iter()
        .map(|name| format!("{SHARED_NAMESPACE}.{name}"))
        .collect();
    names.into_iter().collect()
}

/// Whether `name` is a key binding listed in `free_keys` (did nothing before). Non-key
/// reaches in `free_keys` never count as free.
pub(crate) fn is_free_key(name: &str, free_keys: &BTreeSet<String>) -> bool {
    free_keys.contains(name)
        && capability_of(name).is_some_and(|cap| cap.kind == CapabilityKind::BindKeys)
}

/// What `capabilities` reaches beyond the session's grant, the person's approvals, and
/// `free_keys` (unbound keys that need no question).
pub(crate) fn live_asks(
    scope: LiveScope,
    granted: &BTreeSet<String>,
    free_keys: &BTreeSet<String>,
    capabilities: &CapabilitySummary,
) -> CapabilitySummary {
    CapabilitySummary::from_reaches(capabilities.externs.iter().filter(|name| {
        !granted.contains(*name)
            && !is_free_key(name, free_keys)
            && capability_of(name).is_none_or(|cap| scope.rule(cap.kind) == LiveRule::Ask)
    }))
}

/// Refuses what module `name` shows and knows to a session that may not do `unseen` itself.
pub(crate) fn not_for_session(name: &str, unseen: &CapabilitySummary) -> LiveError {
    let message = format!(
        "What `{name}` shows, stores and reports is not for you yet, because it needs or needed a \
         permission this session does not have. {}. You can read its source. To see more, ask \
         the person for that permission first: put a version that uses it, and wait for their \
         yes. Or make a new module under another name.",
        unseen.describe().join("; ")
    );
    LiveError::new(LiveErrorCode::Refused, message)
}

/// Failure of one step, before the job's identity is attached.
struct Failure {
    stage: Stage,
    code: LiveErrorCode,
    message: String,
    diagnostics: Vec<LiveDiagnostic>,
    sha256: String,
    shared_modules: Vec<String>,
    compiled: Option<Compiled>,
    runs: Vec<LoggedRun>,
}

impl Failure {
    fn new(stage: Stage, code: LiveErrorCode, message: impl Into<String>) -> Self {
        Self {
            stage,
            code,
            message: message.into(),
            diagnostics: Vec::new(),
            sha256: String::new(),
            shared_modules: Vec::new(),
            compiled: None,
            runs: Vec::new(),
        }
    }

    fn of_source(mut self, sha256: &str, shared_modules: Vec<String>) -> Self {
        sha256.clone_into(&mut self.sha256);
        self.shared_modules = shared_modules;
        self
    }

    fn of_compiled(mut self, compiled: &Compiled) -> Self {
        self.sha256.clone_from(&compiled.sha256);
        self.shared_modules.clone_from(&compiled.shared_modules);
        self.compiled = Some(compiled.clone());
        self
    }
}

/// Compile the job's source, run its tests (live modules), check what it reaches, then run
/// `init` or `migrate` and the first `view`. Writes are refused throughout.
///
/// Call it from a worker. It never panics: a toolchain panic becomes an error.
pub fn prepare(job: PrepareJob) -> Result<Prepared, Box<PrepareError>> {
    let (name, kind, basis) = (job.name.clone(), job.kind.clone(), job.basis);
    // A compiler bug must not take the worker, or the editor, down.
    catch_unwind(AssertUnwindSafe(|| run_job(job)))
        .unwrap_or_else(|_| {
            Err(Box::new(Failure::new(
                Stage::Compile,
                LiveErrorCode::Compile,
                "internal error: the Morrow toolchain panicked while preparing this source",
            )))
        })
        .map_err(|failure| {
            let failure = *failure;
            Box::new(PrepareError {
                name,
                kind,
                basis,
                stage: failure.stage,
                code: failure.code,
                message: failure.message,
                diagnostics: failure.diagnostics,
                sha256: failure.sha256,
                shared_modules: failure.shared_modules,
                compiled: failure.compiled,
                runs: failure.runs,
            })
        })
}

fn run_job(mut job: PrepareJob) -> Result<Prepared, Box<Failure>> {
    let kept = kept_stamp(&job)?;
    let source = std::mem::replace(&mut job.source, JobSource::Text(String::new()));
    let mut ready = match source {
        JobSource::Ready(ready) => *ready,
        source => match compile_job(&job, source)? {
            Some(ready) => ready,
            None => {
                return Ok(Prepared {
                    job,
                    ready: None,
                    started: None,
                });
            }
        },
    };
    ready.kept = kept;
    if let JobKind::Live(LiveTarget {
        place: Some(place), ..
    }) = &job.kind
    {
        popup::declare(&mut ready.compiled, place).map_err(|message| {
            let failure = Failure::new(Stage::Compile, LiveErrorCode::Invalid, message);
            Box::new(failure.of_compiled(&ready.compiled))
        })?;
    }
    if let JobKind::Live(target) = &job.kind
        && !ready
            .compiled
            .capabilities
            .externs
            .is_superset(&target.unread.externs)
    {
        let e = not_for_session(&job.name, &target.unread);
        let failure = Failure::new(Stage::Compile, e.code, e.message);
        return Err(Box::new(failure.of_compiled(&ready.compiled)));
    }
    if !may_run(&job.approval, &ready.compiled)? {
        return Ok(Prepared {
            job,
            ready: Some(ready),
            started: None,
        });
    }
    let started = start(&job, &ready.compiled)?;
    Ok(Prepared {
        job,
        ready: Some(ready),
        started: Some(started),
    })
}

/// Checks that the kept plugin a live module is about to stand in for still has its text.
fn kept_stamp(job: &PrepareJob) -> Result<Option<FileStamp>, Box<Failure>> {
    let JobKind::Live(LiveTarget {
        over: Some(kept), ..
    }) = &job.kind
    else {
        return Ok(None);
    };
    let stamp = FileStamp::of(kept.path.clone());
    if read_text(&kept.path).is_ok_and(|text| source_sha256(&text) == kept.sha256) {
        return Ok(Some(stamp));
    }
    let e = Failure::new(Stage::Read, LiveErrorCode::Refused, kept.changed());
    Err(Box::new(e))
}

/// `None` when the source is one that needs no work.
fn compile_job(job: &PrepareJob, source: JobSource) -> Result<Option<Ready>, Box<Failure>> {
    let begun = Instant::now();
    let modules = StampedModules {
        dir: job.shared.as_ref(),
        files: RefCell::default(),
    };
    let embedded = matches!(source, JobSource::Embedded(_));
    let text = match source {
        JobSource::Text(text) => text,
        JobSource::File(path) => {
            modules.files.borrow_mut().push(FileStamp::of(path.clone()));
            read_text(&path).map_err(|message| {
                Box::new(Failure::new(Stage::Read, LiveErrorCode::Invalid, message))
            })?
        }
        JobSource::Embedded(name) => builtin_plugin_source(&name)
            .ok_or_else(|| {
                Box::new(Failure::new(
                    Stage::Read,
                    LiveErrorCode::NotFound,
                    format!("no built-in plugin named `{name}`"),
                ))
            })?
            .to_owned(),
        JobSource::Ready(ready) => return Ok(Some(*ready)),
    };
    let resolved = if matches!(job.kind, JobKind::Installed { builtin: true, .. }) {
        Ok(ResolvedSource::bare(text.as_str()))
    } else {
        resolve_shared(&text, &modules)
    }
    .map_err(|error| {
        let mut failure = Failure::new(Stage::Resolve, LiveErrorCode::Compile, error.to_string())
            .of_source(&source_sha256(&text), direct_shared_modules(&text));
        if job.is_live() {
            let (report, _) = check_and_compile(&text, false, &modules);
            failure.message = compile_message(&report);
            failure.diagnostics = live_diagnostics(&report);
        }
        Box::new(failure)
    })?;
    let sha256 = resolved.sha256();
    if let JobKind::Installed { settled, .. } = &job.kind
        && settled.contains(&sha256)
    {
        return Ok(None);
    }
    let shared_modules = resolved.module_names();
    let mut diagnostics = Vec::new();
    let module = if job.is_live() {
        compile_live(&resolved, &mut diagnostics)
    } else if embedded {
        compile_builtin_plugin(&job.name, false).map_err(|e| e.to_string())
    } else {
        resolved.compile_plugin(false).map_err(|e| e.to_string())
    }
    .map_err(|message| {
        let mut failure = Failure::new(Stage::Compile, LiveErrorCode::Compile, message)
            .of_source(&sha256, shared_modules.clone());
        failure.diagnostics = std::mem::take(&mut diagnostics);
        Box::new(failure)
    })?;
    let compiled = Compiled {
        capabilities: CapabilitySummary::for_module(&module, PLUGIN_EXPORTS),
        module,
        sha256,
        shared_modules,
    };
    if !compiled.capabilities.unknown.is_empty() {
        let names: Vec<&str> = compiled
            .capabilities
            .unknown
            .iter()
            .map(String::as_str)
            .collect();
        let message = format!("plugin calls unknown host functions: {}", names.join(", "));
        return Err(Box::new(
            Failure::new(Stage::Compile, LiveErrorCode::Compile, message).of_compiled(&compiled),
        ));
    }
    if let Err(message) = popup::check_export(&compiled.module.program) {
        return Err(Box::new(
            Failure::new(Stage::Compile, LiveErrorCode::Compile, message).of_compiled(&compiled),
        ));
    }
    Ok(Some(Ready {
        compiled,
        files: modules.files.into_inner(),
        kept: None,
        diagnostics,
        compile_us: micros(begun),
    }))
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Compile with warnings and test results a client can act on.
fn compile_live(
    resolved: &ResolvedSource,
    diagnostics: &mut Vec<LiveDiagnostic>,
) -> Result<CompiledModule, String> {
    // The modules already read: another read could see other text than the hash covers.
    let modules = InMemoryModules(resolved.modules.clone());
    let (report, compiled) = check_and_compile(&resolved.root, true, &modules);
    *diagnostics = live_diagnostics(&report);
    if !report.ok {
        return Err(compile_message(&report));
    }
    match compiled {
        // Without `test` blocks this is the program a normal compile produces.
        Some((program, sources)) if program.tests.is_empty() => Ok(CompiledModule {
            extensions: zeile_protocol::sources::plugin_extensions(&program)
                .map_err(|e| e.to_string())?,
            program,
            sources,
        }),
        _ => resolved.compile_plugin(false).map_err(|e| e.to_string()),
    }
}

fn compile_message(report: &AuthoringReport) -> String {
    let failed = |kind| report.messages.iter().find(|m| m.kind == kind);
    match (failed(MessageKind::Error), failed(MessageKind::TestFailed)) {
        (Some(error), _) => format!(
            "The source did not compile, so nothing changed. Fix this and send it again: {}",
            error.text
        ),
        (None, Some(test)) => format!(
            "A test failed, so nothing changed. Fix the module or its test and send it again: {}",
            test.text
        ),
        (None, None) => report.summary.clone(),
    }
}

fn live_diagnostics(report: &AuthoringReport) -> Vec<LiveDiagnostic> {
    let one_based = |n: Option<usize>| {
        n.map_or(0, |n| {
            u32::try_from(n).unwrap_or(u32::MAX).saturating_add(1)
        })
    };
    let severity = |kind| match kind {
        MessageKind::Error => Some("error"),
        MessageKind::TestFailed => Some("test_failed"),
        MessageKind::Warning => Some("warning"),
        MessageKind::TestPassed => Some("test_passed"),
        MessageKind::Note => None,
    };
    let mut messages: Vec<_> = report
        .messages
        .iter()
        .filter_map(|message| Some((severity(message.kind)?, message)))
        .collect();
    // What failed must survive the cut.
    messages.sort_by_key(|(_, message)| !message.error);
    messages
        .into_iter()
        .take(MAX_DIAGNOSTICS)
        .map(|(severity, message)| LiveDiagnostic {
            severity: severity.to_owned(),
            message: clip(&message.text, MAX_MESSAGE_BYTES),
            line: one_based(message.line),
            column: one_based(message.column),
        })
        .collect()
}

/// Whether the compiled source may run now. Refused capabilities are an error.
fn may_run(approval: &Approval, compiled: &Compiled) -> Result<bool, Box<Failure>> {
    let caps = &compiled.capabilities;
    match approval {
        Approval::Person => Ok(true),
        Approval::Lockfile(entry) => {
            Ok(CapabilityLockfile::check_entry(entry.as_ref(), caps).is_approved())
        }
        Approval::Live {
            scope,
            granted,
            free_keys,
        } => {
            if let Some(message) = live_refusal(*scope, caps) {
                return Err(Box::new(
                    Failure::new(Stage::Compile, LiveErrorCode::Refused, message)
                        .of_compiled(compiled),
                ));
            }
            Ok(live_asks(*scope, granted, free_keys, caps)
                .externs
                .is_empty())
        }
    }
}

/// Why `caps` can never run in a live session, if it reaches something no session gets.
pub(crate) fn live_refusal(scope: LiveScope, caps: &CapabilitySummary) -> Option<String> {
    let refused = scope.review(caps).refused;
    if refused.is_empty() {
        return None;
    }
    let calls: Vec<&str> = caps
        .externs
        .iter()
        .map(String::as_str)
        .filter(|name| capability_of(name).is_some_and(|cap| refused.contains(&cap.kind)))
        .collect();
    Some(format!(
        "Live modules can never control agents or manage plugins. Remove the calls to {}.",
        calls.join(", ")
    ))
}

fn micros(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn start(job: &PrepareJob, compiled: &Compiled) -> Result<Started, Box<Failure>> {
    let mut started = Started {
        session: ExecutionSession::default(),
        state: StateEnvelope::default(),
        view: None,
        outline: String::new(),
        runs: Vec::new(),
        view_us: 0,
        fuel: 0,
    };
    let result = start_with(job, compiled, &mut started);
    match result {
        Ok(()) => Ok(started),
        Err(message) => {
            let mut failure =
                Failure::new(Stage::Run, LiveErrorCode::Runtime, message).of_compiled(compiled);
            failure.runs = started.runs;
            Err(Box::new(failure))
        }
    }
}

fn start_with(job: &PrepareJob, compiled: &Compiled, out: &mut Started) -> Result<(), String> {
    let nothing = HostSnapshot::default();
    let migrates = compiled.module.program.find_export("migrate").is_some();
    out.state = match &job.start {
        Start::Init => run(
            job,
            compiled,
            out,
            "init",
            None,
            &nothing,
            true,
            decode_state,
        )?,
        Start::Carry { state, sha256 } if migrates && *sha256 != compiled.sha256 => run(
            job,
            compiled,
            out,
            "migrate",
            Some(state),
            &nothing,
            true,
            decode_state,
        )?,
        Start::Carry { state, .. } => state.clone(),
    };
    if let Some(snapshot) = &job.snapshot {
        let begun = Instant::now();
        let state = out.state.clone();
        let view = run(
            job,
            compiled,
            out,
            "view",
            Some(&state),
            snapshot,
            job.record_all_runs,
            |value| decode_view(value).map_err(|e| e.to_string()),
        )?;
        out.view_us = micros(begun);
        if job.is_live() {
            out.outline = outline_view(&view);
        }
        out.view = Some(view);
    }
    Ok(())
}

fn decode_state(value: &morrow::HostValue) -> Result<StateEnvelope, String> {
    StateEnvelope::from_host_value(value).map_err(|e| e.to_string())
}

/// Run one export without write access, keep its record, and decode its value.
#[allow(clippy::too_many_arguments)]
fn run<T>(
    job: &PrepareJob,
    compiled: &Compiled,
    out: &mut Started,
    export: &str,
    state: Option<&StateEnvelope>,
    snapshot: &HostSnapshot,
    record_success: bool,
    decode: impl FnOnce(&morrow::HostValue) -> Result<T, String>,
) -> Result<T, String> {
    let args: Vec<_> = state.iter().map(|state| state.to_host_value()).collect();
    let (output, mut logged) = out.session.run_logged(
        &job.name,
        &compiled.module,
        export,
        &args,
        snapshot,
        &job.policy,
        &job.limits,
        WriteAccess::Denied,
        record_success,
    );
    out.fuel = out.fuel.saturating_add(output.telemetry.fuel_used);
    let decoded = output
        .result
        .map_err(|e| e.rendered)
        .and_then(|value| decode(&value).map_err(|e| format!("{export}: {e}")));
    if let Err(message) = &decoded {
        logged.fail(message);
    }
    out.runs.push(logged);
    decoded
}
