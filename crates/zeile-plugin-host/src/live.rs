//! Live modules: plugins a person or a coding agent creates and changes while the editor
//! runs.
//!
//! A live module is an ordinary plugin with another [`PluginOrigin`]. It compiles, starts,
//! runs and renders through the same code; only three things differ:
//!
//! - **Approval.** The session's [`LiveScope`] decides. What the scope does not cover waits
//!   in the usual prompt, and the answer is remembered here, for this module, until it is
//!   removed. The capability lockfile is neither read nor written.
//! - **History.** Every replaced generation is kept with its state and place
//!   ([`MAX_LIVE_HISTORY`]), so undo and automatic rollback restore all three without
//!   compiling or running anything.
//! - **Ownership.** Only the session that made a module may change it. The person in front
//!   of the window, `None` where a session is expected, may undo or remove any of them.
//!   Never pass `None` on behalf of a request. The person can also write a generation. Its
//!   session has to read that one before it may build on it, and cannot take it away.
//!
//! # One change
//!
//! ```
//! use zeile_plugin_host::{HostSnapshot, LiveCommit, PluginSupervisor, prepare};
//! use zeile_protocol::live::{LivePlace, LiveScope};
//!
//! # let source = zeile_protocol::builtin_plugin_source("outline").unwrap().to_owned();
//! let mut plugins = PluginSupervisor::default();
//! let snapshot = HostSnapshot::default();
//! let mut job = plugins
//!     .live_job("claude", "outline", source, None, false, LiveScope::Interface, snapshot)
//!     .unwrap();
//! let module = loop {
//!     // On a worker thread, with an 8 MiB stack.
//!     let prepared = prepare(job).unwrap();
//!     // Back on the UI thread.
//!     let place = Some(LivePlace::Right);
//!     match plugins.commit_live(prepared, place, "An outline".into()).unwrap() {
//!         LiveCommit::Done(module) => break module,
//!         LiveCommit::Again(next) => job = *next,
//!     }
//! };
//! assert_eq!((module.name.as_str(), module.generation), ("live_outline", 1));
//! ```

use std::collections::{BTreeSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

use morrow::export_reaches;
use zeile_protocol::live::{
    LiveError, LiveErrorCode, LiveHealth, LiveModule, LiveModuleSummary, LivePlace, LiveRule,
    LiveScope, MAX_LIVE_HISTORY, MAX_LIVE_MODULES, MAX_LIVE_SOURCE_BYTES, live_plugin_name,
};
use zeile_protocol::{
    Action, CapabilityKind, CapabilitySummary, CompiledModule, Extensions, HostCodec,
    InMemoryModules, POPUP_SURFACES, PluginView, REPLACEABLE_SURFACES, StateEnvelope,
    capability_of, imported_modules,
};

use crate::bridge::{
    HostDataProvider, HostSnapshot, PluginBrokerPolicy, PolicyViolation, WriteAccess,
};
use crate::kept::KeptFile;
use crate::outline::{clip, outline_view};
use crate::playground::{
    EXPORT, MAX_PLAYGROUND_EXPRESSION_BYTES, compile_expression, first_line, playground_limits,
};
use crate::popup;
use crate::prepare::{
    Approval, Basis, Compiled, JobKind, JobSource, LiveTarget, PrepareError, PrepareJob, Prepared,
    Ready, Start, compiled_shared_modules, is_free_key, live_asks, not_for_session, reported_state,
    root_source,
};
use crate::runner::{ExecutionSession, PluginLimits, run_export};
use crate::supervisor::{
    ApprovalRequest, LoadedPlugin, PendingChange, PluginOrigin, PluginStatus, PluginSupervisor,
    log_prepared_runs,
};

/// This many failed runs of one generation within [`ROLLBACK_WINDOW`] take it back.
pub const ROLLBACK_FAILURES: usize = 3;
pub const ROLLBACK_WINDOW: Duration = Duration::from_secs(5);

/// Longest failure text kept in a module's health and sent to clients.
const MAX_REASON_BYTES: usize = 2 * 1024;

/// Who wrote a generation. It goes wherever the generation goes: from waiting to running,
/// into the history and back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Writer {
    Session,
    /// The person, and whether the session has read it since.
    Person {
        read: bool,
    },
}

impl Writer {
    const fn is_person(self) -> bool {
        matches!(self, Self::Person { .. })
    }
}

/// What the host keeps for a live module besides the plugin itself.
#[derive(Debug, Clone)]
pub struct LiveOrigin {
    /// The session that made the module.
    pub session: String,
    pub scope: LiveScope,
    pub place: LivePlace,
    /// One line about the running generation, for the timeline.
    pub note: String,
    /// The change to the running generation began at `init` and not at the state before.
    pub from_init: bool,
    health: LiveHealth,
    /// The installed plugin this module stands in for; see [`crate::kept`].
    pub(crate) over: Option<KeptFile>,
    /// Externs the person approved for this module, for as long as it exists.
    pub(crate) granted: BTreeSet<String>,
    /// Key reaches that had no binding before and therefore needed no question.
    pub(crate) free_keys: BTreeSet<String>,
    /// What the running version reaches beyond `scope` and `granted`. It is held back, and
    /// asks like a new one, until this is empty. See [`LoadedPlugin::weigh`].
    lacks: CapabilitySummary,
    /// Every extern the state and the saved data may come from. It only grows.
    pub knows: BTreeSet<String>,
    /// Replaced generations, oldest first.
    history: VecDeque<Generation>,
    /// Older generations were dropped, so the history no longer reaches the creation.
    history_cut: bool,
    last_generation: u64,
    /// Order of the running generation among all live changes.
    change: u64,
    writer: Writer,
    failures: VecDeque<Instant>,
    /// Rollbacks the app has not been told about yet.
    rollbacks: Vec<LiveRollback>,
}

/// A generation Zeile took back on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRollback {
    /// The plugin name of the module.
    pub name: String,
    /// The generation that failed.
    pub failed: u64,
    /// The generation that took over, by the number it had back then. `None` when there was
    /// none and the module is down.
    pub restored: Option<u64>,
    /// The number the module runs under now.
    pub generation: u64,
    /// Whether it ran at all. A change the person approved may fail to start.
    pub started: bool,
    pub reason: String,
}

/// What a tested press did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LivePress {
    /// What a real press would have done besides, in plain words. None of it happened.
    pub effects: Vec<String>,
    /// The view and the state the press led to, when there are such effects. The module is
    /// back to what it had before, because its new state would tell of things that never
    /// happened, such as a timer that runs.
    pub taken_back: Option<(String, String)>,
}

/// A replaced generation, as undo restores it.
#[derive(Debug, Clone)]
struct Generation {
    number: u64,
    compiled: Compiled,
    state: StateEnvelope,
    view: Option<PluginView>,
    place: LivePlace,
    note: String,
    change: u64,
    writer: Writer,
    free_keys: BTreeSet<String>,
}

/// The part of a waiting change that is not its code.
#[derive(Debug, Clone)]
pub(crate) struct PendingLive {
    generation: u64,
    scope: LiveScope,
    place: LivePlace,
    note: String,
    reset: bool,
    change: u64,
    writer: Writer,
    free_keys: BTreeSet<String>,
}

impl LiveOrigin {
    fn new(session: &str, scope: LiveScope, place: LivePlace, change: u64) -> Self {
        Self {
            session: session.to_owned(),
            scope,
            place,
            note: String::new(),
            from_init: true,
            health: LiveHealth::Running,
            over: None,
            granted: BTreeSet::new(),
            free_keys: BTreeSet::new(),
            lacks: CapabilitySummary::default(),
            knows: BTreeSet::new(),
            history: VecDeque::new(),
            history_cut: false,
            last_generation: 0,
            change,
            writer: Writer::Session,
            failures: VecDeque::new(),
            rollbacks: Vec::new(),
        }
    }

    /// The kept plugin this module stands in for, if there is one.
    pub fn stands_in_for(&self) -> Option<&str> {
        self.over.as_ref().map(|over| over.plugin.name.as_str())
    }

