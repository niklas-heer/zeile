//! Live sessions: the messages a person at a prompt or a coding agent sends to change the
//! running editor.
//!
//! Every client (`zeile live`, `zeile mcp`, the prompt inside Zeile) speaks these types.
//! On the local socket a message is one line of JSON: a [`LiveCall`] up, a [`LiveReply`]
//! down, matched by `id`. Replies may arrive out of order.
//!
//! What is *absent* here is part of the design. No request can approve a capability, answer
//! a trusted prompt, keep a change on disk, run an editor command, or press a control that
//! belongs to someone else. Those stay with the person in front of the window.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Action, CapabilityKind, CapabilitySummary, Surface, UiDocument};

/// Bumped when a client built for an older editor would misread a message.
pub const LIVE_PROTOCOL: u32 = 1;
/// Longest accepted line, in bytes. Leaves room for a full source and JSON escaping.
pub const MAX_LIVE_LINE_BYTES: usize = 1024 * 1024;
/// Largest module source a session may send.
pub const MAX_LIVE_SOURCE_BYTES: usize = 256 * 1024;
/// Modules one session may have running.
pub const MAX_LIVE_MODULES: usize = 16;
/// Earlier generations kept per module for undo.
pub const MAX_LIVE_HISTORY: usize = 20;
/// Live modules run under this prefix, so they can never shadow an installed plugin or
/// inherit its approval.
pub const LIVE_PREFIX: &str = "live_";

/// What the person allowed when the session started.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum LiveScope {
    /// Build UI, read the open file and workspace, move around, restyle the window.
    #[default]
    Interface,
    /// Also change text in open files, when the person presses the control that does it.
    Edit,
}

/// How a session treats one kind of capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRule {
    /// Covered by the session's grant. No prompt.
    Allowed,
    /// The module waits for the person to approve this in the usual prompt.
    Ask,
    /// Never available to a live module: it would let a session widen its own authority.
    Refused,
}

impl LiveScope {
    /// The rule for `kind`. Exhaustive on purpose: a new capability must be classified.
    pub const fn rule(self, kind: CapabilityKind) -> LiveRule {
        match kind {
            CapabilityKind::ReadBuffer
            | CapabilityKind::ReadWorkspaceMetadata
            | CapabilityKind::ReadStats
            | CapabilityKind::ReadStorage
            | CapabilityKind::WriteStorage
            | CapabilityKind::Navigate
            | CapabilityKind::AsyncWork => LiveRule::Allowed,
            CapabilityKind::EditBuffer => match self {
                Self::Interface => LiveRule::Ask,
                Self::Edit => LiveRule::Allowed,
            },
            // Conversations from other projects, terminals, forges, the network and
            // signals into installed plugins each deserve their own answer.
            CapabilityKind::ReadTerminal
            | CapabilityKind::ReadAgent
            | CapabilityKind::ReadForge
            | CapabilityKind::GitMutate
            | CapabilityKind::Terminal
            | CapabilityKind::Projects
            | CapabilityKind::WriteForge
            | CapabilityKind::SignalPlugins
            | CapabilityKind::ReadWorkspaceFiles
            | CapabilityKind::FetchWeb
            // The host leaves out keys that did nothing before, so a question names real loss.
            | CapabilityKind::BindKeys
            | CapabilityKind::AdviseCommands
            | CapabilityKind::ReplaceInputChrome => LiveRule::Ask,
            CapabilityKind::Agent | CapabilityKind::ManagePlugins => LiveRule::Refused,
        }
    }

    /// Splits what a module reaches into the kinds that need a prompt and the kinds that
    /// are refused. Both empty means it may run now.
    pub fn review(self, caps: &CapabilitySummary) -> LiveReview {
        let mut review = LiveReview::default();
        for kind in &caps.kinds {
            match self.rule(*kind) {
                LiveRule::Allowed => {}
                LiveRule::Ask => {
                    review.ask.insert(*kind);
                }
                LiveRule::Refused => {
                    review.refused.insert(*kind);
                }
            }
        }
        review
    }

