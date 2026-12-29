//! Live sessions: a person or a coding agent changes the editor while it runs.
//!
//! Every client sends the same requests over the local socket ([`zeile_protocol::live`]),
//! and this is the one place that answers them. The rules it keeps:
//!
//! - A session is let in once, by the person in front of the window ([`session`]). What a
//!   module may do is decided when it is prepared, by scope and the usual prompt.
//! - The UI thread never compiles. [`work`] prepares a change on a worker against a pinned
//!   snapshot, and the swap here is a few assignments.
//! - Appearance changes are laid over the person's config and never written ([`style`]).
//! - No request can approve, answer a prompt, write a file, run an editor command or touch
//!   what another session made. Only `LiveCmd`, which the window's own controls send, can
//!   undo anybody's change, keep it ([`keep`]) or end a session.
//! - A change never moves focus, the caret or the scroll position. Panels come and go; the
//!   keyboard stays where the person left it.

mod edit;
pub(crate) mod guide;
mod keep;
mod keys;
mod picture;
mod prompt;
mod saved;
mod scene;
mod session;
mod sheet;
mod style;
#[cfg(all(test, unix))]
mod tests;
pub(crate) mod work;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use zeile_core::{BufferId, Severity};
use zeile_plugin_host::playground::MAX_PLAYGROUND_EXPRESSION_BYTES;
use zeile_plugin_host::{ApprovalRequest, LiveRollback, LiveUndo};
use zeile_protocol::live::{
    LiveAnswer, LiveDiagnostic, LiveError, LiveErrorCode, LiveHealth, LiveModule, LiveOutcome,
    LivePlace, LiveReply, LiveRequest, LiveStatus, live_plugin_name,
};
use zeile_protocol::{POPUP_SURFACES, PanelLayout, PluginView, REPLACEABLE_SURFACES, SidebarSide};
use zeile_services::live::{LiveConn, LiveEvent, LiveServer};
use zeile_ui_rune::{
    LIVE_KEYS, LiveChangeState, LiveChangeView, LiveClientView, LiveCmd, LiveEvalView,
    LiveLayoutRequest, LiveModuleLayout, LiveNews, LivePermission, LivePulse, LivePulseTarget,
    LiveUi,
};

use self::style::Before;
pub(crate) use self::style::check_look_setting;
pub(crate) use self::work::bare;
use self::work::{Put, Task};
use crate::controller::{Controller, PROMPT_GUARD};
use crate::plugin_storage::Entries;
use crate::plugins::PartStates;
use crate::replacements::Surface;

/// The session name of the person in front of the window. No client can get it: theirs
/// are numbered.
pub(crate) const PERSON: &str = zeile_ui_rune::StyleOwner::PERSON;
/// The person as the author of a change.
const YOU: &str = "You";
/// Time one frame spends on requests before it lets the window paint.
const CALL_BUDGET: Duration = Duration::from_millis(2);
/// How long an answer waits to learn where its module was painted.
const LAYOUT_WAIT: Duration = Duration::from_millis(450);
/// A prompt that a live change raises waits for this pause in typing. Until then the bar says
/// that there is a question.
const PROMPT_QUIET: Duration = Duration::from_secs(3);
/// Changes listed in the timeline.
const MAX_CHANGES: usize = 200;
/// Outlines kept for the window to draw.
const MAX_PULSES: usize = 8;
/// What a session did when it changed settings.
const CHANGED_LOOK: &str = "changed how the window looks";
/// How long an answer stays once the person is back at the keyboard.
const NEWS_FOR: Duration = Duration::from_secs(20);
/// Panels the window docks besides the sidebar.
pub(crate) const MAX_DOCKS: usize = 4;

/// Where an answer goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Caller {
    conn: LiveConn,
    id: u64,
}

/// One change in the timeline.
struct Change {
    id: u64,
    session: String,
    client: String,
    /// The plugin name, or empty for a change of style.
    module: String,
    note: String,
    generation: u64,
    state: LiveChangeState,
    /// The person wrote it. `session` is the owner of the module.
    yours: bool,
    /// For a change of style: what the session's overrides were.
    before: Before,
}

impl Change {
    /// A change of style that no longer changes anything.
    fn is_empty_style(&self) -> bool {
        self.module.is_empty() && self.before.settings.is_empty() && self.before.sheet.is_none()
    }
}

/// Who a change comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Author {
    Client(Caller),
    /// The person wrote it in a tab.
    Person,
    /// The person's approval started what waited.
    Approved,
}

/// What committing a change means besides the module itself.
struct Committed {
    /// The module did not run this version before.
    new: bool,
    author: Author,
    note: String,
    /// Where the module was before, if it existed.
    place: Option<LivePlace>,
}

/// An answer that is complete but for the painted rectangles.
struct LayoutWait {
    caller: Caller,
    /// `None` asks about the window.
    module: Option<Box<LiveModule>>,
    /// The layout request it is part of.
    request: Option<u64>,
    until: Instant,
}

/// Live sessions, their changes, and the worker that prepares modules.
#[derive(Default)]
pub(crate) struct LiveState {
    server: Option<LiveServer>,
    /// What the window shows, once live sessions are on offer.
    ui: Option<LiveUi>,
    dirty: bool,
    paused: bool,
    pub(crate) ask_requested: bool,
    /// The person writes in the Ask field, which a prompt would close.
    questions_held: bool,
    sessions: session::Sessions,
    pub(crate) work: work::Work,
    /// Approved changes that wait for the end of a pause.
    held: Vec<(String, Task)>,
    style: style::Overlay,
    personal: sheet::Personal,
    /// The `style` of `config.mr` when live sheets were last compared with it, with the
    /// config's generation.
    config_sheet: Option<(u64, zeile_protocol::StyleSheet)>,
    keys: keys::Keys,
    /// Oldest first.
    changes: Vec<Change>,
    pulses: Vec<LivePulse>,
    waits: Vec<LayoutWait>,
    last_id: u64,
    /// What live modules saved. Never on disk.
    pub(crate) saved: BTreeMap<String, saved::Saved>,
    /// Live modules in the order they took their place, the latest last.
    placed: Vec<String>,
    /// A live module shown in the sidebar for the panel it replaces, and that panel.
    stands_in: Option<(String, String)>,
    /// The live panel a pause took out of the sidebar.
    paused_panel: Option<String>,
    /// Installed copies that wait for approval.
    keeping: BTreeMap<String, keep::Keeping>,
    /// Modules the person edits in a tab.
    tabs: BTreeMap<BufferId, edit::Tab>,
    /// Questions that opened on their own already and still wait.
    opened: Vec<Question>,
    /// When the person last said no to a change.
    denied_at: Option<Instant>,
    /// What came of the last permission, until its agent has looked again.
    answered: Option<prompt::Answered>,
    /// When the agent of a thread last changed something, by [`Controller::live_mark`]. Its
    /// session may be gone when the card needs this.
    touched: BTreeMap<String, u64>,
    /// Wishes that reached no agent, for the field to give them back.
    refused_asks: u64,
    news: Option<News>,
}

/// One version of a module that waits for the person's permission.
struct Question {
    module: String,
    source_hash: String,
    /// The same source asks for more once its session may do less.
    asks: BTreeSet<String>,
}

impl Question {
    fn is(&self, request: &ApprovalRequest) -> bool {
        self.module == request.name
            && self.source_hash == request.source_hash
            && self.asks == request.added_capabilities
    }
}

/// What an agent said when it was done.
struct News {
    view: LiveNews,
    /// The changes it is about.
    about: Vec<u64>,
    since: Instant,
    /// When the person typed again, and so may have seen it.
    met: Option<Instant>,
}

impl News {
    /// A question, a failure and a wish that was dropped wait for the person.
    fn until(&self) -> Option<Instant> {
        self.met
            .filter(|_| {
                let v = &self.view;
                !v.asks && !v.failed && !v.stopped && v.needs.is_none()
            })
            .map(|met| met + NEWS_FOR)
    }
}

impl LiveState {
    fn id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    /// The window has to hear about something.
    pub(crate) fn changed(&mut self) {
        self.dirty = true;
    }

    fn pulse(&mut self, target: LivePulseTarget, client: String) {
        let id = self.id();
        self.pulses.push(LivePulse { id, target, client });
        let extra = self.pulses.len().saturating_sub(MAX_PULSES);
        self.pulses.drain(..extra);
        self.dirty = true;
    }

    fn start_eval(&mut self, expression: &str) {
        if let Some(ui) = &mut self.ui {
            ui.eval = Some(LiveEvalView {
                expression: expression.to_owned(),
                result: None,
            });
        }
        self.dirty = true;
    }

    /// Shows a result unless the person has asked something else since.
    fn show_eval(&mut self, expression: &str, result: Result<String, String>) {
        if let Some(eval) = self.ui.as_mut().and_then(|ui| ui.eval.as_mut())
            && eval.expression == expression
        {
            eval.result = Some(result);
        }
        self.dirty = true;
    }

    /// `session` changed something, or took it away.
    fn touch(&mut self, session: &str) {
        let now = self.id();
        if let Some(thread) = self.sessions.thread(session) {
            self.touched.insert(thread.to_owned(), now);
        }
    }

    fn record(&mut self, change: Change) {
        if !change.yours {
            self.touch(&change.session);
        }
        self.changes.push(change);
        while self.changes.len() > MAX_CHANGES {
            // What still waits for the person is needed for their answer.
            let waits = |c: &Change| {
                let newest = self.changes.iter().rfind(|other| other.module == c.module);
                c.state == LiveChangeState::Waiting && newest.is_some_and(|n| n.id == c.id)
            };
            let oldest = self.changes.iter().position(|c| !waits(c));
            self.changes.remove(oldest.unwrap_or_default());
        }
        self.dirty = true;
    }

    /// The buffers are gone, and their ids are given out again.
    pub(crate) fn forget_tabs(&mut self) {
        self.tabs.clear();
    }

