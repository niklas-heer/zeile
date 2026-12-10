//! The plugin, extension, and config inspector: a built-in sidebar view rendered through the
//! same `UiDocument` panel model as Morrow plugins.
//!
//! Its buttons send `PluginAction`s for the pseudo-plugin [`INSPECTOR`] (`inspector:tab:keys`,
//! `inspector:verify_replay:42`, ...), which the controller handles itself.

use std::path::PathBuf;
use std::sync::OnceLock;

use zeile_core::{CommandId, KeyInput, LogicalKey, Mode, Severity};
use zeile_plugin_host::{
    PluginProfileSummary, PluginStatus, PluginTelemetry, RegressionSummary, ReplayEntrySummary,
    SEAL_KEY_LEN, SealKey, SealStatus,
};
use zeile_protocol::{Action, Face, NodeKind, UiDocument, UiNode};
use zeile_ui_rune::SidebarPanel;

use crate::controller::Controller;

/// The sidebar name of the inspector.
pub(crate) const INSPECTOR: &str = "inspector";

/// Replay rows listed at once.
const MAX_REPLAY_ROWS: usize = 14;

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
}

impl InspectorTab {
    pub(crate) const ALL: [Self; 5] = [
        Self::Plugins,
        Self::Config,
        Self::Replays,
        Self::Keys,
        Self::Profile,
    ];

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Plugins => "plugins",
            Self::Config => "config",
            Self::Replays => "replays",
            Self::Keys => "keys",
            Self::Profile => "profile",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Plugins => "Plugins",
            Self::Config => "Config",
            Self::Replays => "Replays",
            Self::Keys => "Keys",
            Self::Profile => "Profile",
        }
    }

    pub(crate) fn parse(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|t| t.id() == name || (name.len() == 1 && t.id().starts_with(&name)))
    }
}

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
        let snap = self.snapshot();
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

    /// Inspector shortcuts while it is shown: `Alt-1`..`Alt-5` anywhere, and `1`..`5` in
    /// Normal mode when the keymap leaves the digit unbound.
    pub(crate) fn inspector_key(&mut self, key: KeyInput) -> bool {
        if !self.inspector_open() || key.ctrl || key.super_key {
            return false;
        }
        let LogicalKey::Char(c @ '1'..='5') = key.key else {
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

    fn inspector_document(&self) -> UiDocument {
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
        let tab_row = d.parent(UiNode::new("tabs", NodeKind::Row), tabs);
        let header = d.parent(
            UiNode {
                text: "Inspector".into(),
                detail: self
                    .shortcut_for(&CommandId::OpenInspector)
                    .map_or_else(|| "alt 1–5".to_owned(), |keys| format!("alt 1–5 · {keys}")),
                face: Face::Heading,
                ..UiNode::new("header", NodeKind::Header)
            },
            vec![tab_row],
        );
        d.root(header);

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
        }
        d.finish()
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
    fn tabs_parse_by_name_and_initial() {
        assert_eq!(InspectorTab::parse("profile"), Some(InspectorTab::Profile));
        assert_eq!(InspectorTab::ALL.len(), 5);
        assert_eq!(InspectorTab::parse("Keys"), Some(InspectorTab::Keys));
        assert_eq!(InspectorTab::parse("r"), Some(InspectorTab::Replays));
        assert_eq!(InspectorTab::parse("nope"), None);
    }
}