    /// What the person allowed this module beyond its scope.
    pub fn granted(&self) -> CapabilitySummary {
        CapabilitySummary::from_reaches(&self.granted)
    }

    /// Earlier generations undo can go back to.
    pub fn undo_depth(&self) -> usize {
        self.history.len()
    }

    /// Numbers are never reused, so a client cannot mistake one version for another.
    const fn next_generation(&mut self) -> u64 {
        self.last_generation += 1;
        self.last_generation
    }

    pub(crate) fn granted_capabilities(&self, reached: &CapabilitySummary) -> Vec<String> {
        let covered = reached.externs.iter().filter(|name| {
            is_free_key(name, &self.free_keys)
                || capability_of(name).is_some_and(|c| self.scope.rule(c.kind) == LiveRule::Allowed)
        });
        let all: BTreeSet<&String> = covered.chain(&self.granted).collect();
        all.into_iter().cloned().collect()
    }
}

impl LoadedPlugin {
    /// The newest generation, running or waiting: what a client's next change is based on.
    fn head(&self) -> u64 {
        self.pending
            .as_ref()
            .and_then(|p| p.live.as_ref())
            .map_or(self.generation, |live| live.generation)
    }

    /// The generation [`PluginSupervisor::live_source`] tells. `None` when there is no
    /// source: this is no live module, or it is down.
    pub fn live_head(&self) -> Option<u64> {
        self.head_writer().map(|_| self.head())
    }

    /// Who wrote the newest generation, running or waiting, if there is one.
    fn head_writer(&self) -> Option<Writer> {
        match &self.pending {
            Some(pending) => pending.live.as_ref().map(|live| live.writer),
            None => self.running_writer(),
        }
    }

    fn running_writer(&self) -> Option<Writer> {
        self.module.as_ref()?;
        self.live().map(|live| live.writer)
    }

    /// Whether the person wrote the newest generation, running or waiting.
    pub fn person_wrote_head(&self) -> bool {
        self.head_writer().is_some_and(Writer::is_person)
    }

    /// Whether the person wrote the running generation.
    pub fn person_wrote_running(&self) -> bool {
        self.running_writer().is_some_and(Writer::is_person)
    }

    /// Refuses a change that was not written against the newest generation.
    fn stale(&self) -> LiveError {
        let (name, current) = (&self.name, self.head());
        let (by, keep) = if self.person_wrote_head() {
            (", which the person wrote", "keep what they changed, ")
        } else {
            ("", "")
        };
        LiveError {
            current: Some(current),
            ..error(
                LiveErrorCode::Stale,
                format!(
                    "`{name}` is at generation {current}{by}. Read its source, {keep}apply your \
                     change to that, and send it with \"base\": {current}."
                ),
            )
        }
    }

    /// Refuses a session that would take a generation of the person away.
    fn keep_from_session(&self) -> LiveError {
        error(
            LiveErrorCode::Denied,
            format!(
                "The person edited `{}` themselves, so only they can take that back: with Undo \
                 in the bar at the bottom. To change it, read its source and build on that.",
                self.name
            ),
        )
    }

    /// The oldest generation of a live module that is left, running or in its history, once
    /// older ones were dropped. `None` while undo still reaches the creation.
    pub fn history_start(&self) -> Option<u64> {
        let live = self.live().filter(|live| live.history_cut)?;
        let oldest = live.history.front();
        Some(oldest.map_or(self.generation, |g| g.number))
    }

    /// Whether version `generation` of a live module runs or ran, and undo can still reach it.
    pub fn has_run(&self, generation: u64) -> bool {
        let runs = self.module.is_some() && self.generation == generation;
        let mut earlier = self.live().into_iter().flat_map(|live| &live.history);
        runs || earlier.any(|g| g.number == generation)
    }

    /// How a live module is doing.
    pub fn live_health(&self) -> LiveHealth {
        let Some(live) = self.live() else {
            return LiveHealth::default();
        };
        match self.waiting() {
            Some((asks, _)) => LiveHealth::NeedsApproval {
                permissions: if asks.externs.is_empty() {
                    Vec::new()
                } else {
                    asks.describe()
                },
                previous: (self.module.is_some() && !self.is_held()).then_some(self.generation),
            },
            None if self.is_held() => LiveHealth::NeedsApproval {
                permissions: live.lacks.describe(),
                previous: None,
            },
            None => live.health.clone(),
        }
    }

    /// Whether the running version of a live module may do more than its session by now, so
    /// that it stopped until the person answers.
    pub fn is_held(&self) -> bool {
        self.live()
            .is_some_and(|live| !live.lacks.externs.is_empty())
    }

    /// Compare the running version with what the session and the person allow. Call it after
    /// anything that changes one of them.
    fn weigh(&mut self) {
        let running = self.module.is_some().then(|| self.capabilities.clone());
        if let Some(live) = self.live_mut() {
            let running = running.unwrap_or_default();
            live.lacks = live_asks(live.scope, &live.granted, &live.free_keys, &running);
            live.knows.extend(running.externs);
        }
    }

    /// What the state and the saved data may come from and the session may not read. Editing
    /// text is not reading: such a call only answers whether it worked. Neither is drawing a
    /// popup, which leaves nothing behind.
    fn unread(&self) -> CapabilitySummary {
        let Some(live) = self.live() else {
            return CapabilitySummary::default();
        };
        let edits = |name: &String| {
            capability_of(name).is_some_and(|c| {
                matches!(
                    c.kind,
                    CapabilityKind::EditBuffer | CapabilityKind::ReplaceInputChrome
                )
            })
        };
        let read = live.knows.iter().filter(|name| !edits(name));
        live_asks(
            live.scope,
            &live.granted,
            &live.free_keys,
            &CapabilitySummary::from_reaches(read),
        )
    }

    /// Why the session may not see what the module shows, stores or reports now: it could
    /// not do itself what the running version does, or read what an earlier one read.
    fn open_to_session(&self) -> Result<(), LiveError> {
        let mut unseen = self.unread().externs;
        unseen.extend(
            self.live()
                .into_iter()
                .flat_map(|l| l.lacks.externs.clone()),
        );
        if unseen.is_empty() {
            return Ok(());
        }
        let unseen = CapabilitySummary::from_reaches(&unseen);
        Err(not_for_session(&self.name, &unseen))
    }

    /// The waiting change and what the person has not approved of it yet.
    fn waiting(&self) -> Option<(CapabilitySummary, &Compiled)> {
        let pending = self.pending.as_ref()?;
        let waiting = pending.live.as_ref()?;
        let asks = live_asks(
            waiting.scope,
            &self.live()?.granted,
            &waiting.free_keys,
            &pending.compiled.capabilities,
        );
        Some((asks, &pending.compiled))
    }

    pub(crate) fn live_approval(&self) -> Option<ApprovalRequest> {
        let (asks, sha256, capabilities, shared_modules) = match self.waiting() {
            Some((asks, new)) => (asks, &new.sha256, &new.capabilities, &new.shared_modules),
            None => (
                self.live()?.lacks.clone(),
                &self.sha256,
                &self.capabilities,
                &self.shared_modules,
            ),
        };
        (!asks.externs.is_empty()).then(|| ApprovalRequest {
            generation: self.head(),
            ..ApprovalRequest::new(
                &self.name,
                sha256,
                capabilities,
                asks,
                self.module.is_some() && !self.is_held(),
                shared_modules,
            )
        })
    }

    /// Move the running generation into the history. The caller puts another one in its
    /// place: moving keeps the program's text from being copied on the UI thread.
    fn archive(&mut self) {
        let Some(compiled) = self.take_compiled() else {
            return;
        };
        let (number, state, view) = (self.generation, self.state.clone(), self.view.take());
        let Some(live) = self.live_mut() else {
            return;
        };
        if live.history.len() >= MAX_LIVE_HISTORY {
            live.history.pop_front();
            live.history_cut = true;
        }
        live.history.push_back(Generation {
            number,
            compiled,
            state,
            view,
            place: live.place.clone(),
            note: live.note.clone(),
            change: live.change,
            writer: live.writer,
            free_keys: live.free_keys.clone(),
        });
    }