    /// What live module `module` has saved in the project at `root`.
    pub(crate) fn storage(&self, module: &str, root: &Path) -> Arc<Entries> {
        let saved = self.saved.get(module);
        saved.map(|s| s.entries(root)).unwrap_or_default()
    }
}

fn paused_error() -> LiveError {
    LiveError::new(
        LiveErrorCode::Paused,
        "The person paused live changes. Nothing can change until they resume in the Zeile \
         window.",
    )
}

fn warning(message: impl Into<String>) -> LiveDiagnostic {
    LiveDiagnostic {
        severity: "warning".into(),
        message: message.into(),
        ..LiveDiagnostic::default()
    }
}

const fn side_of(place: &LivePlace) -> Option<SidebarSide> {
    match place {
        LivePlace::Left => Some(SidebarSide::Left),
        LivePlace::Right => Some(SidebarSide::Right),
        LivePlace::Top => Some(SidebarSide::Top),
        LivePlace::Bottom => Some(SidebarSide::Bottom),
        LivePlace::Floating => Some(SidebarSide::Floating),
        LivePlace::Surfaces | LivePlace::Replace(_) => None,
    }
}

const fn place_at(side: SidebarSide) -> LivePlace {
    match side {
        SidebarSide::Left => LivePlace::Left,
        SidebarSide::Right => LivePlace::Right,
        SidebarSide::Top => LivePlace::Top,
        SidebarSide::Bottom => LivePlace::Bottom,
        SidebarSide::Floating => LivePlace::Floating,
    }
}

/// Names of icons that do not exist draw nothing, so whoever sent them has to hear it.
fn icon_advice(view: &PluginView) -> Vec<LiveDiagnostic> {
    let nodes = view.panel.nodes.iter();
    let icons: BTreeSet<&str> = nodes
        .chain(view.surfaces.iter().map(|s| &s.node))
        .map(|node| node.icon.as_str())
        // A drawing says there how it may be dragged.
        .filter(|icon| !icon.is_empty() && !icon.starts_with("drag"))
        .filter(|icon| !zeile_ui_rune::icon_exists(icon))
        .collect();
    let unknown = icons.into_iter().take(8);
    unknown
        .map(|icon| {
            warning(format!(
                "There is no icon `{icon}`, so nothing is drawn there. Close ones: {}.",
                close_icons(icon).join(", ")
            ))
        })
        .collect()
}

/// The three existing icon names that share most words with `name`, or most letters.
fn close_icons(name: &str) -> Vec<&'static str> {
    let words: Vec<&str> = name.split('-').collect();
    let mut icons: Vec<_> = zeile_ui_rune::icon_names()
        .map(|icon| {
            let shared = icon.split('-').filter(|w| words.contains(w)).count();
            ((Reverse(shared), edits(name, icon)), icon)
        })
        .collect();
    icons.sort_unstable();
    icons.into_iter().take(3).map(|(_, icon)| icon).collect()
}

/// How many letters to add, drop or replace to get from `a` to `b`.
fn edits(a: &str, b: &str) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.bytes().enumerate() {
        let mut corner = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.bytes().enumerate() {
            let next = (corner + usize::from(x != y))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            corner = std::mem::replace(&mut row[j + 1], next);
        }
    }
    row[b.len()]
}

/// Refuses parts of the window that decide what agents may do.
fn check_place(place: Option<&LivePlace>) -> Result<(), LiveError> {
    let Some(LivePlace::Replace(id)) = place else {
        return Ok(());
    };
    let own = [Surface::AgentStudio.id(), Surface::AgentPanel.id()];
    if own.contains(&id.as_str()) {
        return Err(LiveError::new(
            LiveErrorCode::Refused,
            format!(
                "`{id}` cannot be replaced: the person answers agents there. Use `right` instead."
            ),
        ));
    }
    let known: Vec<&str> = [REPLACEABLE_SURFACES, POPUP_SURFACES]
        .concat()
        .into_iter()
        .filter(|s| !own.contains(s))
        .collect();
    if known.contains(&id.as_str()) {
        return Ok(());
    }
    Err(LiveError::new(
        LiveErrorCode::NotFound,
        format!(
            "There is no part of the window with that name. A module can replace: {}",
            known.join(", ")
        ),
    ))
}

impl Controller {
    /// Offers live sessions on a socket in `dir`. Only a window with a person in front of
    /// it does this.
    pub fn start_live(&mut self, dir: &Path) -> std::io::Result<()> {
        let slot = self.waker.clone();
        let waker = Arc::new(move || {
            if let Some(wake) = slot.lock().ok().and_then(|w| w.clone()) {
                wake();
            }
        });
        let server = LiveServer::start(dir, &self.root, env!("CARGO_PKG_VERSION"), waker)?;
        self.live.server = Some(server);
        self.live.ui = Some(LiveUi::default());
        self.live.changed();
        Ok(())
    }

    /// The socket clients connect to, while live sessions are on offer.
    #[cfg(test)]
    pub(crate) fn live_socket(&self) -> Option<&Path> {
        self.live.server.as_ref().map(LiveServer::socket)
    }

    /// Closes the socket, so no client can start anything during shutdown.
    pub(crate) fn stop_live(&mut self) {
        self.live.server = None;
        self.live.ui = None;
    }

    /// Live sessions are on offer, and nothing holds them back.
    pub(crate) const fn live_runs(&self) -> bool {
        self.live.ui.is_some() && !self.live.paused
    }

    pub(crate) const fn live_ui(&self) -> Option<&LiveUi> {
        self.live.ui.as_ref()
    }

    /// Whether `name` belongs to a live session. Names do not tell: an installed plugin
    /// may start with the same letters.
    pub(crate) fn is_live(&self, name: &str) -> bool {
        self.plugins
            .plugin(name)
            .is_some_and(|p| p.live().is_some())
    }

    /// Whether a pause holds plugin `name` back.
    pub(crate) fn live_held(&self, name: &str) -> bool {
        self.live.paused && self.is_live(name)
    }

    /// Tells the person who opens `name` that a pause holds it back.
    pub(crate) fn say_live_held(&mut self, name: &str) -> bool {
        let held = self.live_held(name);
        if held {
            self.status(
                Severity::Info,
                format!("{name} is paused. Resume live changes to open it."),
            );
        }
        held
    }

    // ----- the loop --------------------------------------------------------------------

    pub(crate) fn poll_live(&mut self) {
        self.finish_work();
        self.settle_live_sheets();
        if self.live.ui.is_none() {
            return;
        }
        self.receive_live_events();
        self.settle_live_style();
        self.retry_failing_modules();
        self.show_rollbacks();
        self.follow_live_tabs();
        self.review_live_prompt();
        self.expire_layout_waits(Instant::now());
        self.request_layout();
        self.age_news(Instant::now());
        self.publish_live();
    }

    fn age_news(&mut self, now: Instant) {
        let input = self.studio.last_input;
        let Some(news) = &mut self.live.news else {
            return;
        };
        news.met = news.met.or(input.filter(|at| *at > news.since));
        if news.until().is_some_and(|until| now >= until) {
            self.live.news = None;
            self.live.changed();
        }
    }

    /// Marks this moment, to tell later what was changed after it.
    pub(crate) const fn live_mark(&self) -> u64 {
        self.live.last_id
    }

    /// Shows what the agent of `thread` said, with the modules it changed after `mark`.
    pub(crate) fn show_live_news(&mut self, thread: &str, mark: u64, mut view: LiveNews) {
        let touched = self.live.touched.remove(thread).is_some_and(|at| at > mark);
        let session = self.live.sessions.of_thread(thread).map(|s| s.id.clone());
        let changes = self.live.changes.iter().rev();
        let made = |c: &&Change| c.id > mark && !c.yours && session.as_ref() == Some(&c.session);
        let mut about = Vec::new();
        let mut failed = true;
        for c in changes.filter(made) {
            about.push(c.id);
            failed &= matches!(c.state, LiveChangeState::RolledBack(_));
            let module = !c.module.is_empty() && keys::session_of(&c.module).is_none();
            if module && !view.modules.contains(&c.module) {
                view.modules.push(c.module.clone());
            }
        }
        view.unchanged = !touched || failed && !about.is_empty();
        if let Some(answered) = self.live.answered.take()
            && session.as_ref() == Some(&answered.session)
        {
            answered.tell(&mut view);
        }
        view.id = self.live.id();
        thread.clone_into(&mut view.thread);
        self.live.news = Some(News {
            view,
            about,
            since: Instant::now(),
            met: None,
        });
        self.live.changed();
    }

    #[cfg(test)]
    pub(crate) fn live_news(&self) -> Option<&LiveNews> {
        self.live.news.as_ref().map(|n| &n.view)
    }

    fn drop_news(&mut self) {
        if self.live.news.take().is_some() {
            self.live.changed();
        }
    }

    /// Change `id` was taken back, so what its agent said about it is no longer true.
    fn drop_news_of(&mut self, id: u64) {
        let news = self.live.news.as_ref();
        if news.is_some_and(|n| n.about.contains(&id)) {
            self.drop_news();
        }
    }

    /// Module `name` is gone, and with it every change of it.
    fn forget_changes(&mut self, name: &str) {
        let changes = std::mem::take(&mut self.live.changes).into_iter();
        let (gone, left): (Vec<_>, _) = changes.partition(|c| c.module == name);
        self.live.changes = left;
        for change in gone {
            self.drop_news_of(change.id);
        }
    }

