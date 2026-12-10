//! Pull and merge requests: the forge reads answer in every export, the forge writes are
//! queued only from `update`, capability growth needs a new approval, and the built-in
//! `forge_reviews` panel runs end to end on the public externs.

mod common;

use std::collections::BTreeSet;

use common::{
    TempDir, builtin_supervisor, forge_detail, forge_list, forge_snapshot, snapshot, supervisor,
};
use zeile_plugin_host::{
    DenyOutcome, EMPTY_FORGE_LIST_JSON, HostSnapshot, PluginStatus, PluginSupervisor,
    PolicyViolation, QueuedWrite, ReloadOutcome,
};
use zeile_protocol::{
    Action, CapabilityKind, FORGE_DETAIL_WORK, FORGE_REFRESH_WORK, ForgeDetailRequest,
    ForgeListInfo, MAX_FORGE_REVIEWS, NodeKind, PLUGIN_TOTAL_FUEL, PluginEvent, UiToast,
    WorkRequest, json_payload,
};

fn act(name: &str) -> PluginEvent {
    PluginEvent::Action(Action::new(name))
}

fn toast(severity: &str, title: &str, detail: &str) -> UiToast {
    UiToast {
        severity: severity.to_owned(),
        title: title.to_owned(),
        detail: detail.to_owned(),
        action_cmd: String::new(),
    }
}

fn approve(number: i64) -> QueuedWrite {
    QueuedWrite::ForgeReview {
        number,
        verdict: "approve".to_owned(),
        body: String::new(),
    }
}

// ---------------------------------------------------------------------------------------
// The externs, driven by a small plugin
// ---------------------------------------------------------------------------------------

/// Calls every forge extern from both `update` and `view` and reports what each answered.
const FORGE_PROBE: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

fn flag(ok: Bool) -> String {
    if ok { "y" } else { "n" }
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let seen = match a.name {
                "create" => flag(editor.forge_create(a.text_arg, "Body", "", true)),
                "base" => flag(editor.forge_create("Title", "", a.text_arg, false)),
                "review" => flag(editor.forge_review(a.int_arg, a.text_arg, "Please rename this")),
                "approve" => flag(editor.forge_review(a.int_arg, "approve", "")),
                "checkout" => flag(editor.forge_checkout(a.int_arg)),
                "flood" => {
                    let mut out = ""
                    for n in 1..=a.int_arg {
                        out = out + flag(editor.forge_review(n, "approve", ""))
                    }
                    out + flag(editor.set_status("flooded"))
                },
                "trap" => {
                    let _ = editor.forge_review(a.int_arg, "approve", "")
                    let zero = state.version - 1
                    (10 / zero).to_string()
                },
                _ => "",
            }
            editor.StateEnvelope(version: state.version + 1, json: seen)
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let created = flag(editor.forge_create("From a view", "", "", false))
    let reviewed = flag(editor.forge_review(42, "approve", ""))
    let checked_out = flag(editor.forge_checkout(42))
    editor.PluginView(
        title: "probe " + created + reviewed + checked_out,
        lines: [
            editor.GenLine(text: editor.forge_list_json()),
            editor.GenLine(text: editor.forge_detail_json(42)),
            editor.GenLine(text: editor.forge_detail_json(7)),
            editor.GenLine(text: editor.forge_detail_json(0)),
        ],
    )
}
"#;

fn probe() -> PluginSupervisor {
    let mut sup = supervisor();
    let status = sup.load_from_source("probe", FORGE_PROBE).unwrap();
    let PluginStatus::PendingApproval(caps) = status else {
        panic!("expected a capability prompt, got {status:?}");
    };
    assert_eq!(
        caps.kinds,
        BTreeSet::from([
            CapabilityKind::ReadForge,
            CapabilityKind::Navigate,
            CapabilityKind::GitMutate,
            CapabilityKind::WriteForge,
        ])
    );
    let prompt = caps.describe().join("\n");
    assert!(
        prompt.contains("Read pull and merge requests: can list open pull and merge requests"),
        "{prompt}"
    );
    assert!(
        prompt.contains("Change pull and merge requests: can open pull and merge requests"),
        "{prompt}"
    );
    assert!(
        prompt.contains("Change git: can check out the branch of a pull or merge request"),
        "{prompt}"
    );
    sup.approve_plugin("probe").unwrap();
    sup
}

