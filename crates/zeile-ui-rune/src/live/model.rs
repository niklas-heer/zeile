//! What the host tells the UI about live sessions, and what the UI asks back.
//!
//! Nothing here can be reached by a plugin: a plugin's controls send
//! [`UiCommand::PluginAction`](crate::UiCommand::PluginAction), never a [`LiveCmd`].

use zeile_protocol::live::{LiveRect, LiveScope};
use zeile_protocol::{StyleRule, StyleSheet};

/// How a change and a question about a session's keys are named: this, and the session. No
/// plugin has such a name.
pub const LIVE_KEYS: &str = "keys:";

/// Live sessions as the window shows them. A host that offers live sessions always returns
/// one, also while nobody is connected: the Ask field and the way out work from the start.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LiveUi {
    /// Connected sessions, the one that acted last first.
    pub clients: Vec<LiveClientView>,
    /// Changes that can still be undone, oldest first.
    pub changes: Vec<LiveChangeView>,
    /// Live modules and styles are stopped and hidden.
    pub paused: bool,
    /// Someone wants to connect. The UI waits for a pause in typing before it shows this.
    pub grant: Option<LiveGrantPrompt>,
    /// What an agent made waits for a yes that is not on screen: the person is typing.
    pub permission: Option<LivePermission>,
    /// The latest expression sent with [`LiveCmd::Eval`].
    pub eval: Option<LiveEvalView>,
    /// What to outline. Each id is outlined once, so entries may stay in the list.
    pub pulses: Vec<LivePulse>,
    /// Asks for painted rectangles; see
    /// [`EditorHost::live_layout`](crate::EditorHost::live_layout).
    pub layout_request: Option<LiveLayoutRequest>,
    /// The agent that gets the next [`LiveCmd::Ask`], if one would.
    pub ask_to: Option<String>,
    /// Why nobody would get it, and what to do about that. One sentence.
    pub ask_refusal: Option<String>,
    /// The installed agents that could get it.
    pub ask_agents: Vec<LiveAgent>,
    /// What an agent had to say when it was done with a wish.
    pub news: Option<LiveNews>,
    /// Grows with every [`LiveCmd::Ask`] and [`LiveCmd::Answer`] that reached nobody. The field then gives the
    /// wish back.
    pub refused_asks: u64,
}

impl LiveUi {
    /// Whether the bar has something to say.
    #[must_use]
    pub fn has_bar(&self) -> bool {
        self.paused || !self.clients.is_empty() || !self.changes.is_empty()
    }

    /// What **Keep** does now: the modules, or without any the look, or else the keys. `None`
    /// when nothing here can be kept.
    #[must_use]
    pub fn to_keep(&self) -> Option<LiveCmd> {
        let any = |fits: fn(&LiveChangeView) -> bool| {
            let mut changes = self.changes.iter();
            changes.any(|c| c.state == LiveChangeState::Applied && fits(c))
        };
        let module = if any(|c| c.of_module().is_some()) {
            None
        } else if any(|c| c.module.is_empty()) {
            Some(String::new())
        } else if any(LiveChangeView::is_keys) {
            Some(LIVE_KEYS.to_owned())
        } else {
            return None;
        };
        Some(LiveCmd::Keep { module })
    }

    /// Who last changed `module`, by plugin name.
    #[must_use]
    pub fn author(&self, module: &str) -> Option<&str> {
        self.changes
            .iter()
            .rev()
            .find(|c| c.module == module)
            .map(|c| if c.yours { "you" } else { &c.client })
    }
}

/// An installed agent that can change the window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveAgent {
    pub id: String,
    pub name: String,
    /// The next [`LiveCmd::Ask`] is for this one.
    pub next: bool,
}

/// One connected session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveClientView {
    pub session: String,
    /// The name the client gave itself. Shown on one line, never trusted.
    pub name: String,
    /// What it is doing, to read after the name: `is changing timer`. Empty reads as
    /// `is connected`.
    pub activity: String,
    /// It is doing that right now.
    pub working: bool,
    /// Zeile started it, so [`LiveCmd::Stop`] can end its turn.
    pub can_stop: bool,
}