    /// Go back one generation: source, state and place together, under a new number. Runs
    /// nothing, `migrate` least of all: the state belongs to exactly this source. Returns
    /// the number the generation had before.
    fn step_back(&mut self) -> Option<u64> {
        let live = self.live_mut()?;
        let previous = live.history.pop_back()?;
        live.place = previous.place;
        live.note = previous.note;
        live.change = previous.change;
        live.writer = previous.writer;
        live.free_keys = previous.free_keys;
        live.failures.clear();
        let number = live.next_generation();
        // A change waiting for approval stays in front of the person.
        let waiting = self.pending.take();
        let status = self.status.clone();
        let had_view = previous.view.is_some();
        self.adopt(
            previous.compiled,
            ExecutionSession::default(),
            previous.state,
            previous.view,
        );
        if !had_view {
            self.view = None;
        }
        // The view is the one it had back then; the editor has moved on since.
        self.view_dirty = true;
        self.generation = number;
        if waiting.is_some() {
            self.pending = waiting;
            self.status = status;
        }
        self.weigh();
        Some(previous.number)
    }

    /// Count a failed run of a live generation. At the third within five seconds the
    /// previous generation takes over, or the module goes down when there is none. Returns
    /// whether that happened.
    pub(crate) fn live_failure(&mut self, error: &str, now: Instant) -> bool {
        let Some(live) = self.live_mut() else {
            return false;
        };
        live.failures
            .retain(|at| now.saturating_duration_since(*at) < ROLLBACK_WINDOW);
        live.failures.push_back(now);
        if live.failures.len() < ROLLBACK_FAILURES {
            return false;
        }
        let failed = self.generation;
        let restored = self.step_back();
        if restored.is_none() {
            self.take_down(error);
        }
        let reason = format!("generation {failed} failed {ROLLBACK_FAILURES} times: {error}");
        self.report_rollback(failed, restored, true, &reason);
        true
    }

    /// Say why `failed` is gone: in the health for the session, and once to the app. The
    /// health may be hidden behind another change that waits for approval.
    fn report_rollback(&mut self, failed: u64, restored: Option<u64>, started: bool, reason: &str) {
        let reason = clip(reason, MAX_REASON_BYTES);
        let (name, generation) = (self.name.clone(), self.generation);
        let Some(live) = self.live_mut() else {
            return;
        };
        live.health = LiveHealth::RolledBack {
            reason: reason.clone(),
            restored,
        };
        live.rollbacks.push(LiveRollback {
            name,
            failed,
            restored,
            generation,
            started,
            reason,
        });
    }

    /// Stop a module that has nothing to go back to. It stays listed, so its session can
    /// learn why and send a fix.
    fn take_down(&mut self, error: &str) {
        self.module = None;
        self.session = ExecutionSession::default();
        self.view = None;
        self.last_error = Some(error.to_owned());
        self.basis.edits += 1;
        if self.pending.is_none() {
            self.status = PluginStatus::Error(error.to_owned());
        }
        if let Some(live) = self.live_mut() {
            live.failures.clear();
        }
        self.weigh();
    }
}

/// Result of [`PluginSupervisor::commit_live`].
#[derive(Debug)]
pub enum LiveCommit {
    /// The module runs, or waits for approval while an earlier generation keeps running;
    /// `health` says which. Ready to send to the client, except for `layout`.
    Done(Box<LiveModule>),
    /// Only the module's state moved on, because the person used it meanwhile, or a shared
    /// module file changed. Nothing happened. Prepare this job, which compiles again only
    /// for a changed file, and commit it with the same place and note.
    Again(Box<PrepareJob>),
}

/// Result of [`PluginSupervisor::undo_live`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveUndo {
    /// `name` runs what generation `from` was, now numbered `generation`. The two are equal
    /// when undo only dropped a change that was waiting for approval.
    Restored {
        name: String,
        generation: u64,
        from: u64,
    },
    /// The undone change had created the module, so it is gone.
    Removed { name: String },
}

/// An expression to evaluate against the editor on a worker. See [`eval_live`].
#[derive(Debug, Clone)]
pub struct EvalJob {
    expression: String,
    source: String,
    shared: InMemoryModules,
    state: Option<StateEnvelope>,
    scope: LiveScope,
    granted: BTreeSet<String>,
    snapshot: HostSnapshot,
    policy: PluginBrokerPolicy,
}

fn error(code: LiveErrorCode, message: impl Into<String>) -> LiveError {
    LiveError::new(code, message)
}

fn plugin_name(name: &str) -> Result<String, LiveError> {
    live_plugin_name(name).ok_or_else(|| {
        error(
            LiveErrorCode::Invalid,
            "Module names use lowercase letters, digits and `_`, at most 40 of them.",
        )
    })
}

fn check_place(place: &LivePlace) -> Result<(), LiveError> {
    let known = [REPLACEABLE_SURFACES, POPUP_SURFACES].concat();
    match place {
        LivePlace::Replace(surface) if !known.contains(&surface.as_str()) => Err(error(
            LiveErrorCode::NotFound,
            format!(
                "`{}` is not a part of the window a module can replace; use one of: {}",
                clip(surface, 80).escape_debug(),
                known.join(", ")
            ),
        )),
        _ => Ok(()),
    }
}

fn check_size(source: &str) -> Result<(), LiveError> {
    if source.len() > MAX_LIVE_SOURCE_BYTES {
        return Err(error(
            LiveErrorCode::Invalid,
            format!(
                "The source is {} bytes; a live module may have {MAX_LIVE_SOURCE_BYTES}.",
                source.len()
            ),
        ));
    }
    Ok(())
}

impl PluginSupervisor {
    /// Why there is no live module `name`.
    pub fn no_live_module(&self, name: &str) -> LiveError {
        let message = match self.kept_behind(name) {
            Some(kept) => format!(
                "`{}` is a plugin the person kept, and no change of it runs. Read its source and \
                 put your change.",
                kept.name
            ),
            None => "There is no live module with that name.".to_owned(),
        };
        error(LiveErrorCode::NotFound, message)
    }

    /// The live module `name` (with or without the `live_` prefix) if `session` may change
    /// it. `None` is the person in front of the window.
    fn owned_live(&self, session: Option<&str>, name: &str) -> Result<&LoadedPlugin, LiveError> {
        let name = plugin_name(name)?;
        let plugin = self
            .plugins
            .get(&name)
            .filter(|p| p.live().is_some())
            .ok_or_else(|| self.no_live_module(&name))?;
        let owner = plugin.live().map(|live| live.session.as_str());
        if session.is_some() && session != owner {
            return Err(error(
                LiveErrorCode::Denied,
                format!("`{name}` belongs to another session. Create your own under a new name."),
            ));
        }
        Ok(plugin)
    }

    fn check_module_limit(&self, session: &str) -> Result<(), LiveError> {
        let count = self
            .plugins
            .values()
            .filter(|p| p.live().is_some_and(|live| live.session == session))
            .count();
        if count >= MAX_LIVE_MODULES {
            return Err(error(
                LiveErrorCode::Limit,
                format!(
                    "This session already has {MAX_LIVE_MODULES} modules. Remove one, or change \
                     an existing one."
                ),
            ));
        }
        Ok(())
    }

