//! Compiling and starting modules off the UI thread, one change per module at a time.
//!
//! Live changes and plugin files take the same way: the UI thread pins a snapshot and makes
//! a job, the worker compiles, tests, starts and renders it, and the UI thread swaps the
//! result in. A job is made when its turn comes, not when it is asked for, so a change
//! written against an old generation is recognised.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zeile_core::Severity;
use zeile_plugin_host::{
    ApprovalRequest, EvalJob, HostSnapshot, LiveCommit, PrepareError, PrepareJob, Prepared,
    ReloadCommit, ReloadOutcome, eval_live, prepare,
};
use zeile_protocol::live::{
    LiveAnswer, LiveError, LiveErrorCode, LiveHealth, LivePlace, live_plugin_name,
};
use zeile_ui_rune::UiWaker;

use super::edit::Edit;
use super::saved::Saved;
use super::{Author, Caller, Committed, PERSON};
use crate::controller::Controller;
use crate::plugins::{PartStates, named_reads};

/// Rounds a change gets when the module's state or files move while it is prepared. Only
/// the first one compiles.
const MAX_ROUNDS: usize = 8;
/// Matches the interpreter's need for deep recursion; see `zeile_plugin_host::prepare`.
const WORKER_STACK: usize = 8 * 1024 * 1024;
/// Changes and evaluations of all clients together that wait or are under way. Each one
/// holds its source and a snapshot of the editor. What the person asks for is not counted.
pub(super) const MAX_CLIENT_JOBS: usize = 32;
/// The share of one session, so that the others get their turn.
pub(super) const MAX_SESSION_JOBS: usize = 8;

/// What the timeline says about a version of the person.
const EDITED: &str = "You edited the code";

enum Job {
    Prepare(Box<PrepareJob>),
    Eval(Box<EvalJob>),
    /// Keeps the worker busy until the other end is dropped.
    #[cfg(test)]
    Hold(Receiver<()>),
}

/// Set once nobody waits for a job any more. It stays counted until the worker has let go
/// of it.
type Abandoned = Arc<AtomicBool>;

/// A job on its way to the worker.
struct Sent {
    ticket: u64,
    /// The person waits for it, so it goes before everything clients sent.
    person: bool,
    abandoned: Abandoned,
    job: Job,
}

enum Done {
    Prepared(Result<Box<Prepared>, Box<PrepareError>>),
    Evaluated(Result<String, LiveError>),
    /// Nobody waited for it any more when its turn came.
    Skipped,
    /// The toolchain panicked. It never should, and it must not take the editor along.
    Panicked,
}

struct Worker {
    jobs: Sender<Sent>,
    done: Receiver<(u64, Done)>,
}

impl Worker {
    fn start(waker: Arc<Mutex<Option<UiWaker>>>) -> std::io::Result<Self> {
        let (jobs, next) = channel::<Sent>();
        let (out, done) = channel();
        std::thread::Builder::new()
            .name("zeile-live".into())
            .stack_size(WORKER_STACK)
            .spawn(move || {
                let mut waiting = VecDeque::new();
                loop {
                    waiting.extend(next.try_iter());
                    let first = waiting.iter().position(|sent: &Sent| sent.person);
                    let Some(Sent {
                        ticket,
                        abandoned,
                        job,
                        ..
                    }) = waiting.remove(first.unwrap_or(0))
                    else {
                        match next.recv() {
                            Ok(sent) => waiting.push_back(sent),
                            Err(_) => break,
                        }
                        continue;
                    };
                    let work = std::panic::AssertUnwindSafe(|| match job {
                        _ if abandoned.load(Ordering::Relaxed) => Done::Skipped,
                        Job::Prepare(job) => Done::Prepared(prepare(*job).map(Box::new)),
                        Job::Eval(job) => Done::Evaluated(eval_live(&job)),
                        #[cfg(test)]
                        Job::Hold(until) => {
                            let _ = until.recv();
                            Done::Skipped
                        }
                    });
                    let done = std::panic::catch_unwind(work).unwrap_or(Done::Panicked);
                    if out.send((ticket, done)).is_err() {
                        break;
                    }
                    if let Some(wake) = waker.lock().ok().and_then(|w| w.clone()) {
                        wake();
                    }
                }
            })?;
        Ok(Self { jobs, done })
    }
}