/// The end of a wish, in the agent's own words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveNews {
    /// Grows with every answer.
    pub id: u64,
    /// Whose words these are, for [`LiveCmd::Answer`].
    pub thread: String,
    pub client: String,
    pub text: String,
    /// What it was asked for.
    pub wish: String,
    /// `text` asks the person something.
    pub asks: bool,
    /// What came of a permission it needed, to be read before the question in `text`.
    pub answered: Option<String>,
    /// Something it made waits for this permission. Until there is an answer, that matters
    /// more than `text`.
    pub needs: Option<LiveNeed>,
    /// `text` is the reason why it could not finish.
    pub failed: bool,
    /// The person stopped it before it got to `wish`.
    pub stopped: bool,
    /// Whatever it says, the window is as it was before the wish.
    pub unchanged: bool,
    /// The modules it changed for this wish, by plugin name, the latest first.
    pub modules: Vec<String>,
}

/// What an agent needs the person's permission for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveNeed {
    /// The plugin name of what waits, for [`LiveCmd::Review`].
    pub module: String,
    /// The question, as one sentence.
    pub question: String,
}

/// One change in the timeline.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveChangeView {
    /// Grows with every change.
    pub id: u64,
    /// The plugin name of the module (`live_timer`), empty for a style change, or
    /// [`LIVE_KEYS`] and the session for a change of keys.
    pub module: String,
    pub client: String,
    /// One line, such as `Bigger timer digits`.
    pub note: String,
    pub generation: u64,
    pub state: LiveChangeState,
    /// The person wrote it.
    pub yours: bool,
}

impl LiveChangeView {
    /// It bound keys.
    #[must_use]
    pub fn is_keys(&self) -> bool {
        self.module.starts_with(LIVE_KEYS)
    }

    /// The plugin name of the module it changed.
    #[must_use]
    pub fn of_module(&self) -> Option<&str> {
        (!self.module.is_empty() && !self.is_keys()).then_some(&*self.module)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LiveChangeState {
    #[default]
    Applied,
    /// Waits in the capability prompt.
    Waiting,
    /// Zeile took it back because it kept failing, with the reason.
    RolledBack(String),
}

/// A client asking to be let in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveGrantPrompt {
    /// Answers carry it back, so a late one can never let someone else in.
    pub id: u64,
    pub client: String,
    /// The code the client shows on its side too.
    pub code: String,
    /// Plugin names of modules it takes over from a client with the same name that left.
    pub continues: Vec<String>,
    /// Everything the person allowed those modules before, in words that follow “may”, each
    /// with the plugin names of the modules it counts for, or with the keys.
    pub keeps: Vec<(String, Vec<String>)>,
}

/// Something that has to wait for the person's permission.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LivePermission {
    /// The plugin name of what waits, for [`LiveCmd::Review`].
    pub module: String,
    /// Who made it. Empty when the person did.
    pub client: String,
}

/// An expression evaluated from the Ask field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveEvalView {
    /// The expression as [`LiveCmd::Eval`] sent it.
    pub expression: String,
    /// `None` while it runs.
    pub result: Option<Result<String, String>>,
}

/// Something that just changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePulse {
    /// Grows with every pulse.
    pub id: u64,
    pub target: LivePulseTarget,
    /// Who changed it.
    pub client: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LivePulseTarget {
    /// Every part of the window a module draws, by plugin name.
    Module(String),
    /// A replaceable surface: `status_line`, `toolbar`, `tabs`, `breadcrumb`.
    Surface(String),
    /// A change to appearance or layout.
    Window,
}

/// Asks where things are painted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveLayoutRequest {
    /// Answered once. Take a new id to ask again.
    pub id: u64,
    /// Plugin names. Empty asks for the window's own regions.
    pub modules: Vec<String>,
}

/// Painted rectangles of one module, or of the window's regions when `module` is empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LiveModuleLayout {
    pub module: String,
    pub rects: Vec<LiveRect>,
    /// Width and height of its panel, while that is on screen.
    pub size: Option<[f32; 2]>,
    /// Width and height of the window.
    pub window: [f32; 2],
}

