//! Writes are transactional, the broker enforces scope, and runaway plugins are cancelled.

mod common;

use std::borrow::Cow;

use common::{snapshot, supervisor};
use zeile_plugin_host::{
    BufferReadView, EMPTY_DIR_LISTING_JSON, HostDataProvider, HostSnapshot, PluginBrokerPolicy,
    PluginLimits, PluginStatus, PolicyViolation, QueuedWrite,
};
use zeile_protocol::{Action, PluginEvent, UiToast};

const FLAKY: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "inserted")
    let _ = editor.set_status("edited")
    match ev {
        editor.Event::Key(k) => {
            if k == "trap" {
                let zero = state.version - 1
                return editor.StateEnvelope(version: 10 / zero, json: state.json)
            }
            if k == "spin" {
                let mut i = 0
                while i >= 0 {
                    i = i + 1
                }
            }
            editor.StateEnvelope(version: state.version + 1, json: state.json)
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "flaky " + state.version.to_string())
}
"#;

fn flaky() -> zeile_plugin_host::PluginSupervisor {
    let mut sup = supervisor();
    let status = sup.load_from_source("flaky", FLAKY).unwrap();
    assert!(matches!(status, PluginStatus::PendingApproval(_)));
    sup.approve_plugin("flaky").unwrap();
    sup
}

fn key(k: &str) -> PluginEvent {
    PluginEvent::Key(k.to_owned())
}

#[test]
fn a_clean_run_commits_its_writes() {
    let mut sup = flaky();
    let result = sup.dispatch_event("flaky", key("ok"), &snapshot());
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::ProposeEdit {
                buffer_id: 1,
                start_byte: 0,
                end_byte: 0,
                insert: "inserted".to_owned()
            },
            QueuedWrite::SetStatus {
                message: "edited".to_owned()
            },
        ]
    );
    assert_eq!(sup.plugin("flaky").unwrap().state.version, 2);
}

#[test]
fn a_trap_discards_every_queued_write_and_keeps_state() {
    let mut sup = flaky();
    let result = sup.dispatch_event("flaky", key("trap"), &snapshot());
    assert!(result.writes.is_empty(), "{:?}", result.writes);
    let error = result.error.expect("trap reported");
    assert!(error.contains("division by zero"), "{error}");
    assert!(error.contains("10 / zero"), "rendered with source: {error}");
    assert!(!result.view_dirty);
    let plugin = sup.plugin("flaky").unwrap();
    assert_eq!(plugin.state.version, 1, "state unchanged");
    assert_eq!(
        plugin.status,
        PluginStatus::Active,
        "a trap does not disable"
    );
    assert_eq!(plugin.last_error.as_deref(), Some(error.as_str()));

    // The failed run is in the replay ring, including the discarded write attempts.
    let trace = sup.export_replay_trace("flaky").unwrap();
    assert!(trace.contains("editor.propose_edit"));
    assert!(trace.contains("DivisionByZero") || trace.contains("division"));
}

#[test]
fn a_runaway_plugin_is_cancelled_after_its_slice_budget() {
    let mut sup = flaky();
    // Slices that grant less than the total fuel make the slice count the binding limit.
    sup.set_limits(PluginLimits {
        slice_fuel: 1_000,
        max_slices: 200,
        ..PluginLimits::default()
    });
    let result = sup.dispatch_event("flaky", key("spin"), &snapshot());
    assert!(result.writes.is_empty());
    let error = result.error.unwrap();
    assert!(error.contains("cancelled after 200 fuel slices"), "{error}");
    let telemetry = result.telemetry.unwrap();
    assert_eq!(telemetry.slices, 200);
    assert!(telemetry.fuel_used > 0);
    let run = &sup.recent_replays()[0];
    assert!(!run.has_transcript);
    assert!(sup.verify_replay(run.id).unwrap_err().contains("cancelled"));
    assert_eq!(sup.plugin("flaky").unwrap().state.version, 1);

    // Reuse the same VM with a different snapshot. Neither the pending
    // writes nor the exhausted budget may survive the cancellation.
    let mut next = snapshot();
    next.buffer_id = 42;
    let retry = sup.dispatch_event("flaky", key("trap"), &next);
    assert!(retry.error.is_some() && retry.writes.is_empty());
    sup.verify_replay(sup.recent_replays()[0].id).unwrap();
    let ok = sup.dispatch_event("flaky", key("ok"), &next);
    assert!(ok.error.is_none(), "{:?}", ok.error);
    assert_eq!(ok.writes.len(), 2);
    assert!(matches!(
        ok.writes[0],
        QueuedWrite::ProposeEdit { buffer_id: 42, .. }
    ));
    sup.verify_replay(sup.recent_replays()[0].id).unwrap();
    assert_eq!(sup.plugin("flaky").unwrap().state.version, 2);
}

