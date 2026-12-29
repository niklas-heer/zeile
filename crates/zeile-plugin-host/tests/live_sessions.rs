//! Live modules: created, changed, undone and rolled back while everything else keeps
//! running, without ever touching the capability lockfile.

mod common;

use std::collections::BTreeSet;

use common::{TempDir, snapshot, supervisor};
use zeile_plugin_host::{
    ApproveError, DenyOutcome, EvalJob, HostSnapshot, LiveCommit, LivePress, LiveUndo,
    PluginStatus, PluginSupervisor, PrepareError, PrepareJob, Prepared, QueuedWrite, ReloadCommit,
    ReloadOutcome, eval_live, prepare,
};
use zeile_protocol::live::{
    LiveError, LiveErrorCode, LiveHealth, LiveModule, LivePlace, LiveScope, MAX_LIVE_HISTORY,
    MAX_LIVE_MODULES, MAX_LIVE_SOURCE_BYTES,
};
use zeile_protocol::{Action, CapabilitySummary, PluginEvent};

const A: &str = "claude";
const B: &str = "codex";

/// A counter. `step` is what one click adds, `body` goes into `update`, `extra` after it.
fn counter(title: &str, step: i64, body: &str, extra: &str) -> String {
    format!(
        r#"import editor

pub fn init() -> editor.StateEnvelope {{ editor.StateEnvelope(version: 1, json: "0") }}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{
    {body}
    editor.StateEnvelope(version: state.version + {step}, json: state.json)
}}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {{
    editor.PluginView(
        title: "{title}",
        panel: editor.UiDocument(roots: [0], nodes: [editor.UiNode(
            id: "count",
            kind: editor.NodeKind::Button,
            text: state.version.to_string(),
            action: Some(editor.Action(name: "add")),
        )]),
    )
}}
{extra}
"#
    )
}

fn plain(title: &str) -> String {
    counter(title, 1, "", "")
}

/// Turns the state into version × 100, so a migration that ran twice shows.
fn migrating(title: &str) -> String {
    counter(
        title,
        1,
        "",
        r#"pub fn migrate(state: editor.StateEnvelope) -> editor.StateEnvelope {
    editor.StateEnvelope(version: state.version * 100, json: "migrated")
}"#,
    )
}

const READS_TERMINAL: &str = "let _ = editor.terminal_snapshot_json()";

fn job(
    sup: &PluginSupervisor,
    session: &str,
    name: &str,
    source: &str,
    base: Option<u64>,
) -> Result<PrepareJob, LiveError> {
    sup.live_job(
        session,
        name,
        source.to_owned(),
        base,
        false,
        LiveScope::Interface,
        snapshot(),
    )
}

/// `prepare` on another thread, as the app runs it.
fn on_worker(job: PrepareJob) -> Result<Prepared, Box<PrepareError>> {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || prepare(job))
        .unwrap()
        .join()
        .unwrap()
}

fn done(commit: LiveCommit) -> LiveModule {
    match commit {
        LiveCommit::Done(module) => *module,
        LiveCommit::Again(_) => panic!("expected a finished change"),
    }
}

fn put(sup: &mut PluginSupervisor, name: &str, source: &str, base: Option<u64>) -> LiveModule {
    let prepared = on_worker(job(sup, A, name, source, base).unwrap()).unwrap();
    done(sup.commit_live(prepared, None, String::new()).unwrap())
}

fn click(sup: &mut PluginSupervisor, name: &str) -> Option<String> {
    sup.dispatch_event(
        name,
        PluginEvent::Action(Action::new("add")),
        &HostSnapshot::default(),
    )
    .error
}

fn version(sup: &PluginSupervisor, name: &str) -> i64 {
    sup.plugin(name).unwrap().state.version
}

fn title(sup: &PluginSupervisor, name: &str) -> String {
    sup.view(name).unwrap().title.clone()
}

/// Everything a failed change must not touch.
fn fingerprint(sup: &PluginSupervisor, name: &str) -> String {
    let p = sup.plugin(name).unwrap();
    format!(
        "{:?} {:?} {:?} {} {:?} {:?} {} {:?} {:?} {:?} {:?}",
        p.generation,
        p.state,
        p.view,
        p.sha256,
        p.status,
        p.telemetry,
        p.run_count,
        p.last_error,
        p.live_health(),
        sup.live_modules(),
        sup.recent_replays(),
    )
}

#[test]
fn a_module_appears_with_everything_a_client_needs_to_judge_it() {
    let mut sup = supervisor();
    let source = counter(
        "Counter",
        1,
        "let _ = editor.set_status(\"clicked\")",
        "test \"adds\" { assert(1 + 1 == 2) }",
    );
    let prepared = on_worker(job(&sup, A, "counter", &source, None).unwrap()).unwrap();
    assert!(sup.live_modules().is_empty(), "preparing registers nothing");
    let module = done(
        sup.commit_live(prepared, Some(LivePlace::Right), "A counter".into())
            .unwrap(),
    );
    assert_eq!(
        (module.name.as_str(), module.generation),
        ("live_counter", 1)
    );
    assert_eq!(
        (&module.health, &module.place),
        (&LiveHealth::Running, &LivePlace::Right)
    );
    assert_eq!(
        module.view,
        "title \"Counter\"\npanel\n  Button #count \"1\" -> add\n"
    );
    assert_eq!(module.state, "0");
    assert!(module.timing.compile_us > 0 && module.timing.fuel > 0);
    let passed = &module.diagnostics[0];
    assert_eq!(passed.severity, "test_passed");
    assert!(passed.line > 1, "one-based: {passed:?}");

    // It is an ordinary running plugin: a real click may write.
    let plugin = sup.plugin("live_counter").unwrap();
    assert!(plugin.is_runnable() && !plugin.view_dirty);
    assert_eq!(plugin.live().unwrap().note, "A counter");
    let result = sup.dispatch_event(
        "live_counter",
        PluginEvent::Action(Action::new("add")),
        &snapshot(),
    );
    assert_eq!(
        result.writes,
        [QueuedWrite::SetStatus {
            message: "clicked".into()
        }]
    );
    assert_eq!(sup.live_source("counter"), Some((1, source.as_str())));
    let seen = sup.live_module("counter").unwrap();
    assert_eq!((seen.generation, seen.view), (1, module.view));
}

#[test]
fn a_change_carries_state_and_migrates_it_once() {
    let mut sup = supervisor();
    put(&mut sup, "c", &plain("one"), None);
    click(&mut sup, "live_c");
    assert_eq!(version(&sup, "live_c"), 2);

    let module = put(&mut sup, "c", &plain("two"), Some(1));
    assert_eq!(module.generation, 2);
    assert_eq!(
        (version(&sup, "live_c"), title(&sup, "live_c")),
        (2, "two".into())
    );

    put(&mut sup, "c", &migrating("three"), Some(2));
    assert_eq!(version(&sup, "live_c"), 200);

    // The same source again: nothing to migrate, nothing to undo.
    let again = put(&mut sup, "c", &migrating("three"), Some(3));
    assert_eq!((again.generation, version(&sup, "live_c")), (3, 200));
    let live = sup.plugin("live_c").unwrap().live().unwrap();
    assert_eq!(live.undo_depth(), 2);

    // Only moving it is a change, and still no migration.
    let moved = on_worker(job(&sup, A, "c", &migrating("three"), Some(3)).unwrap()).unwrap();
    let moved = done(
        sup.commit_live(moved, Some(LivePlace::Bottom), String::new())
            .unwrap(),
    );
    assert_eq!(
        (moved.generation, version(&sup, "live_c")),
        (4, 200),
        "{moved:?}"
    );

    let reset = sup
        .live_job(
            A,
            "c",
            plain("fresh"),
            Some(4),
            true,
            LiveScope::Interface,
            snapshot(),
        )
        .unwrap();
    let prepared = prepare(reset).unwrap();
    // A click cannot matter to a change that starts over.
    click(&mut sup, "live_c");
    let module = done(sup.commit_live(prepared, None, String::new()).unwrap());
    assert_eq!((module.generation, version(&sup, "live_c")), (5, 1));
    assert_eq!(module.place, LivePlace::Bottom, "None keeps the place");
}