/// One change waiting for its turn.
pub(super) enum Task {
    Put(Box<Put>),
    /// The person's own version, from the tab they edit it in.
    Edit(Box<Edit>),
    /// Start the version the person just approved, which reaches these externs.
    Start(BTreeSet<String>),
    /// Read a plugin's file again.
    Reload(u64),
    /// Load a file the editor just installed.
    Load(Box<PrepareJob>),
    /// Start the installed plugin the person just approved, exactly as they saw it.
    Approve(Box<ApprovalRequest>),
}

pub(super) struct Put {
    pub(super) caller: Caller,
    pub(super) session: String,
    pub(super) source: String,
    pub(super) base: Option<u64>,
    pub(super) place: Option<LivePlace>,
    pub(super) reset: bool,
    pub(super) dry_run: bool,
    pub(super) note: String,
}

struct Running {
    /// The plugin the change is for.
    name: String,
    task: Task,
    rounds: usize,
    /// Externs its snapshot has to answer beyond the usual ones, also in another round.
    reaches: BTreeSet<String>,
    /// What the job's snapshot showed, to tell whether its view is still the current one.
    seen: PartStates,
    /// Time this change has cost the UI thread so far.
    ui_time: Duration,
    abandoned: Abandoned,
}

/// Files being reloaded together, reported together.
#[derive(Default)]
struct Batch {
    left: usize,
    swapped: usize,
    errors: Vec<String>,
}

/// Whose question an evaluation answers.
enum Asked {
    /// A client of this session.
    Client(Caller, String),
    Person(String),
}

#[derive(Default)]
pub(crate) struct Work {
    worker: Option<Worker>,
    last_ticket: u64,
    waiting: BTreeMap<String, VecDeque<Task>>,
    running: BTreeMap<u64, Running>,
    evals: BTreeMap<u64, (Asked, Abandoned)>,
    batches: BTreeMap<u64, Batch>,
    /// Finish reloads and approvals before returning, for runs without a window to come
    /// back to: tests and headless commands.
    pub(crate) reload_in_place: bool,
}

impl Work {
    fn ticket(&mut self) -> u64 {
        self.last_ticket += 1;
        self.last_ticket
    }

    /// Whether `session` has a change under way.
    pub(super) fn busy(&self, session: &str) -> bool {
        let of_session = |task: &Task| matches!(task, Task::Put(put) if put.session == session);
        self.running.values().any(|r| of_session(&r.task))
            || self.waiting.values().flatten().any(of_session)
    }

    /// Whether `session` has to wait before it sends more.
    pub(super) fn is_full(&self, session: &str) -> bool {
        let running = self.running.values().map(|run| &run.task);
        let puts = running
            .chain(self.waiting.values().flatten())
            .filter_map(|task| match task {
                Task::Put(put) => Some(&put.session),
                _ => None,
            });
        let evals = self.evals.values().filter_map(|(asked, _)| match asked {
            Asked::Client(_, session) => Some(session),
            Asked::Person(_) => None,
        });
        let (mut all, mut own) = (0, 0);
        for of in puts.chain(evals) {
            all += 1;
            own += usize::from(of == session);
        }
        all >= MAX_CLIENT_JOBS || own >= MAX_SESSION_JOBS
    }

    /// Jobs on the worker that somebody waits for.
    #[cfg(test)]
    pub(super) fn awaited(&self) -> usize {
        let running = self.running.values().map(|run| &run.abandoned);
        let evals = self.evals.values().map(|(_, abandoned)| abandoned);
        running
            .chain(evals)
            .filter(|abandoned| !abandoned.load(Ordering::Relaxed))
            .count()
    }