    /// When [`Self::poll_live`] has something to do without anybody calling.
    pub(crate) fn next_live_tick(&self) -> Option<Instant> {
        self.live.ui.as_ref()?;
        let layout = self.live.waits.iter().map(|w| w.until);
        let retry = self
            .plugins
            .active_plugins()
            .filter(|p| p.live().is_some())
            .filter_map(|p| self.view_retry_at(&p.name));
        let quiet = self.studio.last_input.map(|at| at + PROMPT_QUIET);
        let denied = self.live.denied_at.map(|at| at + session::DENIED_FOR);
        // One that cannot open yet has no time either: what it waits for wakes the window.
        let opens = self.live_question_opens();
        let prompt = opens.then(|| quiet.max(denied)).flatten();
        let ready = self
            .prompt
            .as_ref()
            .filter(|p| p.ui.ask.as_ref().is_some_and(|ask| !ask.ready))
            .map(|p| p.opened_at + PROMPT_GUARD);
        let news = self.live.news.as_ref().and_then(News::until);
        layout
            .chain(retry)
            .chain(prompt)
            .chain(ready)
            .chain(news)
            .min()
    }

    fn receive_live_events(&mut self) {
        let begun = Instant::now();
        while let Some(event) = self.live.server.as_ref().and_then(LiveServer::try_recv) {
            match event {
                LiveEvent::Call(call) => {
                    let caller = Caller {
                        conn: call.conn,
                        id: call.id,
                    };
                    self.live_call(caller, call.request);
                }
                LiveEvent::Closed(conn) => self.live_closed(conn),
            }
            if begun.elapsed() > CALL_BUDGET {
                // The rest can wait for the next frame, which must come.
                if let Some(wake) = self.waker.lock().ok().and_then(|w| w.clone()) {
                    wake();
                }
                return;
            }
        }
    }

    fn live_closed(&mut self, conn: LiveConn) {
        self.live.sessions.hung_up(conn);
        self.live.work.forget_caller(|c| c.conn == conn);
        self.live.waits.retain(|w| w.caller.conn != conn);
        self.sweep_sessions();
        self.live.changed();
    }

    fn sweep_sessions(&mut self) {
        let owners: BTreeSet<String> = self
            .plugins
            .live_modules()
            .into_iter()
            .map(|m| m.session)
            .collect();
        self.live.sessions.sweep(|id| owners.contains(id));
    }

    fn answer(&self, to: Caller, result: Result<LiveAnswer, LiveError>) {
        if let Some(server) = &self.live.server {
            let outcome = match result {
                Ok(answer) => LiveOutcome::Ok(answer),
                Err(e) => LiveOutcome::Error(e),
            };
            server.reply(to.conn, LiveReply { id: to.id, outcome });
        }
    }

    // ----- requests --------------------------------------------------------------------

    fn live_call(&mut self, caller: Caller, request: LiveRequest) {
        if matches!(request, LiveRequest::Hello { .. }) {
            self.hello(caller, request);
            return;
        }
        let Some(session) = self
            .live
            .sessions
            .of_conn(caller.conn)
            .map(|s| s.id.clone())
        else {
            let e = LiveError::new(LiveErrorCode::Denied, "This session has ended.");
            self.answer(caller, Err(e));
            return;
        };
        let changes = matches!(
            request,
            LiveRequest::Put { .. }
                | LiveRequest::Style { .. }
                | LiveRequest::Bind { .. }
                | LiveRequest::Send { .. }
                | LiveRequest::Undo { .. }
                | LiveRequest::Remove { .. }
        );
        if changes && self.live.paused {
            self.answer(caller, Err(paused_error()));
            return;
        }
        self.live.answered.take_if(|a| a.session == session);
        let work = matches!(request, LiveRequest::Put { .. } | LiveRequest::Eval { .. });
        if work && self.live.work.is_full(&session) {
            let e = LiveError::new(
                LiveErrorCode::Limit,
                "Zeile is still busy with earlier requests. Wait a moment and send this again.",
            );
            self.answer(caller, Err(e));
            return;
        }
        self.live.changed();
        let result = match request {
            LiveRequest::Hello { .. } => return,
            LiveRequest::Status => Ok(self.live_status(&session)),
            LiveRequest::Api { query } => {
                self.live
                    .sessions
                    .busy_with(&session, "is looking something up");
                Ok(LiveAnswer::Text {
                    text: guide::api(&query),
                })
            }
            LiveRequest::Source { name } => self.live_source_text(&session, &name),
            LiveRequest::Put {
                name,
                source,
                base,
                place,
                reset,
                dry_run,
                note,
            } => match check_place(place.as_ref()) {
                Ok(()) => {
                    let doing = if dry_run { "checking" } else { "changing" };
                    let shown = live_plugin_name(&name).unwrap_or_default();
                    self.live
                        .sessions
                        .acted(&session, format!("is {doing} {}", bare(&shown)));
                    let put = Put {
                        caller,
                        session,
                        source,
                        base,
                        place,
                        reset,
                        dry_run,
                        note: one_line(&note),
                    };
                    self.queue_put(&name, put);
                    return;
                }
                Err(e) => Err(e),
            },
            LiveRequest::Bind { keys } => self.bind_live_keys(&session, keys),
            LiveRequest::Style { settings, sheet } => self
                .change_live_style(&session, settings, &sheet)
                .map(|()| self.live_status(&session)),
            LiveRequest::Eval { expression, module } => {
                let name = module.as_deref().and_then(live_plugin_name);
                // One that is too long is refused below, whatever it could see.
                let short = expression.len() <= MAX_PLAYGROUND_EXPRESSION_BYTES;
                let (snapshot, _) = self.live_snapshot(
                    name.as_deref().unwrap_or_default(),
                    if short { &expression } else { "" },
                    &BTreeSet::new(),
                );
                let scope = self.live.sessions.scope(&session);
                let job = self.plugins.eval_job(
                    &session,
                    scope,
                    module.as_deref(),
                    &expression,
                    snapshot,
                );
                match job {
                    Ok(job) => {
                        self.evaluate_for(caller, session, job);
                        return;
                    }
                    Err(e) => Err(e),
                }
            }
            LiveRequest::Look { name: None } => {
                self.wait_for_layout(caller, None);
                return;
            }
            LiveRequest::Look { name: Some(name) } => match self.look(&session, &name) {
                Ok(module) => {
                    self.live
                        .sessions
                        .busy_with(&session, &format!("is checking {}", bare(&module.name)));
                    self.wait_for_layout(caller, Some(module));
                    return;
                }
                Err(e) => Err(e),
            },
            LiveRequest::Picture { name } => match self.look(&session, &name) {
                Ok(mut module) => {
                    self.live
                        .sessions
                        .busy_with(&session, &format!("is checking {}", bare(&module.name)));
                    module.picture = self.picture_of(&module);
                    self.wait_for_layout(caller, Some(module));
                    return;
                }
                Err(e) => Err(e),
            },
            LiveRequest::Send { name, action } => {
                let name = live_plugin_name(&name).unwrap_or(name);
                let snapshot = self.plugin_snapshot(&name);
                self.plugins
                    .send_live(&session, &name, action, &snapshot)
                    .and_then(|press| {
                        self.refresh_plugin_now(&name);
                        self.live
                            .sessions
                            .acted(&session, format!("tried {}", bare(&name)));
                        let mut module = self.look(&session, &name)?;
                        module.effects = press.effects;
                        if let Some((view, state)) = press.taken_back {
                            (module.view, module.state) = (view, state);
                            let timer = if self.has_timer(&module.name) {
                                "; its timer still runs"
                            } else {
                                ""
                            };
                            let told = format!(
                                "Test only. The {} in the window did not change{timer}. The \
                                 answer shows what a press by the person would lead to.",
                                prompt::thing(&module.name, &module.place)
                            );
                            module.diagnostics.insert(0, warning(told));
                        }
                        Ok(LiveAnswer::Module(module))
                    })
            }
            LiveRequest::Undo { name } => {
                let name = name.map(|n| live_plugin_name(&n).unwrap_or(n));
                self.undo_for_session(&session, name.as_deref())
            }
            LiveRequest::Remove { name } => {
                let own = self.own_module(&session, &name);
                own.and_then(|name| self.plugins.remove_live(Some(&session), &name))
                    .map(|name| {
                        self.forget_changes(&name);
                        self.live.touch(&session);
                        self.live_module_gone(&name);
                        self.arrange_live_modules();
                        self.live
                            .sessions
                            .acted(&session, format!("removed {}", bare(&name)));
                        LiveAnswer::Text {
                            text: format!("Removed {name}."),
                        }
                    })
            }
        };
        self.answer(caller, result);
    }

    /// A session hears about its own modules only. What another one built, and why it
    /// failed, may hold what only that session was allowed to read.
    fn live_status(&self, session: &str) -> LiveAnswer {
        let own = self.live.sessions.get(session);
        let mut modules = self.plugins.live_modules();
        modules.retain(|m| m.session == session);
        for module in &mut modules {
            if let LiveHealth::RolledBack { reason, .. } = &mut module.health
                && let Err(e) = self.plugins.may_see_live(session, &module.name)
            {
                *reason = e.message;
            }
        }
        LiveAnswer::Status(LiveStatus {
            scope: self.live.sessions.scope(session),
            modules,
            style: own.map(|s| s.style.clone()).unwrap_or_default(),
            sheet: own.map(|s| s.sheet.clone()).unwrap_or_default(),
            paused: self.live.paused,
            kept: self.plugins.kept_plugins(),
            keys: own.map(|s| s.keys.clone()).unwrap_or_default(),
            keys_waiting: self.keys_waiting_for(session),
        })
    }

    /// The person's or another session's module may hold what only they were allowed to
    /// read, so a session sees its own.
    fn own_module(&self, session: &str, name: &str) -> Result<String, LiveError> {
        let missing = || self.plugins.no_live_module(name);
        let live = live_plugin_name(name).ok_or_else(missing)?;
        let owner = self
            .plugins
            .plugin(&live)
            .and_then(|p| p.live())
            .ok_or_else(missing)?;
        if owner.session != session {
            return Err(LiveError::new(
                LiveErrorCode::Denied,
                format!("`{live}` belongs to another session."),
            ));
        }
        Ok(live)
    }

    /// Whether `name` is a plugin the person kept and no live module stands in for.
    pub(crate) fn is_kept_alone(&self, name: &str) -> bool {
        let module = live_plugin_name(name).and_then(|name| self.plugins.plugin(&name));
        module.is_none() && self.plugins.kept_behind(name).is_some()
    }