#[test]
fn a_failed_change_leaves_no_trace() {
    let mut sup = supervisor();
    put(&mut sup, "c", &plain("good"), None);
    click(&mut sup, "live_c");
    sup.refresh_view("live_c", &snapshot()).unwrap();
    let before = fingerprint(&sup, "live_c");

    let zero = "1 / (state.version - state.version)";
    let traps_in_view = plain("bad").replace(
        "state.version.to_string()",
        &format!("({zero}).to_string()"),
    );
    let traps_in_migrate = counter(
        "bad",
        1,
        "",
        &format!(
            "pub fn migrate(state: editor.StateEnvelope) -> editor.StateEnvelope {{ editor.StateEnvelope(version: {zero}, json: \"\") }}"
        ),
    );
    let cases = [
        (
            "syntax",
            "import editor\npub fn init( {".to_owned(),
            LiveErrorCode::Compile,
        ),
        (
            "missing export",
            "import editor\n".to_owned(),
            LiveErrorCode::Compile,
        ),
        (
            "failing test",
            counter("bad", 1, "", "test \"no\" { assert(1 == 2) }"),
            LiveErrorCode::Compile,
        ),
        (
            "missing shared module",
            plain("bad").replace("import editor", "import editor\nimport shared.nope as n"),
            LiveErrorCode::Compile,
        ),
        ("migrate", traps_in_migrate, LiveErrorCode::Runtime),
        ("view", traps_in_view, LiveErrorCode::Runtime),
        (
            "controls agents",
            counter(
                "bad",
                1,
                "let _ = editor.agent_control(\"stop\", \"x\", \"\")",
                "",
            ),
            LiveErrorCode::Refused,
        ),
    ];
    for (case, source, code) in cases {
        let failed = on_worker(job(&sup, A, "c", &source, Some(1)).unwrap()).unwrap_err();
        assert!(failed.is_live());
        let error = sup.prepare_failed(failed);
        assert_eq!(error.code, code, "{case}: {error:?}");
        assert!(!error.message.is_empty());
        if code == LiveErrorCode::Compile && case != "missing export" {
            assert!(
                error
                    .diagnostics
                    .iter()
                    .any(|d| d.line > 0 && matches!(&*d.severity, "error" | "test_failed")),
                "{case}: {error:?}"
            );
        }
        assert_eq!(fingerprint(&sup, "live_c"), before, "{case}");
    }

    // The same for a module that does not exist yet.
    let failed = prepare(job(&sup, A, "new", "nonsense", None).unwrap()).unwrap_err();
    sup.prepare_failed(failed);
    assert_eq!(sup.live_modules().len(), 1);

    // A dry run succeeds without a trace too.
    let prepared = prepare(job(&sup, A, "c", &plain("dry"), Some(1)).unwrap()).unwrap();
    let report = prepared.dry_run_report();
    assert_eq!(report.health, LiveHealth::Checked);
    assert!(report.view.contains("title \"dry\""));
    drop(prepared);
    assert_eq!(fingerprint(&sup, "live_c"), before);
}

#[test]
fn two_sessions_cannot_fight_over_one_module() {
    let mut sup = supervisor();
    // Both prepare the same new name; the first commit wins.
    let first = prepare(job(&sup, A, "panel", &plain("a"), None).unwrap()).unwrap();
    let second = prepare(job(&sup, B, "panel", &plain("b"), None).unwrap()).unwrap();
    done(sup.commit_live(first, None, String::new()).unwrap());
    let error = sup.commit_live(second, None, String::new()).unwrap_err();
    assert_eq!(error.code, LiveErrorCode::Denied);
    assert_eq!(title(&sup, "live_panel"), "a");

    // Nor can the other session change, undo, remove, press or read its state.
    let code = |result: Result<(), LiveError>| result.unwrap_err().code;
    let denied = LiveErrorCode::Denied;
    assert_eq!(
        code(job(&sup, B, "panel", &plain("b"), Some(1)).map(drop)),
        denied
    );
    assert_eq!(
        code(sup.undo_live(Some(B), Some("panel")).map(drop)),
        denied
    );
    assert_eq!(code(sup.remove_live(Some(B), "panel").map(drop)), denied);
    let press = sup.send_live(B, "panel", Action::new("add"), &snapshot());
    assert_eq!(code(press.map(drop)), denied);
    let peek = sup.eval_job(
        B,
        LiveScope::Edit,
        Some("panel"),
        "state.json",
        HostSnapshot::default(),
    );
    assert_eq!(code(peek.map(drop)), denied);
    assert_eq!(
        sup.undo_live(Some(B), None).unwrap_err().code,
        LiveErrorCode::NotFound
    );
    assert_eq!(version(&sup, "live_panel"), 1);

    // Two changes of one session written against the same version: the second is stale.
    let one = prepare(job(&sup, A, "panel", &plain("a2"), Some(1)).unwrap()).unwrap();
    let two = prepare(job(&sup, A, "panel", &plain("a3"), Some(1)).unwrap()).unwrap();
    done(sup.commit_live(one, None, String::new()).unwrap());
    let error = sup.commit_live(two, None, String::new()).unwrap_err();
    assert_eq!((error.code, error.current), (LiveErrorCode::Stale, Some(2)));
    assert_eq!(title(&sup, "live_panel"), "a2");
    for base in [None, Some(1)] {
        let error = job(&sup, A, "panel", &plain("x"), base).unwrap_err();
        assert_eq!((error.code, error.current), (LiveErrorCode::Stale, Some(2)));
    }

    // The person may remove anybody's module.
    assert_eq!(sup.remove_live(None, "panel").unwrap(), "live_panel");
}

#[test]
fn a_change_for_a_removed_module_cannot_hit_its_successor() {
    let mut sup = supervisor();
    put(&mut sup, "c", &plain("old"), None);
    let late = || job(&sup, A, "c", &plain("late"), Some(1)).unwrap();
    let (gone, replaced) = (prepare(late()).unwrap(), prepare(late()).unwrap());
    sup.remove_live(Some(A), "c").unwrap();
    let error = sup.commit_live(gone, None, String::new()).unwrap_err();
    assert_eq!(error.code, LiveErrorCode::NotFound);
    put(&mut sup, "c", &plain("new"), None);
    let error = sup.commit_live(replaced, None, String::new()).unwrap_err();
    assert_eq!((error.code, error.current), (LiveErrorCode::Stale, Some(1)));
    assert_eq!(title(&sup, "live_c"), "new");
}

#[test]
fn a_click_during_preparation_is_not_lost() {
    let mut sup = supervisor();
    put(&mut sup, "c", &plain("one"), None);
    let prepared = on_worker(job(&sup, A, "c", &migrating("two"), Some(1)).unwrap()).unwrap();
    click(&mut sup, "live_c");
    click(&mut sup, "live_c");
    let before = fingerprint(&sup, "live_c");

    let LiveCommit::Again(again) = sup.commit_live(prepared, None, String::new()).unwrap() else {
        panic!("the state moved on");
    };
    assert_eq!(fingerprint(&sup, "live_c"), before, "nothing happened yet");
    // Not compiled again: the shape of the retry is what keeps it cheap.
    assert!(format!("{again:?}").contains("source: Ready("));
    let module = done(
        sup.commit_live(on_worker(*again).unwrap(), None, String::new())
            .unwrap(),
    );
    assert_eq!((module.generation, version(&sup, "live_c")), (2, 300));
    assert!(module.view.contains("\"300\""), "{}", module.view);
}