    /// Whether the person's yes to installed plugin `name` is being carried out.
    pub(super) fn approving(&self, name: &str) -> bool {
        self.approvals().any(|of| of == name)
    }

    fn approvals(&self) -> impl Iterator<Item = &str> {
        let running = self.running.values().map(|run| (&run.name, &run.task));
        let waiting = self.waiting.iter();
        let waiting = waiting.flat_map(|(name, tasks)| tasks.iter().map(move |task| (name, task)));
        running
            .chain(waiting)
            .filter(|(_, task)| matches!(task, Task::Approve(_)))
            .map(|(name, _)| name.as_str())
    }

    /// Forget what a client that is gone asked for. The worker passes over what it has not
    /// begun, and what it is doing is dropped when it is done: nobody is left to answer.
    pub(super) fn forget_caller(&mut self, gone: impl Fn(&Caller) -> bool) {
        let of_gone = |task: &Task| matches!(task, Task::Put(put) if gone(&put.caller));
        for tasks in self.waiting.values_mut() {
            tasks.retain(|task| !of_gone(task));
        }
        for run in self.running.values().filter(|run| of_gone(&run.task)) {
            run.abandoned.store(true, Ordering::Relaxed);
        }
        for (asked, abandoned) in self.evals.values() {
            if matches!(asked, Asked::Client(caller, _) if gone(caller)) {
                abandoned.store(true, Ordering::Relaxed);
            }
        }
    }
}

fn error(code: LiveErrorCode, message: impl Into<String>) -> LiveError {
    LiveError::new(code, message)
}

impl Controller {
    fn submit(&mut self, sent: Sent) -> Result<(), String> {
        if self.live.work.worker.is_none() {
            let worker = Worker::start(self.waker.clone())
                .map_err(|e| format!("could not start the live worker: {e}"))?;
            self.live.work.worker = Some(worker);
        }
        let worker = self.live.work.worker.as_ref().ok_or("no live worker")?;
        worker.jobs.send(sent).map_err(|_| {
            self.live.work.worker = None;
            "the live worker stopped".to_owned()
        })
    }

    pub(super) fn queue_put(&mut self, name: &str, put: Put) {
        let Some(name) = live_plugin_name(name) else {
            let answer = error(
                LiveErrorCode::Invalid,
                "Module names use lowercase letters, digits and `_`, at most 40 of them.",
            );
            self.answer(put.caller, Err(answer));
            return;
        };
        self.queue(name, Task::Put(Box::new(put)));
    }

    /// Starts the live change of `name` the person approved. `reaches` is what they saw.
    pub(crate) fn start_approved_live(&mut self, name: &str, reaches: BTreeSet<String>) {
        // It is answered. Should the same come up again, that is a new question.
        self.live.opened.retain(|q| q.module != name);
        let running = self.plugins.plugin(name).filter(|p| p.is_runnable());
        if running.is_some_and(|p| !p.has_pending_reload()) {
            // It ran before, so it goes on where it was.
            self.view_gates.remove(name);
            self.arrange_live_modules();
            self.refresh_plugin_now(name);
            return;
        }
        self.queue(name.to_owned(), Task::Start(reaches));
    }

    pub(super) fn queue_load(&mut self, name: &str, job: PrepareJob) {
        self.queue(name.to_owned(), Task::Load(Box::new(job)));
    }

    /// Starts the installed plugin the person approved in the prompt for `request`.
    pub(crate) fn start_approved(&mut self, request: ApprovalRequest) {
        self.queue(request.name.clone(), Task::Approve(Box::new(request)));
        if self.live.work.reload_in_place {
            self.finish_in_place();
        }
    }

    /// The person's version goes before what clients sent, and only their latest one goes.
    pub(super) fn queue_edit(&mut self, name: String, edit: Edit) {
        let tasks = self.live.work.waiting.entry(name.clone()).or_default();
        tasks.retain(|task| !matches!(task, Task::Edit(_)));
        tasks.push_front(Task::Edit(Box::new(edit)));
        self.start_next(&name);
    }