fn run(sup: &mut PluginSupervisor, action: Action) -> zeile_plugin_host::DispatchResult {
    let result = sup.dispatch_event("probe", PluginEvent::Action(action), &snapshot());
    assert_eq!(result.error, None);
    result
}

fn answers(sup: &PluginSupervisor) -> String {
    sup.plugin("probe").unwrap().state.json.clone()
}

#[test]
fn a_view_reads_reviews_but_cannot_change_them() {
    let mut sup = probe();
    let snap = forge_snapshot();
    let view = sup.refresh_view("probe", &snap).unwrap().clone();
    // All three writes answered `false`.
    assert_eq!(view.title, "probe nnn");
    // Both reads answered, straight from the snapshot.
    assert_eq!(view.lines[0].text, json_payload(&forge_list()).unwrap());
    assert_eq!(view.lines[1].text, json_payload(&forge_detail()).unwrap());
    // A review the host has not loaded, and a number that names none, answer "".
    assert_eq!(view.lines[2].text, "");
    assert_eq!(view.lines[3].text, "");

    // A host that knows no forge answers the empty list, which decodes like any other.
    let view = sup
        .refresh_view("probe", &HostSnapshot::default())
        .unwrap()
        .clone();
    assert_eq!(view.lines[0].text, EMPTY_FORGE_LIST_JSON);
    assert_eq!(
        serde_json::from_str::<ForgeListInfo>(&view.lines[0].text).unwrap(),
        ForgeListInfo::default()
    );
    assert_eq!(view.lines[1].text, "");
}

#[test]
fn update_queues_forge_writes_in_order() {
    let mut sup = probe();

    let result = run(&mut sup, Action::new("create").with_text("Add diffs"));
    assert_eq!(
        result.writes,
        [QueuedWrite::ForgeCreate {
            title: "Add diffs".to_owned(),
            body: "Body".to_owned(),
            base: String::new(),
            draft: true,
        }]
    );
    assert!(result.rejected.is_empty());
    assert_eq!(answers(&sup), "y");

    let result = run(&mut sup, Action::new("base").with_text("release/1.x"));
    assert_eq!(
        result.writes,
        [QueuedWrite::ForgeCreate {
            title: "Title".to_owned(),
            body: String::new(),
            base: "release/1.x".to_owned(),
            draft: false,
        }]
    );

    let result = run(
        &mut sup,
        Action::new("review")
            .with_int(42)
            .with_text("request_changes"),
    );
    assert_eq!(
        result.writes,
        [QueuedWrite::ForgeReview {
            number: 42,
            verdict: "request_changes".to_owned(),
            body: "Please rename this".to_owned(),
        }]
    );

    let result = run(&mut sup, Action::new("approve").with_int(41));
    assert_eq!(result.writes, [approve(41)]);

    let result = run(&mut sup, Action::new("checkout").with_int(40));
    assert_eq!(result.writes, [QueuedWrite::ForgeCheckout { number: 40 }]);
    assert!(result.writes.iter().all(QueuedWrite::is_forge));
    assert_eq!(result.writes[0].extern_name(), "editor.forge_checkout");
}

#[test]
fn the_broker_refuses_malformed_forge_writes() {
    let mut sup = probe();

    // The plugin sees `false`; the host sees why; nothing is queued.
    let refused = |sup: &mut PluginSupervisor, action: Action| {
        let result = run(sup, action);
        assert!(result.writes.is_empty(), "{:?}", result.writes);
        assert_eq!(answers(sup), "n");
        assert_eq!(result.rejected.len(), 1);
        result.rejected[0].clone()
    };

    for number in [0, -42] {
        assert_eq!(
            refused(&mut sup, Action::new("approve").with_int(number)),
            PolicyViolation::InvalidReviewNumber {
                extern_name: "editor.forge_review".to_owned(),
                number
            }
        );
        assert_eq!(
            refused(&mut sup, Action::new("checkout").with_int(number)),
            PolicyViolation::InvalidReviewNumber {
                extern_name: "editor.forge_checkout".to_owned(),
                number
            }
        );
    }
    // Only the three documented verdicts exist; a plugin cannot merge through a review.
    for verdict in ["merge", "close", "Approve"] {
        assert_eq!(
            refused(
                &mut sup,
                Action::new("review").with_int(42).with_text(verdict)
            ),
            PolicyViolation::UnknownAction {
                extern_name: "editor.forge_review".to_owned(),
                action: verdict.to_owned()
            }
        );
    }
    assert!(matches!(
        refused(&mut sup, Action::new("create").with_text("  ")),
        PolicyViolation::EmptyArgument { .. }
    ));
    assert!(matches!(
        refused(&mut sup, Action::new("create").with_text("two\nlines")),
        PolicyViolation::InvalidCharacters { .. }
    ));
    // A base branch can never pass as an option to the forge tool.
    for base in ["--repo=evil/x", "-f", "main..evil", "a b"] {
        let violation = refused(&mut sup, Action::new("base").with_text(base));
        assert!(
            matches!(
                violation,
                PolicyViolation::InvalidBranch { .. } | PolicyViolation::InvalidCharacters { .. }
            ),
            "{base}: {violation:?}"
        );
    }
    assert_eq!(
        refused(&mut sup, Action::new("base").with_text("--repo=evil/x")).to_string(),
        PolicyViolation::InvalidBranch {
            extern_name: "editor.forge_create".to_owned(),
            branch: "--repo=evil/x".to_owned()
        }
        .to_string()
    );
}