#[test]
fn approvals_stay_in_the_session_and_out_of_the_lockfile() {
    let mut sup = supervisor();
    // An old entry under the same name must not count.
    let everything = CapabilitySummary::from_reaches(["editor.terminal_snapshot_json"]);
    sup.lockfile_mut().approve("live_c", "old", &everything);
    let lockfile = sup.lockfile().to_json();

    put(&mut sup, "c", &plain("one"), None);
    let asks = counter("two", 1, READS_TERMINAL, "");
    let prepared = on_worker(job(&sup, A, "c", &asks, Some(1)).unwrap()).unwrap();
    assert!(prepared.needs_approval() && prepared.view().is_none());
    let module = done(
        sup.commit_live(prepared, Some(LivePlace::Left), "Shows output".into())
            .unwrap(),
    );
    let LiveHealth::NeedsApproval {
        permissions,
        previous,
    } = &module.health
    else {
        panic!("{module:?}");
    };
    assert!(permissions[0].starts_with("Read the terminal"));
    assert_eq!((*previous, module.generation), (Some(1), 2));
    // The previous generation keeps running, in its place.
    assert_eq!(title(&sup, "live_c"), "one");
    assert_eq!(click(&mut sup, "live_c"), None);
    assert_eq!(sup.live_modules()[0].place, LivePlace::Surfaces);

    let shown = sup.pending_approvals().remove(0);
    assert!(shown.expanded);
    assert_eq!(
        shown.added_capabilities,
        BTreeSet::from(["editor.terminal_snapshot_json".to_owned()])
    );
    assert!(matches!(
        sup.approve_pending_checked("live_c", "other", &shown.added_capabilities),
        Err(ApproveError::Stale { .. })
    ));
    assert!(sup.live_start_job("live_c", snapshot()).is_none());

    // Approving runs nothing. The start is a worker's job.
    let runs = sup.plugin("live_c").unwrap().run_count;
    sup.approve_pending_checked("live_c", &shown.source_hash, &shown.added_capabilities)
        .unwrap();
    assert_eq!(sup.plugin("live_c").unwrap().run_count, runs);
    assert_eq!(sup.pending_approval("live_c"), None);
    let start = sup.live_start_job("live_c", snapshot()).unwrap();
    let module = done(
        sup.commit_live(on_worker(start).unwrap(), None, String::new())
            .unwrap(),
    );
    assert_eq!(module.health, LiveHealth::Running);
    assert_eq!((module.generation, module.place), (2, LivePlace::Left));
    let plugin = sup.plugin("live_c").unwrap();
    assert_eq!(plugin.live().unwrap().note, "Shows output");
    assert_eq!(plugin.state.version, 2, "the click while waiting counts");
    assert_eq!(
        sup.telemetry()[0].granted_capabilities,
        ["editor.terminal_snapshot_json"]
    );

    // The same capability in the next change needs no second prompt.
    let module = put(
        &mut sup,
        "c",
        &counter("three", 1, READS_TERMINAL, ""),
        Some(2),
    );
    assert_eq!((module.generation, module.health), (3, LiveHealth::Running));

    // Another module does not inherit it.
    let module = put(&mut sup, "d", &counter("d", 1, READS_TERMINAL, ""), None);
    assert!(matches!(
        module.health,
        LiveHealth::NeedsApproval { previous: None, .. }
    ));
    assert!(!sup.plugin("live_d").unwrap().is_runnable());
    let shown = sup.pending_approval("live_d").unwrap();
    assert!(!shown.expanded);
    let start = sup
        .approve_pending_job(
            "live_d",
            &shown.source_hash,
            &shown.added_capabilities,
            snapshot(),
        )
        .unwrap();
    assert!(start.is_live());
    let module = done(
        sup.commit_live(prepare(start).unwrap(), None, String::new())
            .unwrap(),
    );
    assert_eq!((module.generation, module.health), (1, LiveHealth::Running));
    assert_eq!(sup.lockfile().to_json(), lockfile);
}

#[test]
fn a_denied_change_is_gone_and_does_not_ask_again() {
    let mut sup = supervisor();
    let lockfile = sup.lockfile().clone();
    let asks = counter("t", 1, READS_TERMINAL, "");
    put(&mut sup, "c", &asks, None);
    assert_eq!(sup.deny_pending("live_c"), Ok(DenyOutcome::Unloaded));
    assert!(sup.live_modules().is_empty());

    put(&mut sup, "c", &plain("one"), None);
    let prepared = prepare(job(&sup, A, "c", &asks, Some(1)).unwrap()).unwrap();
    let error = sup.commit_live(prepared, None, String::new()).unwrap_err();
    assert_eq!(error.code, LiveErrorCode::Denied);
    assert!(error.message.contains("ask them"), "{error:?}");
    assert!(sup.pending_approvals().is_empty());

    // Once the person asks for more, it may ask them again. Others gain nothing.
    sup.forgive_live_session(B);
    let prepared = prepare(job(&sup, A, "c", &asks, Some(1)).unwrap()).unwrap();
    assert!(sup.commit_live(prepared, None, String::new()).is_err());
    sup.forgive_live_session(A);
    assert!(matches!(
        put(&mut sup, "c", &asks, Some(1)).health,
        LiveHealth::NeedsApproval { .. }
    ));
    sup.deny_pending("live_c").unwrap();

    // An update that is denied leaves the previous generation running.
    let other = counter("u", 1, "let _ = editor.apply_edits(\"\")", "");
    assert!(matches!(
        put(&mut sup, "c", &other, Some(1)).health,
        LiveHealth::NeedsApproval { .. }
    ));
    assert_eq!(
        sup.deny_pending("live_c"),
        Ok(DenyOutcome::KeptPrevious { generation: 1 })
    );
    assert_eq!(sup.live_modules()[0].health, LiveHealth::Running);
    assert_eq!(sup.live_modules()[0].generation, 1);
    // The Edit scope covers it without asking.
    let edit = sup
        .live_job(A, "c", other, Some(1), false, LiveScope::Edit, snapshot())
        .unwrap();
    let module = done(
        sup.commit_live(prepare(edit).unwrap(), None, String::new())
            .unwrap(),
    );
    assert_eq!((module.generation, module.health), (4, LiveHealth::Running));
    assert_eq!(sup.lockfile(), &lockfile);
}

#[test]
fn the_persons_own_version_keeps_the_owner_and_makes_older_changes_stale() {
    let mut sup = supervisor();
    put(&mut sup, "c", &plain("agent"), None);
    click(&mut sup, "live_c");
    let edit = |sup: &PluginSupervisor, source: &str, base| {
        sup.live_edit_job(
            "live_c",
            source.to_owned(),
            base,
            LiveScope::Interface,
            snapshot(),
        )
    };
    let commit = |sup: &mut PluginSupervisor, job| {
        let prepared = on_worker(job).unwrap();
        done(sup.commit_live(prepared, None, String::new()).unwrap())
    };

    let agents = job(&sup, A, "c", &plain("agent again"), Some(1)).unwrap();
    let mine = edit(&sup, &plain("mine"), 1).unwrap();
    assert_eq!(commit(&mut sup, mine).generation, 2);
    assert_eq!(title(&sup, "live_c"), "mine");
    assert_eq!(version(&sup, "live_c"), 2, "it goes on where it was");
    assert_eq!(sup.live_modules()[0].session, A);
    // What the agent wrote against the old source cannot replace it.
    let late = sup.commit_live(on_worker(agents).unwrap(), None, String::new());
    let late = late.unwrap_err();
    assert_eq!((late.code, late.current), (LiveErrorCode::Stale, Some(2)));
    assert_eq!(title(&sup, "live_c"), "mine");
    assert_eq!(
        edit(&sup, &plain("late"), 1).unwrap_err().code,
        LiveErrorCode::Stale
    );

    // More than the module may do asks, again also after a no.
    let more = counter("more", 1, READS_TERMINAL, "");
    for _ in 0..2 {
        let base = sup.live_source("c").unwrap().0;
        let job = edit(&sup, &more, base).unwrap();
        assert!(matches!(
            commit(&mut sup, job).health,
            LiveHealth::NeedsApproval { .. }
        ));
        sup.deny_pending("live_c").unwrap();
    }
    assert_eq!(title(&sup, "live_c"), "mine");
    assert!(edit(&sup, &"x".repeat(2 * 1024 * 1024), 2).is_err());
    assert!(
        sup.live_edit_job("live_other", plain("x"), 1, LiveScope::Edit, snapshot())
            .is_err()
    );
}