    fn live_source_text(&mut self, session: &str, name: &str) -> Result<LiveAnswer, LiveError> {
        let text = match self.own_module(session, name) {
            Ok(name) => self
                .plugins
                .read_live_source(&name)
                .map(str::to_owned)
                .ok_or_else(|| {
                    LiveError::new(LiveErrorCode::NotFound, format!("`{name}` has no source."))
                })?,
            Err(_) if self.is_kept_alone(name) => self.plugins.read_kept_source(session, name)?,
            Err(e) => zeile_protocol::builtin_plugin_source(name).ok_or(e)?.into(),
        };
        Ok(LiveAnswer::Text { text })
    }

    fn look(&self, session: &str, name: &str) -> Result<Box<LiveModule>, LiveError> {
        if self.is_kept_alone(name) {
            let scope = self.live.sessions.scope(session);
            let mut module = self.plugins.kept_module(name, scope)?;
            module.place = self.place_of(name);
            return Ok(Box::new(module));
        }
        let name = self.own_module(session, name)?;
        self.plugins.may_see_live(session, &name)?;
        let plugin = self.plugins.plugin(&name);
        let mut module = self
            .plugins
            .live_module(&name)
            .ok_or_else(|| LiveError::new(LiveErrorCode::NotFound, format!("`{name}` is gone.")))?;
        if let Some(e) = plugin.and_then(|p| p.last_error.clone()) {
            module.diagnostics.push(LiveDiagnostic {
                severity: "error".into(),
                message: format!("Its last run failed: {e}"),
                ..LiveDiagnostic::default()
            });
        }
        let view = plugin.and_then(|p| p.view.as_ref());
        module
            .diagnostics
            .extend(self.place_advice(&name, &module.place, view));
        Ok(Box::new(module))
    }

    // ----- changes ---------------------------------------------------------------------

    /// Where live module `name` is. Before there is one, where the kept plugin is that it
    /// will stand in for.
    fn place_of(&self, name: &str) -> LivePlace {
        if let Some(live) = self.plugins.plugin(name).and_then(|p| p.live()) {
            return live.place.clone();
        }
        let Some(kept) = self.plugins.kept_behind(name) else {
            return LivePlace::default();
        };
        let config = self.config.config();
        let replaced = config.replacements.iter().find(|(_, by)| **by == kept.name);
        let replaced = replaced.map(|(id, _)| LivePlace::Replace(id.clone()));
        if let Some(side) = config.layout.panels.get(&kept.name) {
            place_at(*side)
        } else if let Some(place) = replaced.filter(|place| check_place(Some(place)).is_ok()) {
            place
        } else if kept.view.iter().any(|view| !view.panel.nodes.is_empty()) {
            LivePlace::Right
        } else {
            LivePlace::Surfaces
        }
    }

    /// Lets kept plugins rest or go on, as live modules come and go in their place.
    fn settle_kept(&mut self) {
        self.park_timers();
        for (name, rests) in self.plugins.settle_kept() {
            self.view_gates.remove(&name);
            if rests {
                self.rest_timers(&name);
                if let Some(live) = live_plugin_name(&name) {
                    self.see_kept(&live);
                }
                self.expire_input_filter();
                self.drop_stale_layer();
                if let Some(id) = self.plugin_buffer(&name) {
                    self.ws.update_generated(id, Vec::new());
                }
            } else {
                if let Some(from) = self.plugins.plugin(&name).map(|p| p.generation)
                    && self.extensions.earlier_timers.contains_key(&name)
                {
                    self.restore_timers(&name, from);
                    self.extensions.earlier_timers.remove(&name);
                }
                if !self.config.config().layout.panels.contains_key(&name) {
                    // It has no edge of its own to open at.
                    self.closed_panels.remove(&name);
                }
                self.refresh_plugin_now(&name);
            }
        }
        self.unpark_timers();
    }

    /// Follows what session `id` may do from now on. A module that may no longer do what its
    /// code reaches stops until the person answers.
    pub(super) fn live_scope_changed(&mut self, id: &str) {
        let scope = self.live.sessions.scope(id);
        let changed = self.plugins.set_live_scope(id, scope);
        if changed.is_empty() {
            return;
        }
        self.expire_input_filter();
        self.drop_stale_layer();
        self.arrange_live_modules();
        for name in changed {
            self.view_gates.remove(&name);
            if self.plugins.plugin(&name).is_some_and(|p| p.is_runnable()) {
                self.refresh_plugin_now(&name);
            } else if let Some(id) = self.plugin_buffer(&name) {
                self.ws.update_generated(id, Vec::new());
            }
        }
        self.bump();
    }

    /// Marks changes in the timeline that stopped and ask the person again, and those that
    /// go on or that another version replaced.
    fn mark_held_changes(&mut self) {
        for change in &mut self.live.changes {
            let module = self.plugins.plugin(&change.module);
            let Some(module) = module.filter(|p| p.has_run(change.generation)) else {
                continue;
            };
            if module.generation == change.generation && module.is_held() {
                change.state = LiveChangeState::Waiting;
            } else if change.state == LiveChangeState::Waiting {
                change.state = LiveChangeState::Applied;
            }
        }
    }

    /// Whether `change` waits for its first run. One that ran before and stopped is not that.
    fn is_new_question(&self, change: &Change) -> bool {
        let module = self.plugins.plugin(&change.module);
        change.state == LiveChangeState::Waiting
            && module.is_none_or(|p| !p.has_run(change.generation))
    }

    /// Puts a committed change in front of the person: its view, its place, the timeline,
    /// and last the answer to who sent it.
    fn live_committed(
        &mut self,
        name: &str,
        mut module: Box<LiveModule>,
        change: Committed,
        seen: &PartStates,
    ) {
        let Committed {
            new,
            author,
            note,
            place: before,
        } = change;
        let begun = Instant::now();
        // Whatever failed before this change was made belongs before it in the timeline.
        self.show_rollbacks();
        let waiting = matches!(module.health, LiveHealth::NeedsApproval { .. });
        let session = self
            .plugins
            .plugin(name)
            .and_then(|p| p.live())
            .map(|live| live.session.clone())
            .unwrap_or_default();
        // Whatever waited before was replaced by this change or started with it.
        let replaced = |c: &Change| {
            let started = c.state == LiveChangeState::Waiting && c.generation == module.generation;
            c.module == name && (started || self.is_new_question(c))
        };
        let started = self.live.changes.iter().position(replaced);
        let started = started.map(|i| self.live.changes.remove(i));
        let yours = match author {
            Author::Client(_) => false,
            Author::Person => true,
            Author::Approved => self.head_is_yours(name),
        };
        let note = match started {
            Some(old) if author == Author::Approved => old.note,
            _ => note,
        };
        let client = if yours {
            YOU.to_owned()
        } else {
            self.live.sessions.client(&session)
        };
        if new {
            let id = self.live.id();
            self.live.record(Change {
                id,
                session: session.clone(),
                client: client.clone(),
                module: name.to_owned(),
                note,
                generation: module.generation,
                state: if waiting {
                    LiveChangeState::Waiting
                } else {
                    LiveChangeState::Applied
                },
                yours,
                before: Before::default(),
            });
            self.drop_expired_changes(name);
        }
        if !yours {
            let did = if waiting {
                "needs your permission for"
            } else {
                "changed"
            };
            let sessions = &mut self.live.sessions;
            sessions.acted(&session, format!("{did} {}", bare(name)));
        }
        if waiting {
            self.live.changed();
            if let Author::Client(caller) = author {
                self.answer(caller, Ok(LiveAnswer::Module(module)));
            }
            return;
        }
        let aside = self.note_place(name, before.as_ref());
        self.show_prepared_view(name, seen);
        self.arrange_live_modules();
        self.settle_layers();
        self.live
            .pulse(LivePulseTarget::Module(name.to_owned()), client);
        module.timing.swap_us += u64::try_from(begun.elapsed().as_micros()).unwrap_or(u64::MAX);
        let view = self.plugins.view(name);
        let advice = self.place_advice(name, &module.place, view);
        module.diagnostics.extend(advice);
        module.diagnostics.extend(aside.map(|other| {
            warning(format!(
                "`{other}` is off screen now: the window docks {MAX_DOCKS} panels, the latest \
                 first. Tell the person, or remove one."
            ))
        }));
        if let Author::Client(caller) = author {
            self.wait_for_layout(caller, Some(module));
        }
    }

    /// Takes changes out of the timeline whose versions are gone: Zeile keeps a limited
    /// number of them, and nobody can go back to the others.
    fn drop_expired_changes(&mut self, name: &str) {
        if let Some(start) = self.plugins.plugin(name).and_then(|p| p.history_start()) {
            self.live
                .changes
                .retain(|c| c.module != name || c.generation >= start);
        }
    }

    /// Remembers that `name` took a new place last. Changing what a module draws does not
    /// push another one aside. Returns the panel that has no room any more, after telling
    /// the person.
    fn note_place(&mut self, name: &str, before: Option<&LivePlace>) -> Option<String> {
        let placed = self.live.placed.iter().any(|n| n == name);
        if placed && before == Some(&self.place_of(name)) {
            return None;
        }
        let was_docked = placed && before.is_some_and(|place| side_of(place).is_some());
        let mut had_room = self.dock_order();
        had_room.retain(|(n, _)| n != name || was_docked);
        had_room.truncate(self.dock_room());
        self.live.placed.retain(|n| n != name);
        self.live.placed.push(name.to_owned());
        let has_room = self.dock_order();
        let has_room = &has_room[..has_room.len().min(self.dock_room())];
        let (aside, _) = had_room.into_iter().find(|had| !has_room.contains(had))?;
        self.status(
            Severity::Info,
            format!("{} made way for {}", bare(&aside), bare(name)),
        );
        Some(aside)
    }