#[test]
fn one_run_queues_at_most_eight_forge_writes() {
    let mut sup = probe();
    let result = run(&mut sup, Action::new("flood").with_int(12));
    // Eight approvals are queued, four are refused, and the run still sets its status.
    assert_eq!(answers(&sup), "yyyyyyyynnnny");
    let mut expected: Vec<QueuedWrite> = (1..=8).map(approve).collect();
    expected.push(QueuedWrite::SetStatus {
        message: "flooded".to_owned(),
    });
    assert_eq!(result.writes, expected);
    assert_eq!(
        result.rejected,
        vec![PolicyViolation::TooManyForgeWrites { limit: 8 }; 4]
    );
}

#[test]
fn a_trap_discards_a_queued_review() {
    let mut sup = probe();
    let result = sup.dispatch_event(
        "probe",
        PluginEvent::Action(Action::new("trap").with_int(42)),
        &snapshot(),
    );
    let error = result.error.expect("trap reported");
    assert!(error.contains("division by zero"), "{error}");
    // The approval was accepted during the run and thrown away with it.
    assert!(result.writes.is_empty(), "{:?}", result.writes);
    assert_eq!(sup.plugin("probe").unwrap().state.version, 1);
    let trace = sup.export_replay_trace("probe").unwrap();
    assert!(trace.contains("editor.forge_review"), "{trace}");
}

// ---------------------------------------------------------------------------------------
// Capability approval
// ---------------------------------------------------------------------------------------

const READS_REVIEWS: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.set_status("read " + editor.forge_list_json().byte_len().to_string() + " bytes")
    state
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "reader") }
"#;

const APPROVES_REVIEWS: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.set_status("read " + editor.forge_list_json().byte_len().to_string() + " bytes")
    let _ = editor.forge_review(42, "approve", "")
    state
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "approver") }
"#;

#[test]
fn a_plugin_that_starts_reviewing_needs_a_new_approval() {
    let dir = TempDir::new("forge-grow");
    let mut sup = supervisor();
    let snap = forge_snapshot();
    let path = dir.write("reviewer.mr", READS_REVIEWS);
    let status = sup.load_from_file("reviewer", &path).unwrap();
    let PluginStatus::PendingApproval(caps) = status else {
        panic!("expected a capability prompt, got {status:?}");
    };
    assert!(caps.has(CapabilityKind::ReadForge) && !caps.has(CapabilityKind::WriteForge));
    sup.approve_plugin("reviewer").unwrap();
    let lock_before = sup.lockfile().clone();

    // The update reaches `forge_review`: the prompt names exactly that.
    std::fs::write(&path, APPROVES_REVIEWS).unwrap();
    assert!(matches!(
        sup.reload_plugin("reviewer").unwrap(),
        ReloadOutcome::PendingApproval(_)
    ));
    let request = sup.pending_approval("reviewer").expect("pending");
    assert!(request.expanded);
    assert_eq!(
        request.added_capabilities,
        BTreeSet::from(["editor.forge_review".to_owned()])
    );

    // Until the user answers, the approved version keeps running and reviews nothing.
    let result = sup.dispatch_event("reviewer", act("go"), &snap);
    assert_eq!(result.error, None);
    assert!(
        matches!(result.writes.as_slice(), [QueuedWrite::SetStatus { .. }]),
        "{:?}",
        result.writes
    );

    // Denying keeps it that way, and the lockfile never learns the write.
    assert_eq!(
        sup.deny_pending("reviewer"),
        Ok(DenyOutcome::KeptPrevious { generation: 1 })
    );
    assert_eq!(sup.lockfile(), &lock_before);
    assert!(
        !sup.lockfile()
            .get("reviewer")
            .unwrap()
            .externs
            .contains("editor.forge_review")
    );
    assert_eq!(sup.refresh_view("reviewer", &snap).unwrap().title, "reader");
    let result = sup.dispatch_event("reviewer", act("go"), &snap);
    assert!(!result.writes.iter().any(QueuedWrite::is_forge));

    // A new version that the user approves may review.
    std::fs::write(&path, format!("{APPROVES_REVIEWS}\n// v3\n")).unwrap();
    assert!(matches!(
        sup.reload_plugin("reviewer").unwrap(),
        ReloadOutcome::PendingApproval(_)
    ));
    let request = sup.pending_approval("reviewer").expect("pending");
    sup.approve_pending_checked(
        "reviewer",
        &request.source_hash,
        &request.added_capabilities,
    )
    .unwrap();
    let result = sup.dispatch_event("reviewer", act("go"), &snap);
    assert_eq!(result.writes.last(), Some(&approve(42)));
}