#[test]
fn what_the_person_wrote_stays_theirs_wherever_the_generation_goes() {
    let mut sup = supervisor();
    put(&mut sup, "c", &plain("agent"), None);
    let edit = |sup: &mut PluginSupervisor, source: &str| {
        let base = sup.live_source("c").unwrap().0;
        let scope = LiveScope::Interface;
        let job = sup.live_edit_job("live_c", source.to_owned(), base, scope, snapshot());
        let prepared = on_worker(job.unwrap()).unwrap();
        done(sup.commit_live(prepared, None, String::new()).unwrap()).generation
    };
    let next = |sup: &PluginSupervisor, base| job(sup, A, "c", &plain("next"), Some(base));
    let denied = |sup: &mut PluginSupervisor| {
        let undo = sup.undo_live(Some(A), Some("c")).unwrap_err();
        let remove = sup.remove_live(Some(A), "c").unwrap_err();
        assert_eq!(undo.code, LiveErrorCode::Denied);
        assert_eq!(remove.code, LiveErrorCode::Denied);
    };

    // It waits, it runs, and its session has read neither.
    let base = edit(&mut sup, &counter("asks", 1, READS_TERMINAL, ""));
    denied(&mut sup);
    assert_eq!(next(&sup, base).unwrap_err().code, LiveErrorCode::Stale);
    let shown = sup.pending_approval("live_c").unwrap();
    sup.approve_pending_checked("live_c", &shown.source_hash, &shown.added_capabilities)
        .unwrap();
    let start = sup.live_start_job("live_c", snapshot()).unwrap();
    sup.commit_live(on_worker(start).unwrap(), None, String::new())
        .unwrap();
    assert!(sup.plugin("live_c").unwrap().person_wrote_running());
    denied(&mut sup);
    let e = next(&sup, base).unwrap_err();
    assert!(e.message.contains("the person wrote"), "{}", e.message);

    // Looking at it for the person is not reading it for the session.
    assert!(sup.live_source("c").is_some());
    assert!(next(&sup, base).is_err());
    assert!(sup.read_live_source("c").unwrap().contains("asks"));
    assert!(next(&sup, base).is_ok());

    // Into the history and back, each generation with its own answer.
    let unread = edit(&mut sup, &plain("mine"));
    assert!(next(&sup, unread).is_err());
    sup.undo_live(None, Some("c")).unwrap();
    let head = sup.plugin("live_c").unwrap().live_head().unwrap();
    assert!(next(&sup, head).is_ok());
    denied(&mut sup);
    sup.undo_live(None, Some("c")).unwrap();
    assert!(!sup.plugin("live_c").unwrap().person_wrote_head());
    sup.remove_live(Some(A), "c").unwrap();
}

#[test]
fn an_approved_change_that_does_not_start_stops_waiting() {
    let mut sup = supervisor();
    let broken = plain("x").replace(
        "text: state.version.to_string()",
        "text: editor.terminal_snapshot_json() + (1 / (state.version - state.version)).to_string()",
    );
    put(&mut sup, "c", &plain("one"), None);
    put(&mut sup, "c", &broken, Some(1));
    sup.approve_plugin("live_c").unwrap();
    let start = sup.live_start_job("live_c", snapshot()).unwrap();
    sup.prepare_failed(prepare(start).unwrap_err());
    let LiveHealth::RolledBack { reason, restored } = sup.live_modules()[0].health.clone() else {
        panic!("{:?}", sup.live_modules());
    };
    assert_eq!(restored, Some(1));
    assert!(reason.contains("did not start"), "{reason}");
    let told = sup.take_live_rollbacks().remove(0);
    assert_eq!(
        (told.failed, told.restored, told.generation),
        (2, Some(1), 1)
    );
    assert_eq!(click(&mut sup, "live_c"), None, "generation 1 still runs");
}

#[test]
fn undo_restores_source_state_and_place_without_migrating() {
    let mut sup = supervisor();
    let one = migrating("one");
    let prepared = prepare(job(&sup, A, "c", &one, None).unwrap()).unwrap();
    sup.commit_live(prepared, Some(LivePlace::Left), "first".into())
        .unwrap();
    click(&mut sup, "live_c");
    let prepared = prepare(job(&sup, A, "c", &migrating("two"), Some(1)).unwrap()).unwrap();
    sup.commit_live(prepared, Some(LivePlace::Right), "second".into())
        .unwrap();
    click(&mut sup, "live_c");
    assert_eq!(version(&sup, "live_c"), 201);

    let runs = sup.plugin("live_c").unwrap().run_count;
    assert_eq!(
        sup.undo_live(Some(A), Some("c")).unwrap(),
        LiveUndo::Restored {
            name: "live_c".into(),
            generation: 3,
            from: 1
        }
    );
    let plugin = sup.plugin("live_c").unwrap();
    assert_eq!(plugin.run_count, runs, "undo runs nothing");
    assert_eq!((plugin.generation, plugin.state.version), (3, 2));
    assert!(plugin.view_dirty);
    let live = plugin.live().unwrap();
    assert_eq!(
        (&live.place, live.note.as_str()),
        (&LivePlace::Left, "first")
    );
    assert_eq!(title(&sup, "live_c"), "one");
    assert_eq!(sup.live_source("c"), Some((3, one.as_str())));
    assert_eq!(click(&mut sup, "live_c"), None);

    // The undone version is history for whoever still builds on it.
    assert_eq!(
        job(&sup, A, "c", &plain("x"), Some(2)).unwrap_err().code,
        LiveErrorCode::Stale
    );
    // Undoing the creation takes the module away.
    assert_eq!(
        sup.undo_live(None, Some("c")).unwrap(),
        LiveUndo::Removed {
            name: "live_c".into()
        }
    );
    assert!(sup.live_modules().is_empty());
}

#[test]
fn undo_without_a_name_walks_back_through_all_modules_of_the_session() {
    let mut sup = supervisor();
    put(&mut sup, "a", &plain("a1"), None);
    put(&mut sup, "b", &plain("b1"), None);
    put(&mut sup, "a", &plain("a2"), Some(1));
    let other = prepare(job(&sup, B, "theirs", &plain("t"), None).unwrap()).unwrap();
    done(sup.commit_live(other, None, String::new()).unwrap());
    // A change that still waits is the latest change.
    put(
        &mut sup,
        "b",
        &counter("b2", 1, READS_TERMINAL, ""),
        Some(1),
    );

    let mut names = Vec::new();
    while let Ok(step) = sup.undo_live(Some(A), None) {
        names.push(match step {
            LiveUndo::Restored { name, .. } => format!("{name} {}", title(&sup, &name)),
            LiveUndo::Removed { name } => format!("{name} removed"),
        });
    }
    assert_eq!(
        names,
        ["live_b b1", "live_a a1", "live_b removed", "live_a removed"]
    );
    assert_eq!(sup.live_modules().len(), 1);
    assert_eq!(sup.end_live_session(B), ["live_theirs"]);
}

#[test]
fn history_is_bounded() {
    let mut sup = supervisor();
    put(&mut sup, "c", &plain("0"), None);
    for n in 1..=(MAX_LIVE_HISTORY as u64 + 3) {
        assert_eq!(
            sup.plugin("live_c").unwrap().history_start(),
            (n > 21).then(|| n - 20)
        );
        put(&mut sup, "c", &plain(&n.to_string()), Some(n));
    }
    let plugin = sup.plugin("live_c").unwrap();
    assert_eq!(plugin.live().unwrap().undo_depth(), MAX_LIVE_HISTORY);
    assert_eq!(plugin.history_start(), Some(4));

    // The oldest version left was not the module's creation, so undo stops there.
    for _ in 0..MAX_LIVE_HISTORY {
        sup.undo_live(Some(A), Some("c")).unwrap();
    }
    let before = fingerprint(&sup, "live_c");
    assert_eq!(title(&sup, "live_c"), "3");
    for session in [Some(A), None] {
        let error = sup.undo_live(session, Some("c")).unwrap_err();
        assert_eq!(error.code, LiveErrorCode::NotFound);
        assert!(error.message.contains("no earlier version"), "{error:?}");
    }
    assert_eq!(fingerprint(&sup, "live_c"), before);
}

/// Fails whenever the version is odd and above one, so the first view is fine.
fn fails_later(title: &str) -> String {
    plain(title).replace(
        "text: state.version.to_string()",
        "text: (10 / (state.version % 2 + if state.version > 2 { -1 } else { 1 })).to_string()",
    )
}