/// What the person changes in the style inspector. Each rule is everything they set for its
/// part and state, and takes the place of what they set there before. [`Self::apply`] says
/// what that makes of their sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StyleEdit {
    /// Show it without making it a change. `None` takes the preview back.
    Preview(Option<StyleRule>),
    /// Make it one change in the timeline. A rule without properties takes theirs away.
    Set(StyleRule),
    /// The same two for a named colour. An empty value takes theirs away.
    PreviewToken {
        name: String,
        value: String,
    },
    SetToken {
        name: String,
        value: String,
    },
}

impl StyleEdit {
    /// The person's own `sheet` with this edit in it.
    #[must_use]
    pub fn apply(&self, sheet: &StyleSheet) -> StyleSheet {
        let mut next = sheet.clone();
        match self {
            Self::Preview(None) => {}
            Self::Preview(Some(rule)) | Self::Set(rule) => {
                next.rules
                    .retain(|r| r.part != rule.part || r.state != rule.state);
                if !rule.is_empty() {
                    next.rules.push(rule.clone());
                }
            }
            Self::PreviewToken { .. } | Self::SetToken { .. } => next.patch(&self.patch()),
        }
        next
    }

    /// What the edit is about, as a sheet that only holds that.
    #[must_use]
    pub fn patch(&self) -> StyleSheet {
        let mut patch = StyleSheet::default();
        match self {
            Self::Preview(rule) => patch.rules.extend(rule.clone()),
            Self::Set(rule) => patch.rules.push(rule.clone()),
            Self::PreviewToken { name, value } | Self::SetToken { name, value } => {
                patch.tokens.insert(name.clone(), value.clone());
            }
        }
        patch
    }

    /// Whether it is a change, and not something to look at for a moment.
    #[must_use]
    pub const fn commits(&self) -> bool {
        matches!(self, Self::Set(_) | Self::SetToken { .. })
    }
}

/// What the person does with live sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveCmd {
    /// Hand this wish to the agent.
    Ask(String),
    /// Hand this one to the agent that [`LiveUi::news`] came from, and to nobody else.
    Answer {
        thread: String,
        text: String,
    },
    /// Choose the agent for the next [`Self::Ask`], by the id of a [`LiveAgent`].
    AskOf {
        provider: String,
    },
    /// Look again for agents on this computer: there was none to ask.
    FindAgents,
    /// Stop the agent of a session. What it changed so far stays.
    Stop {
        session: String,
    },
    /// The person has read [`LiveUi::news`] with this id.
    DismissNews {
        id: u64,
    },
    /// Evaluate a Morrow expression, without the leading `=`, and report it in
    /// [`LiveUi::eval`].
    Eval(String),
    /// Open the code of a module in a tab.
    Edit {
        module: String,
    },
    /// Undo the latest change, or every change after `to`.
    Undo {
        to: Option<u64>,
    },
    /// Stop and hide every live module and style. Also `Ctrl+Alt+Escape`.
    Pause,
    Resume,
    /// The person restyles a part themselves. Also works where live sessions are not on offer.
    Style(Box<StyleEdit>),
    /// Take values out of the `style` of `config.mr`, as [`StyleSheet::patch`] reads it: an
    /// empty colour, a rule without properties, or the properties a rule clears.
    Unset(Box<StyleSheet>),
    /// Show the question about this module now.
    Review {
        module: String,
    },
    /// Give the open question the keyboard: the person pressed F6.
    EnterPrompt,
    /// Take the open question down without an answer: the person types on, or wants to
    /// decide later. It waits in [`LiveUi::permission`].
    PutAside,
    /// Keep one module, or all of them, by installing it the usual way. An empty name
    /// keeps the live look instead, by writing it to `config.mr`. [`LIVE_KEYS`] does the
    /// same with the keys, of one session when its name follows.
    Keep {
        module: Option<String>,
    },
    /// End one session, or all of them, and take down what was not kept.
    End {
        session: Option<String>,
    },
    /// Let the client of grant prompt `id` in.
    Grant {
        id: u64,
        scope: LiveScope,
    },
    Deny {
        id: u64,
    },
}