#[test]
fn an_unapproved_forge_plugin_never_runs() {
    let mut sup = supervisor();
    let status = sup.load_from_source("probe", FORGE_PROBE).unwrap();
    assert!(matches!(status, PluginStatus::PendingApproval(_)));
    let result = sup.dispatch_event(
        "probe",
        PluginEvent::Action(Action::new("approve").with_int(42)),
        &forge_snapshot(),
    );
    assert!(result.error.is_some());
    assert!(result.writes.is_empty());
    assert_eq!(sup.deny_pending("probe"), Ok(DenyOutcome::Unloaded));
    assert!(sup.plugin("probe").is_none());
    assert!(sup.lockfile().get("probe").is_none());
}

#[test]
fn the_builtin_panel_is_approved_with_exactly_its_externs() {
    let sup = builtin_supervisor();
    let entry = sup.lockfile().get("forge_reviews").expect("seeded");
    assert_eq!(
        entry.externs,
        BTreeSet::from([
            "editor.forge_checkout".to_owned(),
            "editor.forge_detail_json".to_owned(),
            "editor.forge_list_json".to_owned(),
            "editor.forge_review".to_owned(),
            "editor.notify".to_owned(),
            "editor.request_work".to_owned(),
        ])
    );
    // It was never granted the right to open a review on its own.
    assert!(!entry.externs.contains("editor.forge_create"));

    // Without the seeded approval it waits for the user like any other plugin.
    let mut sup = supervisor();
    let status = sup.load_builtin("forge_reviews").unwrap();
    let PluginStatus::PendingApproval(caps) = status else {
        panic!("expected pending approval, got {status:?}");
    };
    assert!(caps.has(CapabilityKind::WriteForge) && caps.has(CapabilityKind::GitMutate));
    let result = sup.dispatch_event("forge_reviews", act("forge:approve:42"), &forge_snapshot());
    assert!(result.error.is_some());
    assert!(result.writes.is_empty());
}

// ---------------------------------------------------------------------------------------
// The built-in panel
// ---------------------------------------------------------------------------------------

fn panel() -> PluginSupervisor {
    let mut sup = builtin_supervisor();
    assert_eq!(sup.load_builtin("forge_reviews"), Ok(PluginStatus::Active));
    sup
}

fn rows(view: &zeile_protocol::PluginView) -> Vec<(&str, &str, &str, bool)> {
    view.panel
        .nodes
        .iter()
        .filter(|n| n.id.starts_with("forge.item."))
        .map(|n| {
            (
                n.text.as_str(),
                n.icon.as_str(),
                n.detail.as_str(),
                n.active,
            )
        })
        .collect()
}

fn node_text<'a>(view: &'a zeile_protocol::PluginView, id: &str) -> &'a str {
    &view
        .panel
        .node_by_id(id)
        .unwrap_or_else(|| panic!("no node `{id}`"))
        .1
        .text
}