#[test]
fn a_generation_that_keeps_failing_goes_back_by_itself() {
    let mut sup = supervisor();
    put(&mut sup, "c", &plain("good"), None);
    click(&mut sup, "live_c");
    put(&mut sup, "c", &fails_later("flaky"), Some(1));
    click(&mut sup, "live_c");
    assert_eq!(version(&sup, "live_c"), 3);

    for _ in 0..2 {
        assert!(sup.refresh_view("live_c", &snapshot()).is_err());
        assert_eq!(sup.plugin("live_c").unwrap().generation, 2);
        assert_eq!(title(&sup, "live_c"), "flaky", "the last good view stays");
    }
    assert!(sup.refresh_view("live_c", &snapshot()).is_err());
    let plugin = sup.plugin("live_c").unwrap();
    assert_eq!((plugin.generation, plugin.state.version), (3, 2));
    assert_eq!(
        (title(&sup, "live_c"), &plugin.last_error),
        ("good".into(), &None)
    );
    let LiveHealth::RolledBack { reason, restored } = plugin.live_health() else {
        panic!("{:?}", plugin.live_health());
    };
    assert_eq!(restored, Some(1));
    assert!(
        reason.contains("generation 2") && reason.contains("DivideByZero")
            || reason.contains("zero"),
        "{reason}"
    );
    let told = sup.take_live_rollbacks().remove(0);
    assert_eq!(told.name, "live_c");
    assert_eq!(
        (told.failed, told.restored, told.generation),
        (2, Some(1), 3)
    );
    assert!(sup.take_live_rollbacks().is_empty());
    sup.refresh_view("live_c", &snapshot()).unwrap();
}

#[test]
fn a_rollback_is_told_while_another_change_waits() {
    let mut sup = supervisor();
    put(&mut sup, "c", &plain("good"), None);
    click(&mut sup, "live_c");
    put(&mut sup, "c", &fails_later("flaky"), Some(1));
    let asks = counter("asks", 1, READS_TERMINAL, "");
    put(&mut sup, "c", &asks, Some(2));
    click(&mut sup, "live_c");
    for _ in 0..3 {
        assert!(sup.refresh_view("live_c", &snapshot()).is_err());
    }
    assert_eq!(title(&sup, "live_c"), "good");
    let plugin = sup.plugin("live_c").unwrap();
    assert!(matches!(
        plugin.live_health(),
        LiveHealth::NeedsApproval { .. }
    ));
    let current = plugin.generation;
    let told = sup.take_live_rollbacks();
    assert_eq!(told.len(), 1);
    assert_eq!((told[0].failed, told[0].restored), (2, Some(1)));
    assert_eq!(told[0].generation, current);
    assert!(
        told[0].reason.contains("generation 2"),
        "{}",
        told[0].reason
    );
    assert!(sup.pending_approval("live_c").is_some(), "it still waits");
}

#[test]
fn sending_the_failing_source_again_does_not_put_off_the_rollback() {
    let mut sup = supervisor();
    put(&mut sup, "c", &plain("good"), None);
    // Its first view is fine and every click fails, so sending it again always works.
    let fragile = counter("bad", 1, "let _ = 1 / (state.version - state.version)", "");
    put(&mut sup, "c", &fragile, Some(1));
    for _ in 0..2 {
        assert!(click(&mut sup, "live_c").is_some());
        assert_eq!(put(&mut sup, "c", &fragile, Some(2)).generation, 2);
    }
    assert!(click(&mut sup, "live_c").is_some());
    assert_eq!(title(&sup, "live_c"), "good");

    // A new version starts with a clean record.
    let next = sup.live_modules()[0].generation;
    put(&mut sup, "c", &fragile, Some(next));
    assert!(click(&mut sup, "live_c").is_some() && click(&mut sup, "live_c").is_some());
    let other = fragile.replace("\"bad\"", "\"worse\"");
    put(&mut sup, "c", &other, Some(next + 1));
    assert!(click(&mut sup, "live_c").is_some());
    assert_eq!(title(&sup, "live_c"), "worse");
}

#[test]
fn a_failing_first_generation_goes_down_and_can_be_fixed() {
    let mut sup = supervisor();
    let broken = counter("one", 1, "let _ = 1 / (state.version - state.version)", "");
    put(&mut sup, "c", &broken, None);
    for _ in 0..3 {
        assert!(click(&mut sup, "live_c").is_some());
    }
    let plugin = sup.plugin("live_c").unwrap();
    assert!(!plugin.is_runnable() && plugin.view.is_none());
    assert!(matches!(
        plugin.live_health(),
        LiveHealth::RolledBack { restored: None, .. }
    ));
    // Its session is told which version to build the fix on.
    let current = job(&sup, A, "c", &plain("fixed"), None)
        .unwrap_err()
        .current;
    let module = put(&mut sup, "c", &plain("fixed"), current);
    assert_eq!((module.generation, module.health), (2, LiveHealth::Running));
    assert_eq!(version(&sup, "live_c"), 1);
}

fn eval(sup: &PluginSupervisor, module: Option<&str>, text: &str) -> Result<String, LiveError> {
    let job: EvalJob = sup.eval_job(A, LiveScope::Interface, module, text, snapshot())?;
    std::thread::spawn(move || eval_live(&job)).join().unwrap()
}

#[test]
fn eval_reads_the_editor_and_changes_nothing() {
    let mut sup = supervisor();
    let source = counter(
        "c",
        1,
        "",
        "fn double(n: Int) -> Int { n * 2 }\nfn output() -> String { editor.terminal_snapshot_json() }",
    );
    put(&mut sup, "c", &source, None);
    click(&mut sup, "live_c");
    let before = fingerprint(&sup, "live_c");

    assert_eq!(eval(&sup, None, "1 + 2").unwrap(), "3 : Int");
    assert_eq!(
        eval(&sup, None, "editor.buffer_path()").unwrap(),
        "\"src/parser.rs\" : String"
    );
    assert_eq!(
        eval(&sup, Some("c"), "double(state.version)").unwrap(),
        "4 : Int"
    );
    // Writes answer false and are named.
    let text = eval(&sup, None, "editor.git_commit(\"x\")").unwrap();
    assert!(
        text.starts_with("false : Bool\nnot applied: would "),
        "{text}"
    );
    assert!(text.contains("editor.git_commit"));

    // No way around the prompt, not even through the module's own helpers.
    for (module, text) in [
        (None, "editor.terminal_snapshot_json()"),
        (None, "editor.agent_threads_json()"),
        (Some("c"), "output()"),
        (None, "editor.agent_control(\"stop\", \"x\", \"\")"),
    ] {
        let error = eval(&sup, module, text).unwrap_err();
        assert_eq!(error.code, LiveErrorCode::Refused, "{text}: {error:?}");
    }
    assert_eq!(
        eval(&sup, None, "1 +").unwrap_err().code,
        LiveErrorCode::Compile
    );
    let error = eval(&sup, Some("c"), "1 / (state.version - 2)").unwrap_err();
    assert_eq!(error.code, LiveErrorCode::Runtime, "{error:?}");
    assert_eq!(fingerprint(&sup, "live_c"), before);

    let alias = source
        .replace("import editor", "import editor as ed")
        .replace("editor.", "ed.");
    put(&mut sup, "aliased", &alias, None);
    assert_eq!(
        eval(&sup, Some("aliased"), "state.json").unwrap(),
        "\"0\" : String"
    );
}

