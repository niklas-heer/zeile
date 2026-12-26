//! The plugin, extension, and config inspector: a built-in sidebar view rendered through the
//! same `UiDocument` panel model as Morrow plugins.
//!
//! Its buttons send `PluginAction`s for the pseudo-plugin [`INSPECTOR`] (`inspector:tab:keys`,
//! `inspector:verify_replay:42`, ...), which the controller handles itself.
//!
//! The Morrow tab checks draft plugins, runs their tests with mocks, and shows the draft
//! running in a sandbox: its panel is embedded here with every action renamed to
//! `inspector:preview:<action>`, so a click runs the draft's `update` and nothing else.
//! Profile shows fuel hotspots, regression replays, sealed
//! checkpoints, symbolic branch exploration (`inspector:explore`), and the behavioral impact
//! of a pending reload (`inspector:impact`). Replays: the recorded host calls of the newest
//! recorded run, a what-if fork of it (`inspector:fork_replay`), and a `.mr` regression test
//! generated from it (`inspector:save_test`). All of them run offline against recordings,
//! so none has a live side effect.

use std::path::PathBuf;
use std::sync::OnceLock;

use zeile_core::{CommandId, KeyInput, LogicalKey, Mode, Severity};
use zeile_plugin_host::authoring::PreviewStep;
use zeile_plugin_host::{
    ExploreSummary, PluginImpactSummary, PluginProfileSummary, PluginStatus, PluginTelemetry,
    RecordedHostCall, RegressionSummary, ReplayEntrySummary, SEAL_KEY_LEN, SealKey, SealStatus,
    TimeTravelDiff, source_sha256,
};
use zeile_protocol::{Action, Face, MAX_UI_NODES, NodeKind, PluginView, UiDocument, UiNode};
use zeile_ui_rune::SidebarPanel;

use crate::controller::Controller;

mod workshop;

/// The sidebar name of the inspector.
pub(crate) const INSPECTOR: &str = "inspector";

/// Seconds between rebuilds of a shown inspector while nothing it watches changed.
const INSPECTOR_RECHECK: f64 = 0.25;

/// Replay rows listed at once.
const MAX_REPLAY_ROWS: usize = 14;

/// Recorded host calls the time-travel card lists before summarizing the rest.
const MAX_HOST_CALL_ROWS: usize = 4;

/// Impact groups the impact card lists, and field changes per group.
const MAX_IMPACT_GROUPS: usize = 3;
const MAX_FIELD_CHANGES: usize = 2;

/// View lines and key bindings of a previewed plugin the Morrow tab shows.
const MAX_PREVIEW_LINES: usize = 300;
const MAX_PREVIEW_KEYS: usize = 8;

/// Captured writes, toasts, and refusals the Morrow tab lists for the last preview action.
const MAX_PREVIEW_NOTES: usize = 6;

/// Nodes of the Inspector document kept free for what follows an embedded preview.
const PREVIEW_NODE_RESERVE: usize = 128;

/// The longest one-line value the sidebar shows before eliding it.
const MAX_LINE_CHARS: usize = 64;

/// The export `inspector:explore` checks unless one is named: every plugin's `init` is pure.
const DEFAULT_EXPLORE_EXPORT: &str = "init";

/// The inspector's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum InspectorTab {
    #[default]
    Plugins,
    Config,
    Replays,
    Keys,
    /// Morrow v0.9 tooling: fuel hotspots, regression replays, sealed state.
    Profile,
    Morrow,
}

impl InspectorTab {
    pub(crate) const ALL: [Self; 6] = [
        Self::Plugins,
        Self::Config,
        Self::Replays,
        Self::Keys,
        Self::Profile,
        Self::Morrow,
    ];

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Plugins => "plugins",
            Self::Config => "config",
            Self::Replays => "replays",
            Self::Keys => "keys",
            Self::Profile => "profile",
            Self::Morrow => "morrow",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Plugins => "Plugins",
            Self::Config => "Config",
            Self::Replays => "Replays",
            Self::Keys => "Keys",
            Self::Profile => "Profile",
            Self::Morrow => "Morrow",
        }
    }

    pub(crate) fn parse(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|t| t.id() == name || (name.len() == 1 && t.id().starts_with(&name)))
    }
}

/// The keys that switch tabs, as the header names them.
const TAB_KEYS: &str = if cfg!(target_os = "macos") {
    "⌥⌘1–6"
} else {
    "alt 1–6"
};

/// What the inspector shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InspectorState {
    pub(crate) tab: InspectorTab,
    /// The last replay verification: run id and verdict.
    pub(crate) verify: Option<(u64, Result<String, String>)>,
    /// The plugin the Profile tab measures (`outline` until another is profiled).
    pub(crate) profile_plugin: String,
    /// The last deterministic profile (`PluginSupervisor::profile_plugin`).
    pub(crate) profile: Option<Result<PluginProfileSummary, String>>,
    /// The last call-level regression replay (`PluginSupervisor::regression_replay`).
    pub(crate) regression: Option<Result<RegressionSummary, String>>,
    /// The last `MRSE` v1 checkpoint: its status and size in bytes.
    pub(crate) seal: Option<Result<(SealStatus, usize), String>>,
    /// Where the last flame graph was written.
    pub(crate) flamegraph: Option<PathBuf>,
    /// The last symbolic branch exploration (`PluginSupervisor::explore_plugin`).
    pub(crate) explore: Option<Result<ExploreSummary, String>>,
    /// The last impact analysis: the plugin, and its report (`None` when it had no pending
    /// reload and no changed source on disk).
    pub(crate) impact: Option<(String, Result<Option<PluginImpactSummary>, String>)>,
    /// The recorded run the time-travel card follows after a fork or a saved test.
    pub(crate) travel_run: Option<u64>,
    /// The last what-if fork (`PluginSupervisor::fork_and_replay`).
    pub(crate) fork: Option<Result<TimeTravelDiff, String>>,
    /// Where the last regression test was saved.
    pub(crate) saved_test: Option<PathBuf>,
}

/// A neutral reply that differs from the recorded one, for a what-if fork. Each variant
/// encodes through `zeile_protocol::to_host_value`, so Morrow sees the exact ABI value.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WhatIf {
    Bool(bool),
    Int(i64),
    Str(String),
    NoneOption,
    EmptyList,
}

impl WhatIf {
    /// The alternate for a reply of type `ret` (Morrow's display, such as `Option<String>`)
    /// that was recorded as `recorded`, or `None` when no simple alternate differs.
    fn for_reply(ret: &str, recorded: &str) -> Option<Self> {
        match ret {
            "Bool" => Some(Self::Bool(recorded.trim() != "true")),
            "Int" => Some(Self::Int(i64::from(recorded.trim() == "0"))),
            "String" if recorded.trim() == "\"\"" => Some(Self::Str("what-if".to_owned())),
            "String" => Some(Self::Str(String::new())),
            r if r.starts_with("Option<") && !recorded.trim().starts_with("None") => {
                Some(Self::NoneOption)
            }
            r if r.starts_with("List<") && recorded.trim() != "[]" => Some(Self::EmptyList),
            _ => None,
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
            Self::Str(s) => format!("{s:?}"),
            Self::NoneOption => "None".to_owned(),
            Self::EmptyList => "[]".to_owned(),
        }
    }
}

/// `s` cut to `max` characters with an ellipsis.
fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", s[..cut].trim_end()),
        None => s.to_owned(),
    }
}

/// `a` and `b` from shortly before the first character where they differ, so two long
/// outcomes that share a prefix show what changed.
fn divergent_tails(a: &str, b: &str) -> (String, String) {
    const CONTEXT: usize = 16;
    let first = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let tail = |s: &str| {
        let skip = first.saturating_sub(CONTEXT);
        if skip == 0 {
            clip(s, MAX_LINE_CHARS)
        } else {
            let rest: String = s.chars().skip(skip).collect();
            format!("…{}", clip(&rest, MAX_LINE_CHARS))
        }
    };
    (tail(a), tail(b))
}

/// The tone of a Morrow v1.0 verification status.
fn status_face(status: &str) -> Face {
    match status {
        "proven" | "exhaustive_within_domain" => Face::Success,
        "searched" => Face::Accent,
        "counterexample" => Face::Error,
        _ => Face::Warning,
    }
}

/// `exhaustive_within_domain` → `exhaustive`: the badge text of a verification status.
fn status_label(status: &str) -> &str {
    match status {
        "exhaustive_within_domain" => "exhaustive",
        other => other,
    }
}

/// The plugin the Profile tab measures by default.
const DEFAULT_PROFILE_PLUGIN: &str = "outline";

/// The key this editor session seals plugin checkpoints with. It is made fresh for every
/// session and never written anywhere, so no production seal key ships with Zeile; a
/// checkpoint proves only that this session sealed it and nobody changed it since.
fn session_seal_key() -> &'static SealKey {
    static KEY: OnceLock<SealKey> = OnceLock::new();
    KEY.get_or_init(|| {
        use std::hash::{BuildHasher, Hasher};
        let mut bytes = [0u8; SEAL_KEY_LEN];
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        for (i, chunk) in bytes.chunks_mut(8).enumerate() {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(nanos);
            h.write_u32(std::process::id());
            h.write_usize(i);
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
        // RandomState keys are random per process: an all-zero result is impossible in
        // practice, and `SealKey::new` refuses one anyway.
        bytes[0] |= 1;
        SealKey::new(format!("zeile-session-{}", std::process::id()), bytes)
            .unwrap_or_else(|_| unreachable!("a non-zero 32-byte key with a plain id"))
    })
}

/// Builds a flat node arena.
#[derive(Default)]
struct Doc {
    nodes: Vec<UiNode>,
    roots: Vec<usize>,
}