#[test]
fn default_limits_stop_runaways_by_total_fuel_not_slice_count() {
    let limits = PluginLimits::default();
    assert!(limits.slices_cover_total_fuel(), "{limits:?}");
    assert_eq!(limits.slice_fuel, 20_000);
    assert_eq!(limits.max_slices, 100);
    assert_eq!(limits.total_limits.fuel, 2_000_000);

    let mut sup = flaky();
    let result = sup.dispatch_event("flaky", key("spin"), &snapshot());
    assert!(result.writes.is_empty());
    let error = result.error.unwrap();
    assert!(error.to_lowercase().contains("fuel"), "{error}");
    assert!(!error.contains("cancelled after"), "{error}");
    assert_eq!(sup.plugin("flaky").unwrap().state.version, 1);
}

#[test]
fn a_plugin_out_of_total_fuel_traps_and_rolls_back() {
    let mut sup = flaky();
    let mut limits = PluginLimits {
        max_slices: usize::MAX,
        ..PluginLimits::default()
    };
    limits.total_limits.fuel = 50_000;
    sup.set_limits(limits);
    let result = sup.dispatch_event("flaky", key("spin"), &snapshot());
    assert!(result.writes.is_empty());
    let error = result.error.unwrap();
    assert!(error.to_lowercase().contains("fuel"), "{error}");
    assert!(result.telemetry.unwrap().fuel_used >= 50_000);
}

const OPENER: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let opened = editor.open_file(a.text_arg)
            let staged = editor.git_stage(a.text_arg)
            let _ = editor.set_status(if opened { "open ok" } else { "open refused" })
            let _ = editor.set_status(if staged { "stage ok" } else { "stage refused" })
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let _ = editor.set_status("views cannot write")
    editor.PluginView(title: "opener")
}
"#;

#[test]
fn the_broker_refuses_paths_outside_the_workspace() {
    let mut sup = supervisor();
    sup.load_from_source("opener", OPENER).unwrap();
    sup.approve_plugin("opener").unwrap();
    let snap = snapshot();

    for bad in ["../../etc/passwd", "/etc/passwd", "src/../../x"] {
        let result = sup.dispatch_event(
            "opener",
            PluginEvent::Action(Action::new("go").with_text(bad)),
            &snap,
        );
        assert_eq!(result.error, None);
        assert_eq!(
            result.writes,
            [
                QueuedWrite::SetStatus {
                    message: "open refused".to_owned()
                },
                QueuedWrite::SetStatus {
                    message: "stage refused".to_owned()
                },
            ],
            "{bad}"
        );
        assert_eq!(result.rejected.len(), 2);
        assert!(matches!(
            &result.rejected[0],
            PolicyViolation::PathOutsideWorkspace { extern_name, .. } if extern_name == "editor.open_file"
        ));
        assert!(matches!(
            &result.rejected[1],
            PolicyViolation::PathOutsideWorkspace { extern_name, .. } if extern_name == "editor.git_stage"
        ));
    }

    let result = sup.dispatch_event(
        "opener",
        PluginEvent::Action(Action::new("go").with_text("/work/repo/src/main.rs")),
        &snap,
    );
    // Accepted paths are queued in verified, workspace-relative form.
    assert_eq!(
        result.writes[..2],
        [
            QueuedWrite::OpenFile {
                path: "src/main.rs".to_owned()
            },
            QueuedWrite::GitStage {
                path: "src/main.rs".to_owned()
            },
        ]
    );
    assert!(result.rejected.is_empty());
}