#[test]
fn send_presses_only_the_modules_own_controls_and_applies_nothing() {
    let mut sup = supervisor();
    let source = counter(
        "c",
        1,
        "let _ = editor.set_status(\"x\")\n    let _ = editor.notify(\"info\", \"t\", \"d\", \"\")",
        "",
    );
    put(&mut sup, "c", &source, None);
    let press = sup
        .send_live(A, "c", Action::new("add"), &snapshot())
        .unwrap();
    assert_eq!(press.effects.len(), 2, "{press:?}");
    assert!(press.effects[0].contains("editor.set_status"));
    // It shows what a real press leads to, and leaves the module as it was.
    let (view, state) = press.taken_back.unwrap();
    assert!(
        view.contains("\"2\"") && !state.is_empty(),
        "{state} {view}"
    );
    assert_eq!(version(&sup, "live_c"), 1);
    put(&mut sup, "d", &counter("d", 1, "", ""), None);
    let press = sup
        .send_live(A, "d", Action::new("add"), &snapshot())
        .unwrap();
    assert_eq!(press, LivePress::default());
    assert_eq!(version(&sup, "live_d"), 2, "nothing was withheld");
    let error = sup
        .send_live(A, "c", Action::new("quit"), &snapshot())
        .unwrap_err();
    assert_eq!(error.code, LiveErrorCode::NotFound);
    assert!(error.message.contains("add"), "{}", error.message);

    // A press that would lead to a broken view says so and is not held against the module.
    let breaks = source.replace(
        "    editor.PluginView(",
        "    let _ = [0][state.version - 1]\n    editor.PluginView(",
    );
    assert_ne!(breaks, source);
    put(&mut sup, "e", &plain("e"), None);
    put(&mut sup, "e", &breaks, Some(1));
    for _ in 0..4 {
        let error = sup
            .send_live(A, "e", Action::new("add"), &snapshot())
            .unwrap_err();
        assert_eq!(error.code, LiveErrorCode::Runtime);
    }
    assert_eq!(sup.plugin("live_e").unwrap().generation, 2);
    assert_eq!(version(&sup, "live_e"), 1);
}

#[test]
fn limits_names_and_places_are_checked() {
    let mut sup = supervisor();
    let code = |result: Result<PrepareJob, LiveError>| result.unwrap_err().code;
    assert_eq!(
        code(job(&sup, A, "Bad Name", &plain("x"), None)),
        LiveErrorCode::Invalid
    );
    let huge = " ".repeat(MAX_LIVE_SOURCE_BYTES + 1);
    assert_eq!(code(job(&sup, A, "c", &huge, None)), LiveErrorCode::Invalid);
    assert_eq!(
        code(job(&sup, A, "c", &plain("x"), Some(4))),
        LiveErrorCode::NotFound
    );

    let prepared = prepare(job(&sup, A, "c", &plain("x"), None).unwrap()).unwrap();
    let nowhere = Some(LivePlace::Replace("permission".into()));
    let error = sup
        .commit_live(prepared, nowhere, String::new())
        .unwrap_err();
    assert_eq!(error.code, LiveErrorCode::NotFound);
    assert!(sup.live_modules().is_empty());

    let late = prepare(job(&sup, A, "late", &plain("x"), None).unwrap()).unwrap();
    for n in 0..MAX_LIVE_MODULES {
        put(&mut sup, &format!("m{n}"), &plain("x"), None);
    }
    assert_eq!(
        code(job(&sup, A, "more", &plain("x"), None)),
        LiveErrorCode::Limit
    );
    let error = sup.commit_live(late, None, String::new()).unwrap_err();
    assert_eq!(error.code, LiveErrorCode::Limit, "checked again at commit");
    assert!(job(&sup, B, "more", &plain("x"), None).is_ok());
}

#[test]
fn installed_plugins_and_live_modules_keep_out_of_each_others_way() {
    let mut sup = supervisor();
    sup.load_from_source("live_mine", &plain("mine")).unwrap();
    sup.approve_plugin("live_mine").unwrap();
    assert_eq!(
        job(&sup, A, "mine", &plain("x"), Some(1)).unwrap_err().code,
        LiveErrorCode::Denied
    );
    assert!(sup.live_modules().is_empty() && sup.undo_live(None, None).is_err());

    put(&mut sup, "c", &plain("x"), None);
    let error = sup.load_from_source("live_c", &plain("y")).unwrap_err();
    assert!(error.contains("live module"), "{error}");
    // "Reload all plugins" passes over live modules.
    assert_eq!(sup.reload_plugin("live_c"), Ok(ReloadOutcome::Unchanged));
    assert!(sup.reload_job("live_c").is_none());
    assert!(sup.lockfile().get("live_c").is_none());
}

#[test]
fn an_installed_copy_takes_the_state_of_its_own_source_only() {
    let mut sup = supervisor();
    let source = fails_later("kept");
    put(&mut sup, "c", &source, None);
    click(&mut sup, "live_c");
    for (name, text) in [("same", &source), ("other", &plain("kept"))] {
        sup.load_from_source(name, text).unwrap();
        sup.approve_plugin(name).unwrap();
        assert_eq!(version(&sup, name), 1);
    }
    assert!(!sup.hand_over_state("live_c", "other", &snapshot()));
    assert_eq!(version(&sup, "other"), 1);
    assert!(sup.hand_over_state("live_c", "same", &snapshot()));
    assert_eq!(version(&sup, "same"), 2);
    assert_eq!(version(&sup, "live_c"), 2, "it goes on until it is removed");

    // One it cannot draw is not taken, and is no failure of the copy.
    click(&mut sup, "live_c");
    assert!(!sup.hand_over_state("live_c", "same", &snapshot()));
    let copy = sup.plugin("same").unwrap();
    assert_eq!((copy.state.version, &copy.last_error), (2, &None));
    sup.refresh_view("same", &snapshot()).unwrap();
    assert!(!sup.hand_over_state("gone", "same", &snapshot()));
}

#[test]
fn a_live_module_uses_shared_modules_and_notices_when_they_change() {
    let dir = TempDir::new("live-shared");
    dir.write("kit.mr", "pub pure fn name() -> String { \"v1\" }\n");
    let source = plain("x")
        .replace("import editor", "import editor\nimport shared.kit as kit")
        .replace("title: \"x\"", "title: kit.name()");
    let mut sup = supervisor();
    sup.set_shared_modules_dir(Some(dir.0.clone()));
    let prepared = prepare(job(&sup, A, "c", &source, None).unwrap()).unwrap();
    dir.write("kit.mr", "pub pure fn name() -> String { \"version 2\" }\n");
    let LiveCommit::Again(again) = sup.commit_live(prepared, None, String::new()).unwrap() else {
        panic!("the shared module changed");
    };
    done(
        sup.commit_live(prepare(*again).unwrap(), None, String::new())
            .unwrap(),
    );
    assert_eq!(title(&sup, "live_c"), "version 2");
    assert_eq!(
        eval(&sup, Some("c"), "kit.name()").unwrap(),
        "\"version 2\" : String"
    );
    let summary = &sup.plugin("live_c").unwrap().shared_modules;
    assert_eq!(summary, &["shared.kit"]);
}

// ----- file reloads on a worker ---------------------------------------------------------

fn installed(dir: &TempDir, source: &str) -> (PluginSupervisor, std::path::PathBuf) {
    let path = dir.write("c.mr", source);
    let mut sup = supervisor();
    sup.load_from_file("c", &path).unwrap();
    sup.approve_plugin("c").unwrap();
    (sup, path)
}

fn finished(commit: ReloadCommit) -> ReloadOutcome {
    match commit {
        ReloadCommit::Done(outcome) => outcome,
        ReloadCommit::Again(_) => panic!("expected a finished reload"),
    }
}

#[test]
fn a_file_reload_runs_on_a_worker_and_never_loses_a_newer_file_or_state() {
    let dir = TempDir::new("reload-job");
    let (mut sup, path) = installed(&dir, &plain("one"));
    // Unchanged.
    let prepared = on_worker(sup.reload_job("c").unwrap()).unwrap();
    assert_eq!(
        finished(sup.commit_reload(prepared).unwrap()),
        ReloadOutcome::Unchanged
    );

    // The file is read by the worker, not when the job is made.
    let job = sup.reload_job("c").unwrap();
    std::fs::write(&path, migrating("two")).unwrap();
    let prepared = on_worker(job.with_snapshot(snapshot())).unwrap();
    assert_eq!(prepared.view().unwrap().title, "two");
    assert_eq!(sup.plugin("c").unwrap().generation, 1);

    // A click meanwhile: again, with the new state and without compiling.
    click(&mut sup, "c");
    let ReloadCommit::Again(again) = sup.commit_reload(prepared).unwrap() else {
        panic!("the state moved on");
    };
    assert!(format!("{again:?}").contains("source: Ready("));
    let prepared = on_worker(*again).unwrap();

    // The file changes meanwhile: again, from the file.
    std::fs::write(&path, migrating("number three")).unwrap();
    let ReloadCommit::Again(again) = sup.commit_reload(prepared).unwrap() else {
        panic!("the file moved on");
    };
    let prepared = on_worker(again.with_snapshot(snapshot())).unwrap();
    assert_eq!(
        finished(sup.commit_reload(prepared).unwrap()),
        ReloadOutcome::Swapped { generation: 2 }
    );
    assert_eq!(version(&sup, "c"), 200);
    let plugin = sup.plugin("c").unwrap();
    assert!(!plugin.view_dirty);
    assert_eq!(title(&sup, "c"), "number three");
}