    /// Check a client's change and turn it into work for a worker.
    ///
    /// `base` is the generation `source` was written against, required when the module
    /// exists, or when the person kept a plugin with this name. One the person wrote counts
    /// only after [`Self::read_live_source`], and a kept one after
    /// [`Self::read_kept_source`]. With `reset` the module starts from `init` instead of its
    /// current state.
    /// `snapshot` is what the first view reads. Run the job with [`crate::prepare()`], then
    /// commit it with [`Self::commit_live`], or for a dry run answer with
    /// [`Prepared::dry_run_report`] and drop it.
    #[allow(clippy::too_many_arguments)]
    pub fn live_job(
        &self,
        session: &str,
        name: &str,
        source: String,
        base: Option<u64>,
        reset: bool,
        scope: LiveScope,
        snapshot: HostSnapshot,
    ) -> Result<PrepareJob, LiveError> {
        let name = plugin_name(name)?;
        check_size(&source)?;
        let (mut over, mut read_more) = (None, CapabilitySummary::default());
        match self.plugins.get(&name) {
            None if let Some(kept) = self.kept_behind(&name) => {
                over = Some(self.check_kept_base(session, kept, base)?);
                self.check_module_limit(session)?;
            }
            None if base.is_some() => {
                return Err(error(
                    LiveErrorCode::NotFound,
                    format!("`{name}` is not running any more. Leave out `base` to create it."),
                ));
            }
            None => self.check_module_limit(session)?,
            Some(plugin) => {
                if plugin.live().is_none() {
                    return Err(name_taken(&name));
                }
                self.owned_live(Some(session), &name)?;
                let unread = plugin.head_writer() == Some(Writer::Person { read: false });
                if base != Some(plugin.head()) || unread {
                    return Err(plugin.stale());
                }
                read_more = plugin.unread();
            }
        }
        let target = LiveTarget {
            session: session.to_owned(),
            scope,
            base,
            approved: false,
            by_person: false,
            unread: read_more,
            over,
            place: None,
        };
        Ok(self.live_job_from(name, target, JobSource::Text(source), reset, snapshot))
    }

    /// The person's own version of live module `name`, written against generation `base`.
    ///
    /// The module stays with its session and may do what `scope`, the one the session has
    /// now, and earlier approvals allow; anything more waits for approval like an agent's
    /// change. Only the person's own hands may lead here, never a request.
    pub fn live_edit_job(
        &self,
        name: &str,
        source: String,
        base: u64,
        scope: LiveScope,
        snapshot: HostSnapshot,
    ) -> Result<PrepareJob, LiveError> {
        check_size(&source)?;
        let plugin = self.owned_live(None, name)?;
        if base != plugin.head() {
            return Err(plugin.stale());
        }
        let gone = || error(LiveErrorCode::NotFound, format!("`{name}` is gone."));
        let live = plugin.live().ok_or_else(gone)?;
        let target = LiveTarget {
            session: live.session.clone(),
            scope,
            base: Some(base),
            approved: false,
            by_person: true,
            unread: CapabilitySummary::default(),
            over: None,
            place: Some(Box::new(live.place.clone())),
        };
        let name = plugin.name.clone();
        Ok(self.live_job_from(name, target, JobSource::Text(source), false, snapshot))
    }

    fn live_job_from(
        &self,
        name: String,
        mut target: LiveTarget,
        source: JobSource,
        reset: bool,
        snapshot: HostSnapshot,
    ) -> PrepareJob {
        // A module that runs nothing yet, or any more, is about to stand in for its plugin.
        if let Some(module) = self.plugins.get(&name).filter(|p| p.module.is_none()) {
            target.over = module.live().and_then(|live| live.over.clone());
        }
        PrepareJob {
            approval: self.live_grant(&name, target.scope),
            start: self.live_start(&name, target.scope, reset),
            basis: self.live_basis(&name, &target),
            kind: JobKind::Live(target),
            source,
            shared: self.shared_modules.clone(),
            snapshot: Some(snapshot),
            policy: self.policy.clone(),
            limits: self.limits,
            record_all_runs: self.record_all_runs,
            name,
        }
    }

    /// Where the next version of live module `name` goes on from.
    fn live_start(&self, name: &str, scope: LiveScope, reset: bool) -> Start {
        let from = self.takes_over(name, scope).or(self.plugins.get(name));
        from.filter(|_| !reset)
            .map_or(Start::Init, LoadedPlugin::carry)
    }

    /// Set the key reaches (such as `"keys:g x"` from [`zeile_protocol::key_reach`]) that
    /// currently do nothing in the editor. Live modules may bind these keys without a
    /// permission prompt, while still recording them in their capabilities.
    pub fn set_live_free_keys(&mut self, keys: BTreeSet<String>) {
        self.live_free_keys = keys;
    }

    /// The key reaches currently treated as free for live modules.
    pub const fn live_free_keys(&self) -> &BTreeSet<String> {
        &self.live_free_keys
    }

    fn live_grant(&self, name: &str, scope: LiveScope) -> Approval {
        let granted = self
            .plugins
            .get(name)
            .and_then(LoadedPlugin::live)
            .map(|live| live.granted.clone())
            .unwrap_or_default();
        Approval::Live {
            scope,
            granted,
            free_keys: self.live_free_keys.clone(),
        }
    }

    /// The person approved what the waiting change of `name` reaches.
    pub(crate) fn grant_live(&mut self, name: &str) {
        let Some(plugin) = self.plugins.get_mut(name) else {
            return;
        };
        let asks = plugin.waiting().map(|(asks, _)| asks);
        if let Some(live) = plugin.live_mut() {
            let asks = asks.unwrap_or_else(|| live.lacks.clone());
            live.granted.extend(asks.externs);
        }
        plugin.weigh();
    }

    /// Somebody else goes on as `session`. They have not read what the person wrote, whoever
    /// had the session before them.
    pub fn forget_live_reads(&mut self, session: &str) {
        for plugin in self.plugins.values_mut() {
            plugin.read_by.remove(session);
            let waiting = plugin.pending.as_mut().and_then(|p| p.live.as_mut());
            let mut writers: Vec<_> = waiting.map(|w| &mut w.writer).into_iter().collect();
            if let PluginOrigin::Live(live) = &mut plugin.origin
                && live.session == session
            {
                writers.push(&mut live.writer);
                writers.extend(live.history.iter_mut().map(|g| &mut g.writer));
                for writer in writers {
                    if let Writer::Person { read } = writer {
                        *read = false;
                    }
                }
            }
        }
    }

    /// The person allowed the modules of `session` something for whoever had it before, and
    /// not for who has it now. Call [`Self::set_live_scope`] afterwards.
    pub fn forget_live_grants(&mut self, session: &str) {
        let lives = self.plugins.values_mut().filter_map(LoadedPlugin::live_mut);
        for live in lives.filter(|live| live.session == session) {
            live.granted.clear();
        }
    }

    /// `session` has `scope` from now on. What runs or waits and needs more asks the person
    /// again, and does not run until they answer. Returns the modules that stopped or go on.
    pub fn set_live_scope(&mut self, session: &str, scope: LiveScope) -> Vec<String> {
        let mut changed = Vec::new();
        for plugin in self.plugins.values_mut() {
            let held = plugin.is_held();
            let Some(live) = plugin.live_mut().filter(|live| live.session == session) else {
                continue;
            };
            live.scope = scope;
            if let Some(waiting) = plugin.pending.as_mut().and_then(|p| p.live.as_mut()) {
                // Allowing more starts nothing on its own.
                waiting.scope = waiting.scope.min(scope);
            }
            plugin.weigh();
            if plugin.is_held() != held {
                changed.push(plugin.name.clone());
            }
        }
        changed
    }

    /// The job that starts a live change the person approved with
    /// [`Self::approve_pending_checked`]. `None` while something still needs approval, and
    /// when nothing waits. Commit it with [`Self::commit_live`]; the place and note given
    /// with the change are used unless the commit names others.
    pub fn live_start_job(&self, name: &str, snapshot: HostSnapshot) -> Option<PrepareJob> {
        let plugin = self.plugins.get(name)?;
        let session = plugin.live()?.session.clone();
        let (asks, compiled) = plugin.waiting()?;
        if !asks.externs.is_empty() {
            return None;
        }
        let waiting = plugin.pending.as_ref()?.live.as_ref()?;
        let free_keys = waiting.free_keys.clone();
        let target = LiveTarget {
            session,
            scope: waiting.scope,
            base: Some(waiting.generation),
            approved: true,
            by_person: false,
            unread: CapabilitySummary::default(),
            over: None,
            place: Some(Box::new(waiting.place.clone())),
        };
        let source = JobSource::Ready(Box::new(Ready {
            compiled: compiled.clone(),
            // The person approved this text, whatever its files say now.
            files: Vec::new(),
            kept: None,
            diagnostics: Vec::new(),
            compile_us: 0,
        }));
        Some(
            self.live_job_from(name.to_owned(), target, source, waiting.reset, snapshot)
                .with_free_keys(free_keys),
        )
    }