    /// Like [`Self::review`], leaving `free_keys` (key reaches such as `"keys:g x"` that
    /// did nothing before) out of [`LiveReview::ask`]. Non-key reaches in `free_keys` are
    /// ignored.
    pub fn review_with_free_keys(
        self,
        caps: &CapabilitySummary,
        free_keys: &BTreeSet<String>,
    ) -> LiveReview {
        let asked = CapabilitySummary::from_reaches(caps.externs.iter().filter(|name| {
            !(free_keys.contains(*name)
                && crate::capability_of(name)
                    .is_some_and(|cap| cap.kind == CapabilityKind::BindKeys))
        }));
        self.review(&asked)
    }
}

/// The outcome of [`LiveScope::review`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveReview {
    pub ask: BTreeSet<CapabilityKind>,
    pub refused: BTreeSet<CapabilityKind>,
}

/// Where a module's panel appears. Placing one never moves keyboard focus.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "at", content = "surface")]
pub enum LivePlace {
    /// Only its `surfaces` (status, toolbar, gutter, inline, ...) and commands show.
    #[default]
    Surfaces,
    Left,
    Right,
    Top,
    Bottom,
    Floating,
    /// Stand in for a built-in part of the window, one of
    /// [`crate::REPLACEABLE_SURFACES`]. Undo or removal brings the original back.
    Replace(String),
}