    /// Live panels the window has room for. The person's own always keep theirs.
    fn dock_room(&self) -> usize {
        let own = self.config.config().layout.panels.keys();
        let shown = own.filter(|name| !self.plugins.rests(name) && !self.is_closed(name));
        MAX_DOCKS.saturating_sub(shown.count())
    }

    /// Every live module that belongs at an edge, the latest first.
    fn dock_order(&self) -> Vec<(String, SidebarSide)> {
        self.live
            .placed
            .iter()
            .rev()
            .filter(|name| !self.is_closed(name))
            .filter_map(|name| {
                let plugin = self.plugins.plugin(name).filter(|p| p.is_runnable())?;
                Some((name.clone(), side_of(&plugin.live()?.place)?))
            })
            .collect()
    }

    /// Why a module that works may still not be on screen, or draw less than it asked for,
    /// for a client that cannot look.
    fn place_advice(
        &self,
        name: &str,
        place: &LivePlace,
        view: Option<&PluginView>,
    ) -> Vec<LiveDiagnostic> {
        let Some(view) = view else {
            return Vec::new();
        };
        let mut advice = icon_advice(view);
        advice.extend(self.extensions.layers.refusal(name).map(warning));
        let held = self.extensions.layers.held().get(name);
        for lost in held.into_iter().flatten() {
            let what = keys::spoken_loss(lost);
            let why = if lost.is_new_key() {
                "the person decides about this command"
            } else {
                "something else has the key"
            };
            advice.push(warning(format!(
                "Off until the person allows it, because {why}: {what}."
            )));
        }
        let live = self
            .plugins
            .plugin(name)
            .and_then(|p| p.module.as_ref())
            .is_none_or(|m| m.extensions.live || m.extensions.language.is_some());
        if !view.surfaces.is_empty() && !live {
            advice.push(warning(
                "Its `surfaces` stay hidden: return `editor.Extensions(live: true)` from \
                 `extensions`.",
            ));
        }
        match place {
            LivePlace::Surfaces if !view.panel.nodes.is_empty() => advice.push(warning(
                "It draws a panel, but its place is `surfaces`, so the panel is not shown. Put \
                 it with place `right`.",
            )),
            LivePlace::Replace(id) => {
                let surface = Surface::ALL.into_iter().find(|s| s.id() == id);
                if let Some(slot) = surface.and_then(Surface::chrome_slot) {
                    if !view.surfaces.iter().any(|s| s.slot == slot) {
                        advice.push(warning(format!(
                            "It has no item in slot `{slot}`, so the built-in {id} stays."
                        )));
                    }
                } else if self.sidebar_plugin.as_deref() != Some(name) {
                    advice.push(warning(format!(
                        "It shows the next time the person opens {id}."
                    )));
                }
            }
            place if side_of(place).is_some() && self.is_closed(name) => {
                advice.push(warning(
                    "The person closed its panel. It keeps running, and they can open it again.",
                ));
            }
            place if side_of(place).is_some() => {
                let known = self.plugins.plugin(name).is_some();
                if known && !self.live.paused && !self.live_docks().iter().any(|(n, _)| n == name) {
                    advice.push(warning(format!(
                        "There is no room for it: the window docks {MAX_DOCKS} panels. Remove one."
                    )));
                }
            }
            _ => {}
        }
        advice
    }

    /// Whether live module `name` belongs at an edge of the window.
    pub(crate) fn live_docked(&self, name: &str) -> bool {
        self.plugins
            .plugin(name)
            .filter(|p| p.is_runnable())
            .and_then(|p| p.live())
            .is_some_and(|live| side_of(&live.place).is_some())
    }

    pub(crate) fn live_dock_names(&self) -> Vec<String> {
        let docked = |name: &&String| self.live_docked(name);
        self.live.placed.iter().filter(docked).cloned().collect()
    }

    /// Live modules docked at an edge, the latest first as far as there is room.
    pub(crate) fn live_docks(&self) -> Vec<(String, SidebarSide)> {
        if self.live.paused {
            return Vec::new();
        }
        // A floating panel must never lie over a question the person has to answer.
        let asked = self.prompt.is_some()
            || self.quit_confirm.is_some()
            || self.agents.open
            || self.live_grant_prompt().is_some();
        self.dock_order()
            .into_iter()
            .take(self.dock_room())
            .filter(|(_, side)| !asked || *side != SidebarSide::Floating)
            .collect()
    }

    /// The live module that stands in for `surface`: the one put there last.
    pub(crate) fn live_replacement(&self, surface: Surface) -> Option<String> {
        self.placed_at(surface.id()).cloned()
    }

    /// The same for a surface or a popup by its id.
    pub(crate) fn placed_at(&self, id: &str) -> Option<&String> {
        self.live.placed.iter().rev().find(|name| {
            self.plugins
                .plugin(name)
                .filter(|p| p.is_runnable())
                .and_then(|p| p.live())
                .is_some_and(|live| matches!(&live.place, LivePlace::Replace(at) if at == id))
        })
    }

    /// Whether a client waits for the person to let it in.
    pub(crate) fn asks_to_connect(&self) -> bool {
        self.live_grant_prompt().is_some()
    }

    /// The live module that belongs where the panel of `plugin` is open.
    fn stand_in_for(&self, plugin: &str) -> Option<String> {
        Surface::for_plugin(plugin)
            .and_then(|surface| self.live_replacement(surface))
            .or_else(|| live_plugin_name(plugin).filter(|_| self.plugins.rests(plugin)))
    }

    /// Makes the window agree with the live modules there are now. The sidebar holds one
    /// panel, so a module that replaces an open panel is swapped in here and out again later.
    fn arrange_live_modules(&mut self) {
        self.settle_kept();
        self.mark_held_changes();
        if let Some((live, original)) = self.live.stands_in.clone() {
            let still = self
                .stand_in_for(&original)
                .is_some_and(|name| name == live);
            if self.sidebar_plugin.as_deref() != Some(&live) {
                self.live.stands_in = None;
            } else if !still {
                self.live.stands_in = None;
                self.sidebar.clear();
                self.sidebar_plugin = None;
                if self
                    .plugins
                    .plugin(&original)
                    .is_some_and(|p| p.is_runnable())
                    && let Some(view) = self.render_view(&original)
                {
                    self.set_sidebar_panel(&original, &view);
                }
            }
        }
        if let Some(shown) = self.sidebar_plugin.clone() {
            let gone = match self.plugins.plugin(&shown) {
                Some(p) => p.live().is_some() && !p.is_runnable(),
                None => shown != crate::inspector::INSPECTOR,
            };
            if gone {
                self.sidebar.clear();
                self.sidebar_plugin = None;
            } else if let Some(live) = self.stand_in_for(&shown)
                && let Some(view) = self.plugins.view(&live).cloned()
                // A page would take the keyboard, and a picker opens on request only.
                && view.panel.panel_layout() != PanelLayout::Canvas
                && view.panel.layout != "picker"
            {
                self.set_sidebar_panel(&live, &view);
                self.live.stands_in = Some((live, shown));
            } else if self.plugins.rests(&shown) {
                self.sidebar.clear();
                self.sidebar_plugin = None;
            }
        }
        self.publish_surfaces();
        // The keys and the advice of modules come and go with them.
        self.settle_layers();
        self.live.changed();
        self.bump();
    }

    /// Live modules, the latest last.
    pub(crate) fn live_placed(&self) -> &[String] {
        &self.live.placed
    }

    /// Forgets what sessions were last said to do with `name`, because it is no longer so.
    fn forget_activity(&mut self, name: &str) {
        for session in &mut self.live.sessions.list {
            if session.activity.rsplit(' ').next() == Some(bare(name)) {
                session.activity.clear();
            }
        }
        self.live.changed();
    }

    /// Cleans up after a module that no longer exists.
    fn live_module_gone(&mut self, name: &str) {
        self.forget_activity(name);
        self.closed_panels.remove(name);
        self.live.saved.remove(name);
        self.extensions.earlier_timers.remove(name);
        self.live.placed.retain(|n| n != name);
        self.forget_module_keys(name);
        if self.live.paused_panel.as_deref() == Some(name) {
            self.live.paused_panel = None;
        }
        self.view_gates.remove(name);
        self.retire_prompt_of(name);
        if self.plugin_buffer(name).is_some() {
            // Closing its pane walks the focus there; the person was somewhere else.
            let pane = self.ws.active_pane_id();
            let sidebar = (
                self.sidebar_plugin.clone(),
                std::mem::take(&mut self.sidebar),
            );
            self.sidebar_plugin = None;
            self.close_plugin_views(name);
            (self.sidebar_plugin, self.sidebar) = sidebar;
            if self.ws.pane(pane).is_some() {
                self.ws.focus_pane(pane);
            }
        }
        self.live.changed();
        self.bump();
    }

    // ----- failures --------------------------------------------------------------------

    /// Renders a failing module again without waiting for the person to touch something
    /// it reads, so one that keeps failing goes back within seconds.
    fn retry_failing_modules(&mut self) {
        let now = Instant::now();
        let due: Vec<String> = self
            .plugins
            .active_plugins()
            .filter(|p| p.live().is_some())
            .filter(|p| self.view_retry_at(&p.name).is_some_and(|at| at <= now))
            .map(|p| p.name.clone())
            .collect();
        for name in due {
            self.refresh_plugin_now(&name);
            // One that is out of sight is not rendered. It tries again when it shows.
            if let Some(gate) = self.view_gates.get_mut(&name) {
                gate.retry_at.take_if(|at| *at <= now);
            }
        }
    }