    /// Put a prepared live change into service.
    ///
    /// Compiles and runs nothing: it checks that the module is still the one the change was
    /// written against, then swaps. `place: None` keeps the current place. An error means
    /// nothing changed, and [`LiveCommit::Again`] means it needs one more round.
    pub fn commit_live(
        &mut self,
        mut prepared: Prepared,
        place: Option<LivePlace>,
        note: String,
    ) -> Result<LiveCommit, LiveError> {
        let begun = Instant::now();
        let JobKind::Live(target) = prepared.job.kind.clone() else {
            return Err(error(
                LiveErrorCode::Invalid,
                "This is an installed plugin; use commit_reload.",
            ));
        };
        if let Some(place) = &place {
            check_place(place)?;
        }
        let name = prepared.job.name.clone();
        let Some(ready) = &prepared.ready else {
            return Err(error(LiveErrorCode::Invalid, "Nothing was prepared."));
        };
        let files_changed = !ready.files.iter().all(|file| file.is_current());
        let kept_moved = ready.kept.as_ref().is_some_and(|file| !file.is_current());
        let resets = matches!(prepared.job.start, Start::Init);

        if let Some(file) = &target.over
            && !self.still_kept(file)
        {
            let e = error(LiveErrorCode::Refused, file.changed());
            if target.approved {
                self.approved_start_failed(&name, &e.message);
            }
            return Err(e);
        }

        // Is this still the module the change was written against?
        let mut moved = false;
        match (self.plugins.get(&name), prepared.job.basis) {
            (None, basis)
                if let Some(file) = &target.over
                    && target.base == Some(file.generation) =>
            {
                self.check_module_limit(&target.session)?;
                let current = self.live_basis(&name, &target).zip(basis);
                let (now, basis) = current.ok_or_else(|| self.no_live_module(&name))?;
                moved = moved_on(now, basis, resets);
            }
            (None, None) => self.check_module_limit(&target.session)?,
            (None, Some(_)) => {
                return Err(error(
                    LiveErrorCode::NotFound,
                    format!("`{name}` was removed while this change was being prepared."),
                ));
            }
            (Some(plugin), basis) => {
                if plugin.live().is_none() {
                    return Err(name_taken(&name));
                }
                self.owned_live(Some(&target.session), &name)?;
                let now = self.live_basis(&name, &target).unwrap_or(plugin.basis);
                match basis {
                    Some(basis)
                        if basis.instance == now.instance && target.base == Some(plugin.head()) =>
                    {
                        moved = moved_on(now, basis, resets);
                    }
                    _ => return Err(plugin.stale()),
                }
            }
        }

        // Where it goes decides whether it asks, whatever the job was told.
        let current = self.plugins.get(&name);
        let waiting = current.and_then(|p| p.pending.as_ref()?.live.as_ref());
        let goes = place
            .clone()
            .or_else(|| waiting.filter(|_| target.approved).map(|w| w.place.clone()))
            .or_else(|| Some(current?.live()?.place.clone()))
            .unwrap_or_default();
        if let Some(ready) = &mut prepared.ready {
            popup::declare(&mut ready.compiled, &goes)
                .map_err(|why| error(LiveErrorCode::Invalid, why))?;
        }
        let Some(ready) = &prepared.ready else {
            return Err(error(LiveErrorCode::Invalid, "Nothing was prepared."));
        };
        let mut approval = self.live_grant(&name, target.scope);
        let job_free_keys = match &prepared.job.approval {
            Approval::Live { free_keys, .. } => free_keys.clone(),
            _ => BTreeSet::new(),
        };
        let Approval::Live {
            granted,
            free_keys: approval_free_keys,
            ..
        } = &mut approval
        else {
            return Err(error(LiveErrorCode::Invalid, "Not a live change."));
        };
        approval_free_keys.extend(job_free_keys);
        let free_keys = approval_free_keys.clone();
        let caps = &ready.compiled.capabilities;
        let asks = live_asks(target.scope, granted, &free_keys, caps);
        let may_run = asks.externs.is_empty();
        let approved_since = may_run && prepared.started.is_none();
        if files_changed || kept_moved || moved || approved_since {
            return Ok(LiveCommit::Again(Box::new(self.live_again(
                prepared,
                approval,
                files_changed,
                resets,
            ))));
        }
        if !may_run
            && !target.by_person
            && self
                .live_denied
                .get(&target.session)
                .is_some_and(|denied| denied.contains(&ready.compiled.sha256))
        {
            return Err(error(
                LiveErrorCode::Denied,
                format!(
                    "The person said no to exactly this source. Do not send it again on your \
                     own: ask them first. Once they ask you for it in Zeile, you can send it \
                     again. Until then work without: {}",
                    asks.describe().join("; ")
                ),
            ));
        }

        // What the plugin it stands in for left it comes from what that one could read.
        let taken = self.takes_over(&name, target.scope);
        let taken = taken.and_then(|kept| self.lockfile().get(&kept.name));
        let taken = taken.map(|entry| entry.knows().externs).unwrap_or_default();

        self.live_changes += 1;
        let change = self.live_changes;
        if !self.plugins.contains_key(&name) {
            let mut origin = LiveOrigin::new(
                &target.session,
                target.scope,
                place.clone().unwrap_or_default(),
                change,
            );
            if let Some(file) = &target.over {
                origin.over = Some(file.clone());
                origin.last_generation = target.base.unwrap_or_default();
            }
            let instance = self.next_instance();
            let origin = PluginOrigin::Live(Box::new(origin));
            let mut plugin = LoadedPlugin::new(&name, origin, false, None, instance);
            plugin.generation = 0;
            self.plugins.insert(name.clone(), plugin);
        }
        let Self {
            plugins, replay, ..
        } = self;
        let writer = if target.by_person {
            Writer::Person { read: false }
        } else {
            Writer::Session
        };
        let vanished = || error(LiveErrorCode::NotFound, format!("`{name}` is gone."));
        let plugin = plugins.get_mut(&name).ok_or_else(vanished)?;
        let mut report = prepared.report(0, LiveHealth::Running, LivePlace::default(), 0);
        let (Some(ready), started) = (prepared.ready, prepared.started) else {
            return Err(vanished());
        };
        let compiled = ready.compiled;

        match started.filter(|_| may_run) {
            // The person allowed this before its session lost something. It asks again.
            None if target.approved => {}
            None => {
                let live = plugin.live_mut().ok_or_else(vanished)?;
                let generation = live.next_generation();
                let pending = PendingLive {
                    generation,
                    scope: target.scope,
                    place: place.unwrap_or_else(|| live.place.clone()),
                    note,
                    reset: resets && plugin.is_runnable(),
                    change,
                    writer,
                    free_keys: free_keys.clone(),
                };
                report.place = pending.place.clone();
                // Nothing of the new version ran, so show what keeps running.
                if plugin.open_to_session().is_ok() {
                    report.view = plugin.view.as_ref().map(outline_view).unwrap_or_default();
                    report.state = reported_state(&plugin.state);
                }
                plugin.status = PluginStatus::PendingApproval(asks);
                plugin.pending = Some(PendingChange {
                    compiled,
                    live: Some(pending),
                    offer: None,
                });
                plugin.basis.edits += 1;
                if plugin.module.is_none() {
                    plugin.generation = generation;
                }
            }
            Some(started) => {
                let running = plugin.module.is_some();
                let waiting = plugin.pending.take().and_then(|p| p.live);
                let waiting = waiting.filter(|_| target.approved);
                let live = plugin.live_mut().ok_or_else(vanished)?;
                let place = place
                    .or_else(|| waiting.as_ref().map(|w| w.place.clone()))
                    .unwrap_or_else(|| live.place.clone());
                let same = running
                    && !resets
                    && waiting.is_none()
                    && place == live.place
                    && compiled.sha256 == plugin.sha256;
                if running && !same {
                    plugin.archive();
                }
                log_prepared_runs(replay, plugin, started.runs);
                let reloads = plugin.reload_count;
                plugin.adopt(compiled, started.session, started.state, started.view);
                plugin.reload_count = reloads + usize::from(running && !same);
                let live = plugin.live_mut().ok_or_else(vanished)?;
                live.scope = target.scope;
                live.free_keys = free_keys;
                live.knows.extend(taken);
                live.health = LiveHealth::Running;
                // Sending the running source again is not a change anybody could undo. Nor
                // does it clear the failures, or a client could put off the rollback forever.
                if !same {
                    live.failures.clear();
                    live.from_init = resets;
                    live.place = place;
                    let (number, change, waiting_note, writer) = match waiting {
                        Some(w) => (w.generation, w.change, w.note, w.writer),
                        None => (live.next_generation(), change, String::new(), writer),
                    };
                    live.note = if note.is_empty() { waiting_note } else { note };
                    live.change = change;
                    live.writer = writer;
                    plugin.generation = number;
                }
                plugin.weigh();
                report.place = plugin
                    .live()
                    .map(|live| live.place.clone())
                    .unwrap_or_default();
            }
        }
        report.generation = plugin.head();
        report.health = plugin.live_health();
        report.timing.swap_us = u64::try_from(begun.elapsed().as_micros()).unwrap_or(u64::MAX);
        Ok(LiveCommit::Done(Box::new(report)))
    }