    fn queue(&mut self, name: String, task: Task) {
        self.live
            .work
            .waiting
            .entry(name.clone())
            .or_default()
            .push_back(task);
        self.start_next(&name);
    }

    /// Reads the files of `names` again on the worker. The status says how it went once
    /// all of them are done.
    pub(crate) fn reload_plugins_named(&mut self, names: Vec<String>) {
        let ticket = self.live.work.ticket();
        let names: Vec<String> = names
            .into_iter()
            .filter(|name| self.plugins.reload_job(name).is_some())
            .collect();
        let batch = Batch {
            left: names.len(),
            ..Batch::default()
        };
        self.live.work.batches.insert(ticket, batch);
        if names.is_empty() {
            self.finish_batch(ticket);
        }
        for name in names {
            self.queue(name, Task::Reload(ticket));
        }
        if self.live.work.reload_in_place {
            self.finish_in_place();
        }
    }

    /// Waits until no reload and no approval is under way.
    fn finish_in_place(&mut self) {
        while !self.live.work.batches.is_empty() || self.live.work.approvals().next().is_some() {
            let Some(worker) = &self.live.work.worker else {
                return;
            };
            let Ok((ticket, done)) = worker.done.recv() else {
                return;
            };
            self.finish(ticket, done);
        }
    }

    fn reload_done(&mut self, batch: u64, result: Result<ReloadOutcome, String>) {
        let Some(b) = self.live.work.batches.get_mut(&batch) else {
            return;
        };
        b.left = b.left.saturating_sub(1);
        match result {
            Ok(ReloadOutcome::Swapped { .. }) => b.swapped += 1,
            Ok(_) => {}
            Err(e) => b.errors.push(e),
        }
        if b.left == 0 {
            self.finish_batch(batch);
        }
    }

    fn finish_batch(&mut self, batch: u64) {
        let Some(batch) = self.live.work.batches.remove(&batch) else {
            return;
        };
        self.next_prompt();
        // A verdict about a run of the previous generation is stale now.
        self.inspector.verify = None;
        self.refresh_open_plugins();
        if batch.errors.is_empty() {
            self.status(
                Severity::Info,
                format!("plugins reloaded ({} changed)", batch.swapped),
            );
        } else {
            self.status(Severity::Error, batch.errors.join("; "));
        }
    }

    /// Hands the next change of `name` to the worker unless one is under way.
    fn start_next(&mut self, name: &str) {
        while !self.live.work.running.values().any(|r| r.name == name) {
            let Some(tasks) = self.live.work.waiting.get_mut(name) else {
                return;
            };
            let Some(task) = tasks.pop_front() else {
                self.live.work.waiting.remove(name);
                return;
            };
            self.start(name.to_owned(), task);
        }
    }