    /// Tells the person about modules Zeile took back on its own. Their session finds the
    /// reason in the module's health.
    fn show_rollbacks(&mut self) {
        for rollback in self.plugins.take_live_rollbacks() {
            let LiveRollback {
                name,
                failed,
                restored,
                generation,
                started,
                reason,
            } = rollback;
            let mut client = String::new();
            let mut session = String::new();
            let mut taken_back = None;
            for change in self.live.changes.iter_mut().filter(|c| c.module == name) {
                if change.generation == failed {
                    change.state = LiveChangeState::RolledBack(reason.clone());
                    client.clone_from(&change.client);
                    session.clone_from(&change.session);
                    taken_back = Some(change.id);
                } else if Some(change.generation) == restored {
                    change.generation = generation;
                }
            }
            self.view_gates.remove(&name);
            self.live_edit_refused(&name, failed);
            let what = if started {
                "Took back"
            } else {
                "Could not start"
            };
            let asks = self.plugins.plugin(&name).is_some_and(|p| p.is_held());
            let detail = match (started, restored) {
                (true, Some(_)) if asks => {
                    "The change kept failing. The one before needs your permission to go on."
                }
                (_, None) if self.plugins.kept_behind(&name).is_some() => {
                    "The change failed, so the version you kept runs again."
                }
                (true, Some(_)) => "The change kept failing, so Zeile went back to the one before.",
                (true, None) => "It kept failing, so Zeile took it down.",
                (false, Some(_)) if asks => {
                    "The change you allowed failed. The one before needs your permission to go on."
                }
                (false, Some(_)) => "The change you allowed failed. The one before keeps running.",
                (false, None) => "The change you allowed failed, so there is nothing to show.",
            };
            self.toast("warning", format!("{what} {}", bare(&name)), detail);
            if !started {
                self.permission_answered(prompt::Answered {
                    session,
                    text: format!("Could not start {}. {detail}", bare(&name)),
                    failed: true,
                });
            } else if let Some(id) = taken_back {
                self.drop_news_of(id);
            }
            self.forget_activity(&name);
            if let Some(from) = restored {
                if from != generation {
                    self.restore_timers(&name, from);
                }
                self.refresh_plugin_now(&name);
                self.live.pulse(LivePulseTarget::Module(name), client);
            }
            self.arrange_live_modules();
        }
    }

    // ----- undo, pause, keep -----------------------------------------------------------

    /// Takes back the latest change of a session, or of one of its modules.
    fn undo_for_session(
        &mut self,
        session: &str,
        name: Option<&str>,
    ) -> Result<LiveAnswer, LiveError> {
        if let Some(name) = name {
            self.own_module(session, name)?;
        }
        self.show_rollbacks();
        // Without a name it is about what the session did itself.
        let meant = |c: &Change| name.map_or(!c.yours, |n| c.module == n);
        let mut changes = self.live.changes.iter();
        let found = changes.rposition(|c| c.session == session && meant(c));
        let Some(i) = found else {
            return Err(LiveError::new(
                LiveErrorCode::NotFound,
                "There is no live change left to undo.",
            ));
        };
        let module = self.live.changes[i].module.clone();
        self.undo_change(i, Some(session))?;
        self.live.touch(session);
        self.live.sessions.acted(session, "undid a change".into());
        if module.is_empty() || keys::session_of(&module).is_some() {
            return Ok(self.live_status(session));
        }
        match self.look(session, &module) {
            Ok(module) => Ok(LiveAnswer::Module(module)),
            Err(e) if self.is_live(&module) => Ok(LiveAnswer::Text {
                text: format!("`{module}` went back to the version before. {}", e.message),
            }),
            Err(_) => Ok(LiveAnswer::Text {
                text: match self.plugins.kept_behind(&module) {
                    Some(kept) => {
                        format!("`{}` runs again as the person kept it.", kept.name)
                    }
                    None => format!("Removed {module}: that was its first change."),
                },
            }),
        }
    }

    /// Takes back change `i`, the latest of its module.
    fn undo_change(&mut self, i: usize, session: Option<&str>) -> Result<(), LiveError> {
        let change = &self.live.changes[i];
        let (id, name, client) = (change.id, change.module.clone(), change.client.clone());
        if name.is_empty() {
            self.drop_news_of(id);
            let change = self.live.changes.remove(i);
            if let Some(session) = self.live.sessions.get_mut(&change.session)
                && session.activity == CHANGED_LOOK
            {
                session.activity.clear();
            }
            self.restore_live_style(&change.session, change.before);
            self.live.pulse(LivePulseTarget::Window, client);
            return Ok(());
        }
        if keys::session_of(&name).is_some() {
            self.drop_news_of(id);
            let change = self.live.changes.remove(i);
            if let Some(session) = self.live.sessions.get_mut(&change.session) {
                session.activity.clear();
            }
            self.undo_live_keys(&change.session, id, &change.state);
            self.live.pulse(LivePulseTarget::Window, client);
            self.sweep_sessions();
            return Ok(());
        }
        if matches!(change.state, LiveChangeState::RolledBack(_)) {
            self.clear_rolled_back(&name);
            return Ok(());
        }
        let before = self.place_of(&name);
        let undone = self.plugins.undo_live(session, Some(&name))?;
        self.live.changes.remove(i);
        self.drop_news_of(id);
        self.forget_activity(&name);
        self.retire_prompt_of(&name);
        match undone {
            LiveUndo::Restored {
                generation, from, ..
            } => {
                self.live_undone(&name);
                if from != generation {
                    self.restore_timers(&name, from);
                }
                // The version that came back runs under a new number.
                for change in self.live.changes.iter_mut().filter(|c| c.module == name) {
                    if change.generation == from {
                        change.generation = generation;
                    }
                }
                self.view_gates.remove(&name);
                self.note_place(&name, Some(&before));
                if self.plugins.plugin(&name).is_some_and(|p| p.is_runnable()) {
                    self.refresh_plugin_now(&name);
                }
                self.live.pulse(LivePulseTarget::Module(name), client);
            }
            LiveUndo::Removed { .. } => {
                self.forget_changes(&name);
                self.live_module_gone(&name);
            }
        }
        self.arrange_live_modules();
        self.sweep_sessions();
        Ok(())
    }

    /// Zeile took these changes back already, so only what is left of them goes: their
    /// entries, and a module that had nothing to go back to.
    fn clear_rolled_back(&mut self, name: &str) {
        self.live
            .changes
            .retain(|c| c.module != name || !matches!(c.state, LiveChangeState::RolledBack(_)));
        let down = self
            .plugins
            .plugin(name)
            .is_some_and(|p| p.live().is_some() && p.module.is_none() && !p.has_pending_reload());
        if down && self.plugins.remove_live(None, name).is_ok() {
            self.forget_changes(name);
            self.live_module_gone(name);
            self.arrange_live_modules();
            self.sweep_sessions();
        }
        self.live.changed();
    }

    /// The person takes back the latest change, or every change after `to`.
    fn undo_live_changes(&mut self, to: Option<u64>) {
        self.show_rollbacks();
        let mut undone = 0;
        while let Some(i) = self.live.changes.len().checked_sub(1) {
            let change = &self.live.changes[i];
            if to.is_some_and(|to| change.id <= to) || (to.is_none() && undone > 0) {
                break;
            }
            if let Err(e) = self.undo_change(i, None) {
                self.status(Severity::Warning, format!("Could not undo: {}", e.message));
                break;
            }
            undone += 1;
        }
        self.live.changed();
    }

    /// The way out: everything live stops and leaves the window, and nothing can change
    /// until the person resumes. What the modules knew is kept.
    pub(crate) fn pause_live(&mut self) {
        if self.live.paused {
            return;
        }
        self.live.paused = true;
        self.live.personal.preview = None;
        self.live.paused_panel = self
            .sidebar_plugin
            .clone()
            .filter(|name| self.is_live(name) && self.live.stands_in.is_none());
        self.plugins.suspend_live(true);
        self.expire_input_filter();
        self.drop_stale_layer();
        // A picker may have come from a live module, and a way out leaves nothing open.
        self.close_overlay();
        if let Some(name) = self.prompt.as_ref().map(|p| p.ui.plugin.clone())
            && self.asks_live(&name)
        {
            self.prompt = None;
            self.next_prompt();
        }
        let buffers: Vec<_> = self
            .plugin_buffers
            .iter()
            .filter(|(name, _)| self.is_live(name))
            .map(|(_, id)| *id)
            .collect();
        for id in buffers {
            self.ws.update_generated(id, Vec::new());
        }
        self.apply_live_style();
        self.arrange_live_modules();
        self.status(Severity::Info, "Live changes paused");
    }

    pub(crate) fn resume_live(&mut self) {
        if !self.live.paused {
            return;
        }
        self.live.paused = false;
        self.plugins.suspend_live(false);
        self.apply_live_style();
        if let Some(name) = self.live.paused_panel.take()
            && self.sidebar_plugin.is_none()
            && let Some(view) = self.plugins.view(&name).cloned()
        {
            self.set_sidebar_panel(&name, &view);
        }
        self.arrange_live_modules();
        // The editor has moved on while they were stopped.
        let names: Vec<String> = self
            .plugins
            .active_plugins()
            .filter(|p| p.live().is_some())
            .map(|p| p.name.clone())
            .collect();
        for name in names {
            self.view_gates.remove(&name);
            self.refresh_plugin_now(&name);
        }
        self.release_held();
        self.status(Severity::Info, "Live changes are on again");
    }

    /// Hands a wish to an agent, or to the one of `thread`, and says why when none took it.
    fn wish(&mut self, thread: Option<&str>, text: &str) -> bool {
        let asked = match thread {
            _ if self.live.paused => Err("Live changes are paused. Resume them first".into()),
            Some(thread) => self.answer_live_agent(thread, text),
            None => self.ask_live_agent(text),
        };
        if let Err(e) = &asked {
            self.toast("warning", "Could not ask", e);
        }
        asked.is_ok()
    }

    /// A wish from the Ask field, which keeps the text of one that reached nobody.
    fn wish_of_field(&mut self, thread: Option<&str>, text: &str) {
        if self.wish(thread, text) {
            self.drop_news();
            return;
        }
        if thread.is_some_and(|thread| !self.can_answer(thread)) {
            self.drop_news();
        }
        self.live.refused_asks += 1;
        self.live.changed();
    }