impl Doc {
    fn add(&mut self, node: UiNode) -> usize {
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    fn parent(&mut self, mut node: UiNode, children: Vec<usize>) -> usize {
        node.children = children;
        self.add(node)
    }

    fn root(&mut self, idx: usize) {
        self.roots.push(idx);
    }

    fn finish(self) -> UiDocument {
        UiDocument {
            roots: self.roots,
            nodes: self.nodes,
            ..UiDocument::default()
        }
    }
}

fn text(id: impl Into<String>, s: impl Into<String>, face: Face) -> UiNode {
    UiNode {
        text: s.into(),
        face,
        ..UiNode::new(id, NodeKind::Text)
    }
}

fn button(id: impl Into<String>, label: impl Into<String>, action: &str, active: bool) -> UiNode {
    UiNode {
        text: label.into(),
        active,
        action: Some(Action::new(action)),
        ..UiNode::new(id, NodeKind::Button)
    }
}

fn metric(id: impl Into<String>, label: &str, value: impl Into<String>, face: Face) -> UiNode {
    UiNode {
        text: label.to_owned(),
        detail: value.into(),
        face,
        ..UiNode::new(id, NodeKind::Metric)
    }
}

fn section(id: impl Into<String>, title: impl Into<String>) -> UiNode {
    UiNode {
        text: title.into(),
        ..UiNode::new(id, NodeKind::Section)
    }
}

/// A section titled as a heading (`Git Status`) rather than a small uppercase label.
fn heading_section(id: impl Into<String>, title: impl Into<String>) -> UiNode {
    UiNode {
        face: Face::Heading,
        ..section(id, title)
    }
}

/// `git_status` → `Git Status`, `outline` → `Outline`.
pub(crate) fn humanize(name: &str) -> String {
    // The workbench built-ins read as the feature they power.
    match name {
        "agent_studio" => return "Agent Studio".to_owned(),
        "terminal_panel" => return "Terminal".to_owned(),
        "plugin_manager" => return "Plugin Manager".to_owned(),
        "forge_reviews" => return "Forge Reviews".to_owned(),
        "projects" => return "Projects".to_owned(),
        "wrapped" => return "Wrapped".to_owned(),
        _ => {}
    }
    name.split(['_', '-', '.'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Points of a 0..=1000 meter for `used` of `budget` on a square-root scale, so a run that
/// spends 0.4% of its budget still shows a visible sliver instead of an empty track.
fn sqrt_meter(used: u64, budget: u64) -> i64 {
    if used == 0 || budget == 0 {
        return 0;
    }
    let frac = (used as f64 / budget as f64).clamp(0.0, 1.0);
    ((frac.sqrt() * 1000.0).round() as i64).max(1)
}

/// The toggle for recording every plugin run: a quiet bordered button with its state on
/// the right, so it never outshouts the panel.
fn record_toggle(record: bool) -> UiNode {
    UiNode {
        detail: if record { "ON" } else { "OFF" }.into(),
        ..button(
            "toggle-record",
            "Record all replays",
            "inspector:toggle_record",
            false,
        )
    }
}

/// `3_700` → `3.7k`.
fn compact(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// The status badge of a plugin: label and tone.
fn plugin_status(t: &PluginTelemetry) -> (&'static str, Face) {
    match &t.status {
        PluginStatus::PendingApproval(_) => ("Pending", Face::Warning),
        PluginStatus::Error(_) => ("Trapped", Face::Error),
        PluginStatus::Active if t.last_error.is_some() => ("Trapped", Face::Error),
        PluginStatus::Active => ("Running", Face::Success),
    }
}

impl Controller {
    /// True while the inspector is in the sidebar.
    pub(crate) fn inspector_open(&self) -> bool {
        self.sidebar_plugin.as_deref() == Some(INSPECTOR)
    }

    /// Shows the inspector (`space h d`, `C-h d`, the palette, the `Inspect` button), or
    /// hides it when it is already shown.
    pub(crate) fn toggle_inspector(&mut self) {
        if self.inspector_open() {
            self.sidebar.clear();
            self.sidebar_plugin = None;
            self.bump();
        } else {
            self.open_inspector(None);
        }
    }

    /// Shows the inspector, optionally on `tab`.
    pub(crate) fn open_inspector(&mut self, tab: Option<InspectorTab>) {
        self.leave_zen_for_panel();
        if let Some(tab) = tab {
            self.inspector.tab = tab;
        }
        self.sidebar_plugin = Some(INSPECTOR.to_owned());
        self.sidebar.clear();
        self.refresh_inspector();
    }

    /// Rebuilds the inspector panel when it is shown; bumps the version only when it changed.
    pub(crate) fn refresh_inspector(&mut self) {
        if !self.inspector_open() {
            return;
        }
        let document = self.inspector_document();
        if self
            .sidebar
            .first()
            .is_some_and(|p| p.plugin == INSPECTOR && p.document == document)
        {
            return;
        }
        self.sidebar = vec![SidebarPanel {
            plugin: INSPECTOR.to_owned(),
            title: "Inspector".to_owned(),
            document,
        }];
        self.bump();
    }

    /// Keeps the shown inspector current between frames. Its document covers every plugin
    /// and replay, so it is rebuilt when a plugin ran or anything on screen changed, and
    /// otherwise only every [`INSPECTOR_RECHECK`].
    pub(crate) fn poll_inspector(&mut self, now: f64) {
        if !self.inspector_open() {
            return;
        }
        let runs = self.plugins.active_plugins().map(|p| p.run_count).sum();
        let (version, seen_runs, at) = self.inspector_seen;
        if (version, seen_runs) == (self.version, runs) && (now - at).abs() < INSPECTOR_RECHECK {
            return;
        }
        self.refresh_inspector();
        self.inspector_seen = (self.version, runs, now);
    }

    /// Runs an inspector button.
    pub(crate) fn inspector_action(&mut self, action: &Action) {
        let name = action
            .name
            .strip_prefix("inspector:")
            .unwrap_or(&action.name);
        let (verb, arg) = name.split_once(':').unwrap_or((name, ""));
        match verb {
            "tab" => {
                if let Some(tab) = InspectorTab::parse(arg) {
                    self.inspector.tab = tab;
                }
            }
            "new_plugin" => self.new_plugin_example(),
            "workshop" => self.workshop_action(arg, &action.text_arg),
            "check_plugin" => self.request_plugin_check(false),
            "test_plugin" => self.request_plugin_check(true),
            "install_copy" => self.prompt_install_copy(),
            "choose_tool" => {
                if let Some(surface) = crate::replacements::Surface::ALL
                    .into_iter()
                    .find(|s| s.id() == arg)
                {
                    self.choose_tool(surface);
                }
            }
            "restore_tool" => {
                if let Some(surface) = crate::replacements::Surface::ALL
                    .into_iter()
                    .find(|s| s.id() == arg)
                {
                    self.restore_default_tool(surface);
                }
            }
            "load_at_startup" => self.enable_draft_on_startup(),
            "goto_message" => {
                if let Ok(index) = arg.parse() {
                    self.goto_plugin_message(index);
                }
            }
            // An action of the previewed draft: everything after the verb is its name.
            "preview" => self.preview_action(Action {
                name: arg.to_owned(),
                ..action.clone()
            }),
            "preview_reset" => self.reset_plugin_preview(),
            "preview_refresh" => self.refresh_plugin_preview(),
            "reload_plugins" => self.reload_plugins(),
            "reload_config" => self.reload_config(),
            "toggle_record" => {
                let on = !self.plugins.record_all_runs();
                self.plugins.set_record_all_runs(on);
                self.status(
                    Severity::Info,
                    format!("record all replays: {}", if on { "ON" } else { "OFF" }),
                );
            }
            "clear_trace" => self.ws.key_trace_mut().clear(),
            "profile" => {
                let name = if arg.is_empty() {
                    self.profile_target()
                } else {
                    arg.to_owned()
                };
                self.profile_plugin(&name);
            }
            "regression" => {
                let name = if arg.is_empty() {
                    self.profile_target()
                } else {
                    arg.to_owned()
                };
                self.regression_replay(&name);
            }
            "flamegraph" => {
                self.export_flamegraph();
            }
            "seal" => {
                let name = if arg.is_empty() {
                    self.profile_target()
                } else {
                    arg.to_owned()
                };
                self.seal_plugin_checkpoint(&name);
            }
            "explore" => {
                let (plugin, export) = arg.split_once(':').unwrap_or((arg, ""));
                let name = if plugin.is_empty() {
                    self.profile_target()
                } else {
                    plugin.to_owned()
                };
                let export = if export.is_empty() {
                    DEFAULT_EXPLORE_EXPORT
                } else {
                    export
                };
                self.explore_plugin_branches(&name, export);
            }
            "impact" => {
                let name = if arg.is_empty() {
                    self.profile_target()
                } else {
                    arg.to_owned()
                };
                self.analyze_plugin_impact(&name);
            }
            "fork_replay" => {
                let id = arg.parse::<u64>().ok();
                self.fork_replay(id);
            }
            "save_test" => {
                let id = arg.parse::<u64>().ok();
                self.save_regression_test(id);
            }
            "verify_replay" => {
                let id = arg
                    .parse::<u64>()
                    .ok()
                    .or_else(|| u64::try_from(action.int_arg).ok().filter(|i| *i > 0));
                match id {
                    Some(id) => self.verify_replay(id),
                    None => self.status(Severity::Warning, "verify replay: no run id"),
                }
            }
            other => self.status(
                Severity::Warning,
                format!("inspector: unknown action `{other}`"),
            ),
        }
        self.refresh_inspector();
        self.bump();
    }

    /// Re-runs a recorded transcript offline and shows the verdict.
    pub(crate) fn verify_replay(&mut self, id: u64) {
        let verdict = self.plugins.verify_replay(id);
        match &verdict {
            Ok(msg) => {
                self.status(Severity::Info, format!("run #{id}: {msg}"));
                let how = msg.strip_prefix("Replay verified ").unwrap_or(msg);
                self.toast("success", "Replay verified", &format!("run #{id}: {how}"));
            }
            Err(e) => {
                self.status(Severity::Warning, format!("run #{id}: {e}"));
                self.toast("warning", "Replay did not verify", e);
            }
        }
        self.inspector.verify = Some((id, verdict));
        self.refresh_inspector();
    }

    /// The plugin the Profile tab measures.
    fn profile_target(&self) -> String {
        if self.inspector.profile_plugin.is_empty() {
            DEFAULT_PROFILE_PLUGIN.to_owned()
        } else {
            self.inspector.profile_plugin.clone()
        }
    }

    /// Profiles `name`'s view deterministically: per-function fuel hotspots and an HTML
    /// flame graph, compared with its previous profile.
    pub(crate) fn profile_plugin(&mut self, name: &str) {
        let snap = self.plugin_snapshot(name);
        let result = self.plugins.profile_plugin(name, &snap);
        match &result {
            Ok(p) => {
                let top = p.top_hotspot().map_or_else(String::new, |h| {
                    format!(" · hottest {} {}%", h.function, h.share_pct)
                });
                self.status(
                    Severity::Info,
                    format!("profiled {name}: {} fuel{top}", compact(p.total_fuel)),
                );
            }
            Err(e) => self.status(Severity::Warning, format!("profile: {e}")),
        }
        self.inspector.profile_plugin = name.to_owned();
        self.inspector.profile = Some(result);
        self.inspector.tab = InspectorTab::Profile;
        self.refresh_inspector();
    }

    /// Replays a recorded run of `name` against its current (or pending) program and
    /// reports the call-level verdict.
    pub(crate) fn regression_replay(&mut self, name: &str) {
        let result = self.plugins.regression_replay(name);
        match &result {
            Ok(r) if r.ok => self.toast(
                "success",
                "Regression replay passed",
                &format!(
                    "{name}: {}/{} host calls matched",
                    r.matched_calls, r.recorded_calls
                ),
            ),
            Ok(r) => self.toast(
                "warning",
                "Regression replay diverged",
                &format!("{name}: {}", r.status),
            ),
            Err(e) => self.status(Severity::Warning, format!("regression replay: {e}")),
        }
        self.inspector.profile_plugin = name.to_owned();
        self.inspector.regression = Some(result);
        self.inspector.tab = InspectorTab::Profile;
        self.refresh_inspector();
    }

    /// Writes the last profile's Morrow flame graph to `scratch/` (or the temp directory
    /// when the workspace is read-only) and says where.
    pub(crate) fn export_flamegraph(&mut self) -> Option<PathBuf> {
        let Some(Ok(profile)) = &self.inspector.profile else {
            self.toast("warning", "No profile yet", "Profile a plugin first");
            return None;
        };
        let Some(html) = profile.flamegraph_html.clone() else {
            self.toast(
                "warning",
                "No flame graph",
                "This profile has no flame graph",
            );
            return None;
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let file = format!("flamegraph-{}-{stamp}.html", profile.plugin);
        let written = [
            self.root.join("scratch"),
            std::env::temp_dir().join("zeile"),
        ]
        .into_iter()
        .find_map(|dir| {
            let path = dir.join(&file);
            std::fs::create_dir_all(&dir)
                .and_then(|()| std::fs::write(&path, &html))
                .ok()
                .map(|()| path)
        });
        match &written {
            Some(path) => {
                let shown = self.rel_path(path);
                self.toast("success", "Flame graph saved", &shown);
                self.status(Severity::Info, format!("flame graph: {shown}"));
            }
            None => self.toast("error", "Could not save the flame graph", &file),
        }
        self.inspector.flamegraph.clone_from(&written);
        self.refresh_inspector();
        written
    }

    /// Seals `name`'s state into an `MRSE` v1 checkpoint with this session's key and
    /// verifies it straight away by restoring it.
    pub(crate) fn seal_plugin_checkpoint(&mut self, name: &str) {
        let key = session_seal_key();
        let result = self
            .plugins
            .seal_plugin_state(name, key, crate::studio::now_ms())
            .and_then(|sealed| {
                self.plugins
                    .restore_sealed_plugin_state(name, &sealed, key)
                    .map(|status| (status, sealed.len()))
            });
        if let Err(e) = &result {
            self.status(Severity::Warning, format!("seal: {e}"));
        }
        self.inspector.profile_plugin = name.to_owned();
        self.inspector.seal = Some(result);
        self.inspector.tab = InspectorTab::Profile;
        self.refresh_inspector();
    }

    /// Explores `name`'s pure `export` symbolically: branch coverage, Morrow's verification
    /// status, and a trap witness when one input traps.
    pub(crate) fn explore_plugin_branches(&mut self, name: &str, export: &str) {
        let result = self.plugins.explore_plugin(name, export);
        match &result {
            Ok(s) if s.trap_witness.is_some() => {
                self.toast(
                    "warning",
                    "Explore found a trap",
                    s.trap_witness.as_deref().unwrap_or_default(),
                );
            }
            Ok(s) => self.status(Severity::Info, s.summary_line.clone()),
            Err(e) => self.status(Severity::Warning, format!("explore: {e}")),
        }
        self.inspector.profile_plugin = name.to_owned();
        self.inspector.explore = Some(result);
        self.inspector.tab = InspectorTab::Profile;
        self.refresh_inspector();
    }

    /// Replays `name`'s recorded runs against its pending reload, or else against its
    /// changed source on disk, and shows the field-level behavior changes.
    pub(crate) fn analyze_plugin_impact(&mut self, name: &str) {
        let result = self.plugin_impact(name);
        match &result {
            Ok(Some(r)) if r.changed_runs > 0 => self.toast(
                "warning",
                "Reload changes behavior",
                &format!(
                    "{}: {} of {} runs changed · capabilities {}",
                    humanize(name),
                    r.changed_runs,
                    r.transcripts_analyzed,
                    r.permission_status
                ),
            ),
            Ok(Some(r)) => self.status(
                Severity::Info,
                format!(
                    "impact {name}: {} runs unchanged · capabilities {}",
                    r.unchanged_runs, r.permission_status
                ),
            ),
            Ok(None) => self.status(
                Severity::Info,
                format!("impact {name}: no pending reload or source change"),
            ),
            Err(e) => self.status(Severity::Warning, format!("impact: {e}")),
        }
        self.inspector.profile_plugin = name.to_owned();
        self.inspector.impact = Some((name.to_owned(), result));
        self.inspector.tab = InspectorTab::Profile;
        self.refresh_inspector();
    }

    fn plugin_impact(&self, name: &str) -> Result<Option<PluginImpactSummary>, String> {
        if let Some(report) = self.plugins.analyze_pending_impact(name)? {
            return Ok(Some(report));
        }
        let plugin = self
            .plugins
            .plugin(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        let Some(path) = &plugin.source_path else {
            return Ok(None);
        };
        let source =
            std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if source_sha256(&source) == plugin.sha256 {
            return Ok(None);
        }
        self.plugins.analyze_reload_impact(name, &source).map(Some)
    }

    /// The recorded run the time-travel card shows: the run of the last fork or saved test
    /// while its transcript is kept, else the newest recorded `view` run, else the newest
    /// recorded run.
    fn time_travel_run(&self, replays: &[ReplayEntrySummary]) -> Option<ReplayEntrySummary> {
        let recorded = || replays.iter().filter(|r| r.has_transcript);
        self.inspector
            .travel_run
            .and_then(|id| recorded().find(|r| r.id == id))
            .or_else(|| recorded().find(|r| r.export == "view"))
            .or_else(|| recorded().next())
            .cloned()
    }

    fn resolve_travel_run(&mut self, id: Option<u64>) -> Option<ReplayEntrySummary> {
        let replays = self.plugins.recent_replays();
        let run = match id {
            Some(id) => replays.into_iter().find(|r| r.id == id && r.has_transcript),
            None => self.time_travel_run(&replays),
        };
        if run.is_none() {
            self.toast(
                "warning",
                "No recorded run",
                "Turn on Record all replays, then use a plugin",
            );
        }
        run
    }

    /// The declared return type of host function `extern_name`, as Morrow displays it.
    /// Every plugin shares the `editor` interface, so `plugin`'s program declares it.
    fn extern_return_type(&self, plugin: &str, extern_name: &str) -> Option<String> {
        let program = &self.plugins.plugin(plugin)?.module.as_ref()?.program;
        program
            .externs
            .iter()
            .find(|e| e.qualified_name == extern_name)
            .map(|e| e.sig.ret.display_with(&program.types))
    }

    /// Forks a recorded run at its first host call with a simple reply, answers that call
    /// with a neutral alternate (`false`, `0`, `""`, `None`, `[]`), and finishes the fork
    /// offline. Nothing reaches the editor: later calls reuse recorded or simulated replies.
    pub(crate) fn fork_replay(&mut self, id: Option<u64>) {
        let Some(run) = self.resolve_travel_run(id) else {
            return;
        };
        let result = self.plugins.recorded_host_calls(run.id).and_then(|calls| {
            let (call, what_if) = calls
                .iter()
                .find_map(|c| {
                    let ret = self.extern_return_type(&run.plugin, &c.extern_name)?;
                    WhatIf::for_reply(&ret, &c.reply_preview).map(|w| (c, w))
                })
                .ok_or_else(|| {
                    format!(
                        "run #{}: no recorded host call with a simple reply to fork",
                        run.id
                    )
                })?;
            let label = what_if.label();
            let fork = |value| {
                self.plugins
                    .fork_and_replay(run.id, call.index, value, false)
            };
            match what_if {
                WhatIf::Bool(b) => fork(zeile_protocol::to_host_value(&b)),
                WhatIf::Int(n) => fork(zeile_protocol::to_host_value(&n)),
                WhatIf::Str(s) => fork(zeile_protocol::to_host_value(&s)),
                WhatIf::NoneOption => fork(zeile_protocol::to_host_value(&None::<String>)),
                WhatIf::EmptyList => fork(zeile_protocol::to_host_value(&Vec::<String>::new())),
            }
            .map(|diff| (diff, label))
        });
        let result = match result {
            Ok((diff, label)) => {
                let verdict = if diff.outcome_changed {
                    "outcome changed"
                } else {
                    "same outcome"
                };
                self.toast(
                    "info",
                    "What-if fork replayed",
                    &format!(
                        "run #{}: {} → {label} · {verdict} · {} calls diverged",
                        run.id, diff.fork_extern, diff.diverged_calls
                    ),
                );
                Ok(diff)
            }
            Err(e) => {
                self.status(Severity::Warning, format!("fork: {e}"));
                Err(e)
            }
        };
        self.inspector.travel_run = Some(run.id);
        self.inspector.fork = Some(result);
        self.inspector.tab = InspectorTab::Replays;
        self.refresh_inspector();
    }

    /// Turns a recorded run into a Morrow `test` block (host replies as mocks, the recorded
    /// result as the assertion) and writes it to `scratch/<plugin>_regression_test.mr`, or
    /// the temp directory when the workspace is read-only.
    pub(crate) fn save_regression_test(&mut self, id: Option<u64>) -> Option<PathBuf> {
        let run = self.resolve_travel_run(id)?;
        self.inspector.travel_run = Some(run.id);
        self.inspector.tab = InspectorTab::Replays;
        let name = format!(
            "{} {} matches recorded run {}",
            run.plugin, run.export, run.id
        );
        let test = match self.plugins.generate_regression_test(run.id, &name) {
            Ok(test) => test,
            Err(e) => {
                self.toast("warning", "Could not generate a test", &e);
                self.refresh_inspector();
                return None;
            }
        };
        let body = format!(
            "// Regression test for {}.{} from recorded run #{}, generated by Zeile.\n\
             // Append it to the plugin's source; its mocks replay the recorded host replies.\n\n{test}",
            run.plugin, run.export, run.id
        );
        let file = format!("{}_regression_test.mr", run.plugin);
        let written = [
            self.root.join("scratch"),
            std::env::temp_dir().join("zeile"),
        ]
        .into_iter()
        .find_map(|dir| {
            let path = dir.join(&file);
            std::fs::create_dir_all(&dir)
                .and_then(|()| std::fs::write(&path, &body))
                .ok()
                .map(|()| path)
        });
        match &written {
            Some(path) => {
                let shown = self.rel_path(path);
                self.toast("success", "Saved regression test", &shown);
                self.status(Severity::Info, format!("regression test: {shown}"));
            }
            None => self.toast("error", "Could not save the regression test", &file),
        }
        self.inspector.saved_test.clone_from(&written);
        self.refresh_inspector();
        written
    }

    /// Inspector shortcuts while it is shown: `Alt-1`..`Alt-6` anywhere, and `1`..`6` in
    /// Normal mode when the keymap leaves the digit unbound.
    ///
    /// A Mac types characters with Option, so there `⌥⌘` always works.
    pub(crate) fn inspector_key(&mut self, key: KeyInput) -> bool {
        if !self.inspector_open() || key.ctrl || key.super_key {
            return false;
        }
        if key.key == LogicalKey::Escape
            && (self.authoring.workshop.in_place.take().is_some()
                || self.authoring.workshop.full.take().is_some())
        {
            self.refresh_inspector();
            return true;
        }
        let LogicalKey::Char(c @ '1'..='6') = key.key else {
            return false;
        };
        if !key.alt {
            let bound = self
                .ws
                .keymap()
                .lookup(Mode::Normal, &[KeyInput::char(c)])
                .is_some();
            if self.ws.mode() != Mode::Normal || self.ws.keymap().is_pending() || bound {
                return false;
            }
        }
        let idx = (c as usize) - ('1' as usize);
        self.inspector.tab = InspectorTab::ALL[idx];
        self.refresh_inspector();
        self.bump();
        true
    }

    /// `Alt-1`..`Alt-6` while the inspector is shown.
    pub(crate) fn inspector_shortcut(&self, key: KeyInput) -> bool {
        self.inspector_open()
            && key.alt
            && !(key.ctrl || key.super_key)
            && matches!(key.key, LogicalKey::Char('1'..='6'))
    }

    fn inspector_document(&self) -> UiDocument {
        if let Some(view) = self.workshop_panel() {
            return view;
        }
        let mut d = Doc::default();
        let telemetry = self.plugins.telemetry();
        let replays = self.plugins.recent_replays();
        let trace_len = self.ws.key_trace().len();
        let total_runs: u64 = telemetry.iter().map(|t| t.run_count).sum();
        let tab = self.inspector.tab;

        // Header with the tab strip.
        let tabs: Vec<usize> = InspectorTab::ALL
            .into_iter()
            .map(|t| {
                d.add(button(
                    format!("tab-{}", t.id()),
                    t.label(),
                    &format!("inspector:tab:{}", t.id()),
                    t == tab,
                ))
            })
            .collect();
        let rows = tabs
            .chunks(3)
            .enumerate()
            .map(|(i, row)| {
                d.parent(
                    UiNode::new(format!("tabs-{i}"), NodeKind::Row),
                    row.to_vec(),
                )
            })
            .collect();
        let header = d.parent(
            UiNode {
                text: "Inspector".into(),
                detail: self.shortcut_for(&CommandId::OpenInspector).map_or_else(
                    || TAB_KEYS.to_owned(),
                    |keys| format!("{TAB_KEYS} · {keys}"),
                ),
                face: Face::Heading,
                ..UiNode::new("header", NodeKind::Header)
            },
            rows,
        );
        d.root(header);

        if tab == InspectorTab::Morrow {
            self.inspector_morrow(&mut d);
            return d.finish();
        }

        // Summary metrics.
        let pending = telemetry
            .iter()
            .filter(|t| matches!(t.status, PluginStatus::PendingApproval(_)))
            .count();
        let m1 = d.add(metric(
            "m-plugins",
            "plugins",
            telemetry.len().to_string(),
            if pending > 0 {
                Face::Warning
            } else {
                Face::Accent
            },
        ));
        let m2 = d.add(metric("m-runs", "runs", compact(total_runs), Face::Default));
        let m3 = d.add(metric(
            "m-replays",
            "replays",
            replays
                .iter()
                .filter(|r| r.has_transcript)
                .count()
                .to_string(),
            Face::Default,
        ));
        let m4 = d.add(metric(
            "m-keys",
            "keys",
            trace_len.to_string(),
            Face::Default,
        ));
        let metrics = d.parent(UiNode::new("metrics", NodeKind::Row), vec![m1, m2, m3, m4]);
        d.root(metrics);

        if let Some((id, verdict)) = &self.inspector.verify {
            let (label, face, msg) = match verdict {
                Ok(m) => ("✓ verified", Face::Success, m.clone()),
                Err(e) => ("✗ not verified", Face::Error, e.clone()),
            };
            let badge = d.add(UiNode::badge("verify-badge", label, face));
            let run = d.add(UiNode::badge(
                "verify-run",
                format!("run #{id}"),
                Face::Muted,
            ));
            let row = d.parent(UiNode::new("verify-row", NodeKind::Row), vec![badge, run]);
            let body = d.add(text("verify-text", msg, face));
            let banner = d.parent(UiNode::new("verify", NodeKind::Col), vec![row, body]);
            d.root(banner);
        }

        match tab {
            InspectorTab::Plugins => self.inspector_plugins(&mut d, &telemetry),
            InspectorTab::Config => self.inspector_config(&mut d),
            InspectorTab::Replays => self.inspector_replays(&mut d, &replays),
            InspectorTab::Keys => self.inspector_keys(&mut d),
            InspectorTab::Profile => self.inspector_profile(&mut d),
            InspectorTab::Morrow => unreachable!(),
        }
        d.finish()
    }

    fn inspector_morrow(&self, d: &mut Doc) {
        let Some(key) = self.plugin_draft() else {
            let intro = d.add(text(
                "mr-intro",
                "Open a Morrow plugin or start with a working example and three tests.",
                Face::Default,
            ));
            let new = d.add(button("mr-new", "New plugin", "inspector:new_plugin", true));
            let tour = d.add(button(
                "mr-tour",
                "Make Zeile yours",
                "inspector:workshop:tour",
                false,
            ));
            let card = d.parent(
                section("mr-empty", "Write a plugin"),
                vec![intro, new, tour],
            );
            d.root(card);
            self.workshop_console(
                d,
                (
                    self.ws.active_buffer_id(),
                    self.ws
                        .active_buffer()
                        .map_or(zeile_core::Revision(0), |b| b.revision()),
                ),
            );
            return;
        };
        let doc = self.ws.active_document().expect("active plugin");
        let title = if doc.is_modified() {
            format!("{} · unsaved", doc.title())
        } else {
            doc.title()
        };
        self.workshop_header(d, key);
        let check = d.add(button("mr-check", "Check", "inspector:check_plugin", false));
        let test = d.add(button(
            "mr-test",
            "Run tests",
            "inspector:test_plugin",
            true,
        ));
        let buttons = d.parent(UiNode::new("mr-actions", NodeKind::Row), vec![check, test]);
        let card = d.parent(heading_section("mr-draft", title), vec![buttons]);
        d.root(card);
        let Some(report) = self.authoring.report(key) else {
            let msg = if self.authoring.testing(key) {
                "Running tests…"
            } else {
                "Checking plugin…"
            };
            let pending = d.add(text("mr-busy", msg, Face::Muted));
            d.root(pending);
            self.inspector_preview(d, key, false);
            return;
        };
        let summary = d.add(text(
            "mr-summary",
            &report.summary,
            if report.ok {
                Face::Success
            } else {
                Face::Error
            },
        ));
        d.root(summary);
        if report.ok && self.opts.plugin_dir.is_some() {
            let install = d.add(button(
                "mr-install-copy",
                "Install a copy…",
                "inspector:install_copy",
                false,
            ));
            d.root(install);
            if self.config.path().is_some()
                && let Some(name) = self.installed_draft()
                && !self.config.config().plugins.contains(&name)
            {
                let startup = if self.config_studio.generated {
                    button(
                        "mr-startup",
                        "Load at startup",
                        "inspector:load_at_startup",
                        false,
                    )
                } else {
                    text(
                        "mr-config",
                        format!("Add \"{name}\" to plugins in config.mr to load it at startup."),
                        Face::Muted,
                    )
                };
                let startup = d.add(startup);
                d.root(startup);
            }
        }
        if self.config.path().is_some() && self.installed_draft().is_some() {
            let tools = d.add(button(
                "mr-tools",
                "Customize tools…",
                "inspector:tab:config",
                false,
            ));
            d.root(tools);
        }
        self.inspector_preview(d, key, true);
        self.workshop_console(d, key);
        let mut rows = vec![];
        for (i, m) in report.messages.iter().enumerate().take(24) {
            let face = if m.error {
                Face::Error
            } else if m.text.starts_with("warning ") {
                Face::Warning
            } else {
                Face::Default
            };
            let mut children = vec![d.add(text(format!("mr-msg-{i}"), &m.text, face))];
            if let Some(line) = m.line {
                children.push(d.add(button(
                    format!("mr-line-{i}"),
                    format!("Go to line {}", line + 1),
                    &format!("inspector:goto_message:{i}"),
                    false,
                )));
            }
            rows.push(d.parent(
                UiNode::new(format!("mr-entry-{i}"), NodeKind::Col),
                children,
            ));
        }
        if report.messages.len() > rows.len() {
            rows.push(d.add(text(
                "mr-more",
                format!(
                    "{} more messages. Run zeile plugin test on the saved file to see all results.",
                    report.messages.len() - rows.len()
                ),
                Face::Muted,
            )));
        }
        if !rows.is_empty() {
            let results = d.parent(section("mr-results", "Results"), rows);
            d.root(results);
        }
        let info = d.add(text(
            "mr-info",
            "Checks and the preview use the current buffer. Tests use mocks. Nothing here installs, approves, or changes a plugin.",
            Face::Muted,
        ));
        d.root(info);
    }

    /// The draft running in its sandbox: status, the plugin's own panel with live
    /// buttons, and what the last action asked the editor to do. `checked`: the draft
    /// at `key` has a report.
    fn inspector_preview(
        &self,
        d: &mut Doc,
        key: (zeile_core::BufferId, zeile_core::Revision),
        checked: bool,
    ) {
        let Some(preview) = self.authoring.preview(key) else {
            let (msg, face) = match self.authoring.preview_error(key) {
                // The results below already list why a draft does not compile.
                Some(_) if self.authoring.report(key).is_some_and(|r| !r.ok) => (
                    "The preview starts when the draft compiles.".to_owned(),
                    Face::Muted,
                ),
                Some(error) => (
                    format!(
                        "The preview could not start: {}",
                        clip(first_line(error), 200)
                    ),
                    Face::Error,
                ),
                None if checked => return,
                None => ("Starting preview…".to_owned(), Face::Muted),
            };
            let body = d.add(text("pv-none", msg, face));
            let card = d.parent(heading_section("pv", "Preview"), vec![body]);
            d.root(card);
            return;
        };
        let current = preview.key == key;
        let view = preview.session.view();
        let title = view.map_or_else(
            || "Preview".to_owned(),
            |v| format!("Preview · {}", clip(&v.title, MAX_LINE_CHARS)),
        );

        let mut badges = vec![d.add(UiNode::badge("pv-sandbox", "Sandbox", Face::Accent))];
        badges.push(if current {
            d.add(UiNode::badge("pv-live", "Current draft", Face::Success))
        } else {
            d.add(UiNode::badge("pv-stale", "Older version", Face::Warning))
        });
        let mut children = vec![d.parent(UiNode::new("pv-badges", NodeKind::Row), badges)];
        if !current {
            let why = if self.authoring.preview_error(key).is_some() {
                "The draft does not run yet. This is the last version that did."
            } else {
                "Updating to the current draft…"
            };
            children.push(d.add(text("pv-stale-why", why, Face::Warning)));
        }
        if let Some(note) = preview.note {
            children.push(d.add(text("pv-note", note, Face::Warning)));
        }
        if let Some(error) = &preview.render_error {
            children.push(d.add(text(
                "pv-render-error",
                format!("view failed: {}", clip(first_line(error), 200)),
                Face::Error,
            )));
        }
        let reset = d.add(button(
            "pv-reset",
            "Reset state",
            "inspector:preview_reset",
            false,
        ));
        let refresh = d.add(button(
            "pv-refresh",
            "Refresh",
            "inspector:preview_refresh",
            false,
        ));
        children.push(d.parent(
            UiNode::new("pv-actions", NodeKind::Row),
            vec![reset, refresh],
        ));
        // Draft prompts stay inside the Inspector. No host dialog or installed
        // plugin sees the input, even when the submit action names a host verb.
        if let Some(action) = &preview.pending_input
            && let Some(prompt) = preview.session.extensions().prompts.get(&action.name)
        {
            let (buffer, revision) = preview.key;
            let input = d.add(UiNode {
                action: Some(preview_action(action)),
                ..UiNode::text_input(
                    format!("pv-input-{}-{}-{}", buffer.0, revision.0, action.name),
                    "",
                    &prompt.label,
                )
            });
            children.push(d.parent(section("pv-input", &prompt.title), vec![input]));
        }
        let card = d.parent(heading_section("pv", title), children);
        d.root(card);

        if let Some(view) = view {
            embed_preview(d, view);
            let spec = preview.session.extensions();
            let mut rows = Vec::new();
            for (i, (action, label)) in spec.commands.iter().take(MAX_PREVIEW_KEYS).enumerate() {
                rows.push(d.add(UiNode {
                    text: label.clone(),
                    action: Some(preview_action(&Action::new(action))),
                    ..UiNode::new(format!("pv:command.{i}"), NodeKind::Button)
                }));
            }
            if !rows.is_empty() {
                let card = d.parent(section("pv:commands", "Try a command"), rows);
                d.root(card);
            }
        }
        if let Some((name, step)) = &preview.last {
            preview_step_card(d, name, step);
        }

        let caps = preview.session.capabilities();
        let needs = if caps.is_pure() {
            "This plugin needs no editor access.".to_owned()
        } else {
            let titles: Vec<&str> = caps.kinds.iter().map(|kind| kind.title()).collect();
            format!(
                "Installing it would ask you to approve: {}.",
                titles.join(", ")
            )
        };
        let info = d.add(text(
            "pv-info",
            format!("The preview reads only this draft. Zeile lists proposed changes without applying them. {needs}"),
            Face::Muted,
        ));
        d.root(info);
    }

    fn inspector_profile(&self, d: &mut Doc) {
        let target = self.profile_target();
        let buttons = vec![
            d.add(button(
                "profile-run",
                format!("Profile {}", humanize(&target)),
                &format!("inspector:profile:{target}"),
                false,
            )),
            d.add(button(
                "profile-regression",
                "Regression replay",
                &format!("inspector:regression:{target}"),
                false,
            )),
            d.add(button(
                "profile-flamegraph",
                "Export flame graph",
                "inspector:flamegraph",
                false,
            )),
            d.add(button(
                "profile-seal",
                "Seal state checkpoint",
                &format!("inspector:seal:{target}"),
                false,
            )),
        ];
        let actions = d.parent(UiNode::new("profile-actions", NodeKind::Col), buttons);
        d.root(actions);
        // Morrow v1.0 analyses side by side: they read the program, never run it live.
        let verify = vec![
            d.add(button(
                "profile-explore",
                "Explore branches",
                &format!("inspector:explore:{target}"),
                false,
            )),
            d.add(button(
                "profile-impact",
                "Impact",
                &format!("inspector:impact:{target}"),
                false,
            )),
        ];
        let verify_row = d.parent(UiNode::new("profile-verify-actions", NodeKind::Row), verify);
        d.root(verify_row);
        // The analysis cards are short, so they sit above the long hotspot list.
        if let Some(result) = &self.inspector.explore {
            explore_card(d, result);
        }
        if let Some((name, result)) = &self.inspector.impact {
            impact_card(d, name, result);
        }

        match &self.inspector.profile {
            None => {
                let t = d.add(text(
                    "profile-empty",
                    "Profile a plugin to see where its fuel goes, function by function.",
                    Face::Muted,
                ));
                d.root(t);
            }
            Some(Err(e)) => {
                let t = d.add(text("profile-error", e.clone(), Face::Error));
                d.root(t);
            }
            Some(Ok(p)) => self.profile_section(d, p),
        }
        if let Some(result) = &self.inspector.regression {
            let children = match result {
                Ok(r) => {
                    let (label, face) = if r.ok {
                        ("✓ matches", Face::Success)
                    } else {
                        ("✗ diverged", Face::Error)
                    };
                    let badges = vec![
                        d.add(UiNode::badge("regression-verdict", label, face)),
                        d.add(UiNode::badge(
                            "regression-run",
                            format!("run #{} → {}", r.run_id, r.target),
                            Face::Muted,
                        )),
                        d.add(UiNode::badge(
                            "regression-calls",
                            format!("{}/{} calls", r.matched_calls, r.recorded_calls),
                            Face::Accent,
                        )),
                    ];
                    let row = d.parent(UiNode::new("regression-badges", NodeKind::Row), badges);
                    let mut detail = format!(
                        "{} · fuel {} → {}",
                        r.status,
                        compact(r.fuel_old),
                        compact(r.fuel_new)
                    );
                    if let Some(pct) = &r.fuel_pct {
                        detail.push_str(&format!(" ({pct}%)"));
                    }
                    let mut children = vec![
                        row,
                        d.add(text(
                            "regression-text",
                            detail,
                            if r.fuel_regressed {
                                Face::Warning
                            } else {
                                Face::Muted
                            },
                        )),
                    ];
                    if let Some(div) = &r.divergence {
                        children.push(d.add(text(
                            "regression-divergence",
                            div.clone(),
                            Face::Error,
                        )));
                    }
                    children
                }
                Err(e) => vec![d.add(text("regression-error", e.clone(), Face::Warning))],
            };
            let s = d.parent(section("regression", "Regression replay"), children);
            d.root(s);
        }
        if let Some(result) = &self.inspector.seal {
            let children = match result {
                Ok((status, len)) => {
                    let badges = vec![
                        d.add(UiNode::badge(
                            "seal-verified",
                            if status.verified {
                                "✓ verified"
                            } else {
                                "unverified"
                            },
                            if status.verified {
                                Face::Success
                            } else {
                                Face::Warning
                            },
                        )),
                        d.add(UiNode::badge(
                            "seal-version",
                            format!("MRSE v{}", status.version),
                            Face::Keyword,
                        )),
                        d.add(UiNode::badge("seal-size", format!("{len} B"), Face::Muted)),
                    ];
                    let row = d.parent(UiNode::new("seal-badges", NodeKind::Row), badges);
                    vec![
                        row,
                        d.add(text(
                            "seal-key",
                            format!(
                                "{} · session key {} (never stored)",
                                humanize(&status.plugin),
                                status.key_id
                            ),
                            Face::Muted,
                        )),
                    ]
                }
                Err(e) => vec![d.add(text("seal-error", e.clone(), Face::Warning))],
            };
            let s = d.parent(section("seal", "Sealed checkpoint"), children);
            d.root(s);
        }
        if let Some(path) = &self.inspector.flamegraph {
            let t = d.add(text(
                "flamegraph-path",
                format!("Flame graph: {}", self.rel_path(path)),
                Face::Muted,
            ));
            d.root(t);
        }
    }

    fn profile_section(&self, d: &mut Doc, p: &PluginProfileSummary) {
        let metrics = vec![
            d.add(metric(
                "profile-fuel",
                "fuel",
                compact(p.total_fuel),
                Face::Accent,
            )),
            d.add(metric(
                "profile-calls",
                "calls",
                compact(p.total_calls),
                Face::Default,
            )),
            d.add(metric(
                "profile-host",
                "host calls",
                compact(p.host_calls),
                Face::Default,
            )),
            d.add(metric(
                "profile-mem",
                "mem peak",
                compact(p.mem_peak),
                Face::Default,
            )),
        ];
        let row = d.parent(UiNode::new("profile-metrics", NodeKind::Row), metrics);
        let mut children = vec![row];
        if let Some(b) = &p.baseline {
            let (label, face) = if b.fuel_regressed {
                ("fuel regressed", Face::Warning)
            } else {
                ("within budget", Face::Success)
            };
            let pct = b.fuel_pct.clone().unwrap_or_else(|| "0".to_owned());
            let badges = vec![
                d.add(UiNode::badge("profile-baseline", label, face)),
                d.add(UiNode::badge(
                    "profile-delta",
                    format!("{pct}% vs last"),
                    Face::Muted,
                )),
            ];
            children.push(d.parent(UiNode::new("profile-baseline-row", NodeKind::Row), badges));
        }
        for (i, h) in p.hotspots.iter().enumerate() {
            children.push(d.add(UiNode::meter(
                format!("hotspot-{i}"),
                format!("{} · {} calls", h.function, h.calls),
                i64::from(h.share_pct),
                100,
                format!("{} self · {}%", compact(h.self_fuel), h.share_pct),
                if i == 0 { Face::Warning } else { Face::Accent },
            )));
        }
        if p.hotspots.is_empty() {
            children.push(d.add(text(
                "hotspots-empty",
                "The run executed no code.",
                Face::Muted,
            )));
        }
        let s = d.parent(
            heading_section(
                "profile",
                format!("{}.{} · {}", humanize(&p.plugin), p.export, p.outcome),
            ),
            children,
        );
        d.root(s);
    }

    fn inspector_plugins(&self, d: &mut Doc, telemetry: &[PluginTelemetry]) {
        let record = self.plugins.record_all_runs();
        let reload = d.add(button(
            "reload-plugins",
            "Reload plugins",
            "inspector:reload_plugins",
            false,
        ));
        let rec = d.add(record_toggle(record));
        let actions = d.parent(
            UiNode::new("plugin-actions", NodeKind::Col),
            vec![reload, rec],
        );
        d.root(actions);
        for t in telemetry {
            let key = |s: &str| format!("plugin-{}-{s}", t.name);
            let (status, tone) = plugin_status(t);
            let mut badges = vec![
                d.add(UiNode::badge(key("status"), status, tone)),
                d.add(UiNode::badge(
                    key("gen"),
                    format!("gen {}", t.generation),
                    Face::Muted,
                )),
                d.add(UiNode::badge(
                    key("origin"),
                    if t.builtin { "built-in" } else { "user" },
                    Face::Accent,
                )),
            ];
            if t.recorded_replays > 0 {
                badges.push(d.add(UiNode::badge(
                    key("replays"),
                    format!("{} replays", t.recorded_replays),
                    Face::Keyword,
                )));
            }
            if t.run_count > 0 {
                badges.push(d.add(UiNode::badge(
                    key("runs"),
                    format!("{} runs", compact(t.run_count)),
                    Face::Muted,
                )));
            }
            let badge_row = d.parent(UiNode::new(key("badges"), NodeKind::Row), badges);
            let fuel = d.add(UiNode::meter(
                key("fuel"),
                format!("Fuel · {}", t.last_export.as_deref().unwrap_or("idle")),
                sqrt_meter(t.last_fuel, t.fuel_budget),
                1000,
                format!(
                    "{}µs · {} / {}",
                    t.last_run_us,
                    compact(t.last_fuel),
                    compact(t.fuel_budget)
                ),
                if t.failed_runs > 0 && t.last_error.is_some() {
                    Face::Error
                } else {
                    Face::Accent
                },
            ));
            let mut caps: Vec<usize> = t
                .granted_capabilities
                .iter()
                .map(|c| {
                    let short = c.strip_prefix("editor.").unwrap_or(c);
                    d.add(UiNode::badge(
                        key(&format!("cap-{c}")),
                        short,
                        Face::Success,
                    ))
                })
                .collect();
            for c in t
                .requested_capabilities
                .iter()
                .filter(|c| !t.granted_capabilities.contains(c))
            {
                let short = c.strip_prefix("editor.").unwrap_or(c);
                caps.push(d.add(UiNode::badge(
                    key(&format!("req-{c}")),
                    format!("{short}?"),
                    Face::Warning,
                )));
            }
            if caps.is_empty() {
                caps.push(d.add(UiNode::badge(key("pure"), "pure", Face::Success)));
            }
            let caps_row = d.parent(UiNode::new(key("caps"), NodeKind::Row), caps);
            let mut children = vec![badge_row, fuel, caps_row];
            if let Some(e) = &t.last_error {
                children.push(d.add(text(key("error"), e.clone(), Face::Error)));
            }
            children.push(d.add(UiNode::divider(key("rule"))));
            let s = d.parent(heading_section(key("section"), humanize(&t.name)), children);
            d.root(s);
        }
    }

    fn inspector_config(&self, d: &mut Doc) {
        if let Some(target) = &self.authoring.workshop.layout_target {
            let about=d.add(text("wi-native",format!("{target} is native. Change the layout in config.mr or adjust the appearance in Settings."),Face::Default));
            let config = d.add(button(
                "wi-config",
                "Edit config.mr",
                "inspector:workshop:layout",
                true,
            ));
            let settings = d.add(button(
                "wi-settings",
                "Settings",
                "inspector:workshop:settings",
                false,
            ));
            let card = d.parent(
                heading_section("wi-layout", "Customize this area"),
                vec![about, config, settings],
            );
            d.root(card);
        }
        let diag = self.config.diagnostics();
        let path = diag.path.as_ref().map_or_else(
            || "built-in defaults".to_owned(),
            |p| p.display().to_string(),
        );
        let mut children = vec![d.add(text("cfg-path", path, Face::Muted))];
        let ok = if diag.loaded_ok {
            UiNode::badge("cfg-ok", "OK", Face::Success)
        } else {
            UiNode::badge("cfg-ok", "Error", Face::Error)
        };
        let badges = vec![
            d.add(ok),
            d.add(UiNode::badge(
                "cfg-gen",
                format!("gen {}", diag.generation),
                Face::Muted,
            )),
            d.add(UiNode::badge(
                "cfg-reloads",
                format!("{} reloads", diag.reload_count),
                Face::Muted,
            )),
        ];
        children.push(d.parent(UiNode::new("cfg-badges", NodeKind::Row), badges));
        if let Some(e) = &diag.last_error {
            children.push(d.add(text("cfg-error", e.clone(), Face::Error)));
        }
        children.push(d.add(button(
            "reload-config",
            "Reload config",
            "inspector:reload_config",
            false,
        )));
        let s = d.parent(section("cfg", "config.mr"), children);
        d.root(s);

        if self.config.path().is_some() {
            let help = if self.config_studio.generated {
                "Choose a plugin for each tool. Select “Use default” to switch back."
            } else {
                "Choose a tool and plugin to see what to add to your handwritten config.mr."
            };
            let mut tools = vec![d.add(text("tools-hint", help, Face::Muted))];
            for surface in crate::replacements::Surface::ALL {
                let mut node = button(
                    format!("tool-{}", surface.id()),
                    surface.label(),
                    &format!("inspector:choose_tool:{}", surface.id()),
                    false,
                );
                node.detail = self
                    .replacement_for(surface)
                    .unwrap_or_else(|| "Default".into());
                tools.push(d.add(node));
            }
            let row = d.parent(section("tools", "Customize tools"), tools);
            d.root(row);
        }

        let preset = self.ws.keymap().preset();
        let active = vec![
            d.add(UiNode::badge(
                "active-keymap",
                format!("keymap {}", preset.label()),
                Face::Accent,
            )),
            d.add(UiNode::badge(
                "active-theme",
                format!("theme {}", self.theme_name()),
                Face::Keyword,
            )),
        ];
        let active_row = d.parent(UiNode::new("active-row", NodeKind::Row), active);
        let counts = d.add(text(
            "active-counts",
            format!(
                "{} preset bindings · {} user overrides · {} applied",
                diag.preset_bindings, diag.keybinding_overrides, self.keymap_overrides
            ),
            Face::Muted,
        ));
        let s = d.parent(section("active", "Active"), vec![active_row, counts]);
        d.root(s);

        let custom = &self.custom_themes;
        let mut children = Vec::new();
        for name in &custom.inline {
            let b = d.add(UiNode::badge(
                format!("inline-{name}"),
                name.clone(),
                Face::Keyword,
            ));
            let src = d.add(UiNode::badge(
                format!("inline-src-{name}"),
                "config.mr",
                Face::Muted,
            ));
            children.push(d.parent(
                UiNode::new(format!("inline-row-{name}"), NodeKind::Row),
                vec![b, src],
            ));
        }
        for (path, name) in &custom.files {
            let b = d.add(UiNode::badge(
                format!("file-{name}"),
                name.clone(),
                Face::Keyword,
            ));
            let file = path
                .file_name()
                .map_or_else(String::new, |f| f.to_string_lossy().into_owned());
            let src = d.add(UiNode::badge(format!("file-src-{name}"), file, Face::Muted));
            children.push(d.parent(
                UiNode::new(format!("file-row-{name}"), NodeKind::Row),
                vec![b, src],
            ));
        }
        for (i, e) in custom.errors.iter().enumerate() {
            let file = e.path.file_name().map_or_else(
                || e.path.display().to_string(),
                |f| f.to_string_lossy().into_owned(),
            );
            children.push(d.add(text(
                format!("theme-error-{i}"),
                format!("{file}: {}", e.message),
                Face::Error,
            )));
        }
        if children.is_empty() {
            children.push(d.add(text(
                "themes-empty",
                "No custom themes. Add pure .mr files to ~/.config/zeile/themes.",
                Face::Muted,
            )));
        }
        let s = d.parent(
            section(
                "custom-themes",
                format!("Custom themes ({})", custom.count()),
            ),
            children,
        );
        d.root(s);
    }

    fn inspector_replays(&self, d: &mut Doc, replays: &[ReplayEntrySummary]) {
        let record = self.plugins.record_all_runs();
        let rec = d.add(record_toggle(record));
        d.root(rec);
        match self.time_travel_run(replays) {
            Some(run) => self.time_travel_card(d, &run),
            None if !replays.is_empty() && !record => {
                let t = d.add(text(
                    "travel-hint",
                    "Record replays to fork runs and save them as .mr tests.",
                    Face::Muted,
                ));
                d.root(t);
            }
            None => {}
        }
        if replays.is_empty() {
            let t = d.add(text(
                "replays-empty",
                "No plugin runs logged yet.",
                Face::Muted,
            ));
            d.root(t);
        }
        for r in replays.iter().take(MAX_REPLAY_ROWS) {
            let key = |s: &str| format!("replay-{}-{s}", r.id);
            let (label, face) = if r.succeeded {
                ("ok", Face::Success)
            } else {
                ("trap", Face::Error)
            };
            let badges = vec![
                d.add(UiNode::badge(key("id"), format!("#{}", r.id), Face::Muted)),
                d.add(UiNode::badge(key("status"), label, face)),
                d.add(UiNode::badge(
                    key("cost"),
                    format!("{} fuel · {}µs", compact(r.fuel_used), r.duration_us),
                    Face::Accent,
                )),
            ];
            let badge_row = d.parent(UiNode::new(key("badges"), NodeKind::Row), badges);
            let mut children = vec![badge_row];
            if let Some(e) = &r.error {
                children.push(d.add(text(key("error"), e.clone(), Face::Error)));
            }
            if r.has_transcript {
                children.push(d.add(UiNode {
                    detail: "replay".into(),
                    ..button(
                        key("verify"),
                        format!("Verify Replay #{}", r.id),
                        &format!("inspector:verify_replay:{}", r.id),
                        false,
                    )
                }));
            }
            let s = d.parent(
                section(key("section"), format!("{}.{}", r.plugin, r.export)),
                children,
            );
            d.root(s);
        }
    }

    /// The recorded host calls of `run`, its two time-travel actions, and the last fork.
    fn time_travel_card(&self, d: &mut Doc, run: &ReplayEntrySummary) {
        let calls = self.plugins.recorded_host_calls(run.id);
        let mut children = Vec::new();
        match &calls {
            Ok(calls) if calls.is_empty() => children.push(d.add(text(
                "travel-no-calls",
                "This run made no host calls.",
                Face::Muted,
            ))),
            Ok(calls) => {
                for c in calls.iter().take(MAX_HOST_CALL_ROWS) {
                    children.push(host_call_row(d, c));
                }
                if calls.len() > MAX_HOST_CALL_ROWS {
                    children.push(d.add(text(
                        "travel-more",
                        format!("… {} more host calls", calls.len() - MAX_HOST_CALL_ROWS),
                        Face::Muted,
                    )));
                }
            }
            Err(e) => children.push(d.add(text("travel-error", clip(e, 120), Face::Warning))),
        }
        let actions = vec![
            d.add(button(
                "travel-save-test",
                "Save .mr test",
                &format!("inspector:save_test:{}", run.id),
                false,
            )),
            d.add(button(
                "travel-fork",
                "Fork what-if",
                &format!("inspector:fork_replay:{}", run.id),
                false,
            )),
        ];
        children.push(d.parent(UiNode::new("travel-actions", NodeKind::Row), actions));
        match &self.inspector.fork {
            Some(Ok(diff)) if diff.entry_id == run.id => fork_result(d, diff, &mut children),
            Some(Err(e)) if self.inspector.travel_run == Some(run.id) => {
                children.push(d.add(text("fork-error", clip(e, 120), Face::Warning)));
            }
            _ => {}
        }
        if let Some(path) = &self.inspector.saved_test {
            children.push(d.add(text(
                "travel-saved",
                format!("Saved {}", self.rel_path(path)),
                Face::Muted,
            )));
        }
        let s = d.parent(
            section(
                "travel",
                format!("Time travel · {}.{} #{}", run.plugin, run.export, run.id),
            ),
            children,
        );
        d.root(s);
    }

    fn inspector_keys(&self, d: &mut Doc) {
        let clear = d.add(button(
            "clear-trace",
            "Clear",
            "inspector:clear_trace",
            false,
        ));
        d.root(clear);
        let trace = self.ws.key_trace();
        if trace.is_empty() {
            let t = d.add(text(
                "keys-empty",
                "Press keys in the editor to see how they resolve.",
                Face::Muted,
            ));
            d.root(t);
        }
        let mut rows = Vec::new();
        for (i, e) in trace.entries().rev().enumerate() {
            let key = d.add(UiNode::badge(
                format!("key-{i}"),
                e.key.clone(),
                Face::Accent,
            ));
            let what = d.add(text(
                format!("key-what-{i}"),
                e.outcome.clone(),
                if e.outcome == "unbound" {
                    Face::Muted
                } else {
                    Face::Default
                },
            ));
            let mode = d.add(UiNode::badge(
                format!("key-mode-{i}"),
                mode_label(e.mode),
                Face::Muted,
            ));
            rows.push(d.parent(
                UiNode::new(format!("key-row-{i}"), NodeKind::Row),
                vec![key, what, mode],
            ));
        }
        if !rows.is_empty() {
            let s = d.parent(section("trace", "Newest first"), rows);
            d.root(s);
        }
    }
}

/// `#0  buffer_path() → "src/lib.rs"`.
fn first_line(s: &str) -> &str {
    s.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
}

/// An action of the previewed draft as an Inspector action. The sidebar sends every
/// button of this panel to the Inspector, which runs `preview` ones in the sandbox, so a
/// draft cannot name its way into an Inspector command or an installed plugin.
fn preview_action(action: &Action) -> Action {
    Action {
        name: format!("inspector:preview:{}", action.name),
        ..action.clone()
    }
}

fn embed_preview_panel(d: &mut Doc, panel: &UiDocument, prefix: &str) {
    let offset = d.nodes.len();
    for node in &panel.nodes {
        d.nodes.push(UiNode {
            id: format!("{prefix}{}", node.id),
            children: node.children.iter().map(|c| c + offset).collect(),
            action: node.action.as_ref().map(preview_action),
            ..node.clone()
        });
    }
    for root in &panel.roots {
        d.root(root + offset);
    }
}

/// Adds the previewed plugin's panel to the Inspector document as the plugin drew it:
/// the panel nodes, or its view lines when it draws no panel, then its surfaces and key
/// bindings.
/// Node ids get a `pv:` prefix and actions go through [`preview_action`].
fn embed_preview(d: &mut Doc, view: &PluginView) {
    let budget = MAX_UI_NODES.saturating_sub(d.nodes.len() + PREVIEW_NODE_RESERVE);
    let panel = &view.panel;
    if panel.nodes.len() > budget {
        let note = d.add(text(
            "pv-too-large",
            format!(
                "The panel has {} nodes, more than the Inspector can embed.",
                panel.nodes.len()
            ),
            Face::Warning,
        ));
        d.root(note);
        return;
    }
    embed_preview_panel(d, panel, "pv:");
    if !panel.graph_nodes.is_empty() {
        let note = d.add(text(
            "pv-graph",
            "The graph of this panel is not drawn in the preview.",
            Face::Muted,
        ));
        d.root(note);
    }

    // Like the sidebar: a plugin without a panel shows its lines, minus the title line.
    if panel.nodes.is_empty() {
        let budget = budget.min(MAX_PREVIEW_LINES);
        let mut rows = Vec::new();
        for (i, line) in view.lines.iter().enumerate().skip(1) {
            let label = line.text.trim();
            if label.is_empty() {
                continue;
            }
            if rows.len() >= budget {
                break;
            }
            let id = format!("pv:line.{i}");
            rows.push(d.add(match &line.action {
                Some(action) => UiNode {
                    text: format!("{}{label}", "  ".repeat(line.depth.min(8))),
                    action: Some(preview_action(action)),
                    ..UiNode::new(id, NodeKind::Button)
                },
                None => text(id, label, Face::Default),
            }));
        }
        if !rows.is_empty() {
            let lines = d.parent(UiNode::new("pv:lines", NodeKind::Col), rows);
            d.root(lines);
        }
    }

    // A draft may exercise its source widgets, but cannot draw over the actual
    // text, register a language, or route a click to an installed module.
    if let Some(source) = &view.source {
        let header = d.add(text(
            "pv-source",
            format!(
                "Source view · {} blocks · {} highlights",
                source.blocks.len(),
                source.highlights.len()
            ),
            Face::Muted,
        ));
        d.root(header);
        for (i, block) in source.blocks.iter().take(MAX_PREVIEW_KEYS).enumerate() {
            if d.nodes.len() + block.panel.nodes.len() + 1 + PREVIEW_NODE_RESERVE > MAX_UI_NODES {
                break;
            }
            let label = d.add(text(
                format!("pv-range-{i}"),
                format!(
                    "{} · lines {}–{}",
                    block.id,
                    block.first.saturating_add(1),
                    block.last.saturating_add(1)
                ),
                Face::Muted,
            ));
            d.root(label);
            embed_preview_panel(d, &block.panel, &format!("pv-source-{i}:"));
        }
    }

    // Status items and other native surfaces stay in the Inspector too, labelled by slot.
    let mut surfaces = Vec::new();
    for (i, surface) in view.surfaces.iter().take(MAX_PREVIEW_KEYS).enumerate() {
        let slot = d.add(UiNode::badge(
            format!("pv:slot.{i}"),
            clip(&surface.slot, MAX_LINE_CHARS),
            Face::Muted,
        ));
        let node = d.add(UiNode {
            id: format!("pv:surface.{i}"),
            children: Vec::new(),
            action: surface.node.action.as_ref().map(preview_action),
            ..surface.node.clone()
        });
        surfaces.push(d.parent(
            UiNode::new(format!("pv:surface-row.{i}"), NodeKind::Row),
            vec![slot, node],
        ));
    }
    if !surfaces.is_empty() {
        let card = d.parent(section("pv:surfaces", "Surfaces"), surfaces);
        d.root(card);
    }

    let keys: Vec<usize> = view
        .keys
        .iter()
        .take(MAX_PREVIEW_KEYS)
        .map(|(key, action)| {
            let binding = preview_action(action);
            d.add(UiNode {
                text: key.clone(),
                action: Some(binding),
                ..UiNode::new(format!("pv:key.{key}"), NodeKind::Button)
            })
        })
        .collect();
    if !keys.is_empty() {
        let row = d.parent(UiNode::new("pv:key-row", NodeKind::Row), keys);
        let card = d.parent(section("pv:keys", "Keys"), vec![row]);
        d.root(card);
    }
}

/// What the last preview action did: its cost, its error, and what it asked the editor
/// to do.
fn preview_step_card(d: &mut Doc, name: &str, step: &PreviewStep) {
    let mut rows = vec![d.add(text(
        "pv-step",
        format!(
            "{} · {} · {} fuel",
            clip(name, MAX_LINE_CHARS),
            if step.runs == 1 {
                "1 run".to_owned()
            } else {
                format!("{} runs", step.runs)
            },
            compact(step.fuel_used)
        ),
        if step.error.is_some() {
            Face::Error
        } else {
            Face::Default
        },
    ))];
    if let Some(error) = &step.error {
        rows.push(d.add(text(
            "pv-step-error",
            format!("{} The state was kept.", clip(first_line(error), 200)),
            Face::Error,
        )));
    }
    let notes = step
        .effects
        .iter()
        .map(|e| (format!("Not applied: {}", e.detail), Face::Warning))
        .chain(
            step.toasts
                .iter()
                .map(|t| (format!("Toast not shown: {}", t.title), Face::Muted)),
        )
        .chain(
            step.refused
                .iter()
                .map(|r| (format!("Refused: {r}"), Face::Muted)),
        );
    let total = step.effects.len() + step.effects_dropped + step.toasts.len() + step.refused.len();
    for (i, (note, face)) in notes.take(MAX_PREVIEW_NOTES).enumerate() {
        rows.push(d.add(text(format!("pv-note-{i}"), clip(&note, 160), face)));
    }
    if total > MAX_PREVIEW_NOTES {
        rows.push(d.add(text(
            "pv-notes-more",
            format!("{} more", total - MAX_PREVIEW_NOTES),
            Face::Muted,
        )));
    }
    let card = d.parent(section("pv-last", "Last action"), rows);
    d.root(card);
}

fn host_call_row(d: &mut Doc, c: &RecordedHostCall) -> usize {
    let key = |s: &str| format!("travel-call-{}-{s}", c.index);
    let short = c
        .extern_name
        .strip_prefix("editor.")
        .unwrap_or(&c.extern_name);
    let index = d.add(UiNode::badge(
        key("index"),
        format!("#{}", c.index),
        Face::Muted,
    ));
    let call = d.add(text(
        key("text"),
        clip(
            &format!("{short}{} → {}", c.args_preview, c.reply_preview),
            MAX_LINE_CHARS,
        ),
        Face::Default,
    ));
    d.parent(UiNode::new(key("row"), NodeKind::Row), vec![index, call])
}

/// The verdict of a what-if fork: outcome, diverged calls, and both outcomes.
fn fork_result(d: &mut Doc, diff: &TimeTravelDiff, children: &mut Vec<usize>) {
    let (label, face) = if diff.outcome_changed {
        ("outcome changed", Face::Warning)
    } else {
        ("same outcome", Face::Success)
    };
    let badges = vec![
        d.add(UiNode::badge("fork-verdict", label, face)),
        d.add(UiNode::badge(
            "fork-diverged",
            format!("{} diverged", diff.diverged_calls),
            Face::Accent,
        )),
        d.add(UiNode::badge(
            "fork-at",
            format!(
                "fork #{} {}",
                diff.fork_call_index,
                diff.fork_extern
                    .strip_prefix("editor.")
                    .unwrap_or(&diff.fork_extern)
            ),
            Face::Muted,
        )),
    ];
    children.push(d.parent(UiNode::new("fork-badges", NodeKind::Row), badges));
    let (was, now) = divergent_tails(&diff.original_outcome, &diff.forked_outcome);
    children.push(d.add(text("fork-original", format!("was  {was}"), Face::Muted)));
    children.push(d.add(text(
        "fork-forked",
        format!("fork {now}"),
        if diff.outcome_changed {
            Face::Warning
        } else {
            Face::Default
        },
    )));
}

/// Branch coverage, Morrow's five-state verification status, and any trap witness.
fn explore_card(d: &mut Doc, result: &Result<ExploreSummary, String>) {
    let (title, children) = match result {
        Ok(s) => {
            let mut badges = vec![
                d.add(UiNode::badge(
                    "explore-status",
                    status_label(&s.status),
                    status_face(&s.status),
                )),
                d.add(UiNode::badge(
                    "explore-coverage",
                    if s.branches_total == 0 {
                        "no branches".to_owned()
                    } else {
                        format!("{}/{} branches", s.branches_covered, s.branches_total)
                    },
                    if s.branches_uncovered == 0 {
                        Face::Success
                    } else {
                        Face::Accent
                    },
                )),
            ];
            if s.branches_unreachable > 0 {
                badges.push(d.add(UiNode::badge(
                    "explore-unreachable",
                    format!("{} unreachable", s.branches_unreachable),
                    Face::Muted,
                )));
            }
            let mut children = vec![d.parent(UiNode::new("explore-badges", NodeKind::Row), badges)];
            match &s.trap_witness {
                Some(w) => children.push(d.add(text(
                    "explore-trap",
                    format!("Trap: {}", clip(w, 120)),
                    Face::Error,
                ))),
                None => children.push(d.add(text(
                    "explore-clean",
                    if s.branches_total == 0 {
                        "No branches; its single input returns without a trap."
                    } else {
                        "No input traps."
                    },
                    Face::Muted,
                ))),
            }
            (
                format!("Explore · {}.{}", humanize(&s.plugin), s.export),
                children,
            )
        }
        Err(e) => (
            "Explore".to_owned(),
            vec![d.add(text("explore-error", clip(e, 160), Face::Warning))],
        ),
    };
    let s = d.parent(section("explore", title), children);
    d.root(s);
}

/// Changed and unchanged runs, the capability delta, and grouped field-level changes.
fn impact_card(d: &mut Doc, name: &str, result: &Result<Option<PluginImpactSummary>, String>) {
    let children = match result {
        Ok(Some(r)) => {
            let (perm_face, perm) = match r.permission_status.as_str() {
                "widened" => (Face::Warning, "caps widened"),
                "narrowed" => (Face::Accent, "caps narrowed"),
                "unchanged" => (Face::Success, "caps unchanged"),
                _ => (Face::Muted, "caps unknown"),
            };
            let mut badges = vec![
                d.add(UiNode::badge(
                    "impact-changed",
                    format!("{} changed", r.changed_runs),
                    if r.changed_runs > 0 {
                        Face::Warning
                    } else {
                        Face::Success
                    },
                )),
                d.add(UiNode::badge(
                    "impact-unchanged",
                    format!("{} unchanged", r.unchanged_runs),
                    Face::Muted,
                )),
            ];
            if r.trapped_runs > 0 {
                badges.push(d.add(UiNode::badge(
                    "impact-trapped",
                    format!("{} trap", r.trapped_runs),
                    Face::Error,
                )));
            }
            badges.push(d.add(UiNode::badge("impact-permissions", perm, perm_face)));
            let mut children = vec![d.parent(UiNode::new("impact-badges", NodeKind::Row), badges)];
            if !r.added_externs.is_empty() {
                children.push(d.add(text(
                    "impact-added",
                    clip(&format!("+ {}", r.added_externs.join(", ")), MAX_LINE_CHARS),
                    Face::Warning,
                )));
            }
            if r.transcripts_analyzed == 0 {
                children.push(d.add(text(
                    "impact-no-runs",
                    "No recorded runs to replay; record replays and use the plugin first.",
                    Face::Muted,
                )));
            }
            for (i, g) in r.groups.iter().take(MAX_IMPACT_GROUPS).enumerate() {
                children.push(d.add(text(
                    format!("impact-group-{i}"),
                    clip(&format!("{} ×{}", g.summary, g.count), MAX_LINE_CHARS),
                    Face::Default,
                )));
                for (j, change) in g.field_changes.iter().take(MAX_FIELD_CHANGES).enumerate() {
                    children.push(d.add(text(
                        format!("impact-group-{i}-field-{j}"),
                        clip(change, MAX_LINE_CHARS),
                        Face::Muted,
                    )));
                }
            }
            if r.groups.len() > MAX_IMPACT_GROUPS {
                children.push(d.add(text(
                    "impact-more",
                    format!("… {} more changes", r.groups.len() - MAX_IMPACT_GROUPS),
                    Face::Muted,
                )));
            }
            children
        }
        Ok(None) => vec![d.add(text(
            "impact-none",
            format!(
                "No pending reload or changed source for {}. Edit its .mr file to preview the impact before you approve it.",
                humanize(name)
            ),
            Face::Muted,
        ))],
        Err(e) => vec![d.add(text("impact-error", clip(e, 160), Face::Warning))],
    };
    let s = d.parent(
        section("impact", format!("Impact · {}", humanize(name))),
        children,
    );
    d.root(s);
}

fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Normal => "NOR",
        Mode::Insert => "INS",
        Mode::Select => "SEL",
        Mode::CommandLine => "CMD",
    }
}

#[cfg(test)]
mod tests {
    use super::{InspectorTab, humanize, record_toggle, session_seal_key, sqrt_meter};

    #[test]
    fn the_session_seal_key_is_stable_and_never_a_fixed_secret() {
        let key = session_seal_key();
        assert!(key.id().starts_with("zeile-session-"));
        assert!(std::ptr::eq(key, session_seal_key()), "one key per session");
    }

    #[test]
    fn plugin_names_humanize_and_fuel_uses_a_sqrt_scale() {
        assert_eq!(humanize("git_status"), "Git Status");
        assert_eq!(humanize("outline"), "Outline");
        assert_eq!(humanize("org_mode"), "Org Mode");
        assert_eq!(humanize("vault_graph"), "Vault Graph");
        assert_eq!(humanize("agent_studio"), "Agent Studio");
        assert_eq!(humanize("projects"), "Projects");
        assert_eq!(humanize("terminal_panel"), "Terminal");
        assert_eq!(humanize("wrapped"), "Wrapped");
        assert_eq!(humanize("plugin_manager"), "Plugin Manager");
        assert_eq!(humanize("forge_reviews"), "Forge Reviews");
        assert_eq!(sqrt_meter(0, 2_000_000), 0);
        assert_eq!(sqrt_meter(5, 0), 0);
        // 7.6k of 2.0M is 0.38%: about 6% of the track on a sqrt scale.
        assert_eq!(sqrt_meter(7_600, 2_000_000), 62);
        assert_eq!(sqrt_meter(2_000_000, 2_000_000), 1000);
        assert_eq!(sqrt_meter(9, 3), 1000);
        let rec = record_toggle(true);
        assert_eq!(
            (rec.text.as_str(), rec.detail.as_str(), rec.active),
            ("Record all replays", "ON", false)
        );
    }

    #[test]
    fn what_if_replies_differ_from_the_recorded_ones() {
        use super::WhatIf;
        assert_eq!(WhatIf::for_reply("Bool", "true"), Some(WhatIf::Bool(false)));
        assert_eq!(WhatIf::for_reply("Bool", "false"), Some(WhatIf::Bool(true)));
        assert_eq!(WhatIf::for_reply("Int", "64"), Some(WhatIf::Int(0)));
        assert_eq!(WhatIf::for_reply("Int", "0"), Some(WhatIf::Int(1)));
        assert_eq!(
            WhatIf::for_reply("String", "\"code\""),
            Some(WhatIf::Str(String::new()))
        );
        assert_eq!(
            WhatIf::for_reply("String", "\"\""),
            Some(WhatIf::Str("what-if".into()))
        );
        assert_eq!(
            WhatIf::for_reply("Option<String>", "Some(\"x\")"),
            Some(WhatIf::NoneOption)
        );
        assert_eq!(WhatIf::for_reply("Option<String>", "None"), None);
        assert_eq!(
            WhatIf::for_reply("List<String>", "[\"a\"]"),
            Some(WhatIf::EmptyList)
        );
        assert_eq!(WhatIf::for_reply("List<String>", "[]"), None);
        assert_eq!(WhatIf::for_reply("editor.PluginView", "x"), None);
        assert_eq!(WhatIf::Str(String::new()).label(), "\"\"");
    }

    #[test]
    fn divergent_tails_skip_the_shared_prefix() {
        use super::{clip, divergent_tails};
        let shared = "x".repeat(100);
        let (a, b) = divergent_tails(&format!("{shared}AAA"), &format!("{shared}BBB"));
        assert!(a.starts_with('…') && a.ends_with("AAA"), "{a}");
        assert!(b.ends_with("BBB"), "{b}");
        assert_eq!(divergent_tails("one", "two"), ("one".into(), "two".into()));
        assert_eq!(clip("abcdef", 3), "abc…");
        assert_eq!(clip("abc", 3), "abc");
    }

    #[test]
    fn tabs_parse_by_name_and_initial() {
        assert_eq!(InspectorTab::parse("profile"), Some(InspectorTab::Profile));
        assert_eq!(InspectorTab::ALL.len(), 6);
        assert_eq!(InspectorTab::parse("Keys"), Some(InspectorTab::Keys));
        assert_eq!(InspectorTab::parse("r"), Some(InspectorTab::Replays));
        assert_eq!(InspectorTab::parse("nope"), None);
    }
}