#[test]
fn forge_reviews_lists_filters_and_shows_a_review() {
    let mut sup = panel();
    let snap = forge_snapshot();
    let view = sup.refresh_view("forge_reviews", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    assert_eq!(view.title, "Pull Requests");
    assert_eq!(
        node_text(&view, "forge.stat"),
        "4 open · 1 needs review · 2 approved · GitHub (gh)"
    );
    assert_eq!(
        rows(&view),
        [
            (
                "#42 Add syntax-highlighted diffs",
                "check",
                "@alice · +128 -34 · ✓",
                false
            ),
            (
                "#41 Fix caret glide on wrapped lines",
                "alert",
                "@niklas · +12 -3 · CI ✗",
                false
            ),
            (
                "#40 Rework the plugin inspector",
                "clock",
                "@bob · +310 -45 · draft · CI …",
                false
            ),
            (
                "#39 Document the forge externs",
                "circle-dot",
                "@carol",
                false
            ),
        ]
    );
    assert!(view.panel.node_by_id("forge.detail").is_none());

    // A tab is plugin state: no write, a dirty view, and a shorter list.
    for (tab, shown) in [
        ("mine", vec!["#41 Fix caret glide on wrapped lines"]),
        ("to_review", vec!["#40 Rework the plugin inspector"]),
        ("ci_failed", vec!["#41 Fix caret glide on wrapped lines"]),
    ] {
        let result = sup.dispatch_event("forge_reviews", act(&format!("forge:tab:{tab}")), &snap);
        assert_eq!(result.error, None);
        assert!(result.writes.is_empty() && result.toasts.is_empty());
        assert!(result.view_dirty);
        let view = sup.refresh_view("forge_reviews", &snap).unwrap().clone();
        assert_eq!(view.panel.validate(), Ok(()));
        let texts: Vec<&str> = rows(&view).iter().map(|r| r.0).collect();
        assert_eq!(texts, shown, "{tab}");
    }
    let result = sup.dispatch_key("forge_reviews", "1", 0, &snap);
    assert_eq!(result.error, None);
    assert_eq!(
        rows(sup.refresh_view("forge_reviews", &snap).unwrap()).len(),
        4
    );

    // Clicking a row selects it and asks the host to load that review.
    let click = view
        .panel
        .node_by_id("forge.item.42")
        .unwrap()
        .1
        .action
        .clone()
        .expect("row action");
    assert_eq!(click, Action::new("forge:select:42"));
    let result = sup.dispatch_event("forge_reviews", PluginEvent::Action(click), &snap);
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [QueuedWrite::RequestWork(WorkRequest {
            id: "forge_reviews.detail.42".to_owned(),
            kind: FORGE_DETAIL_WORK.to_owned(),
            payload_json: json_payload(&ForgeDetailRequest { number: 42 }).unwrap(),
        })]
    );
    let view = sup.refresh_view("forge_reviews", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    assert!(rows(&view)[0].3, "the selected row is active");
    assert_eq!(
        node_text(&view, "forge.detail"),
        "#42 Add syntax-highlighted diffs"
    );
    assert_eq!(node_text(&view, "forge.detail.branch"), "feat/diffs → main");
    assert_eq!(
        node_text(&view, "forge.detail.facts"),
        "+128 -34 · 4 files · 1 comment"
    );
    assert_eq!(
        node_text(&view, "forge.detail.body"),
        "Diffs were plain text. This colors them with the theme."
    );
    let badges: Vec<&str> = view
        .panel
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Badge)
        .map(|n| n.text.as_str())
        .collect();
    assert_eq!(badges, ["Approved", "2 passed"]);
    let buttons: Vec<(&str, Action)> = ["checkout", "approve", "workbench"]
        .iter()
        .map(|id| {
            let node = view
                .panel
                .node_by_id(&format!("forge.detail.{id}"))
                .expect("detail button")
                .1;
            (node.text.as_str(), node.action.clone().expect("action"))
        })
        .collect();
    assert_eq!(
        buttons,
        [
            ("Checkout", Action::new("forge:checkout:42")),
            ("Approve", Action::new("forge:approve:42")),
            (
                "Open in Git Workbench",
                Action::new("forge:open_workbench").with_int(42)
            ),
        ]
    );

    // Before the host has loaded a review, the detail shows what the list knows.
    let mut unloaded = snap.clone();
    unloaded.forge_details.clear();
    let view = sup
        .refresh_view("forge_reviews", &unloaded)
        .unwrap()
        .clone();
    assert_eq!(view.panel.validate(), Ok(()));
    assert_eq!(node_text(&view, "forge.detail.facts"), "+128 -34");
    assert!(view.panel.node_by_id("forge.detail.body").is_none());
}