#[test]
fn views_cannot_write() {
    let mut sup = supervisor();
    sup.load_from_source("opener", OPENER).unwrap();
    sup.approve_plugin("opener").unwrap();
    let view = sup.refresh_view("opener", &snapshot()).unwrap();
    assert_eq!(view.title, "opener");
}

// ---------------------------------------------------------------------------------------
// editor.notify and editor.list_dir
// ---------------------------------------------------------------------------------------

const NOTIFIER: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

fn flag(ok: Bool) -> String {
    if ok { "y" } else { "n" }
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let mut seen = ""
            let mut i = 0
            while i < a.int_arg.max(1) {
                seen = seen + flag(editor.notify(a.name, a.text_arg, "detail " + i.to_string(), "plugin.files"))
                i = i + 1
            }
            editor.StateEnvelope(version: state.version + 1, json: seen)
        },
        editor.Event::Key(k) => {
            let _ = editor.notify("info", "before the trap", "", "")
            let zero = state.version - 1
            editor.StateEnvelope(version: 10 / zero, json: k)
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let shown = editor.notify("info", "views cannot notify", "", "")
    editor.PluginView(title: "notifier " + flag(shown) + " " + editor.list_dir(""))
}
"#;

fn notifier() -> zeile_plugin_host::PluginSupervisor {
    let mut sup = supervisor();
    sup.load_from_source("notifier", NOTIFIER).unwrap();
    sup.approve_plugin("notifier").unwrap();
    sup
}

fn toast(severity: &str, title: &str, n: usize) -> UiToast {
    UiToast {
        severity: severity.to_owned(),
        title: title.to_owned(),
        detail: format!("detail {n}"),
        action_cmd: "plugin.files".to_owned(),
    }
}

#[test]
fn a_clean_run_collects_its_toasts_apart_from_writes() {
    let mut sup = notifier();
    let result = sup.dispatch_event(
        "notifier",
        PluginEvent::Action(Action::new("success").with_text("Saved")),
        &snapshot(),
    );
    assert_eq!(result.error, None);
    assert_eq!(result.toasts, [toast("success", "Saved", 0)]);
    // A toast is not a queued write: the app's write loop never sees it.
    assert!(result.writes.is_empty() && result.rejected.is_empty());
    assert_eq!(sup.plugin("notifier").unwrap().state.json, "y");
}

#[test]
fn a_trap_discards_toasts_with_the_rest_of_the_run() {
    let mut sup = notifier();
    let result = sup.dispatch_event("notifier", key("boom"), &snapshot());
    assert!(result.error.is_some());
    assert!(result.toasts.is_empty(), "{:?}", result.toasts);
    assert!(result.writes.is_empty());
}

#[test]
fn the_broker_refuses_malformed_and_excess_toasts() {
    let mut sup = notifier();
    let snap = snapshot();
    let send = |sup: &mut zeile_plugin_host::PluginSupervisor, severity: &str, title: &str| {
        sup.dispatch_event(
            "notifier",
            PluginEvent::Action(Action::new(severity).with_text(title)),
            &snap,
        )
    };

    let result = send(&mut sup, "shout", "Loud");
    assert!(result.toasts.is_empty());
    assert_eq!(
        result.rejected,
        [PolicyViolation::UnknownSeverity("shout".to_owned())]
    );
    // The plugin saw `false` and carried on.
    assert_eq!(sup.plugin("notifier").unwrap().state.json, "n");

    for bad_title in ["", "two\nlines", "nul\u{0}byte"] {
        let result = send(&mut sup, "info", bad_title);
        assert!(result.toasts.is_empty(), "{bad_title:?}");
        assert_eq!(result.rejected.len(), 1, "{bad_title:?}");
        assert_eq!(result.error, None);
    }

    // One run may raise a handful of toasts, not a flood.
    let limit = PluginBrokerPolicy::default().max_toasts_per_call;
    let flood = sup.dispatch_event(
        "notifier",
        PluginEvent::Action(
            Action::new("warning")
                .with_text("Again")
                .with_int(i64::try_from(limit).unwrap() + 3),
        ),
        &snap,
    );
    assert_eq!(flood.error, None);
    assert_eq!(flood.toasts.len(), limit);
    assert_eq!(flood.toasts[0], toast("warning", "Again", 0));
    assert_eq!(flood.rejected.len(), 3);
    assert!(
        flood
            .rejected
            .iter()
            .all(|v| *v == PolicyViolation::TooManyToasts { limit })
    );
    assert_eq!(
        sup.plugin("notifier").unwrap().state.json,
        "y".repeat(limit) + "nnn"
    );
}