    fn start(&mut self, name: String, mut task: Task) {
        let begun = Instant::now();
        let mut seen = PartStates::default();
        let mut reaches = BTreeSet::new();
        let job = match &mut task {
            Task::Put(put) => {
                reaches = named_reads(&put.source).map(str::to_owned).collect();
                self.take_over_storage(&name, Some(&put.session));
                let (snapshot, parts) = self.live_snapshot(&name, "", &reaches);
                seen = parts;
                let scope = self.live.sessions.scope(&put.session);
                let place = put.place.clone().unwrap_or_else(|| self.place_of(&name));
                let job = self.plugins.live_job(
                    &put.session,
                    &name,
                    std::mem::take(&mut put.source),
                    put.base,
                    put.reset,
                    scope,
                    snapshot,
                );
                job.map(|job| job.placed(place))
            }
            Task::Edit(edit) => {
                self.follow_live_modules();
                // The module or the tab may have gone while the text waited.
                let Some(base) = self.live_edit_base(edit) else {
                    return;
                };
                let live = self.plugins.plugin(&name).and_then(|p| p.live());
                let session = live.map(|live| live.session.as_str()).unwrap_or_default();
                let scope = self.live.sessions.scope(session);
                self.take_over_storage(&name, None);
                reaches = named_reads(&edit.source).map(str::to_owned).collect();
                let (snapshot, parts) = self.live_snapshot(&name, "", &reaches);
                seen = parts;
                let source = std::mem::take(&mut edit.source);
                self.plugins
                    .live_edit_job(&name, source, base, scope, snapshot)
            }
            Task::Start(approved) => {
                self.take_over_storage(&name, None);
                reaches.clone_from(approved);
                let (snapshot, parts) = self.live_snapshot(&name, "", &reaches);
                seen = parts;
                // Nothing waits any more when it was undone or replaced meanwhile.
                let Some(job) = self.plugins.live_start_job(&name, snapshot) else {
                    return;
                };
                Ok(job)
            }
            Task::Reload(batch) => {
                let Some(job) = self.plugins.reload_job(&name) else {
                    let batch = *batch;
                    self.reload_done(batch, Ok(ReloadOutcome::Unchanged));
                    return;
                };
                if self.plugin_visible(&name) {
                    let (snapshot, parts) = self.pinned_snapshot(&name);
                    seen = parts;
                    Ok(job.with_snapshot(snapshot))
                } else {
                    Ok(job)
                }
            }
            Task::Load(job) => Ok((**job).clone()),
            Task::Approve(shown) => {
                // Checked when its turn comes: a reload may have changed what waits.
                let job = self.plugins.approve_pending_job(
                    &name,
                    &shown.source_hash,
                    &shown.added_capabilities,
                    HostSnapshot::default(),
                );
                match job {
                    Ok(job) => Ok(job),
                    Err(e) => return self.approval_refused(&name, e),
                }
            }
        };
        let run = Running {
            name,
            task,
            rounds: 1,
            reaches,
            seen,
            ui_time: begun.elapsed(),
            abandoned: Abandoned::default(),
        };
        match job {
            Ok(job) => self.run(run, job),
            Err(e) => self.failed(run, e),
        }
    }

    fn run(&mut self, run: Running, job: PrepareJob) {
        let ticket = self.live.work.ticket();
        let sent = Sent {
            ticket,
            person: !matches!(run.task, Task::Put(_)),
            abandoned: run.abandoned.clone(),
            job: Job::Prepare(Box::new(job)),
        };
        match self.submit(sent) {
            Ok(()) => {
                self.live.work.running.insert(ticket, run);
            }
            Err(e) => self.failed(run, error(LiveErrorCode::Runtime, e)),
        }
    }

    pub(super) fn evaluate_for(&mut self, caller: Caller, session: String, job: EvalJob) {
        self.evaluate(Asked::Client(caller, session), job);
    }

    pub(super) fn evaluate_for_person(&mut self, expression: String, job: EvalJob) {
        self.evaluate(Asked::Person(expression), job);
    }

    fn evaluate(&mut self, asked: Asked, job: EvalJob) {
        let ticket = self.live.work.ticket();
        let abandoned = Abandoned::default();
        let sent = Sent {
            ticket,
            person: matches!(asked, Asked::Person(_)),
            abandoned: abandoned.clone(),
            job: Job::Eval(Box::new(job)),
        };
        match self.submit(sent) {
            Ok(()) => {
                self.live.work.evals.insert(ticket, (asked, abandoned));
            }
            Err(e) => self.evaluated(asked, Err(error(LiveErrorCode::Runtime, e))),
        }
    }

    fn evaluated(&mut self, asked: Asked, result: Result<String, LiveError>) {
        match asked {
            Asked::Client(caller, _) => {
                self.answer(caller, result.map(|text| LiveAnswer::Text { text }));
            }
            Asked::Person(expression) => {
                self.live
                    .show_eval(&expression, result.map_err(|e| e.message));
            }
        }
    }