#[test]
fn forge_reviews_approves_and_checks_out_through_public_externs() {
    let mut sup = panel();
    let snap = forge_snapshot();
    sup.refresh_view("forge_reviews", &snap).unwrap();

    let result = sup.dispatch_event("forge_reviews", act("forge:approve:42"), &snap);
    assert_eq!(result.error, None);
    assert_eq!(result.writes, [approve(42)]);
    assert_eq!(
        result.toasts,
        [toast(
            "info",
            "Approving #42…",
            "Add syntax-highlighted diffs"
        )]
    );
    assert!(result.rejected.is_empty());

    let result = sup.dispatch_event("forge_reviews", act("forge:checkout:40"), &snap);
    assert_eq!(result.error, None);
    assert_eq!(result.writes, [QueuedWrite::ForgeCheckout { number: 40 }]);
    assert_eq!(
        result.toasts,
        [toast(
            "info",
            "Checking out #40…",
            "Rework the plugin inspector"
        )]
    );

    // Keys act on the review under the cursor.
    let view = sup.view("forge_reviews").unwrap();
    let line = view
        .lines
        .iter()
        .position(|l| l.text.contains("#41 Fix caret glide"))
        .expect("line of #41");
    let result = sup.dispatch_key("forge_reviews", "a", line, &snap);
    assert_eq!(result.writes, [approve(41)]);
    let result = sup.dispatch_key("forge_reviews", "c", line, &snap);
    assert_eq!(result.writes, [QueuedWrite::ForgeCheckout { number: 41 }]);
    // `Enter` is unbound, so it runs the line's own action: select.
    let result = sup.dispatch_key("forge_reviews", "Enter", line, &snap);
    assert!(matches!(
        result.writes.as_slice(),
        [QueuedWrite::RequestWork(request)] if request.kind == FORGE_DETAIL_WORK
            && request.payload_json == r#"{"number":41}"#
    ));
    // In the open detail, `Enter` on `[Approve]` approves and `c` there checks out.
    let view = sup.refresh_view("forge_reviews", &snap).unwrap();
    let approve_line = view
        .lines
        .iter()
        .position(|l| l.text == "  [Approve]")
        .expect("approve line");
    let result = sup.dispatch_key("forge_reviews", "Enter", approve_line, &snap);
    assert_eq!(result.writes, [approve(41)]);
    let result = sup.dispatch_key("forge_reviews", "c", approve_line, &snap);
    assert_eq!(result.writes, [QueuedWrite::ForgeCheckout { number: 41 }]);

    // On a line without a review the keys only explain themselves.
    for (key, hint) in [
        ("a", "Move the cursor to a review to approve it"),
        ("c", "Move the cursor to a review to check it out"),
    ] {
        let result = sup.dispatch_key("forge_reviews", key, 0, &snap);
        assert_eq!(result.error, None);
        assert!(result.writes.is_empty(), "{:?}", result.writes);
        assert_eq!(result.toasts, [toast("info", hint, "")]);
    }

    // `r` asks the host for a fresh list.
    let result = sup.dispatch_key("forge_reviews", "r", 0, &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::RequestWork(WorkRequest {
            id: "forge_reviews.refresh".to_owned(),
            kind: FORGE_REFRESH_WORK.to_owned(),
            payload_json: "{}".to_owned(),
        })]
    );
    // The host answers both work kinds itself and reports back with `WorkDone`.
    let result = sup.dispatch_event(
        "forge_reviews",
        PluginEvent::WorkDone {
            id: "forge_reviews.refresh".to_owned(),
            payload_json: "{}".to_owned(),
        },
        &snap,
    );
    assert_eq!(result.error, None);
    assert!(result.writes.is_empty());

    // Host actions pass through `update` untouched: no write, no toast.
    for action in [
        Action::new("forge:open_create"),
        Action::new("forge:open_workbench").with_int(42),
    ] {
        let result = sup.dispatch_event("forge_reviews", PluginEvent::Action(action), &snap);
        assert_eq!(result.error, None);
        assert!(result.writes.is_empty() && result.toasts.is_empty());
    }
    for key in ["n", "o"] {
        let result = sup.dispatch_key("forge_reviews", key, line, &snap);
        assert!(result.writes.is_empty() && result.toasts.is_empty());
    }
}