#[test]
fn views_cannot_notify_but_may_list_folders() {
    let mut sup = notifier();
    let mut snap = snapshot();
    snap.dir_listings
        .insert(String::new(), r#"[{"name":"src"}]"#.to_owned());
    let view = sup.refresh_view("notifier", &snap).unwrap();
    // `notify` answered false in `view`; `list_dir("")` answered the workspace root.
    assert_eq!(view.title, r#"notifier n [{"name":"src"}]"#);
}

const LISTER: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let mut out = ""
            let mut i = 0
            while i < a.int_arg.max(1) {
                out = editor.list_dir(a.text_arg)
                i = i + 1
            }
            editor.StateEnvelope(version: state.version + 1, json: out)
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "lister")
}
"#;

fn lister() -> zeile_plugin_host::PluginSupervisor {
    let mut sup = supervisor();
    sup.load_from_source("lister", LISTER).unwrap();
    sup.approve_plugin("lister").unwrap();
    sup
}

fn listed(
    sup: &mut zeile_plugin_host::PluginSupervisor,
    snap: &HostSnapshot,
    path: &str,
) -> String {
    let result = sup.dispatch_event(
        "lister",
        PluginEvent::Action(Action::new("ls").with_text(path)),
        snap,
    );
    assert_eq!(result.error, None, "{path}");
    assert!(result.rejected.is_empty(), "{path}: {:?}", result.rejected);
    sup.plugin("lister").unwrap().state.json.clone()
}

#[test]
fn list_dir_answers_verified_workspace_relative_folders() {
    let mut sup = lister();
    let mut snap = snapshot();
    snap.dir_listings.insert(String::new(), "ROOT".to_owned());
    snap.dir_listings.insert("src".to_owned(), "SRC".to_owned());
    snap.dir_listings
        .insert("src/ui".to_owned(), "UI".to_owned());

    // The root has three spellings; folders may be relative or absolute under the root.
    for root in ["", ".", "/work/repo"] {
        assert_eq!(listed(&mut sup, &snap, root), "ROOT", "{root:?}");
    }
    for (path, want) in [
        ("src", "SRC"),
        ("./src", "SRC"),
        ("/work/repo/src", "SRC"),
        ("src/ui", "UI"),
        ("src/./ui", "UI"),
    ] {
        assert_eq!(listed(&mut sup, &snap, path), want, "{path:?}");
    }
    // A folder the host has no listing for is empty, not an error.
    assert_eq!(listed(&mut sup, &snap, "target"), EMPTY_DIR_LISTING_JSON);
}

#[test]
fn list_dir_never_leaves_the_workspace() {
    let mut sup = lister();
    let mut snap = snapshot();
    // A careless host that would answer anything it is asked.
    for leak in ["..", "../secrets", "/etc", "/", "src/../.."] {
        snap.dir_listings.insert(leak.to_owned(), "LEAK".to_owned());
    }
    for bad in [
        "..",
        "../secrets",
        "/etc",
        "/",
        "src/../..",
        "/work/repo/../other",
        "a\u{0}b",
    ] {
        let result = sup.dispatch_event(
            "lister",
            PluginEvent::Action(Action::new("ls").with_text(bad)),
            &snap,
        );
        assert_eq!(result.error, None, "{bad:?}");
        assert_eq!(result.rejected.len(), 1, "{bad:?}: {:?}", result.rejected);
        assert_eq!(
            sup.plugin("lister").unwrap().state.json,
            EMPTY_DIR_LISTING_JSON,
            "{bad:?}"
        );
    }
}