    /// Takes in what the worker finished.
    pub(super) fn finish_work(&mut self) {
        while let Some((ticket, done)) = self
            .live
            .work
            .worker
            .as_ref()
            .and_then(|worker| worker.done.try_recv().ok())
        {
            self.finish(ticket, done);
        }
    }

    fn finish(&mut self, ticket: u64, done: Done) {
        if let Some((asked, _)) = self.live.work.evals.remove(&ticket) {
            let result = match done {
                Done::Evaluated(result) => result,
                Done::Skipped => return,
                _ => Err(error(LiveErrorCode::Runtime, "The evaluation stopped.")),
            };
            self.evaluated(asked, result);
            return;
        }
        let Some(run) = self.live.work.running.remove(&ticket) else {
            return;
        };
        let name = run.name.clone();
        match done {
            Done::Skipped => {}
            Done::Prepared(Ok(prepared)) => self.commit(run, *prepared),
            Done::Prepared(Err(e)) => {
                let e = self.plugins.prepare_failed(e);
                self.failed(run, e);
            }
            _ => self.failed(
                run,
                error(LiveErrorCode::Runtime, "Preparing the module stopped."),
            ),
        }
        self.start_next(&name);
    }

    fn failed(&mut self, run: Running, e: LiveError) {
        let name = run.name;
        match run.task {
            Task::Edit(edit) => self.live_edit_failed(&name, &edit, &e),
            Task::Put(put) => {
                // An agent sends the next version after such an answer.
                let fixing = matches!(e.code, LiveErrorCode::Compile | LiveErrorCode::Runtime)
                    && self.live.sessions.connected(put.caller.conn);
                let did = if fixing {
                    "is fixing"
                } else {
                    "could not change"
                };
                self.live
                    .sessions
                    .acted(&put.session, format!("{did} {}", bare(&name)));
                self.answer(put.caller, Err(e));
            }
            // The module's health has the reason, and its rollback is shown from there.
            Task::Start(_) => {}
            Task::Reload(batch) => {
                self.reload_done(batch, Err(format!("{name}: {}", e.message)));
            }
            Task::Load(_) => self.keep_failed(&name, &e.message),
            Task::Approve(_) => {
                self.status(Severity::Error, format!("plugin {name}: {}", e.message));
                self.keep_failed(&name, &e.message);
                self.refresh_inspector();
                self.next_prompt();
            }
        }
        self.live.changed();
    }

