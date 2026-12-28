//! One bounded queue per workspace. Keep VM activity off the input thread and
//! deliver replies only to their original document revision and plugin build.
use crate::extensions::ExtensionState;

use super::{BufferId, Controller, Revision, Severity, WorkRequest};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use zeile_plugin_host::PluginVersion;
use zeile_protocol::WorkReply;
use zeile_protocol::live::MAX_LIVE_HISTORY;
use zeile_ui_rune::UiWaker;

const CAPACITY: usize = 8;
/// Timers one plugin may have at a time.
const TIMERS_PER_PLUGIN: usize = 4;
type Output = Result<WorkReply, String>;
type Job = Box<dyn FnOnce() -> Output + Send>;
struct Target {
    plugin: String,
    version: PluginVersion,
    source: Option<(BufferId, Revision)>,
}

/// Only an approved action starts a timer. The frame poll coalesces missed
/// ticks after sleep. Callbacks run under the same restrictions as compute, but a tick says
/// nothing about a document, so unlike a computed reply it outlives edits.
#[derive(Clone)]
pub(crate) struct Timer {
    plugin: String,
    version: PluginVersion,
    id: String,
    next: Instant,
    period: Duration,
    remaining: u32,
    tick: u32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Schedule {
    delay_ms: u64,
    count: u32,
}

impl Schedule {
    fn parse(req: &WorkRequest) -> Result<Self, &'static str> {
        let Ok(plan) = serde_json::from_str::<Self>(&req.payload_json) else {
            return Err("Timer needs delay_ms and count");
        };
        if req.id.len() > 128
            || plan.count > 3600
            || plan.count != 0 && !(100..=3_600_000).contains(&plan.delay_ms)
        {
            return Err("Timer exceeds limits");
        }
        Ok(plan)
    }
}

/// The timers and computations there will be once the requests checked so far are in.
pub(crate) struct PlannedWork {
    timers: BTreeSet<String>,
    others: usize,
    computing: usize,
    asked: usize,
}

impl PlannedWork {
    /// Adds `req`, or says why the queues would refuse it.
    pub(crate) fn add(&mut self, req: &WorkRequest) -> Result<(), &'static str> {
        self.asked += 1;
        if self.asked > super::MAX_WORK_ITEMS_PER_CHAIN {
            return Err("Too many requests at once");
        }
        if req.kind == "zeile.compute" {
            self.computing += 1;
            return if self.computing > CAPACITY {
                Err("Plugin compute queue full")
            } else {
                Ok(())
            };
        }
        let plan = Schedule::parse(req)?;
        self.timers.remove(&req.id);
        if plan.count != 0 {
            if !timer_fits(self.timers.len() + self.others, self.timers.len()) {
                return Err("Plugin timer queue full");
            }
            self.timers.insert(req.id.clone());
        }
        Ok(())
    }
}

/// Whether one more timer fits next to `all` of them, `mine` of the same plugin.
const fn timer_fits(all: usize, mine: usize) -> bool {
    all < CAPACITY && mine < TIMERS_PER_PLUGIN
}

/// The version that asked still runs, whatever waits for approval next to it.
fn still_runs(c: &Controller, plugin: &str, version: PluginVersion) -> bool {
    c.plugins
        .plugin(plugin)
        .is_some_and(|p| p.is_runnable() && p.version() == version)
}

impl Target {
    fn current(&self, c: &Controller) -> bool {
        self.source == c.source_revision() && still_runs(c, &self.plugin, self.version)
    }
}