/// One message from a client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveCall {
    pub id: u64,
    #[serde(flatten)]
    pub request: LiveRequest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum LiveRequest {
    /// Must be the first message. `token` is set for agents Agent Studio started. Without
    /// one the reply waits until the person answers the prompt in the window.
    Hello {
        protocol: u32,
        client: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
        /// A short code the client shows where it runs. The prompt in the window shows it
        /// too, so the person can tell which program is asking.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// Modules, scope, and the editor's current shape.
    Status,
    /// Search the plugin API and guide. An empty query returns the overview.
    Api {
        #[serde(default)]
        query: String,
    },
    /// Source of a live module or a built-in tool, as a starting point.
    Source { name: String },
    /// Create or change a module. Replies once its first view has rendered.
    Put {
        name: String,
        source: String,
        /// The generation this source was written against. Required when the module
        /// exists; a different current generation refuses the change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<u64>,
        /// `None` keeps the current place.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<LivePlace>,
        /// Start from `init` instead of carrying state over.
        #[serde(default)]
        reset: bool,
        /// Compile, test and render without showing anything.
        #[serde(default)]
        dry_run: bool,
        /// One line for the timeline, such as "Bigger timer digits".
        #[serde(default)]
        note: String,
    },
    /// Change appearance and layout settings for this session, by settings-catalog id.
    /// `null` restores the person's own value.
    Style {
        #[serde(default)]
        settings: BTreeMap<String, Value>,
        /// Folded into what this session already styled ([`crate::StyleSheet::patch`]): an
        /// empty token value and a rule without properties take back what they name, and
        /// `clear` in a rule takes back single properties: `{"part": "status", "clear":
        /// ["height"]}`.
        #[serde(default, skip_serializing_if = "crate::StyleSheet::is_empty")]
        sheet: crate::StyleSheet,
    },
    /// Bind keys for this session, as `"[mode:]keys"` to a command. `null` gives the key back.
    Bind {
        keys: BTreeMap<String, Option<String>>,
    },
    /// Evaluate a Morrow expression against the running editor, without writes. With
    /// `module`, its functions are in scope and `state` is its current state.
    Eval {
        expression: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        module: Option<String>,
    },
    /// What a module shows right now. Without a name, the whole window's layout.
    Look {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// The same for one module, with what a client needs to draw a picture of it. The window
    /// only sends data: drawing costs it nothing.
    Picture { name: String },
    /// Press one of the session's own controls. Runs without write access: effects a real
    /// click would have are reported, never applied, and the state before the press comes
    /// back when there were any.
    Send { name: String, action: Action },
    /// Step a module (or the latest change of the session) back one generation, source and
    /// state together.
    Undo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Stop a module and take its UI away.
    Remove { name: String },
}

/// The answer to one [`LiveCall`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveReply {
    pub id: u64,
    #[serde(flatten)]
    pub outcome: LiveOutcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveOutcome {
    Ok(LiveAnswer),
    Error(LiveError),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LiveAnswer {
    Welcome {
        session: String,
        scope: LiveScope,
        zeile: String,
        /// How to work in a live session, for an agent that has never seen Zeile.
        guide: String,
    },
    Status(LiveStatus),
    Module(Box<LiveModule>),
    Text {
        text: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveStatus {
    pub scope: LiveScope,
    pub modules: Vec<LiveModuleSummary>,
    /// Settings this session overrides.
    pub style: BTreeMap<String, Value>,
    /// Tokens and rules of this session.
    #[serde(default, skip_serializing_if = "crate::StyleSheet::is_empty")]
    pub sheet: crate::StyleSheet,
    /// The person paused live changes. Calls that change something are refused until they
    /// resume.
    pub paused: bool,
    /// Plugins the person kept from a live session. A session may change them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<LiveKept>,
    /// Keys this session bound.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<String, String>,
    /// Keys that would take something away, and wait for the person's permission.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keys_waiting: BTreeMap<String, String>,
}

/// A plugin the person kept. Putting a change under its name, with `generation` as the
/// base, makes a live module that stands in for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveKept {
    pub name: String,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveModuleSummary {
    pub name: String,
    pub generation: u64,
    pub health: LiveHealth,
    pub place: LivePlace,
    /// The session that owns it. Only the owner may change it.
    pub session: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LiveHealth {
    #[default]
    Running,
    /// Waiting for the person. `previous` keeps running meanwhile, if there is one.
    NeedsApproval {
        permissions: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous: Option<u64>,
    },
    /// This generation kept failing, so Zeile went back to `restored` (or took it down).
    RolledBack {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restored: Option<u64>,
    },
    /// Compiled and rendered, but not shown (`dry_run`).
    Checked,
}

/// Everything a client needs to judge a change without asking again.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveModule {
    pub name: String,
    pub generation: u64,
    pub health: LiveHealth,
    pub place: LivePlace,
    /// The view as an indented outline with node ids and actions.
    pub view: String,
    /// On-screen rectangles by node id. Empty until the module has been painted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout: Vec<LiveRect>,
    /// The state JSON after this call.
    pub state: String,
    /// Compiler warnings and test results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<LiveDiagnostic>,
    /// Effects `send` produced but did not apply, in plain words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<String>,
    pub timing: LiveTiming,
    /// Only after [`LiveRequest::Picture`], and only if the module draws something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Box<LivePicture>>,
}

/// A module as data for a client that draws it the way the window does. Holds nothing but
/// the module's own view and how the window looks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LivePicture {
    pub title: String,
    /// Who made the module, as the line above its panel says.
    pub author: String,
    /// `None` when its place shows no panel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<UiDocument>,
    /// Width and height of the panel in logical points.
    pub size: [f32; 2],
    /// `size` was measured. Otherwise the panel is out of sight and this is its usual size.
    pub on_screen: bool,
    /// Its items in bars and lines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surfaces: Vec<Surface>,
    /// Colors and fonts, in the form the interface crate reads.
    pub look: Value,
}

/// A painted node, in logical points from the window's top left corner.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveRect {
    pub node: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Part of the node lies outside its container.
    #[serde(default)]
    pub clipped: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTiming {
    pub compile_us: u64,
    /// Time on the UI thread, the part a person could feel.
    pub swap_us: u64,
    pub view_us: u64,
    pub fuel: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveDiagnostic {
    /// `error`, `warning`, `test_passed` or `test_failed`.
    pub severity: String,
    pub message: String,
    /// One-based. Zero when the message has no position.
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveError {
    pub code: LiveErrorCode,
    /// Says what happened and what to try next.
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<LiveDiagnostic>,
    /// For [`LiveErrorCode::Stale`]: the generation running now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveErrorCode {
    /// Malformed message, unknown protocol, or a value outside its limits.
    Invalid,
    /// The person said no, or ended the session.
    Denied,
    /// The person paused live changes.
    Paused,
    /// No such module, setting or surface.
    NotFound,
    /// Someone changed the module since `base`.
    Stale,
    /// The source did not compile, or a test failed. The running version is untouched.
    Compile,
    /// `init`, `migrate`, `update` or `view` failed. The running version is untouched.
    Runtime,
    /// Needs a capability live modules never get.
    Refused,
    /// Too many modules, or calls arriving faster than Zeile accepts them.
    Limit,
}

impl LiveError {
    pub fn new(code: LiveErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            diagnostics: Vec::new(),
            current: None,
        }
    }
}

/// The plugin name a client's module name runs under, or `None` when it is not a valid
/// name. Accepts names with and without the prefix.
pub fn live_plugin_name(name: &str) -> Option<String> {
    let bare = name.strip_prefix(LIVE_PREFIX).unwrap_or(name);
    (bare.len() <= 40 && crate::is_valid_plugin_name(bare)).then(|| format!("{LIVE_PREFIX}{bare}"))
}

/// Whether `name` belongs to a live module.
pub fn is_live_plugin(name: &str) -> bool {
    name.starts_with(LIVE_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_one_flat_json_object() {
        let call: LiveCall = serde_json::from_str(
            r#"{"id":7,"op":"put","name":"timer","source":"x","place":{"at":"replace","surface":"status_line"}}"#,
        )
        .unwrap();
        assert_eq!(call.id, 7);
        let LiveRequest::Put {
            name, base, place, ..
        } = &call.request
        else {
            panic!("expected put");
        };
        assert_eq!((name.as_str(), *base), ("timer", None));
        assert_eq!(place, &Some(LivePlace::Replace("status_line".into())));
        let text = serde_json::to_string(&call).unwrap();
        assert!(!text.contains('\n'));
        assert_eq!(serde_json::from_str::<LiveCall>(&text).unwrap(), call);
    }

    #[test]
    fn a_style_of_an_older_client_is_read_as_before() {
        let read = |line: &str| match serde_json::from_str::<LiveCall>(line).unwrap().request {
            LiveRequest::Style { settings, sheet } => (settings, sheet),
            other => panic!("{other:?}"),
        };
        // As Zeile 1.8 sends it.
        let (settings, sheet) =
            read(r#"{"id":1,"op":"style","settings":{"font_size":16,"theme":null}}"#);
        assert_eq!((settings.len(), sheet.is_empty()), (2, true));
        // A rule without `clear` still takes back the whole part, and one with it does not.
        let (_, sheet) = read(
            r#"{"id":1,"op":"style","sheet":{"rules":[{"part":"status"},{"part":"tabs","clear":["height"]}]}}"#,
        );
        assert!(sheet.rules[0].is_empty() && !sheet.rules[1].is_empty());
    }

    #[test]
    fn replies_round_trip() {
        for outcome in [
            LiveOutcome::Ok(LiveAnswer::Module(Box::new(LiveModule {
                name: "live_timer".into(),
                generation: 3,
                health: LiveHealth::RolledBack {
                    reason: "out of fuel".into(),
                    restored: Some(2),
                },
                picture: Some(Box::new(LivePicture {
                    panel: Some(UiDocument::default()),
                    size: [316.0, 700.5],
                    surfaces: vec![Surface {
                        slot: "status".into(),
                        node: crate::UiNode::stat_line("left", "24:59"),
                        line: -1,
                    }],
                    look: serde_json::json!({ "dark": true }),
                    ..LivePicture::default()
                })),
                ..LiveModule::default()
            }))),
            LiveOutcome::Ok(LiveAnswer::Status(LiveStatus::default())),
            LiveOutcome::Error(LiveError {
                current: Some(4),
                ..LiveError::new(LiveErrorCode::Stale, "changed")
            }),
        ] {
            let reply = LiveReply { id: 1, outcome };
            let text = serde_json::to_string(&reply).unwrap();
            assert_eq!(serde_json::from_str::<LiveReply>(&text).unwrap(), reply);
        }
    }

    #[test]
    fn no_scope_lets_a_session_widen_its_own_authority() {
        for scope in [LiveScope::Interface, LiveScope::Edit] {
            for kind in [CapabilityKind::Agent, CapabilityKind::ManagePlugins] {
                assert_eq!(scope.rule(kind), LiveRule::Refused);
            }
            for kind in [
                CapabilityKind::Terminal,
                CapabilityKind::FetchWeb,
                CapabilityKind::ReadAgent,
                CapabilityKind::GitMutate,
            ] {
                assert_eq!(scope.rule(kind), LiveRule::Ask);
            }
        }
        assert_eq!(
            LiveScope::Interface.rule(CapabilityKind::EditBuffer),
            LiveRule::Ask
        );
    }

    #[test]
    fn live_names_cannot_shadow_an_installed_plugin() {
        assert_eq!(live_plugin_name("timer").as_deref(), Some("live_timer"));
        assert_eq!(
            live_plugin_name("live_timer").as_deref(),
            Some("live_timer")
        );
        for bad in ["", "live_", "../x", "Timer", &"a".repeat(41)] {
            assert_eq!(live_plugin_name(bad), None, "{bad}");
        }
    }
}