#[test]
fn a_failed_file_reload_only_records_the_error() {
    let dir = TempDir::new("reload-fail");
    let (mut sup, path) = installed(&dir, &plain("one"));
    sup.refresh_view("c", &snapshot()).unwrap();
    std::fs::write(&path, "import editor\nnonsense").unwrap();
    let failed = on_worker(sup.reload_job("c").unwrap()).unwrap_err();
    let error = sup.prepare_failed(failed);
    let plugin = sup.plugin("c").unwrap();
    assert_eq!(plugin.last_error.as_deref(), Some(error.message.as_str()));
    assert_eq!((plugin.generation, title(&sup, "c")), (1, "one".into()));
    assert!(sup.plugin("c").unwrap().is_runnable());

    // A failure about a plugin that was replaced since says nothing about the new one.
    let failed = prepare(sup.reload_job("c").unwrap()).unwrap_err();
    std::fs::write(&path, plain("two")).unwrap();
    sup.reload_plugin("c").unwrap();
    sup.prepare_failed(failed);
    assert_eq!(sup.plugin("c").unwrap().last_error, None);
}

#[test]
fn an_approved_reload_starts_on_a_worker_and_is_recorded_once_it_runs() {
    let dir = TempDir::new("reload-approve");
    let (mut sup, path) = installed(&dir, &plain("one"));
    std::fs::write(&path, counter("two", 1, READS_TERMINAL, "")).unwrap();
    let prepared = on_worker(sup.reload_job("c").unwrap()).unwrap();
    assert!(prepared.needs_approval());
    assert!(matches!(
        finished(sup.commit_reload(prepared).unwrap()),
        ReloadOutcome::PendingApproval(_)
    ));
    let shown = sup.pending_approval("c").unwrap();
    let start = |sup: &mut PluginSupervisor| {
        sup.approve_pending_job(
            "c",
            &shown.source_hash,
            &shown.added_capabilities,
            snapshot(),
        )
        .unwrap()
    };
    let (start, superseded) = (start(&mut sup), start(&mut sup));
    let approved = |sup: &PluginSupervisor| {
        let entry = sup.lockfile().get("c").unwrap();
        entry.externs.contains("editor.terminal_snapshot_json")
    };
    let prepared = on_worker(start).unwrap();
    assert!(!approved(&sup), "not before it runs");
    assert_eq!(
        finished(sup.commit_reload(prepared).unwrap()),
        ReloadOutcome::Swapped { generation: 2 }
    );
    assert!(approved(&sup));

    // The same approval cannot be spent on something that no longer waits.
    let late = on_worker(superseded).unwrap();
    assert!(sup.commit_reload(late).is_err());

    // Revoked while the worker was busy: the change waits for the person again.
    std::fs::write(&path, counter("three", 1, READS_TERMINAL, "")).unwrap();
    let prepared = on_worker(sup.reload_job("c").unwrap()).unwrap();
    assert!(!prepared.needs_approval());
    sup.lockfile_mut().revoke("c");
    assert!(matches!(
        finished(sup.commit_reload(prepared).unwrap()),
        ReloadOutcome::PendingApproval(_)
    ));
    assert!(matches!(
        sup.plugin("c").unwrap().status,
        PluginStatus::PendingApproval(_)
    ));
    assert_eq!(sup.plugin("c").unwrap().generation, 2);
}

#[test]
fn a_first_approval_can_start_on_a_worker_too() {
    let mut sup = supervisor();
    sup.load_from_source("fresh", &plain("x")).unwrap();
    let shown = sup.pending_approval("fresh").unwrap();
    let start = sup
        .approve_pending_job(
            "fresh",
            &shown.source_hash,
            &shown.added_capabilities,
            snapshot(),
        )
        .unwrap();
    let prepared = on_worker(start).unwrap();
    assert_eq!(
        finished(sup.commit_reload(prepared).unwrap()),
        ReloadOutcome::Swapped { generation: 1 }
    );
    assert_eq!(sup.plugin("fresh").unwrap().status, PluginStatus::Active);
    assert!(sup.lockfile().get("fresh").is_some());
    assert_eq!(click(&mut sup, "fresh"), None);
}

#[test]
fn suspended_modules_stop_where_they_are() {
    let mut sup = supervisor();
    put(&mut sup, "counter", &plain("One"), None);
    let source = plain("Installed");
    sup.load_from_source("installed", &source).unwrap();
    sup.approve_plugin("installed").unwrap();
    click(&mut sup, "live_counter");
    let before = version(&sup, "live_counter");

    sup.suspend_live(true);
    assert!(!sup.plugin("live_counter").unwrap().is_runnable());
    assert!(sup.active_plugins().all(|p| p.live().is_none()));
    click(&mut sup, "live_counter");
    assert_eq!(version(&sup, "live_counter"), before);
    assert_eq!(click(&mut sup, "installed"), None, "others keep running");
    assert_eq!(version(&sup, "installed"), 2);

    sup.suspend_live(false);
    assert_eq!(title(&sup, "live_counter"), "One");
    assert_eq!(click(&mut sup, "live_counter"), None);
    assert_eq!(version(&sup, "live_counter"), before + 1);
}

#[test]
fn a_new_file_loads_on_a_worker_and_asks_like_any_other() {
    let dir = TempDir::new("load-job");
    let path = dir.write("fresh.mr", &plain("Fresh"));
    let mut sup = supervisor();
    assert!(sup.load_job("outline", &path).is_err());
    let job = sup.load_job("fresh", &path).unwrap();
    assert!(sup.load_job("fresh", &path).is_err(), "it is on its way");
    assert!(!sup.plugin("fresh").unwrap().is_runnable());
    let prepared = on_worker(job).unwrap();
    assert!(matches!(
        sup.commit_reload(prepared).unwrap(),
        ReloadCommit::Done(ReloadOutcome::PendingApproval(_))
    ));
    sup.approve_plugin("fresh").unwrap();
    assert_eq!(click(&mut sup, "fresh"), None);
    // From here on it is the file's plugin.
    std::fs::write(&path, plain("Newer")).unwrap();
    assert!(matches!(
        sup.reload_plugin("fresh"),
        Ok(ReloadOutcome::Swapped { .. })
    ));
}

// ----- changing a plugin the person kept ------------------------------------------------

/// Plugin `c` as Keep leaves it, one click later.
fn kept(dir: &TempDir, source: &str) -> (PluginSupervisor, std::path::PathBuf) {
    let (mut sup, path) = installed(dir, source);
    sup.lockfile_mut().mark_kept("c", source);
    click(&mut sup, "c");
    sup.refresh_view("c", &snapshot()).unwrap();
    (sup, path)
}