#[test]
fn list_dir_is_bounded_per_run() {
    let mut sup = lister();
    let mut snap = snapshot();
    snap.dir_listings.insert("src".to_owned(), "SRC".to_owned());
    let limit = PluginBrokerPolicy::default().max_dir_listings_per_call;

    let at_limit = sup.dispatch_event(
        "lister",
        PluginEvent::Action(
            Action::new("ls")
                .with_text("src")
                .with_int(i64::try_from(limit).unwrap()),
        ),
        &snap,
    );
    assert!(at_limit.rejected.is_empty());
    assert_eq!(sup.plugin("lister").unwrap().state.json, "SRC");

    let over = sup.dispatch_event(
        "lister",
        PluginEvent::Action(
            Action::new("ls")
                .with_text("src")
                .with_int(i64::try_from(limit).unwrap() + 40),
        ),
        &snap,
    );
    assert_eq!(over.error, None);
    // Calls past the budget answer an empty listing; the refusal is recorded once.
    assert_eq!(
        over.rejected,
        [PolicyViolation::TooManyDirListings { limit }]
    );
    assert_eq!(
        sup.plugin("lister").unwrap().state.json,
        EMPTY_DIR_LISTING_JSON
    );
}

#[test]
fn hosts_without_a_file_tree_answer_an_empty_listing() {
    // The trait default keeps hosts written before `list_dir` compiling and safe.
    struct Bare(Vec<String>);
    impl HostDataProvider for Bare {
        fn buffer_id(&self) -> i64 {
            0
        }
        fn buffer_kind(&self) -> Cow<'_, str> {
            "code".into()
        }
        fn buffer_path(&self) -> Cow<'_, str> {
            "".into()
        }
        fn cursor_line(&self) -> i64 {
            0
        }
        fn buffer(&self) -> &dyn BufferReadView {
            &self.0
        }
        fn symbols_json(&self) -> Cow<'_, str> {
            "[]".into()
        }
        fn diagnostics_json(&self) -> Cow<'_, str> {
            "[]".into()
        }
        fn git_status_json(&self) -> Cow<'_, str> {
            "[]".into()
        }
        fn git_diff_json(&self, _path: &str) -> Option<Cow<'_, str>> {
            None
        }
    }
    let bare = Bare(Vec::new());
    assert_eq!(bare.list_dir(""), EMPTY_DIR_LISTING_JSON);
    assert_eq!(bare.list_dir("src"), "[]");
    assert_eq!(HostSnapshot::default().list_dir(""), "[]");
}

#[test]
fn typing_filters_require_purity_and_stay_bound_to_one_approved_build() {
    use zeile_plugin_host::playground::TypingFilter;
    let mut sup = supervisor();
    let source = format!(
        r#"{FLAKY}
pub pure fn filter_insert(text: String) -> Result<String, String> {{
    if text == "bad" {{ return Err("invalid") }}
    Ok(text.to_uppercase())
}}"#
    );
    sup.load_from_source("upper", &source).unwrap();
    assert!(TypingFilter::new(sup.plugin("upper").unwrap()).is_none());
    sup.approve_plugin("upper").unwrap();
    let plugin = sup.plugin("upper").unwrap();
    let mut filter = TypingFilter::new(plugin).unwrap();
    assert_eq!(filter.apply(plugin, "ß").as_deref(), Some("SS"));
    assert_eq!(filter.apply(plugin, "bad"), None);
    assert_eq!(filter.apply(plugin, "ǆ").as_deref(), Some("Ǆ"));
    let other = format!(
        r#"{FLAKY}
fn helper() -> String {{ editor.buffer_path() }}
pub fn filter_insert(text: String) -> String {{ helper() + text }}"#
    );
    sup.load_from_source("other", &other).unwrap();
    sup.approve_plugin("other").unwrap();
    let other = sup.plugin("other").unwrap();
    assert!(TypingFilter::new(other).is_none());
    assert_eq!(filter.apply(other, "x"), None);
}