pub(crate) struct Worker {
    tx: Option<mpsc::SyncSender<(Target, Job)>>,
    rx: mpsc::Receiver<(Target, Output)>,
    pending: usize,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(waker: Arc<Mutex<Option<UiWaker>>>) -> std::io::Result<Self> {
        let (tx, jobs) = mpsc::sync_channel::<(Target, Job)>(CAPACITY);
        let (results, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("zeile-compute".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                while let Ok((target, job)) = jobs.recv() {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                        .unwrap_or_else(|_| Err("Computation stopped".into()));
                    if results.send((target, result)).is_err() {
                        break;
                    }
                    if let Some(wake) = waker.lock().ok().and_then(|w| w.clone()) {
                        wake();
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            rx,
            pending: 0,
            handle: Some(handle),
        })
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Controller {
    pub(super) fn queue_compute(
        &mut self,
        plugin: &str,
        request: WorkRequest,
        source: Option<(BufferId, Revision)>,
    ) {
        if source != self.source_revision() {
            return;
        }
        let Some(job) = self.plugins.prepare_compute(plugin, request) else {
            return;
        };
        let Some(p) = self.plugins.plugin(plugin) else {
            return;
        };
        let target = Target {
            plugin: plugin.into(),
            version: p.version(),
            source,
        };
        if self.extensions.compute.is_none() {
            match Worker::start(self.waker.clone()) {
                Ok(worker) => self.extensions.compute = Some(worker),
                Err(e) => {
                    self.status(Severity::Error, e.to_string());
                    return;
                }
            }
        }
        let worker = self.extensions.compute.as_mut().unwrap();
        if worker.pending < CAPACITY
            && worker
                .tx
                .as_ref()
                .is_some_and(|tx| tx.try_send((target, Box::new(job))).is_ok())
        {
            worker.pending += 1;
        } else {
            self.status(Severity::Warning, "Plugin compute queue full");
        }
    }

    /// Starts or ends a timer. The action that asks may edit or open a file too, but none
    /// follows into another workspace than the one of `epoch`.
    /// What runs in the background now, for a look ahead at more of it from `plugin`.
    pub(crate) fn planned_work(&self, plugin: &str) -> PlannedWork {
        let runs = |t: &&Timer| still_runs(self, &t.plugin, t.version);
        let timers = self.extensions.timers.iter().filter(runs);
        let (mine, others): (Vec<_>, Vec<_>) = timers.partition(|t| t.plugin == plugin);
        PlannedWork {
            timers: mine.into_iter().map(|t| t.id.clone()).collect(),
            others: others.len(),
            computing: self.extensions.compute.as_ref().map_or(0, |w| w.pending),
            asked: 0,
        }
    }

    pub(super) fn schedule_timer(&mut self, plugin: &str, req: WorkRequest, epoch: u64) {
        if epoch != self.workspace_epoch {
            return;
        }
        let Some(p) = self.plugins.plugin(plugin).filter(|p| p.is_runnable()) else {
            return;
        };
        let Schedule { delay_ms, count } = match Schedule::parse(&req) {
            Ok(plan) => plan,
            Err(why) => {
                self.status(Severity::Warning, why);
                return;
            }
        };
        let version = p.version();
        let mut timers = std::mem::take(&mut self.extensions.timers);
        // Those of a version that is gone take nobody's place.
        timers.retain(|t| {
            (t.id != req.id || t.plugin != plugin) && still_runs(self, &t.plugin, t.version)
        });
        self.extensions.timers = timers;
        if count == 0 {
            return;
        }
        let timers = &mut self.extensions.timers;
        let mine = timers.iter().filter(|t| t.plugin == plugin).count();
        if !timer_fits(timers.len(), mine) {
            self.status(Severity::Warning, "Plugin timer queue full");
            return;
        }
        let period = Duration::from_millis(delay_ms);
        timers.push(Timer {
            plugin: plugin.into(),
            version,
            id: req.id,
            period,
            remaining: count,
            tick: 0,
            next: Instant::now() + period,
        });
    }

    /// Puts the timers of plugins that do not run now aside, where they take nobody's
    /// place, and forgets those of versions that are gone.
    pub(crate) fn park_timers(&mut self) {
        let timers = std::mem::take(&mut self.extensions.timers);
        let (run, rest): (Vec<_>, Vec<_>) = timers
            .into_iter()
            .partition(|t| still_runs(self, &t.plugin, t.version));
        self.extensions.timers = run;
        let rest = rest.into_iter().filter(|t| {
            let plugin = self.plugins.plugin(&t.plugin);
            plugin.is_some_and(|p| p.version() == t.version)
        });
        self.extensions.parked_timers.extend(rest);
    }

    /// Lets the timers of plugins that run again go on, as far as there is room.
    pub(crate) fn unpark_timers(&mut self) {
        let parked = std::mem::take(&mut self.extensions.parked_timers);
        let (run, rest): (Vec<_>, Vec<_>) = parked
            .into_iter()
            .partition(|t| still_runs(self, &t.plugin, t.version));
        self.extensions.parked_timers = rest;
        self.extensions.parked_timers.retain(|t| {
            let plugin = self.plugins.plugin(&t.plugin);
            plugin.is_some_and(|p| p.version() == t.version)
        });
        self.start_timers(run);
    }

    /// Starts `timers` anew, as many as there is room for.
    fn start_timers(&mut self, timers: Vec<Timer>) {
        let now = Instant::now();
        let room = CAPACITY.saturating_sub(self.extensions.timers.len());
        let timers = timers.into_iter().take(room);
        self.extensions.timers.extend(timers.map(|timer| Timer {
            next: now + timer.period,
            ..timer
        }));
    }

    /// Whether a timer of plugin `name` runs.
    pub(crate) fn has_timer(&self, name: &str) -> bool {
        let mut timers = self.extensions.timers.iter();
        timers.any(|t| t.plugin == name && still_runs(self, name, t.version))
    }

    /// The timers of plugin `from` go on in `to`, which runs the same source and took over
    /// its state. That state may say that they run.
    pub(crate) fn hand_over_timers(&mut self, from: &str, to: &str) {
        if let Some(old) = self.plugins.plugin(from).map(|p| p.version()) {
            self.move_timers(from, old, to);
        }
    }

    /// Plugin `name` was version `old` when its file was read again. When it runs the new text
    /// with the state it had, which may say that timers run, they go on: also those it had
    /// when it came to rest.
    pub(crate) fn reload_timers(&mut self, name: &str, old: PluginVersion) {
        let Some(plugin) = self.plugins.plugin(name) else {
            return;
        };
        if !plugin.version().is_of_same_plugin(old)
            || !plugin.capabilities.externs.contains("editor.request_work")
        {
            return;
        }
        let now = plugin.generation;
        if let Some(rested) = self.extensions.earlier_timers.get_mut(name) {
            for (generation, _) in rested {
                if *generation == old.generation() {
                    *generation = now;
                }
            }
        }
        self.move_timers(name, old, name);
    }

    fn move_timers(&mut self, from: &str, old: PluginVersion, to: &str) {
        let Some(new) = self.plugins.plugin(to).map(|p| p.version()) else {
            return;
        };
        let ExtensionState {
            timers,
            parked_timers,
            ..
        } = &mut self.extensions;
        for timer in timers.iter_mut().chain(parked_timers) {
            if timer.plugin == from && timer.version == old {
                timer.plugin = to.to_owned();
                timer.version = new;
            }
        }
    }

    /// Live module `name` runs in place of kept plugin `kept` from now on, and went on from its
    /// state, so the timers [`Self::rest_timers`] put aside go on in it.
    pub(crate) fn take_timers(&mut self, kept: &str, name: &str) {
        let Some(version) = self.plugins.plugin(name).map(|p| p.version()) else {
            return;
        };
        if !self.timers_go_on(name) || !self.plugins.rests(kept) {
            return;
        }
        let had = self.extensions.earlier_timers.get(kept);
        let had = had.and_then(|earlier| earlier.last()).into_iter();
        let had = had.flat_map(|(_, timers)| timers);
        let room = CAPACITY.saturating_sub(self.extensions.timers.len());
        let taken = had.take(room).map(|timer| Timer {
            plugin: name.to_owned(),
            version,
            ..timer.clone()
        });
        let taken: Vec<_> = taken.collect();
        self.extensions.timers.extend(taken);
    }

    /// Puts the timers of plugin `name` aside while it rests.
    pub(crate) fn rest_timers(&mut self, name: &str) {
        let Some(version) = self.plugins.plugin(name).map(|p| p.version()) else {
            return;
        };
        let timers = std::mem::take(&mut self.extensions.timers);
        let (own, others): (Vec<_>, _) = timers.into_iter().partition(|t| t.plugin == name);
        self.extensions.timers = others;
        let had = own.into_iter().filter(|t| t.version == version).collect();
        let earlier = &mut self.extensions.earlier_timers;
        earlier.insert(name.to_owned(), vec![(version.generation(), had)]);
    }

    /// Whether the running version of live module `name` keeps the timers of the version it
    /// went on from: it asks for timers, and did not begin at `init`.
    fn timers_go_on(&self, name: &str) -> bool {
        self.plugins.plugin(name).is_some_and(|p| {
            p.capabilities.externs.contains("editor.request_work")
                && p.live().is_some_and(|live| !live.from_init)
        })
    }

    /// Another version of live module `name` took over from `old`, and its state with it. That
    /// state may say that timers run, so they go on. A version that never asks for any is
    /// not told about them, and neither is one that began at `init`.
    pub(crate) fn carry_timers(&mut self, name: &str, old: PluginVersion) {
        let Some(new) = self.plugins.plugin(name).map(|p| p.version()) else {
            return;
        };
        if old == new {
            return;
        }
        let carried = self.timers_go_on(name);
        let of_old = |t: &Timer| t.plugin == name && t.version == old;
        let ExtensionState {
            timers,
            // Those of a version that stopped to ask the person.
            parked_timers,
            ..
        } = &mut self.extensions;
        let mut had = Vec::new();
        for timers in [timers, parked_timers] {
            had.extend(timers.iter().filter(|t| of_old(t)).cloned());
            timers.retain(|t| carried || !of_old(t));
            for timer in timers.iter_mut().filter(|t| of_old(t)) {
                timer.version = new;
            }
        }
        let earlier = &mut self.extensions.earlier_timers;
        let earlier = earlier.entry(name.to_owned()).or_default();
        earlier.push((old.generation(), had));
        let extra = earlier.len().saturating_sub(MAX_LIVE_HISTORY);
        earlier.drain(..extra);
    }

    /// Plugin `name` went back to the version that was generation `from`, with the state it
    /// had then. Its timers go on from there too.
    pub(crate) fn restore_timers(&mut self, name: &str, from: u64) {
        let Some(version) = self.plugins.plugin(name).map(|p| p.version()) else {
            return;
        };
        self.extensions.timers.retain(|t| t.plugin != name);
        let Some(earlier) = self.extensions.earlier_timers.get_mut(name) else {
            return;
        };
        let Some(at) = earlier.iter().rposition(|(number, _)| *number == from) else {
            return;
        };
        let had = earlier.drain(at..).next().map(|(_, had)| had);
        let had = had.into_iter().flatten();
        let had = had.map(|timer| Timer { version, ..timer }).collect();
        if still_runs(self, name, version) {
            self.start_timers(had);
        } else {
            self.extensions.parked_timers.extend(had);
        }
    }

    #[cfg(test)]
    pub(crate) fn running_timers(&self, plugin: &str) -> usize {
        let timers = self.extensions.timers.iter();
        timers
            .filter(|t| t.plugin == plugin && still_runs(self, &t.plugin, t.version))
            .count()
    }

    /// A paused module waits for the person, so its timers wake nobody.
    pub(crate) fn next_timer_deadline(&self) -> Option<Instant> {
        self.extensions
            .timers
            .iter()
            .filter(|timer| {
                !self.live_held(&timer.plugin) && still_runs(self, &timer.plugin, timer.version)
            })
            .map(|timer| timer.next)
            .min()
    }

    fn poll_timers_at(&mut self, now: Instant) {
        if self.extensions.timers.is_empty() {
            return;
        }
        let mut timers = std::mem::take(&mut self.extensions.timers);
        let mut budget = 2;
        timers.sort_by_key(|t| t.next);
        timers.retain_mut(|timer| {
            if self.live_held(&timer.plugin) {
                timer.next = timer.next.max(now + timer.period);
                return true;
            }
            if !still_runs(self, &timer.plugin, timer.version) {
                return false;
            }
            if now < timer.next || budget == 0 {
                return true;
            }
            budget -= 1;
            let name = &timer.plugin;
            timer.remaining -= 1;
            timer.tick += 1;
            // A tick that comes a little late does not make the next one late. After a
            // longer gap, such as sleep, the missed ones count as one.
            let late = now.duration_since(timer.next);
            let from = if late < timer.period { timer.next } else { now };
            timer.next = from + timer.period;
            let reply = WorkReply {
                id: timer.id.clone(),
                ok: true,
                payload_json: timer.tick.to_string(),
            };
            let snap = self.plugin_snapshot(name);
            let result = self.plugins.deliver_compute(name, reply, &snap);
            self.apply_dispatch(name, result, self.source_revision());
            timer.remaining > 0
        });
        self.extensions.timers = timers;
    }

    pub(crate) fn poll_compute(&mut self) {
        self.poll_timers_at(Instant::now());
        while let Some(worker) = &mut self.extensions.compute {
            let Ok((target, result)) = worker.rx.try_recv() else {
                break;
            };
            worker.pending -= 1;
            let name = &target.plugin;
            if !target.current(self) {
                continue;
            }
            match result {
                Ok(reply) => {
                    let snap = self.plugin_snapshot(name);
                    let run = self.plugins.deliver_compute(name, reply, &snap);
                    self.apply_dispatch(name, run, target.source);
                }
                Err(e) => self.status(
                    Severity::Warning,
                    format!(
                        "{name} compute failed · {}",
                        e.chars().take(200).collect::<String>()
                    ),
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{controller::ControllerOptions, test_dir};
    use zeile_core::LanguageId;
    use zeile_protocol::Action;

    const PLUGIN: &str = r#"
import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, event: editor.Event) -> editor.StateEnvelope uses [editor.request_work, editor.set_status] {
    if let editor.Event::Action(a) = event {
        let _ = editor.request_work(editor.WorkRequest(id: a.name, kind: "zeile.compute"))
    }
    if let editor.Event::WorkDone(id, payload) = event {
        let _ = editor.set_status("forbidden")
        return editor.StateEnvelope(json: payload)
    }
    state
}
pub pure fn work(req: editor.WorkRequest) -> editor.WorkReply {
    editor.WorkReply(id: req.id, payload_json: "42")
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "Worker") }
"#;

    #[test]
    fn timers_coalesce_cancel_and_outlive_edits_but_not_their_plugin() {
        let mut c = Controller::new(ControllerOptions::isolated(test_dir("timers")));
        c.open_scratch("first", "a", LanguageId::Plain);
        let plugin = PLUGIN.replace(
            r#"editor.WorkRequest(id: a.name, kind: "zeile.compute")"#,
            r#"editor.timer("count", 100, a.int_arg)"#,
        );
        c.plugins.load_from_source("proof", &plugin).unwrap();
        c.plugins.approve_plugin("proof").unwrap();
        let start = |c: &mut Controller, n| {
            c.dispatch_plugin_action("proof", Action::new("go").with_int(n))
        };
        // A late tick does not put off the ones after it.
        start(&mut c, 3);
        let first = c.extensions.timers[0].next;
        c.poll_timers_at(first + Duration::from_millis(60));
        let second = first + Duration::from_millis(100);
        assert_eq!(c.extensions.timers[0].next, second);
        c.poll_timers_at(second + Duration::from_millis(100));
        assert_eq!(
            c.extensions.timers[0].next,
            second + Duration::from_millis(200)
        );
        start(&mut c, 0);
        c.plugins.unload("proof");
        c.plugins.load_from_source("proof", &plugin).unwrap();
        c.plugins.approve_plugin("proof").unwrap();
        start(&mut c, 3);
        start(&mut c, 2);
        assert_eq!(c.extensions.timers.len(), 1);
        let due = c.extensions.timers[0].next;
        assert_eq!(zeile_ui_rune::EditorHost::next_plugin_tick(&c), Some(due));
        c.poll_timers_at(due - Duration::from_millis(1));
        assert_eq!(c.plugins.plugin("proof").unwrap().state.json, "{}");
        c.poll_timers_at(due + Duration::from_secs(30));
        assert_eq!(c.plugins.plugin("proof").unwrap().state.json, "1");
        assert!(c.ws.status().unwrap().text.contains("write refused"));
        c.poll_timers_at(due + Duration::from_secs(31));
        assert_eq!(c.plugins.plugin("proof").unwrap().state.json, "2");
        assert!(c.extensions.timers.is_empty());
        assert_eq!(zeile_ui_rune::EditorHost::next_plugin_tick(&c), None);
        start(&mut c, 1);
        start(&mut c, 0);
        assert!(c.extensions.timers.is_empty());
        start(&mut c, 1);
        c.open_scratch("other", "b", LanguageId::Plain);
        c.poll_timers_at(due + Duration::from_secs(32));
        assert!(c.extensions.timers.is_empty(), "it was the last tick");
        assert_eq!(c.plugins.plugin("proof").unwrap().state.json, "1");
        start(&mut c, 5);
        c.plugins
            .load_from_source("proof", &format!("{plugin}\n// newer"))
            .unwrap();
        assert_eq!(c.next_timer_deadline(), None, "nobody left to wake");
        c.poll_timers_at(due + Duration::from_secs(64));
        assert!(c.extensions.timers.is_empty(), "nobody left to tell");
    }

    #[test]
    fn an_action_that_edits_starts_and_ends_its_timer() {
        let mut c = Controller::new(ControllerOptions::isolated(test_dir("timer-edits")));
        c.open_scratch("first", "a", LanguageId::Plain);
        let plugin = PLUGIN
            .replace(
                r#"editor.WorkRequest(id: a.name, kind: "zeile.compute")"#,
                r#"editor.timer("count", 60000, a.int_arg)"#,
            )
            .replace(
                "uses [editor.request_work",
                "uses [editor.propose_edit, editor.buffer_id, editor.request_work",
            )
            .replace(
                "    state\n}",
                "    let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")\n    state\n}",
            );
        c.plugins.load_from_source("proof", &plugin).unwrap();
        c.plugins.approve_plugin("proof").unwrap();
        for (count, text, timers) in [(5, "!a", 1), (0, "!!a", 0)] {
            c.dispatch_plugin_action("proof", Action::new("go").with_int(count));
            assert_eq!(c.ws.active_text().unwrap().to_string(), text);
            assert_eq!(c.extensions.timers.len(), timers);
        }
    }

    #[test]
    fn a_waiting_update_keeps_what_the_running_version_started() {
        let dir = test_dir("waiting-update");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        c.open_scratch("first", "a", LanguageId::Plain);
        // A timer that no real time in this test reaches.
        let source = PLUGIN.replace(
            r#"let _ = editor.request_work(editor.WorkRequest(id: a.name, kind: "zeile.compute"))"#,
            r#"let _ = editor.request_work(if a.name == "timer" { editor.timer("count", 60000, 5) } else { editor.WorkRequest(id: a.name, kind: "zeile.compute") })"#,
        );
        let path = dir.join("proof.mr");
        std::fs::write(&path, &source).unwrap();
        c.plugins.load_from_file("proof", &path).unwrap();
        c.plugins.approve_plugin("proof").unwrap();
        c.dispatch_plugin_action("proof", Action::new("timer"));
        c.dispatch_plugin_action("proof", Action::new("before"));

        let update = source
            .replace(
                "uses [editor.request_work",
                "uses [editor.git_commit, editor.request_work",
            )
            .replace(
                "    state\n}",
                "    let _ = editor.git_commit(\"x\")\n    state\n}",
            );
        std::fs::write(&path, update).unwrap();
        c.plugins.reload_plugin("proof").unwrap();
        assert!(c.plugins.plugin("proof").unwrap().has_pending_reload());
        let state = |c: &Controller| c.plugins.plugin("proof").unwrap().state.json.clone();
        let reply = |c: &mut Controller| {
            let start = Instant::now();
            while c.extensions.compute.as_ref().unwrap().pending != 0 {
                c.poll_compute();
                assert!(start.elapsed().as_secs() < 5);
                std::thread::yield_now();
            }
        };
        reply(&mut c);
        assert_eq!(state(&c), "42", "a reply it asked for before");
        c.poll_timers_at(Instant::now() + Duration::from_secs(61));
        assert_eq!(state(&c), "1", "its timer goes on");
        c.dispatch_plugin_action("proof", Action::new("meanwhile"));
        reply(&mut c);
        assert_eq!(state(&c), "42", "and it can ask for more");

        // Once the update runs, nothing the old version asked for reaches it.
        c.poll_timers_at(Instant::now() + Duration::from_secs(200));
        assert_eq!(state(&c), "2");
        c.dispatch_plugin_action("proof", Action::new("late"));
        c.plugins.approve_plugin("proof").unwrap();
        reply(&mut c);
        c.poll_timers_at(Instant::now() + Duration::from_secs(900));
        assert_eq!(state(&c), "2");
        assert!(c.extensions.timers.is_empty());
    }

    #[test]
    fn background_compute_is_read_only_and_discards_stale_results() {
        let mut c = Controller::new(ControllerOptions::isolated(test_dir("background")));
        c.open_scratch("first", "a", LanguageId::Plain);
        c.plugins.load_from_source("proof", PLUGIN).unwrap();
        c.plugins.approve_plugin("proof").unwrap();
        let wait = |c: &mut Controller| {
            let start = std::time::Instant::now();
            while c.extensions.compute.as_ref().unwrap().pending != 0 {
                c.poll_compute();
                assert!(start.elapsed().as_secs() < 5);
                std::thread::yield_now();
            }
        };
        c.dispatch_plugin_action("proof", Action::new("one"));
        c.open_scratch("other", "b", LanguageId::Plain);
        wait(&mut c);
        assert_eq!(c.plugins.plugin("proof").unwrap().state.json, "{}");
        c.dispatch_plugin_action("proof", Action::new("two"));
        wait(&mut c);
        assert_eq!(c.plugins.plugin("proof").unwrap().state.json, "42");
        assert!(c.ws.status().unwrap().text.contains("write refused"));
    }
}