    /// The same change once more, against what the module and its files are now.
    fn live_again(
        &self,
        prepared: Prepared,
        approval: Approval,
        files_changed: bool,
        resets: bool,
    ) -> PrepareJob {
        let name = &prepared.job.name;
        let (start, basis) = match &prepared.job.kind {
            JobKind::Live(target) => (
                self.live_start(name, target.scope, resets),
                self.live_basis(name, target),
            ),
            JobKind::Installed { .. } => (Start::Init, None),
        };
        let source = prepared
            .ready
            .as_ref()
            .filter(|_| files_changed)
            .map(|ready| ready.compiled.source().to_owned());
        let mut job = prepared.into_job(start, basis, approval);
        if let Some(source) = source {
            job.source = JobSource::Text(source);
        }
        job
    }

    /// An approved change failed to start: the person is done with it, so it must not wait
    /// forever, and its session must learn why.
    pub(crate) fn live_start_failed(&mut self, failed: PrepareError) {
        if !matches!(&failed.kind, JobKind::Live(target) if target.approved) {
            return;
        }
        self.approved_start_failed(&failed.name, &failed.message);
    }

    fn approved_start_failed(&mut self, name: &str, message: &str) {
        let Some(plugin) = self.plugins.get_mut(name) else {
            return;
        };
        let running = plugin.module.is_some();
        let waiting = plugin.pending.take().and_then(|p| p.live);
        plugin.basis.edits += 1;
        if running {
            plugin.status = PluginStatus::Active;
        } else {
            plugin.take_down(message);
        }
        plugin.report_rollback(
            waiting.map_or(plugin.generation, |w| w.generation),
            running.then_some(plugin.generation),
            false,
            &format!("the approved change did not start: {message}"),
        );
    }

    /// Give `copy`, an installed plugin that just started, the state live module `name` has
    /// now. Only the very same source takes it, shared modules included, because a state
    /// means nothing to another one. The copy draws it first: when it cannot, it goes on
    /// from its own `init`. Returns whether it took the state.
    pub fn hand_over_state(&mut self, name: &str, copy: &str, snap: &dyn HostDataProvider) -> bool {
        let running = |plugin: &&LoadedPlugin| plugin.module.is_some() && plugin.pending.is_none();
        let Some(live) = self.plugins.get(name).filter(running) else {
            return false;
        };
        let (state, sha256) = (live.state.clone(), live.sha256.clone());
        let Some(plugin) = self.plugins.get_mut(copy).filter(|p| {
            p.live().is_none() && p.is_runnable() && p.pending.is_none() && p.sha256 == sha256
        }) else {
            return false;
        };
        let own = plugin.state.clone();
        plugin.set_state(state);
        plugin.view_dirty = true;
        if self.draw_view(copy, snap, false).is_ok() {
            return true;
        }
        if let Some(plugin) = self.plugins.get_mut(copy) {
            plugin.set_state(own);
        }
        false
    }

    /// Take back the latest change of `name`, or of the whole session without a name.
    ///
    /// Restores source, state and place together under a new generation number, without
    /// compiling or running anything; refresh the view afterwards. A change still waiting
    /// for approval is dropped, and undoing the change that created a module removes it.
    /// At the oldest generation still kept, undo is refused instead: the change before it
    /// did not create the module. `session: None` is the person, who may undo anybody's
    /// change. A session may not undo what the person wrote.
    pub fn undo_live(
        &mut self,
        session: Option<&str>,
        name: Option<&str>,
    ) -> Result<LiveUndo, LiveError> {
        let name = match name {
            Some(name) => self.owned_live(session, name)?.name.clone(),
            None => self.latest_live_change(session).ok_or_else(|| {
                error(
                    LiveErrorCode::NotFound,
                    "There is no live change left to undo.",
                )
            })?,
        };
        let gone = || error(LiveErrorCode::NotFound, format!("`{name}` is gone."));
        let plugin = self.plugins.get_mut(&name).ok_or_else(gone)?;
        if session.is_some() && plugin.person_wrote_head() {
            return Err(plugin.keep_from_session());
        }
        let running = plugin.module.is_some();
        if running && plugin.pending.take().is_some() {
            plugin.status = PluginStatus::Active;
            plugin.basis.edits += 1;
            let generation = plugin.generation;
            return Ok(LiveUndo::Restored {
                name,
                generation,
                from: generation,
            });
        }
        let live = plugin.live().ok_or_else(gone)?;
        if let Some(previous) = live.history.back() {
            // The scope may be narrower than when that generation ran. When the running one
            // waits for the person anyway, the one before asks them in its place.
            let caps = &previous.compiled.capabilities;
            let asks = live_asks(live.scope, &live.granted, &previous.free_keys, caps);
            let may_ask = session.is_none() && plugin.is_held();
            if !may_ask && !asks.externs.is_empty() {
                return Err(error(
                    LiveErrorCode::Denied,
                    format!(
                        "Generation {} needs more than this session may do now: {}",
                        previous.number,
                        asks.describe().join("; ")
                    ),
                ));
            }
        } else if running && live.history_cut {
            return Err(error(
                LiveErrorCode::NotFound,
                format!(
                    "`{name}` has no earlier version left: Zeile keeps the last \
                     {MAX_LIVE_HISTORY}. End or remove it to take it away."
                ),
            ));
        }
        match plugin.step_back() {
            Some(from) => {
                let generation = plugin.generation;
                if let Some(live) = plugin.live_mut() {
                    live.health = LiveHealth::Running;
                }
                Ok(LiveUndo::Restored {
                    name,
                    generation,
                    from,
                })
            }
            None => {
                self.unload(&name);
                Ok(LiveUndo::Removed { name })
            }
        }
    }

    fn latest_live_change(&self, session: Option<&str>) -> Option<String> {
        self.plugins
            .values()
            .filter_map(|plugin| {
                let live = plugin.live()?;
                let waiting = plugin.pending.as_ref().and_then(|p| p.live.as_ref());
                let change = waiting.map_or(live.change, |w| w.change);
                session
                    .is_none_or(|s| s == live.session)
                    .then_some((change, &plugin.name))
            })
            .max()
            .map(|(_, name)| name.clone())
    }