    fn commit(&mut self, mut run: Running, mut prepared: Prepared) {
        let begun = Instant::now();
        let name = run.name.clone();
        if prepared.is_live() {
            let free = prepared
                .extensions()
                .map(|spec| self.free_keys(&name, spec));
            prepared = prepared.with_free_keys(free.unwrap_or_default());
        }
        let (place, note, author) = match &run.task {
            Task::Reload(_) | Task::Load(_) | Task::Approve(_) => {
                return self.commit_file(run, prepared);
            }
            Task::Put(put) => {
                if !self.live.sessions.connected(put.caller.conn) {
                    // The client vanished, so nobody asked for this any more.
                    return;
                }
                if self.live.paused {
                    let e = super::paused_error();
                    return self.failed(run, e);
                }
                if put.dry_run {
                    let mut report = prepared.dry_run_report();
                    report.place = put.place.clone().unwrap_or_else(|| self.place_of(&name));
                    let view = prepared.view().cloned();
                    report.diagnostics.extend(self.place_advice(
                        &name,
                        &report.place,
                        view.as_ref(),
                    ));
                    let caller = put.caller;
                    self.live
                        .sessions
                        .acted(&put.session, format!("checked {}", bare(&name)));
                    self.answer(caller, Ok(LiveAnswer::Module(Box::new(report))));
                    return;
                }
                let place = put.place.clone();
                (
                    place.or_else(|| (!self.is_live(&name)).then(|| self.place_of(&name))),
                    put.note.clone(),
                    Author::Client(put.caller),
                )
            }
            Task::Edit(_) => {
                if self.live.paused {
                    let e = "Live changes are paused. Resume them and save again.";
                    return self.failed(run, error(LiveErrorCode::Paused, e));
                }
                (None, EDITED.to_owned(), Author::Person)
            }
            Task::Start(_) => {
                if self.live.paused {
                    // It still waits; resuming starts it.
                    self.live.held.push((name, run.task));
                    return;
                }
                (None, String::new(), Author::Approved)
            }
        };
        let before = self.plugins.live_source(&name).map(|(n, _)| n);
        let was = before.map(|_| self.place_of(&name));
        let old = self.plugins.plugin(&name).map(|p| p.version());
        let first = self.runs_nothing(&name);
        let session = match &run.task {
            Task::Put(put) => Some(&*put.session),
            _ => None,
        };
        self.take_over_storage(&name, session);
        // The person may have given the session another scope since the change was sent.
        let owner = self.plugins.plugin(&name).and_then(|p| p.live());
        let owner = owner.map(|live| &*live.session).or(session);
        let scope = self.live.sessions.scope(owner.unwrap_or_default());
        let prepared = prepared.under(scope);
        match self.plugins.commit_live(prepared, place, note.clone()) {
            Ok(LiveCommit::Done(mut module)) => {
                let change = Committed {
                    new: before != Some(module.generation) || author == Author::Approved,
                    author,
                    note,
                    place: was,
                };
                // What the person could have felt: every step on this thread.
                module.timing.swap_us =
                    u64::try_from((run.ui_time + begun.elapsed()).as_micros()).unwrap_or(u64::MAX);
                let waits = matches!(module.health, LiveHealth::NeedsApproval { .. });
                if let Some(old) = old {
                    self.carry_timers(&name, old);
                }
                self.settle_kept();
                if first && !waits {
                    let kept = self.plugins.kept_behind(&name).map(|p| p.name.clone());
                    if let Some(kept) = kept {
                        self.take_timers(&kept, &name);
                    }
                }
                self.live_committed(&name, module, change, &run.seen);
                if let Task::Edit(edit) = &run.task {
                    self.live_edit_done(&name, edit, waits);
                }
            }
            Ok(LiveCommit::Again(job)) if run.rounds < MAX_ROUNDS => {
                run.rounds += 1;
                let (snapshot, seen) = self.live_snapshot(&name, "", &run.reaches);
                run.seen = seen;
                run.ui_time += begun.elapsed();
                self.run(run, job.with_snapshot(snapshot));
            }
            Ok(LiveCommit::Again(_)) => {
                let e = LiveError {
                    current: before,
                    ..error(
                        LiveErrorCode::Stale,
                        format!(
                            "`{name}` kept changing while your change was prepared. Send it again."
                        ),
                    )
                };
                self.failed(run, e);
            }
            Err(e) => self.failed(run, e),
        }
    }

    fn commit_file(&mut self, mut run: Running, prepared: Prepared) {
        let name = run.name.clone();
        let rested = self.plugins.rests(&name);
        let old = self.plugins.plugin(&name).map(|p| p.version());
        match self.plugins.commit_reload(prepared) {
            Ok(ReloadCommit::Done(outcome)) => {
                self.drop_lost_keep(&name);
                if let Some(old) = old {
                    self.reload_timers(&name, old);
                }
                if rested {
                    // Nothing stands in for the text the person wrote themselves.
                    self.arrange_live_modules();
                }
                if matches!(outcome, ReloadOutcome::Swapped { .. }) {
                    self.show_prepared_view(&name, &run.seen);
                }
                match run.task {
                    Task::Reload(batch) => self.reload_done(batch, Ok(outcome)),
                    Task::Approve(_) => self.plugin_approved(&name),
                    _ => self.kept_file_loaded(&name),
                }
            }
            Ok(ReloadCommit::Again(job)) if run.rounds < MAX_ROUNDS => {
                run.rounds += 1;
                run.seen = PartStates::default();
                self.run(run, *job);
            }
            Ok(ReloadCommit::Again(_)) => self.failed(
                run,
                error(
                    LiveErrorCode::Runtime,
                    "the plugin's files keep changing; reload it again",
                ),
            ),
            Err(e) => self.failed(run, error(LiveErrorCode::Runtime, e)),
        }
    }