#[test]
fn forge_reviews_views_never_write_and_replay_exactly() {
    let mut sup = panel();
    sup.set_record_all_runs(true);
    let snap = forge_snapshot();
    sup.dispatch_event("forge_reviews", act("forge:select:42"), &snap);
    sup.refresh_view("forge_reviews", &snap).unwrap();
    sup.dispatch_event("forge_reviews", act("forge:approve:42"), &snap);

    let runs = sup.recent_replays();
    let run = |export: &str| {
        runs.iter()
            .find(|r| r.plugin == "forge_reviews" && r.export == export)
            .unwrap_or_else(|| panic!("no recorded `{export}` run"))
    };
    // The view asked for the list and the selected review, and for nothing else.
    let json = sup
        .replay()
        .find(run("view").id)
        .expect("view transcript")
        .transcript_json
        .clone();
    let transcript = morrow::Transcript::from_json(&json).unwrap();
    let names: Vec<&str> = transcript
        .calls
        .iter()
        .map(|c| c.extern_name.as_str())
        .collect();
    assert_eq!(
        names,
        ["editor.forge_list_json", "editor.forge_detail_json"]
    );
    // Every recorded run reproduces bit for bit: same calls, same result, same fuel.
    for export in ["init", "update", "view"] {
        let verdict = sup.verify_replay(run(export).id).expect("verifies");
        assert!(
            verdict.starts_with("Replay verified bit-for-bit"),
            "{verdict}"
        );
    }
}

#[test]
fn forge_reviews_stays_calm_without_a_forge_and_cheap_with_a_full_list() {
    let mut sup = panel();

    // No forge tool: one calm placeholder, and still a valid panel.
    let view = sup
        .refresh_view("forge_reviews", &snapshot())
        .unwrap()
        .clone();
    assert_eq!(view.panel.validate(), Ok(()));
    let empty = view
        .panel
        .node_by_id("forge.no_cli")
        .expect("empty state")
        .1;
    assert_eq!(empty.kind, NodeKind::Empty);
    assert_eq!(empty.text, "No forge tool found");
    assert_eq!(empty.detail, "Install gh or glab and run gh auth login");
    assert_eq!(view.panel.nodes.len(), 2);

    // Signed out, on GitLab.
    let mut snap = snapshot();
    snap.forge_list_json = json_payload(&ForgeListInfo {
        forge: "gitlab".to_owned(),
        review_noun: "Merge Request".to_owned(),
        cli_name: "glab".to_owned(),
        cli_available: true,
        ..ForgeListInfo::default()
    })
    .unwrap();
    let view = sup.refresh_view("forge_reviews", &snap).unwrap().clone();
    assert_eq!(view.title, "Merge Requests");
    let empty = view
        .panel
        .node_by_id("forge.signed_out")
        .expect("signed out")
        .1;
    assert_eq!(
        (empty.text.as_str(), empty.detail.as_str()),
        ("Not signed in to GitLab", "Run glab auth login")
    );

    // A payload the panel cannot read is reported instead of trapping the view.
    snap.forge_list_json = r#"{"forge":"github"}"#.to_owned();
    let view = sup.refresh_view("forge_reviews", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    assert!(view.panel.node_by_id("forge.unreadable").is_some());

    // The largest list a host sends renders within a small part of the fuel budget.
    let mut full = forge_list();
    let template = full.reviews[1].clone();
    full.reviews = (1..=MAX_FORGE_REVIEWS)
        .map(|n| zeile_protocol::ForgeReviewInfo {
            number: i64::try_from(n).unwrap(),
            title: format!("A long review title that will not fit the row, number {n}"),
            ..template.clone()
        })
        .collect();
    snap.forge_list_json = json_payload(&full).unwrap();
    let view = sup.refresh_view("forge_reviews", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    assert_eq!(rows(&view).len(), 60);
    assert_eq!(node_text(&view, "forge.more"), "… 40 more");
    let fuel = sup.plugin("forge_reviews").unwrap().telemetry.fuel_used;
    assert!(
        fuel < PLUGIN_TOTAL_FUEL / 4,
        "a full list used {fuel} of {PLUGIN_TOTAL_FUEL} fuel"
    );
}