    /// Stop a live module and forget it, its state and its approvals. Returns the plugin
    /// name it ran under. `session: None` is the person. A session may not remove a module
    /// that runs what the person wrote, whatever waits in front of it.
    pub fn remove_live(&mut self, session: Option<&str>, name: &str) -> Result<String, LiveError> {
        let plugin = self.owned_live(session, name)?;
        if session.is_some() && (plugin.person_wrote_running() || plugin.person_wrote_head()) {
            return Err(plugin.keep_from_session());
        }
        let name = plugin.name.clone();
        self.unload(&name);
        Ok(name)
    }

    /// The person asked `session` for something new, so what they said no to before may be
    /// sent again. It still needs their approval.
    pub fn forgive_live_session(&mut self, session: &str) {
        self.live_denied.remove(session);
    }

    /// Remove every module of a session that ended. Returns their plugin names.
    pub fn end_live_session(&mut self, session: &str) -> Vec<String> {
        self.live_denied.remove(session);
        let names: Vec<String> = self
            .plugins
            .values()
            .filter(|p| p.live().is_some_and(|live| live.session == session))
            .map(|p| p.name.clone())
            .collect();
        for name in &names {
            self.unload(name);
        }
        names
    }

    /// Every live module of every session, in name order.
    pub fn live_modules(&self) -> Vec<LiveModuleSummary> {
        self.plugins
            .values()
            .filter_map(|plugin| {
                let live = plugin.live()?;
                Some(LiveModuleSummary {
                    name: plugin.name.clone(),
                    generation: plugin.head(),
                    health: plugin.live_health(),
                    place: live.place.clone(),
                    session: live.session.clone(),
                })
            })
            .collect()
    }

    /// Whether `session` may see what its live module `name` shows, stores and reports. Ask
    /// before each answer about more than its name, its place and its source: the module may
    /// know something from a time when the session was allowed more.
    pub fn may_see_live(&self, session: &str, name: &str) -> Result<(), LiveError> {
        self.owned_live(Some(session), name)?.open_to_session()
    }

    /// What a live module shows right now: its cached view and state. `layout`, `effects`
    /// and compile results are not known here.
    pub fn live_module(&self, name: &str) -> Option<LiveModule> {
        let plugin = self.plugins.get(&live_plugin_name(name)?)?;
        let live = plugin.live()?;
        Some(LiveModule {
            name: plugin.name.clone(),
            generation: plugin.head(),
            health: plugin.live_health(),
            place: live.place.clone(),
            view: plugin.view.as_ref().map(outline_view).unwrap_or_default(),
            state: reported_state(&plugin.state),
            ..LiveModule::default()
        })
    }

    /// The newest source of a live module, running or waiting, with its generation: the
    /// text to edit and the `base` to send it back with.
    pub fn live_source(&self, name: &str) -> Option<(u64, &str)> {
        let plugin = self.plugins.get(&live_plugin_name(name)?)?;
        plugin.live()?;
        let source = match &plugin.pending {
            Some(pending) => pending.compiled.source(),
            None => root_source(plugin.module.as_ref()?),
        };
        Some((plugin.head(), source))
    }

    /// [`Self::live_source`] for the session of the module, which may build on a version of
    /// the person from now on. Only call this to send it the text.
    pub fn read_live_source(&mut self, name: &str) -> Option<&str> {
        let plugin = self.plugins.get_mut(&live_plugin_name(name)?)?;
        let writer = match &mut plugin.pending {
            Some(pending) => pending.live.as_mut().map(|live| &mut live.writer),
            None => plugin.live_mut().map(|live| &mut live.writer),
        };
        if let Some(Writer::Person { read }) = writer {
            *read = true;
        }
        self.live_source(name).map(|(_, source)| source)
    }

    /// Modules that went back or down on their own since the last call, whatever else waits
    /// for approval. Their views and places changed; [`LoadedPlugin::live_health`] has the
    /// reason for their session.
    pub fn take_live_rollbacks(&mut self) -> Vec<LiveRollback> {
        self.plugins
            .values_mut()
            .filter_map(LoadedPlugin::live_mut)
            .flat_map(|live| std::mem::take(&mut live.rollbacks))
            .collect()
    }

    /// Press one of the session's own controls, without write access.
    ///
    /// `action` must be one the module's view, keys or commands declare. The module's own
    /// state changes; everything else a real click would do is refused and returned in
    /// plain words. The module sees those calls answer `false`, and goes back to the state
    /// it had when there were any. Refresh the view afterwards.
    pub fn send_live(
        &mut self,
        session: &str,
        name: &str,
        action: Action,
        snap: &dyn HostDataProvider,
    ) -> Result<LivePress, LiveError> {
        let plugin = self.owned_live(Some(session), name)?;
        plugin.open_to_session()?;
        let name = plugin.name.clone();
        let controls = declared_actions(plugin);
        if !controls.contains(action.name.as_str()) {
            let known: Vec<&str> = controls.into_iter().take(40).collect();
            return Err(error(
                LiveErrorCode::NotFound,
                format!(
                    "`{name}` has no control with the action `{}`. It has: {}",
                    clip(&action.name, 80).escape_debug(),
                    known.join(", ")
                ),
            ));
        }
        let before = (plugin.state.clone(), plugin.view.clone(), plugin.view_dirty);
        let failed = |message: &str| {
            Err(error(
                LiveErrorCode::Runtime,
                clip(message, MAX_REASON_BYTES),
            ))
        };
        let result = self.dispatch_hook(&name, action, snap);
        if let Some(message) = result.error {
            return failed(&message);
        }
        let effects = refused_effects(&result.rejected);
        if effects.is_empty() {
            return Ok(LivePress::default());
        }
        // The window never draws this state, so failing at it is not the module's failure.
        let view = self.draw_view(&name, snap, false).map(outline_view);
        let gone = || error(LiveErrorCode::NotFound, format!("`{name}` is gone."));
        let plugin = self.plugins.get_mut(&name).ok_or_else(gone)?;
        let state = reported_state(&plugin.state);
        plugin.set_state(before.0);
        (plugin.view, plugin.view_dirty) = (before.1, before.2);
        match view {
            Ok(view) => Ok(LivePress {
                effects,
                taken_back: Some((view, state)),
            }),
            Err(message) => failed(&message),
        }
    }

    /// Check what an expression may look at and turn it into work for [`eval_live`]. With
    /// `module`, one of the session's own, its functions are in scope and `state` is its
    /// current state.
    pub fn eval_job(
        &self,
        session: &str,
        scope: LiveScope,
        module: Option<&str>,
        expression: &str,
        snapshot: HostSnapshot,
    ) -> Result<EvalJob, LiveError> {
        if expression.len() > MAX_PLAYGROUND_EXPRESSION_BYTES {
            return Err(error(
                LiveErrorCode::Invalid,
                format!(
                    "The expression is {} bytes; it may have {MAX_PLAYGROUND_EXPRESSION_BYTES}.",
                    expression.len()
                ),
            ));
        }
        let mut job = EvalJob {
            expression: expression.to_owned(),
            source: String::new(),
            shared: InMemoryModules::default(),
            state: None,
            scope,
            granted: BTreeSet::new(),
            snapshot,
            policy: self.policy.clone(),
        };
        if let Some(name) = module {
            // Another session's module may hold what only that session was allowed to read.
            let plugin = self.owned_live(Some(session), name)?;
            plugin.open_to_session()?;
            let running = plugin.module.as_ref().ok_or_else(|| {
                error(
                    LiveErrorCode::NotFound,
                    format!("`{}` is not running yet.", plugin.name),
                )
            })?;
            root_source(running).clone_into(&mut job.source);
            job.shared = compiled_shared_modules(running);
            job.state = Some(plugin.state.clone());
            job.granted = plugin
                .live()
                .map(|live| live.granted.clone())
                .unwrap_or_default();
        }
        Ok(job)
    }
}