    fn runs_nothing(&self, module: &str) -> bool {
        self.plugins
            .plugin(module)
            .is_none_or(|p| p.module.is_none())
    }

    /// Before the first version of live module `name` runs: what the kept plugin it will
    /// stand in for has saved is there for it, if its session may see that. `session` is who
    /// sent the change, when a client did.
    fn take_over_storage(&mut self, name: &str, session: Option<&str>) {
        let module = self.plugins.plugin(name);
        let owner = module.and_then(|p| p.live()).map(|live| &*live.session);
        let Some(session) = owner.or(session) else {
            return;
        };
        if !self.runs_nothing(name) {
            return;
        }
        let scope = self.live.sessions.scope(session);
        if let Some(kept) = self.plugins.takes_over(name, scope) {
            let entries = self.stored(&kept.name).unwrap_or_default();
            let saved = Saved::over(&self.root, entries);
            self.live.saved.insert(name.to_owned(), saved);
        } else if module.is_none() {
            self.live.saved.remove(name);
        }
    }

    /// Shows live module `name` what the kept plugin it stands in for has saved by now in
    /// this project, under what the module saved itself, if it may still see that.
    pub(super) fn see_kept(&mut self, name: &str) {
        if !self.live.saved.get(name).is_some_and(Saved::sees_kept) {
            return;
        }
        let kept = self.plugins.sees_again(name);
        let Some(entries) = kept.and_then(|kept| self.stored(&kept)) else {
            return;
        };
        if let Some(saved) = self.live.saved.get_mut(name) {
            saved.see(&self.root, &entries);
        }
        self.storage_saved(name);
    }

    /// Continues what a pause held back.
    pub(super) fn release_held(&mut self) {
        for (name, task) in std::mem::take(&mut self.live.held) {
            self.queue(name, task);
        }
    }

    /// Keeps the worker busy until the sender it returns is dropped.
    #[cfg(test)]
    pub(crate) fn hold_worker(&mut self, person: bool) -> Sender<()> {
        let (release, until) = channel();
        let ticket = self.live.work.ticket();
        self.submit(Sent {
            ticket,
            person,
            abandoned: Abandoned::default(),
            job: Job::Hold(until),
        })
        .unwrap();
        release
    }

    /// The person's own expression, against what an interface session may read.
    pub(super) fn evaluate_line(&mut self, expression: String) {
        let (snapshot, _) = self.live_snapshot("", &expression, &BTreeSet::new());
        self.live.start_eval(&expression);
        let job = self.plugins.eval_job(
            PERSON,
            zeile_protocol::live::LiveScope::Interface,
            None,
            &expression,
            snapshot,
        );
        match job {
            Ok(job) => self.evaluate_for_person(expression, job),
            Err(e) => self.live.show_eval(&expression, Err(e.message)),
        }
    }
}

/// `live_timer` as people call it.
pub(crate) fn bare(name: &str) -> &str {
    name.strip_prefix(zeile_protocol::live::LIVE_PREFIX)
        .unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worker_passes_over_what_nobody_waits_for() {
        let worker = Worker::start(Arc::default()).unwrap();
        let (_never, until) = channel();
        worker
            .jobs
            .send(Sent {
                ticket: 1,
                person: false,
                abandoned: Arc::new(AtomicBool::new(true)),
                job: Job::Hold(until),
            })
            .unwrap();
        let (ticket, done) = worker.done.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(ticket == 1 && matches!(done, Done::Skipped));
    }
}