    /// What the window's own controls ask for. Nothing a plugin draws can send these.
    pub(crate) fn live_command(&mut self, cmd: LiveCmd) {
        // What the person restyles themselves needs no live session.
        let own = match &cmd {
            LiveCmd::Style(_) | LiveCmd::Unset(_) => true,
            LiveCmd::Keep { module } => module.as_deref() == Some(""),
            _ => false,
        };
        if self.live.ui.is_none() && !own {
            return;
        }
        match cmd {
            LiveCmd::Ask(text) => self.wish_of_field(None, &text),
            LiveCmd::Answer { thread, text } => self.wish_of_field(Some(&thread), &text),
            LiveCmd::AskOf { provider } => {
                self.choose_live_agent(&provider);
                self.live.changed();
            }
            LiveCmd::FindAgents => self.find_agents(),
            LiveCmd::Stop { session } => {
                let thread = self.live.sessions.thread(&session).map(str::to_owned);
                if let Some(thread) = thread {
                    self.stop_live_agent(&thread);
                }
            }
            LiveCmd::DismissNews { id } => {
                if self.live.news.as_ref().is_some_and(|n| n.view.id == id) {
                    self.drop_news();
                }
            }
            LiveCmd::Eval(expression) => self.evaluate_line(expression),
            LiveCmd::Edit { module } => {
                self.edit_live(Some(&module));
            }
            LiveCmd::Undo { to } => self.undo_live_changes(to),
            LiveCmd::Pause => self.pause_live(),
            LiveCmd::Resume if self.suspended() => self.end_suspension(true),
            LiveCmd::Resume => self.resume_live(),
            LiveCmd::Style(edit) => self.edit_style(*edit),
            LiveCmd::Unset(patch) => self.unset_config_style(&patch),
            LiveCmd::Review { module } => self.review_permission(&module),
            LiveCmd::EnterPrompt => self.enter_prompt(),
            LiveCmd::PutAside => self.put_prompt_aside(),
            LiveCmd::Keep { module } => self.keep_live(module.as_deref()),
            LiveCmd::End { session } => {
                self.drop_news();
                self.end_live(session.as_deref());
            }
            LiveCmd::Grant { id, scope } => self.answer_knock(id, Some(scope)),
            LiveCmd::Deny { id } => self.answer_knock(id, None),
        }
        self.publish_live();
    }

    /// `:live pause` and friends.
    pub(crate) fn live_line(&mut self, arg: &str) {
        if self.live.ui.is_none() {
            self.status(Severity::Info, "Live sessions are off in this window");
            return;
        }
        let (verb, rest) = arg.split_once(' ').unwrap_or((arg, ""));
        match verb {
            "" | "ask" if rest.trim().is_empty() => self.live.ask_requested = true,
            "ask" => {
                // Not a wish of the Ask field, so none goes back to it.
                self.wish(None, rest);
                self.publish_live();
            }
            "edit" => {
                let name = rest.trim();
                self.edit_live((!name.is_empty()).then_some(name));
            }
            "undo" => self.live_command(LiveCmd::Undo { to: None }),
            "pause" => self.live_command(LiveCmd::Pause),
            "resume" => self.live_command(LiveCmd::Resume),
            "keep" if rest.trim() == "look" => self.live_command(LiveCmd::Keep {
                module: Some(String::new()),
            }),
            "keep" if rest.trim() == "keys" => self.live_command(LiveCmd::Keep {
                module: Some(LIVE_KEYS.to_owned()),
            }),
            "keep" => {
                // The same as the button, for what there is by now.
                self.publish_live();
                let keep = self.live.ui.as_ref().and_then(|ui| ui.to_keep());
                let kept = |what: &str| {
                    matches!(&keep, Some(LiveCmd::Keep { module: Some(kept) }) if kept == what)
                };
                let (look, keys) = (kept(""), kept(LIVE_KEYS));
                if keep.is_none() && self.plugins.live_modules().is_empty() {
                    self.status(Severity::Info, "No live change to keep");
                }
                self.live_command(keep.unwrap_or(LiveCmd::Keep { module: None }));
                if !keys && self.has_live_keys() {
                    let how = "Type :live keep keys to write them to config.mr.";
                    self.toast("info", "The keys are not kept", how);
                }
                if !look && !(self.live_style().is_empty() && self.live_sheet().is_empty()) {
                    let how = "Type :live keep look to write it to config.mr.";
                    self.toast("info", "The look is not kept", how);
                }
            }
            "end" => self.live_command(LiveCmd::End { session: None }),
            _ => self.status(
                Severity::Info,
                "Usage: :live [ask TEXT|edit [NAME]|undo|pause|resume|keep|keep look|keep keys|end]",
            ),
        }
    }

    // ----- prompts ---------------------------------------------------------------------

    /// Whether the person has stopped typing long enough to be asked something.
    fn typing_paused(&self) -> bool {
        let last = self.studio.last_input;
        !self.live.questions_held && last.is_none_or(|at| at.elapsed() >= PROMPT_QUIET)
    }

    /// The Ask field opened or closed.
    pub(crate) fn hold_live_questions(&mut self, hold: bool) {
        self.live.questions_held = hold;
        // Whoever just closed it gets the same pause as after a key.
        self.studio.last_input = Some(Instant::now());
    }

    /// The question of an agent that waits for a pause in typing.
    fn waiting_permission(&self) -> Option<LivePermission> {
        if self.prompt.is_some() || !self.live_prompt_waits() || self.live_denied_lately() {
            return None;
        }
        let request = self.next_live_request()?;
        let session = self.session_that_asks(&request.name)?;
        let client = if self.head_is_yours(&request.name) {
            String::new()
        } else {
            self.live.sessions.client(session)
        };
        Some(LivePermission {
            module: request.name,
            client,
        })
    }

    /// What waits for the person's permission in live modules.
    fn live_requests(&self) -> impl Iterator<Item = ApprovalRequest> {
        let waiting = self.plugins.pending_approvals().into_iter();
        waiting
            .filter(|r| self.is_live(&r.name) && !self.live.work.approving(&r.name))
            .chain(self.key_requests())
    }

    /// Whether question `name` is about something live: a module, or the keys of a session.
    pub(crate) fn asks_live(&self, name: &str) -> bool {
        keys::session_of(name).is_some() || self.is_live(name)
    }