#[test]
fn a_change_of_a_kept_plugin_stands_in_for_it() {
    let dir = TempDir::new("live-kept");
    let (mut sup, _) = kept(&dir, &plain("kept"));
    let names = |sup: &PluginSupervisor| sup.kept_plugins().len();
    assert_eq!((names(&sup), sup.kept_plugins()[0].generation), (1, 1));
    // Every session has to read it itself.
    sup.read_kept_source(B, "c").unwrap();
    for base in [None, Some(1)] {
        let e = job(&sup, A, "c", &plain("next"), base).unwrap_err();
        assert_eq!((e.code, e.current), (LiveErrorCode::Stale, Some(1)));
    }
    assert_eq!(sup.read_kept_source(A, "c").unwrap(), plain("kept"));

    // What fails, or is only tried, changes nothing.
    let before = fingerprint(&sup, "c");
    assert!(
        on_worker(job(&sup, A, "c", "import editor\npub fn init( {", Some(1)).unwrap()).is_err()
    );
    let tried = on_worker(job(&sup, A, "c", &migrating("next"), Some(1)).unwrap()).unwrap();
    assert_eq!(tried.dry_run_report().state, "migrated");
    assert_eq!(
        (fingerprint(&sup, "c"), sup.settle_kept()),
        (before, vec![])
    );

    // A click while it is prepared is not lost.
    let prepared = on_worker(job(&sup, A, "c", &migrating("next"), Some(1)).unwrap()).unwrap();
    click(&mut sup, "c");
    let LiveCommit::Again(again) = sup.commit_live(prepared, None, String::new()).unwrap() else {
        panic!("the state moved on");
    };
    let module = done(
        sup.commit_live(on_worker(*again).unwrap(), None, String::new())
            .unwrap(),
    );
    assert_eq!((module.name.as_str(), module.generation), ("live_c", 2));
    assert_eq!(
        version(&sup, "live_c"),
        300,
        "one, two clicks, migrated once"
    );
    assert_eq!(sup.settle_kept(), [("c".to_owned(), true)]);
    assert!(sup.rests("c") && !sup.plugin("c").unwrap().is_runnable());
    assert_eq!((names(&sup), sup.settle_kept()), (0, vec![]));

    // The next change is an ordinary one, and the first undone brings the plugin back.
    put(&mut sup, "c", &plain("later"), Some(2));
    sup.undo_live(Some(A), None).unwrap();
    assert_eq!(title(&sup, "live_c"), "next");
    let undone = sup.undo_live(Some(A), None).unwrap();
    assert!(matches!(undone, LiveUndo::Removed { .. }), "{undone:?}");
    assert_eq!(sup.settle_kept(), [("c".to_owned(), false)]);
    assert_eq!((version(&sup, "c"), title(&sup, "c")), (3, "kept".into()));
}

#[test]
fn a_kept_plugin_wakes_however_the_change_ends() {
    let dir = TempDir::new("live-kept-wakes");
    let (mut sup, _) = kept(&dir, &plain("kept"));
    let start = |sup: &mut PluginSupervisor, source: &str| {
        sup.read_kept_source(A, "c").unwrap();
        put(sup, "c", source, Some(1));
        sup.settle_kept();
        assert!(sup.rests("c"));
    };
    start(&mut sup, &plain("next"));
    sup.suspend_live(true);
    sup.settle_kept();
    assert!(!sup.rests("c"), "a pause shows what is installed");
    sup.suspend_live(false);
    sup.settle_kept();
    assert!(sup.rests("c"));
    sup.remove_live(Some(A), "c").unwrap();
    sup.settle_kept();
    assert!(!sup.rests("c"));

    start(&mut sup, &plain("next"));
    sup.end_live_session(A);
    sup.settle_kept();
    assert!(!sup.rests("c"));

    start(&mut sup, &fails_later("next"));
    click(&mut sup, "live_c");
    for _ in 0..3 {
        let _ = sup.refresh_view("live_c", &snapshot());
    }
    sup.settle_kept();
    assert!(sup.plugin("live_c").unwrap().module.is_none());
    assert!(!sup.rests("c"), "one that is down stands in for nothing");
    // The fix goes on from the plugin again.
    click(&mut sup, "c");
    let head = sup.plugin("live_c").unwrap().live_health();
    assert!(matches!(head, LiveHealth::RolledBack { .. }), "{head:?}");
    put(&mut sup, "c", &plain("fixed"), Some(2));
    assert_eq!(version(&sup, "live_c"), 3);
}

#[test]
fn a_session_gets_no_more_from_a_kept_plugin_than_it_may_have_itself() {
    let dir = TempDir::new("live-kept-scope");
    let source = counter("kept", 1, READS_TERMINAL, "");
    let (mut sup, _) = kept(&dir, &source);
    assert_eq!(
        sup.kept_module("c", LiveScope::Interface).unwrap_err().code,
        LiveErrorCode::Refused
    );
    assert!(sup.takes_over("c", LiveScope::Interface).is_none());
    sup.read_kept_source(A, "c").unwrap();
    // What it knows stays with it.
    let module = put(&mut sup, "c", &plain("next"), Some(1));
    assert_eq!(module.state, "0");
    assert_eq!(version(&sup, "live_c"), 1);
    sup.remove_live(None, "c").unwrap();
    // Its permission is not inherited, and it runs until the person says yes.
    let asks = put(&mut sup, "c", &source, Some(1));
    assert!(matches!(asks.health, LiveHealth::NeedsApproval { .. }));
    assert!(sup.settle_kept().is_empty());
    let request = sup.pending_approval("live_c").unwrap();
    let start = sup
        .approve_pending_job(
            "live_c",
            &request.source_hash,
            &request.added_capabilities,
            snapshot(),
        )
        .unwrap();
    let prepared = on_worker(start).unwrap();
    done(sup.commit_live(prepared, None, String::new()).unwrap());
    assert_eq!(version(&sup, "live_c"), 2, "with the permission it goes on");
    assert_eq!(sup.settle_kept(), [("c".to_owned(), true)]);
}

#[test]
fn only_what_the_person_kept_unchanged_can_be_changed() {
    let dir = TempDir::new("live-kept-limits");
    let (mut sup, path) = installed(&dir, &plain("mine"));
    // Not from a live session: a module of that name stays beside it, as ever.
    assert!(sup.kept_plugins().is_empty() && sup.read_kept_source(A, "c").is_err());
    put(&mut sup, "c", &plain("x"), None);
    assert!(sup.settle_kept().is_empty());
    sup.remove_live(None, "c").unwrap();

    // Changed on disk while the plugin still runs the kept text.
    sup.lockfile_mut().mark_kept("c", &plain("mine"));
    sup.read_kept_source(A, "c").unwrap();
    let late = on_worker(job(&sup, A, "c", &plain("next"), Some(1)).unwrap()).unwrap();
    dir.write("c.mr", &plain("edited"));
    let e = on_worker(job(&sup, A, "c", &plain("next"), Some(1)).unwrap()).unwrap_err();
    assert!(e.message().contains(&*path.to_string_lossy()), "{e}");
    // The same when it changes after the worker looked.
    let LiveCommit::Again(again) = sup.commit_live(late, None, String::new()).unwrap() else {
        panic!("the file changed");
    };
    assert!(
        on_worker(*again)
            .unwrap_err()
            .message()
            .contains("Change the file")
    );
    // And once the plugin runs the new text.
    sup.reload_plugin("c").unwrap();
    let e = job(&sup, A, "c", &plain("next"), Some(2)).unwrap_err();
    assert!(e.message.contains("Change the file"), "{e:?}");
    assert!(sup.kept_plugins().is_empty() && sup.live_modules().is_empty());
}

#[test]
fn a_kept_plugin_takes_the_version_the_person_said_yes_to() {
    let dir = TempDir::new("live-kept-offer");
    let (mut sup, _) = kept(&dir, &plain("kept"));
    sup.read_kept_source(A, "c").unwrap();
    put(&mut sup, "c", &plain("next"), Some(1));
    sup.settle_kept();
    // It needs nothing new, and still asks.
    assert_eq!(sup.offer_kept("live_c").as_deref(), Some("c"));
    assert!(sup.withdraw_offer("c") && !sup.withdraw_offer("c"));
    assert_eq!(
        (title(&sup, "c"), sup.pending_approval("c")),
        ("kept".into(), None)
    );

    sup.offer_kept("live_c").unwrap();
    let request = sup.pending_approval("c").unwrap();
    let (hash, caps) = (request.source_hash, request.added_capabilities);
    assert!(sup.accept_offer("c", "other", &caps).is_err());
    click(&mut sup, "live_c");
    sup.accept_offer("c", &hash, &caps).unwrap();
    assert_eq!((title(&sup, "c"), version(&sup, "c")), ("next".into(), 3));
    let entry = sup.lockfile().get("c").unwrap();
    assert_eq!(
        entry.kept,
        Some(zeile_plugin_host::source_sha256(&plain("next")))
    );
    assert!(sup.rests("c"), "until the module goes");
    sup.remove_live(None, "c").unwrap();
    sup.settle_kept();
    assert_eq!(click(&mut sup, "c"), None);
}