/// Whether the state, or the version itself, changed since `then`.
const fn moved_on(now: Basis, then: Basis, resets: bool) -> bool {
    now.instance != then.instance
        || now.edits != then.edits
        || (!resets && now.state_rev != then.state_rev)
}

fn name_taken(name: &str) -> LiveError {
    error(
        LiveErrorCode::Denied,
        format!("`{name}` is an installed plugin. Choose another name."),
    )
}

/// Action names a click, a key or a command can send to `plugin`.
fn declared_actions(plugin: &LoadedPlugin) -> BTreeSet<&str> {
    let view = plugin.view.iter().flat_map(|view| {
        let nodes = view.panel.nodes.iter();
        let nodes = nodes.chain(view.surfaces.iter().map(|surface| &surface.node));
        nodes
            .filter_map(|node| node.action.as_ref())
            .chain(view.lines.iter().filter_map(|line| line.action.as_ref()))
            .chain(view.keys.values())
            .map(|action| action.name.as_str())
    });
    let registered = plugin.module.iter().flat_map(|module| {
        let Extensions {
            commands,
            hooks,
            mode_keys,
            signals,
            mode_typing,
            mode_exit,
            keys,
            advice,
            mode: _,
            live: _,
            prompts: _,
            language: _,
            style: _,
        } = &module.extensions;
        commands
            .keys()
            .chain(hooks.values())
            .chain(mode_keys.values())
            .chain(signals.values())
            .chain(
                keys.values()
                    .filter(|action| commands.contains_key(*action)),
            )
            .chain(advice.iter().map(|a| &a.action))
            .chain([mode_typing, mode_exit])
            .map(String::as_str)
            .filter(|name| !name.is_empty())
    });
    view.chain(registered).collect()
}

/// Refused calls in plain words, each once.
fn refused_effects(rejected: &[PolicyViolation]) -> Vec<String> {
    let mut effects = Vec::new();
    for violation in rejected {
        let text = match violation {
            PolicyViolation::WritesDenied { extern_name } => match capability_of(extern_name) {
                Some(cap) => format!("would {} ({extern_name})", cap.description),
                None => format!("would call {extern_name}"),
            },
            other => clip(&other.to_string(), 400),
        };
        if !effects.contains(&text) {
            effects.push(text);
        }
    }
    effects
}

/// Evaluate an expression against the job's snapshot, on a worker.
///
/// Reads the session's scope covers, or the person approved for the module, answer from the
/// snapshot; an expression that can reach any other read is refused before it runs, so
/// evaluating is no way around the prompt. Writes answer `false` and are listed after the
/// value. Bounded like the playground. Never panics.
///
/// Returns `<value> : <Type>`.
pub fn eval_live(job: &EvalJob) -> Result<String, LiveError> {
    catch_unwind(AssertUnwindSafe(|| evaluate(job))).unwrap_or_else(|_| {
        Err(error(
            LiveErrorCode::Compile,
            "internal error: the Morrow toolchain panicked while evaluating",
        ))
    })
}

fn evaluate(job: &EvalJob) -> Result<String, LiveError> {
    let params = match &job.state {
        Some(_) => format!("state: {}.StateEnvelope", editor_alias(&job.source)),
        None => String::new(),
    };
    let compiled = compile_expression(&job.source, &job.expression, &params, &job.shared)
        .map_err(|message| error(LiveErrorCode::Compile, message))?;
    let reaches = export_reaches(&compiled.program, EXPORT).unwrap_or_default();
    let blocked: Vec<&str> = reaches
        .iter()
        .map(String::as_str)
        .filter(|name| !job.may_reach(name))
        .collect();
    if !blocked.is_empty() {
        return Err(error(
            LiveErrorCode::Refused,
            format!(
                "This session may not evaluate {}. A module that uses it asks the person first.",
                blocked.join(", ")
            ),
        ));
    }
    let module = CompiledModule {
        program: compiled.program.clone(),
        sources: compiled.sources.clone(),
        extensions: Extensions::default(),
    };
    let args: Vec<_> = job.state.iter().map(HostCodec::to_host_value).collect();
    let limits = PluginLimits {
        total_limits: playground_limits(),
        ..PluginLimits::default()
    };
    let out = run_export(
        &module,
        EXPORT,
        &args,
        &job.snapshot,
        &job.policy,
        &limits,
        WriteAccess::Denied,
    );
    let value = out
        .result
        .map_err(|e| error(LiveErrorCode::Runtime, first_line(&e.rendered)))?;
    let mut text = compiled.render(&value);
    for effect in refused_effects(&out.rejected) {
        text.push_str("\nnot applied: ");
        text.push_str(&effect);
    }
    Ok(text)
}

impl EvalJob {
    /// Writes are safe to reach, because they are refused when called. Reads are not.
    fn may_reach(&self, name: &str) -> bool {
        capability_of(name).is_some_and(|cap| match self.scope.rule(cap.kind) {
            LiveRule::Allowed => true,
            LiveRule::Ask => cap.kind.is_write() || self.granted.contains(name),
            LiveRule::Refused => false,
        })
    }
}

/// The name `source` knows the editor interface under.
fn editor_alias(source: &str) -> &str {
    source
        .lines()
        .filter(|line| imported_modules(line) == ["editor"])
        .find_map(|line| {
            let mut words = line.split_whitespace().skip(2);
            (words.next() == Some("as")).then(|| words.next())?
        })
        .map_or("editor", |alias| alias.trim_end_matches(';'))
}

#[cfg(test)]
mod tests {
    use morrow::program_sha256;

    use super::*;

    const SOURCE: &str = r#"import editor
pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "t") }
"#;

    fn put(sup: &mut PluginSupervisor, source: String, base: Option<u64>) {
        let snapshot = HostSnapshot::default();
        let job = sup
            .live_job(
                "s",
                "m",
                source,
                base,
                false,
                LiveScope::Interface,
                snapshot,
            )
            .unwrap();
        let prepared = crate::prepare(job).unwrap();
        let done = sup.commit_live(prepared, None, String::new()).unwrap();
        assert!(matches!(done, LiveCommit::Done(_)));
    }

    fn two_generations() -> PluginSupervisor {
        let mut sup = PluginSupervisor::default();
        put(&mut sup, SOURCE.to_owned(), None);
        put(&mut sup, SOURCE.replace("\"t\"", "\"u\""), Some(1));
        sup
    }

    #[test]
    fn only_failures_close_together_roll_back() {
        let mut sup = two_generations();
        let plugin = sup.plugins.get_mut("live_m").unwrap();
        let start = Instant::now();
        // One failure every 2.5 s never makes three within five.
        for n in 0..10 {
            let at = start + ROLLBACK_WINDOW / 2 * n;
            assert!(!plugin.live_failure("x", at), "failure {n}");
        }
        assert_eq!(plugin.generation, 2);
        let last = start + ROLLBACK_WINDOW / 2 * 9;
        assert!(plugin.live_failure("x", last + ROLLBACK_WINDOW / 4));
        assert_eq!(plugin.generation, 3);
        // The generation that came back starts with a clean record.
        assert!(!plugin.live_failure("x", last + ROLLBACK_WINDOW / 4));
    }

    #[test]
    fn compiling_with_inline_tests_included_yields_the_same_program() {
        let program = |sup: &PluginSupervisor, name: &str| {
            let module = sup.plugin(name).unwrap().module.as_ref().unwrap();
            program_sha256(&module.program)
        };
        // Without a test block the checking compile is reused, with one it is not.
        for tests in ["", "test \"t\" { assert(true) }\n"] {
            let source = format!("{SOURCE}{tests}");
            let mut live = PluginSupervisor::default();
            put(&mut live, source.clone(), None);
            let mut installed = PluginSupervisor::default();
            installed.load_from_source("m", &source).unwrap();
            installed.approve_plugin("m").unwrap();
            assert_eq!(program(&live, "live_m"), program(&installed, "m"));
        }
    }
}