    /// The session behind live question `name`.
    fn session_that_asks<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        let of = keys::session_of(name).unwrap_or(name);
        let live = self.plugins.plugin(of).and_then(|p| p.live());
        live.map(|live| &*live.session)
            .or_else(|| keys::session_of(name))
    }

    /// What the next prompt about a live change asks for.
    fn next_live_request(&self) -> Option<ApprovalRequest> {
        self.live_requests().next()
    }

    /// The person wants to see the question about `module` now.
    fn review_permission(&mut self, module: &str) {
        let request = self.live_requests().find(|r| r.name == module);
        if self.live.paused {
            let how = "Live changes are paused. Resume them to answer.";
            self.status(Severity::Info, how);
        } else if self.prompt.is_none()
            && let Some(request) = request
        {
            self.open_prompt(request, true);
        }
    }

    /// The person goes to the open question: Deny is chosen, and nothing counts for a moment.
    fn enter_prompt(&mut self) {
        if let Some(state) = &mut self.prompt
            && let Some(ask) = &mut state.ui.ask
        {
            (ask.entered, ask.on_yes, ask.ready) = (true, false, false);
            state.opened_at = Instant::now();
            state.moved_at = None;
            self.bump();
        }
    }

    /// The question goes back to waiting, without an answer.
    pub(crate) fn put_prompt_aside(&mut self) {
        let asks = self.prompt.as_ref().and_then(|p| p.ui.ask.as_ref());
        if asks.is_some_and(|ask| ask.can_wait) {
            self.prompt = None;
            self.studio.last_input = Some(Instant::now());
            self.bump();
        }
    }

    fn live_prompt_waits(&self) -> bool {
        !self.live.paused && self.next_live_request().is_some()
    }

    /// Whether the prompt for `plugin` may open now. Files the person changed themselves
    /// ask at once; an agent's change waits until nobody is typing.
    pub(crate) fn may_prompt_for(&self, request: &ApprovalRequest) -> bool {
        if self.live.work.approving(&request.name) {
            // The person just said yes, and it is starting.
            return false;
        }
        !self.asks_live(&request.name)
            || (!self.live.paused
                && !self.live.opened.iter().any(|q| q.is(request))
                && self.typing_paused()
                && !self.live_denied_lately())
    }

    /// A question about a live change opens on its own. It does so once: whoever has seen it
    /// and went on has it in the bar.
    pub(crate) fn note_live_question(&mut self, request: &ApprovalRequest) {
        self.live.opened.push(Question {
            module: request.name.clone(),
            source_hash: request.source_hash.clone(),
            asks: request.added_capabilities.clone(),
        });
    }

    /// Whether a question waits for a pause in typing to open on its own.
    fn live_question_opens(&self) -> bool {
        let opened = |r: &ApprovalRequest| self.live.opened.iter().any(|q| q.is(r));
        self.prompt.is_none()
            && !self.live.paused
            && !self.live.questions_held
            && self.live_requests().any(|r| !opened(&r))
    }

    /// An agent told no could send the same thing in other words. It waits before the
    /// person is asked again.
    fn live_denied_lately(&self) -> bool {
        self.live
            .denied_at
            .is_some_and(|at| at.elapsed() < session::DENIED_FOR)
    }

    /// Draws a prompt about an agent's work as ready once it takes an answer.
    pub(crate) fn settle_prompt(&mut self) {
        let Some(state) = &mut self.prompt else {
            return;
        };
        let ready = state.armed();
        if let Some(ask) = &mut state.ui.ask
            && ask.ready != ready
        {
            ask.ready = ready;
            self.bump();
        }
    }

    /// Takes a prompt down when what it asks about is gone or was replaced, and opens the
    /// next one that waited for a pause in typing.
    fn review_live_prompt(&mut self) {
        if let Some(state) = &self.prompt
            && self.is_live(&state.ui.plugin)
            && self
                .plugins
                .pending_approval(&state.ui.plugin)
                .is_none_or(|r| {
                    let shown = &state.request;
                    (r.generation, &r.source_hash) != (shown.generation, &shown.source_hash)
                        || !r.added_capabilities.is_subset(&shown.added_capabilities)
                })
        {
            self.prompt = None;
            self.bump();
        }
        if let Some(state) = &self.prompt
            && let Some(of) = keys::session_of(&state.ui.plugin)
            && self.key_request(of).as_ref() != Some(&state.request)
        {
            self.prompt = None;
            self.bump();
        }
        if !self.live.opened.is_empty() {
            let mut waiting = self.plugins.pending_approvals();
            waiting.extend(self.key_requests());
            let opened = &mut self.live.opened;
            opened.retain(|q| waiting.iter().any(|r| q.is(r)));
        }
        if self.live_question_opens() && self.typing_paused() && !self.live_denied_lately() {
            self.next_prompt();
        }
        self.settle_prompt();
    }

    fn retire_prompt_of(&mut self, name: &str) {
        if self.prompt.as_ref().is_some_and(|p| p.ui.plugin == name)
            && self.plugins.pending_approval(name).is_none()
        {
            self.prompt = None;
            self.next_prompt();
        }
    }

    /// The person said no to a change of `name` that never ran, and it is gone.
    pub(crate) fn live_denied(&mut self, name: &str) {
        self.live.denied_at = Some(Instant::now());
        // The version before may ask with the same source. That is a question of its own.
        self.live.opened.retain(|q| q.module != name);
        let mut changes = std::mem::take(&mut self.live.changes);
        changes.retain(|c| c.module != name || !self.is_new_question(c));
        self.live.changes = changes;
        if self.plugins.plugin(name).is_none() {
            self.forget_changes(name);
            self.live_module_gone(name);
        }
        self.forget_activity(name);
    }

    /// The person said no to the version of `name` that ran before and stopped. The one
    /// before it goes on, or asks for itself, even with the same source. The module goes when
    /// there is none.
    pub(crate) fn take_back_held(&mut self, name: &str) {
        self.clear_rolled_back(name);
        let last = self.live.changes.iter().rposition(|c| c.module == name);
        let undone = last.is_some_and(|i| self.undo_change(i, None).is_ok());
        if !undone && self.plugins.remove_live(None, name).is_ok() {
            self.forget_changes(name);
            self.live_module_gone(name);
            self.arrange_live_modules();
            self.sweep_sessions();
        }
    }

    // ----- layout ----------------------------------------------------------------------

    /// Answers `caller` once the window has said where things are, or after
    /// [`LAYOUT_WAIT`] without that.
    fn wait_for_layout(&mut self, caller: Caller, module: Option<Box<LiveModule>>) {
        self.live.waits.push(LayoutWait {
            caller,
            module,
            request: None,
            until: Instant::now() + LAYOUT_WAIT,
        });
        self.request_layout();
    }

    /// Asks for one layout at a time: the window's, or that of every module that waits.
    fn request_layout(&mut self) {
        let Some(open) = self.live.ui.as_ref().map(|ui| ui.layout_request.is_some()) else {
            return;
        };
        if open || self.live.waits.is_empty() {
            return;
        }
        let window = self.live.waits[0].module.is_none();
        let id = self.live.id();
        let mut modules = Vec::new();
        for wait in &mut self.live.waits {
            if wait.module.is_none() == window {
                wait.request = Some(id);
                modules.extend(wait.module.iter().map(|m| m.name.clone()));
            }
        }
        modules.sort();
        modules.dedup();
        if let Some(ui) = &mut self.live.ui {
            ui.layout_request = Some(LiveLayoutRequest { id, modules });
        }
        self.bump();
    }

    pub(crate) fn take_live_layout(&mut self, id: u64, layout: &[LiveModuleLayout]) {
        self.close_layout_request(id);
        let waits = std::mem::take(&mut self.live.waits);
        let (answered, rest) = waits
            .into_iter()
            .partition::<Vec<_>, _>(|w| w.request == Some(id));
        self.live.waits = rest;
        for wait in answered {
            self.answer_looked(wait, layout);
        }
        self.request_layout();
    }

    fn close_layout_request(&mut self, id: u64) {
        if let Some(ui) = &mut self.live.ui
            && ui.layout_request.as_ref().is_some_and(|r| r.id == id)
        {
            ui.layout_request = None;
        }
    }

    fn answer_looked(&self, wait: LayoutWait, layout: &[LiveModuleLayout]) {
        let answer = match wait.module {
            Some(mut module) => {
                if let Some(found) = layout.iter().find(|l| l.module == module.name) {
                    module.layout.clone_from(&found.rects);
                    picture::measured(&mut module, found);
                }
                LiveAnswer::Module(module)
            }
            None => LiveAnswer::Text {
                text: self.window_outline(wait.caller, layout),
            },
        };
        self.answer(wait.caller, Ok(answer));
    }

    fn expire_layout_waits(&mut self, now: Instant) {
        if self.live.waits.iter().all(|w| w.until > now) {
            return;
        }
        let waits = std::mem::take(&mut self.live.waits);
        let (late, rest) = waits.into_iter().partition::<Vec<_>, _>(|w| w.until <= now);
        self.live.waits = rest;
        for wait in late {
            if let Some(id) = wait.request
                && !self.live.waits.iter().any(|w| w.request == Some(id))
            {
                self.close_layout_request(id);
            }
            self.answer_looked(wait, &[]);
        }
    }

    /// The window in words: its regions, panes and modules. Modules of other sessions are
    /// only names.
    fn window_outline(&self, caller: Caller, layout: &[LiveModuleLayout]) -> String {
        let mut text = String::from("Regions (x, y, width, height):\n");
        for r in layout.iter().flat_map(|l| &l.rects) {
            let _ = writeln!(
                text,
                "  {} {:.0} {:.0} {:.0} {:.0}",
                r.node, r.x, r.y, r.w, r.h
            );
        }
        if layout.iter().all(|l| l.rects.is_empty()) {
            text.push_str("  unknown, the window is not painting right now\n");
        }
        text.push_str("Panes:\n");
        for id in self.ws.layout().panes() {
            let Some(buffer) = self.ws.pane(id).and_then(|p| self.ws.buffer(p.buffer_id)) else {
                continue;
            };
            let title = match buffer.as_text_document().and_then(|d| d.path()) {
                Some(path) => self.rel_path(path),
                None => buffer.title(),
            };
            let focused = if id == self.ws.active_pane_id() {
                " (focused)"
            } else {
                ""
            };
            let _ = writeln!(text, "  {title:?}{focused}");
        }
        if let Some(name) = &self.sidebar_plugin {
            let _ = writeln!(text, "Sidebar: {name}");
        }
        let closed = |name: &str| {
            if self.is_closed(name) {
                " (closed by the person)"
            } else {
                ""
            }
        };
        let own = self.config.config().layout.panels.iter();
        for (name, side) in own.filter(|(name, _)| !self.plugins.rests(name)) {
            let _ = writeln!(text, "Docked {side:?}: {name}{}", closed(name));
        }
        let modules = self.plugins.live_modules();
        if !modules.is_empty() {
            text.push_str("Live modules:\n");
        }
        let session = self.live.sessions.of_conn(caller.conn).map(|s| &s.id);
        for m in modules {
            let _ = if session == Some(&m.session) {
                writeln!(
                    text,
                    "  {} generation {} at {:?}",
                    m.name, m.generation, m.place
                )
            } else {
                writeln!(text, "  {} of another session", m.name)
            };
        }
        let _ = write!(text, "Theme: {}", self.theme_id);
        text.push_str(&self.sheet_outline(session));
        text
    }

    // ----- what the window shows -------------------------------------------------------

    fn publish_live(&mut self) {
        self.settle_news();
        let Some(ui) = &self.live.ui else {
            return;
        };
        let permission = self.waiting_permission();
        if !std::mem::take(&mut self.live.dirty) && ui.permission == permission {
            return;
        }
        let live = &self.live;
        let Some(old) = &live.ui else {
            return;
        };
        let mut sessions: Vec<_> = live
            .sessions
            .list
            .iter()
            .filter(|s| s.is_connected() || live.sessions.is_working(s))
            .collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.acted));
        let (ask_to, ask_refusal) = match self.live_ask_target() {
            Ok(name) => (Some(name), None),
            Err(why) => (None, Some(why)),
        };
        let next = LiveUi {
            clients: sessions
                .into_iter()
                .map(|s| LiveClientView {
                    session: s.id.clone(),
                    name: s.client.clone(),
                    activity: s.activity.clone(),
                    working: live.work.busy(&s.id) || live.sessions.is_working(s),
                    can_stop: live.sessions.is_working(s),
                })
                .collect(),
            changes: live
                .changes
                .iter()
                .map(|c| LiveChangeView {
                    id: c.id,
                    module: c.module.clone(),
                    client: c.client.clone(),
                    note: c.note.clone(),
                    generation: c.generation,
                    state: c.state.clone(),
                    yours: c.yours,
                })
                .collect(),
            paused: live.paused,
            grant: self.live_grant_prompt(),
            permission,
            eval: old.eval.clone(),
            pulses: live.pulses.clone(),
            layout_request: old.layout_request.clone(),
            ask_to,
            ask_refusal,
            ask_agents: self.live_ask_agents(),
            news: live.news.as_ref().map(|n| n.view.clone()),
            refused_asks: live.refused_asks,
        };
        if live.ui.as_ref() != Some(&next) {
            self.live.ui = Some(next);
            self.bump();
        }
    }
}

/// A note as one short line without control characters.
fn one_line(note: &str) -> String {
    note.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(120)
        .collect()
}
