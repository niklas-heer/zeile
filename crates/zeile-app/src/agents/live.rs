//! Agents that change the running editor: the person's grant per thread, and the Ask
//! field that hands an agent a wish without leaving the document.
//!
//! A grant lives in memory only and ends when the person switches it off, settles or
//! deletes the thread, or quits. Every turn gets a fresh token, which ends with the turn.

use std::collections::BTreeSet;

use super::*;
use zeile_protocol::live::LiveScope;
use zeile_services::{LiveLink, live_agent_support};
use zeile_ui_rune::{LiveAgent, LiveNews};

/// What an agent gets to read before a wish from the Ask field, which rarely says that it
/// is about the editor.
const ASK_NOTE: &str = "The person typed this into the Ask field of Zeile, the text editor \
in front of them. They want the running Zeile window changed, so use the tools of the \
`zeile` MCP server and show a small first version soon. To change a module from an earlier \
turn, send the generation you last saw as `base`. `zeile_status` also lists what another agent \
made before you: it is yours now, so read it with `zeile_source` and change it. Leave the files of this project alone \
unless they ask you to change them. When you are done, start your last message with one short \
sentence that says what is new and where it is, in words for someone who does not read code. \
If something does not work or nothing changed, say so in the second one. Zeile shows them only \
the first two or three short sentences.";

/// Most characters of an agent's answer that the window shows.
const ANSWER_CHARS: usize = 240;
/// Its first sentence can take all of that. More of them come with it up to this many.
const SHORT_CHARS: usize = 160;

#[derive(Default)]
pub(super) struct Live {
    threads: BTreeMap<String, Grant>,
    /// Threads with a running turn that got the window, whatever it may do by now.
    at_work: BTreeSet<String>,
    /// For the thread the current draft will start.
    draft: Option<LiveScope>,
    pub(super) menu: bool,
    /// Threads whose running turn answers the Ask field.
    asked: BTreeMap<String, Asked>,
    /// What the status line said about the last wish, and the thread that got it.
    told: Option<(String, String)>,
    /// The provider the person chose for the next wish, in the Ask field or as a new default.
    next: Option<String>,
}

/// A turn that answers the Ask field.
struct Asked {
    /// [`Controller::live_mark`] when it started.
    mark: u64,
    /// How much of its text came before its last step. The rest is the answer.
    before: usize,
}

struct Grant {
    scope: LiveScope,
    /// What the running turn was started with.
    connected: Option<LiveScope>,
}

impl Live {
    pub(super) fn scope(&self, thread: &str) -> Option<LiveScope> {
        self.threads.get(thread).map(|grant| grant.scope)
    }

    /// The next turn of `thread` answers the Ask field. `mark` is the current
    /// [`Controller::live_mark`].
    pub(super) fn ask(&mut self, thread: &str, mark: u64) {
        let asked = Asked { mark, before: 0 };
        self.asked.insert(thread.to_owned(), asked);
    }

    /// `thread` is gone, and whatever its turn had to say.
    pub(super) fn drop_wish(&mut self, thread: &str) {
        self.asked.remove(thread);
    }

    /// `thread` took another step after `said` bytes of text.
    pub(super) fn worked(&mut self, thread: &str, said: usize) {
        if let Some(asked) = self.asked.get_mut(thread) {
            asked.before = said;
        }
    }

    /// A draft for something else starts without a grant.
    pub(super) fn drop_draft(&mut self) {
        self.draft = None;
        self.menu = false;
    }

    /// The draft became `thread`.
    pub(super) fn adopt_draft(&mut self, thread: &str) {
        if let Some(scope) = self.draft.take() {
            self.allow(thread, scope);
        }
    }

    fn allow(&mut self, thread: &str, scope: LiveScope) {
        self.threads
            .entry(thread.to_owned())
            .and_modify(|grant| grant.scope = scope)
            .or_insert(Grant {
                scope,
                connected: None,
            });
    }
}

impl AgentStudio {
    pub(super) fn live_view(&self) -> AgentLive {
        let grant = self.live.threads.get(&self.active);
        let running = self.thread(&self.active).is_some_and(busy);
        AgentLive {
            scope: if self.active.is_empty() {
                self.live.draft
            } else {
                grant.map(|grant| grant.scope)
            },
            unavailable: live_agent_support(&self.composer.provider_id)
                .err()
                .unwrap_or_default()
                .to_owned(),
            next_turn: running && grant.is_some_and(|grant| grant.connected != Some(grant.scope)),
            menu: self.live.menu,
        }
    }

    fn agent_name(&self, provider: &str) -> String {
        self.provider(provider)
            .map_or_else(|| provider_short(provider), |p| p.name.clone())
    }

    /// The live thread of the project in `root` that is open, or else the one used last.
    fn live_thread(&self, root: &Path) -> Option<&AgentThread> {
        // Asked again with every key, and few threads are live among many.
        let any = !self.live.threads.is_empty();
        let threads = any.then_some(&self.threads).into_iter().flatten();
        threads
            .filter(|t| self.is_live(t, root))
            .max_by_key(|t| (t.id == self.active, t.updated_ms))
    }

    /// Whose agent gets the next wish: the one the person chose for it, the one they asked
    /// last, or their default.
    fn ask_provider(&self, root: &Path) -> Option<&str> {
        let ready = |id: &str| self.providers.iter().any(|p| p.available && p.id == id);
        let chosen = self.live.next.as_deref().filter(|id| ready(id));
        let live = || Some(self.live_thread(root)?.provider_id.as_str());
        let default = || Some(&*self.prefs.preferred_provider).filter(|id| ready(id));
        let any = || self.live_providers().next().map(|p| p.id.as_str());
        chosen.or_else(live).or_else(default).or_else(any)
    }

    /// The installed ones that can change the window.
    fn live_providers(&self) -> impl Iterator<Item = &ProviderStatus> {
        let all = self.providers.iter();
        all.filter(|p| p.available && live_agent_support(&p.id).is_ok())
    }

    /// Who gets a wish from the Ask field: the live thread, or a new one of
    /// [`Self::ask_provider`].
    fn ask_target(&self, root: &Path) -> Result<AskTarget<'_>, String> {
        let id = self
            .ask_provider(root)
            .ok_or("Install Claude Code, Codex or Pi, and Zeile can ask it for changes")?;
        let live = self.live_thread(root);
        if let Some(t) = live.filter(|t| t.provider_id == id) {
            self.has_room(t)?;
            return Ok(AskTarget::Thread(t));
        }
        // Someone else's agent must not get the wish instead, so this is not a fallback.
        live_agent_support(id)
            .map_err(|why| format!("{why}. Choose Claude Code, Codex or Pi in Agent Studio"))?;
        let at_work = |t: &&AgentThread| busy(t) && self.live.at_work.contains(&t.id);
        if let Some(t) = live.filter(at_work) {
            return Err(format!(
                "{} still works on this window. Stop it or let it finish, and {} can go on",
                self.agent_name(&t.provider_id),
                self.agent_name(id)
            ));
        }
        let provider = self.provider(id).ok_or("That agent is gone")?;
        Ok(AskTarget::New {
            provider,
            after: live,
        })
    }

    /// The person made `provider` their default, so it gets the next wish too.
    pub(super) fn ask_next(&mut self, provider: &str) {
        let able = live_agent_support(provider).is_ok();
        self.live.next = able.then(|| provider.to_owned());
    }

    /// Whether the agent of `t` may change a window on the project in `root`.
    fn is_live(&self, t: &AgentThread, root: &Path) -> bool {
        self.live.threads.contains_key(&t.id) && !t.settled && t.project_path == root
    }

    /// Whether `t` takes a wish, now or after its turn.
    fn has_room(&self, t: &AgentThread) -> Result<(), String> {
        let waits = self.queued.get(&t.id).is_some_and(|q| !q.ask || q.paused);
        if busy(t) && waits && !self.can_steer(t) {
            return Err(QUEUE_FULL.into());
        }
        Ok(())
    }

    /// Whether the running turn of `t` takes a wish at once.
    fn can_steer(&self, t: &AgentThread) -> bool {
        t.provider_id == "pi"
            && t.status == ThreadStatus::Working
            && !self.steering.contains_key(&t.id)
            && self
                .live
                .threads
                .get(&t.id)
                .is_some_and(|grant| grant.connected.is_some())
    }
}

enum AskTarget<'a> {
    Thread(&'a AgentThread),
    /// A new thread of `provider`, which goes on with what thread `after` made.
    New {
        provider: &'a ProviderStatus,
        after: Option<&'a AgentThread>,
    },
}

const QUEUE_FULL: &str =
    "One message already waits for this agent. Try again after its current turn";

fn busy(t: &AgentThread) -> bool {
    matches!(
        t.status,
        ThreadStatus::Working | ThreadStatus::WaitingApproval
    )
}

fn checked(wish: &str) -> Result<&str, String> {
    let wish = wish.trim();
    if wish.is_empty() {
        return Err("Write what should change".into());
    }
    Ok(wish)
}

pub(super) fn with_ask_note(wish: &str) -> String {
    format!("{ASK_NOTE}\n\n{wish}")
}

impl Controller {
    /// The person moved the Live switch.
    pub(super) fn set_agent_live(&mut self, scope: Option<LiveScope>) {
        let id = self.agents.active.clone();
        let Some(scope) = scope else {
            self.agents.live.draft = None;
            self.end_agent_live(&id);
            return;
        };
        if let Err(why) = live_agent_support(&self.agents.composer.provider_id) {
            self.agents.notice = format!("{why}.");
            return;
        }
        if self.agents.thread(&id).is_none() {
            self.agents.live.draft = Some(scope);
            return;
        }
        self.agents.live.allow(&id, scope);
        // Allowing less counts at once. Allowing more waits for the next turn's token.
        let connected = self.agents.live.threads.get(&id).and_then(|g| g.connected);
        if scope == LiveScope::Interface && connected != Some(LiveScope::Interface) {
            self.cut_off_agent(&id);
        }
        self.narrow_live_thread(&id, scope);
    }

    /// The turn of thread `id` is over or the person stopped it, so it can no longer reach
    /// the window. The grant stays for the next turn, and so does what the agent made.
    ///
    /// A turn's last event cannot come after the next one started: the hub refuses a new
    /// turn until that event was taken from it.
    pub(super) fn disconnect_agent(&mut self, id: &str) {
        self.agents.live.at_work.remove(id);
        self.cut_off_agent(id);
    }

    /// The running turn of thread `id` can no longer reach the window, and works on.
    fn cut_off_agent(&mut self, id: &str) {
        if let Some(grant) = self.agents.live.threads.get_mut(id) {
            grant.connected = None;
        }
        self.revoke_live_link(id);
    }

    /// The services that ran the agents are gone, and the last events of their turns too.
    pub(crate) fn end_agent_turns(&mut self) {
        if !self.agents_live() {
            return;
        }
        let running: Vec<_> = self
            .agents
            .threads
            .iter()
            .filter(|t| busy(t))
            .map(|t| t.id.clone())
            .collect();
        for id in running {
            let why = "Stopped because you opened another project";
            self.apply_agent_event(&id, AgentStreamEvent::Failed(why.into()));
        }
    }

    /// The person pressed End, so nothing of what they asked thread `id` for in this window
    /// matters any more.
    pub(crate) fn end_agent_work(&mut self, id: &str) {
        self.agents.live.drop_wish(id);
        if self.agents.queued.get(id).is_some_and(|q| q.ask) {
            self.agents.queued.remove(id);
        }
        // A turn that never got the window works on something else.
        if self.agents.live.at_work.contains(id) {
            self.stop_agent_thread(id);
        }
        self.end_agent_live(id);
    }

    /// Ends the grant of thread `id`, also for a turn that is running.
    pub(crate) fn end_agent_live(&mut self, id: &str) {
        if self.agents.live.threads.remove(id).is_some() {
            self.revoke_live_link(id);
        }
    }

    /// Ends the work and the grant of every thread, also of those whose agent never reached the window.
    pub(crate) fn end_all_agent_live(&mut self) {
        self.agents.live.draft = None;
        let live = &self.agents.live;
        let ids: BTreeSet<_> = live.threads.keys().chain(&live.at_work).cloned().collect();
        for id in ids {
            self.end_agent_work(&id);
        }
        self.agents_changed();
    }

    /// What the next turn of `id` needs to reach the window, `None` without a grant.
    pub(super) fn connect_agent(&mut self, id: &str) -> Result<Option<LiveLink>, String> {
        let Some(scope) = self.agents.live.scope(id) else {
            return Ok(None);
        };
        let link = if self.agents_live() {
            let link = self.live_link(id, scope).ok_or(
                "Zeile could not open the connection this agent needs to change the window. \
                 Turn Live off to send this message without it.",
            )?;
            let provider = self.agents.thread(id).map(|t| t.provider_id.clone());
            let name = self.agents.agent_name(&provider.unwrap_or_default());
            self.name_live_agent(id, name);
            Some(link)
        } else {
            None
        };
        if let Some(grant) = self.agents.live.threads.get_mut(id) {
            grant.connected = Some(scope);
        }
        self.agents.live.at_work.insert(id.to_owned());
        Ok(link)
    }

    /// The name of the agent [`Self::ask_live_agent`] would hand the next wish to, or why it
    /// would refuse.
    pub(crate) fn live_ask_target(&self) -> Result<String, String> {
        let provider = match self.agents.ask_target(&self.root)? {
            AskTarget::Thread(t) => &t.provider_id,
            AskTarget::New { provider, .. } => &provider.id,
        };
        Ok(self.agents.agent_name(provider))
    }

    /// The agents the person can choose from for the next wish.
    pub(crate) fn live_ask_agents(&self) -> Vec<LiveAgent> {
        let next = self.agents.ask_provider(&self.root);
        let able = self.agents.live_providers();
        able.map(|p| LiveAgent {
            id: p.id.clone(),
            name: p.name.clone(),
            next: next == Some(&*p.id),
        })
        .collect()
    }

    /// The person chose who gets the next wish.
    pub(crate) fn choose_live_agent(&mut self, provider: &str) {
        if self.agents.live_providers().any(|p| p.id == provider) {
            self.agents.ask_next(provider);
        }
    }

    /// The person pressed Stop in the bar. A wish that waited behind this turn goes too: out
    /// of sight it would only be in the way. The card offers it again.
    pub(crate) fn stop_live_agent(&mut self, id: &str) {
        let waits = self.agents.queued.get(id).is_some_and(|q| q.ask);
        let dropped = waits.then(|| self.agents.queued.remove(id)).flatten();
        let provider = self.agents.thread(id).map(|t| t.provider_id.clone());
        let name = self.agents.agent_name(&provider.unwrap_or_default());
        self.stop_agent_thread(id);
        self.status(
            Severity::Info,
            format!("Stopped {name}. What it changed so far stays."),
        );
        if let Some(dropped) = dropped {
            let first = dropped.text.lines().next().unwrap_or_default();
            let news = LiveNews {
                client: name,
                text: format!("It did not get to “{}”.", cut(first, ANSWER_CHARS / 2)),
                wish: dropped.text,
                stopped: true,
                ..LiveNews::default()
            };
            let mark = self.live_mark();
            self.show_live_news(id, mark, news);
        }
        self.agents_changed();
    }

    /// Hands a wish from the Ask field to the live agent, or to a new thread with the
    /// person's default provider. Never opens the Studio, moves focus or touches a draft.
    pub(crate) fn ask_live_agent(&mut self, text: &str) -> Result<(), String> {
        let wish = checked(text)?;
        match self.agents.ask_target(&self.root)? {
            AskTarget::Thread(t) => {
                let id = t.id.clone();
                self.ask_agent_of(&id, wish)?;
            }
            AskTarget::New { provider, after } => {
                let (provider, after) = (provider.clone(), after.cloned());
                self.ask_new_agent(wish, &provider, after.as_ref());
            }
        }
        self.agents.live.next = None;
        Ok(())
    }

    /// Hands a wish to the agent of thread `id` and to no other: it answers what that one
    /// said.
    pub(crate) fn answer_live_agent(&mut self, id: &str, text: &str) -> Result<(), String> {
        let wish = checked(text)?;
        let t = self.agents.thread(id);
        let Some(t) = t.filter(|t| self.agents.is_live(t, &self.root)) else {
            return Err(
                "That agent can no longer change this window. Your text is still in the Ask \
                 field, and another agent can get it."
                    .into(),
            );
        };
        self.agents.has_room(t)?;
        self.ask_agent_of(id, wish)
    }

    /// Whether [`Self::answer_live_agent`] can still reach the agent of thread `id`.
    pub(crate) fn can_answer(&self, id: &str) -> bool {
        let t = self.agents.thread(id);
        t.is_some_and(|t| self.agents.is_live(t, &self.root))
    }

    fn ask_agent_of(&mut self, id: &str, wish: &str) -> Result<(), String> {
        let t = self.agents.thread(id).ok_or("The live thread is gone")?;
        let name = self.agents.agent_name(&t.provider_id);
        let told = if busy(t) {
            self.ask_busy_agent(id, wish, &name)?
        } else {
            self.start_asked_turn(id, wish);
            format!("Asked {name}")
        };
        self.tell_asked(id, told);
        self.agents_changed();
        Ok(())
    }

    /// Says what became of a wish until something newer is there to say.
    fn tell_asked(&mut self, id: &str, told: String) {
        self.agents.live.told = Some((id.to_owned(), told.clone()));
        self.status(Severity::Info, told);
    }

    /// A turn of thread `id` ended, so what the status line said about a wish for it is old.
    pub(super) fn forget_asked(&mut self, id: &str) {
        let live = &mut self.agents.live;
        let Some((_, told)) = live.told.take_if(|(thread, _)| thread == id) else {
            return;
        };
        if self.ws.status().is_some_and(|s| s.text == told) {
            self.ws.clear_status();
            self.bump();
        }
    }

    fn start_asked_turn(&mut self, id: &str, wish: &str) {
        let mark = self.live_mark();
        self.agents.live.ask(id, mark);
        self.start_turn(id.to_owned(), wish.to_owned(), Vec::new(), true);
    }

    fn ask_new_agent(
        &mut self,
        wish: &str,
        provider: &ProviderStatus,
        after: Option<&AgentThread>,
    ) {
        let goes_on = after.map(|t| {
            let last = self.agents.agent_name(&t.provider_id);
            format!(
                " It goes on with what {last} made here. {last} can no longer change this window. \
                 What you allowed the panels of {last} beyond the window needs your yes again."
            )
        });
        let goes_on = goes_on.unwrap_or_default();
        let (name, model) = (provider.name.clone(), self.agents.preferred_model(provider));
        let id = self.agents.next_id();
        let now = now_ms();
        // Not `insert`: that would select the thread and swap the composer under a draft.
        self.agents.threads.insert(
            0,
            AgentThread {
                id: id.clone(),
                project_name: self
                    .root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                project_path: self.root.clone(),
                title: wish
                    .lines()
                    .next()
                    .unwrap_or(wish)
                    .chars()
                    .take(TITLE_CHARS)
                    .collect(),
                provider_id: provider.id.clone(),
                model,
                created_ms: now,
                updated_ms: now,
                turns: vec![AgentTurn {
                    id: format!("{id}-s0"),
                    role: "system".into(),
                    text: format!(
                        "You asked from the Ask field, so Live is on for this thread: {name} may \
                         change this window.{goes_on} Your text stays as it is, and edits to your project \
                         still need the usual permission. Zeile tells the agent that the wish is \
                         about the window. Live ends when you turn it off below, settle the \
                         thread or quit."
                    ),
                    ts_ms: now,
                    ..AgentTurn::default()
                }],
                ..AgentThread::default()
            },
        );
        self.agents.live.allow(&id, LiveScope::Interface);
        if let Some(after) = after {
            self.end_agent_live(&after.id);
            self.hand_over_live(&after.id, &id);
        }
        self.start_asked_turn(&id, wish);
        self.tell_asked(&id, format!("Asked {name}"));
        self.agents_changed();
    }

    /// Steers a running Pi turn, else queues the wish behind the turn.
    fn ask_busy_agent(&mut self, id: &str, wish: &str, name: &str) -> Result<String, String> {
        let Some(t) = self.agents.thread(id) else {
            return Err("The live thread is gone".into());
        };
        if self.agents.can_steer(t) && self.hub.steer_agent_turn(id, with_ask_note(wish)) {
            self.forgive_live(id);
            self.agents.steering.insert(id.to_owned(), wish.to_owned());
            return Ok(format!("Told {name}"));
        }
        let later = format!("{name} gets this after its current turn");
        match self.agents.queued.get_mut(id) {
            // Several quick wishes belong together. A message for the project does not.
            Some(q) if q.ask && !q.paused => {
                q.text.push_str("\n\n");
                q.text.push_str(wish);
            }
            Some(_) => return Err(QUEUE_FULL.into()),
            None => {
                let next = self
                    .agents
                    .follow_up(id, wish.to_owned(), Vec::new(), true)
                    .ok_or("The live thread is gone")?;
                self.agents.queued.insert(id.to_owned(), next);
            }
        }
        Ok(later)
    }

    /// A turn that answered the Ask field is over. The person is looking at the document,
    /// so what the agent has to say comes to them.
    pub(super) fn report_asked_turn(&mut self, id: &str, stopped: bool) {
        let Some(asked) = self.agents.live.asked.remove(id) else {
            return;
        };
        if stopped || (self.agents.open && self.agents.active == id) {
            return;
        }
        let Some(t) = self.agents.thread(id) else {
            return;
        };
        let Some(turn) = t.turns.last().filter(|turn| turn.role == "assistant") else {
            return;
        };
        let failed = turn.error.is_some();
        let (text, asks) = match &turn.error {
            Some(error) => (error.clone(), false),
            None => {
                let answer = turn.text.get(asked.before..).unwrap_or_default();
                // Some agents say everything before their last step.
                let whole = answer.trim().is_empty();
                first_words(if whole { &turn.text } else { answer }, whole)
            }
        };
        let wish = t.turns.iter().rfind(|turn| turn.role == "user");
        let news = LiveNews {
            client: self.agents.agent_name(&t.provider_id),
            wish: wish.map(|turn| turn.text.clone()).unwrap_or_default(),
            text,
            asks,
            failed,
            ..LiveNews::default()
        };
        self.show_live_news(id, asked.mark, news);
    }
}

/// What a person needs to read of `answer`, as plain text: its first three sentences that say
/// something, if they are short, and what it asks them. `true` when it asks. With `last`, it
/// starts at the last paragraph.
fn first_words(answer: &str, last: bool) -> (String, bool) {
    let paragraphs = paragraphs(answer);
    let skip = if last {
        paragraphs.len().saturating_sub(1)
    } else {
        0
    };
    let asks = |s: &String| s.ends_with('?');
    // Choices or a closing line can follow a question.
    let mut end = paragraphs.iter().rev().map(|p| sentences(p));
    let question = end
        .next()
        .and_then(|last| last.into_iter().rfind(asks))
        .or_else(|| end.next()?.pop().filter(asks));
    let mut all = paragraphs[skip..].iter().flat_map(|p| sentences(p));
    // “Done.” says nothing yet.
    let says = |s: &String| s.split_whitespace().count() > 2 && !asks(s);
    let mut telling = all.clone().filter(says);
    let first = telling.next();
    let more = telling.take(if question.is_some() { 1 } else { 2 });
    let first = first.or_else(|| question.clone()).or_else(|| all.next());
    let mut text = first.unwrap_or_default();
    let asks = question.is_some();
    let question = question.filter(|q| *q != text);
    let max = question.as_ref().map_or(SHORT_CHARS, |_| ANSWER_CHARS / 2);
    for (i, more) in more.enumerate() {
        let room = max.saturating_sub(text.chars().count() + 1);
        let fits = more.chars().count() <= room;
        if fits || i == 0 && room > 20 {
            text = format!("{text} {}", cut(&more, room));
        }
        if !fits {
            break;
        }
    }
    if let Some(question) = question {
        text = format!("{} {question}", cut(&text, max));
    }
    (cut(text.trim(), ANSWER_CHARS), asks)
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(max - 1).collect();
    if let Some((words, _)) = short.rsplit_once(' ') {
        short.truncate(words.len());
    }
    short.push('…');
    short
}

/// The paragraphs of a Markdown text on one line each, without code blocks. One that ends
/// with a colon goes on in the next.
fn paragraphs(answer: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut code = false;
    for line in answer.lines().map(str::trim) {
        let fence = line.starts_with("```");
        code ^= fence;
        let last = out.last_mut().expect("starts with one");
        if (line.is_empty() || line.starts_with('#')) && !last.ends_with(':') {
            out.push(String::new());
        }
        if !code && !fence && !line.is_empty() {
            let last = out.last_mut().expect("starts with one");
            if !last.is_empty() {
                last.push(' ');
            }
            last.push_str(&without_marks(line));
            if line.starts_with('#') {
                out.push(String::new());
            }
        }
    }
    out.retain(|p| !p.is_empty());
    out
}

fn sentences(paragraph: &str) -> Vec<String> {
    let mut found = vec![String::new()];
    let mut words = paragraph.split_whitespace().peekable();
    while let Some(word) = words.next() {
        let sentence = found.last_mut().expect("starts with one");
        if !sentence.is_empty() {
            sentence.push(' ');
        }
        sentence.push_str(word);
        let ends = word
            .trim_end_matches([')', '"', '”', '’'])
            .ends_with(['.', '!', '?']);
        // “e.g. this” goes on.
        let goes_on = words
            .peek()
            .is_some_and(|next| next.starts_with(char::is_lowercase));
        if ends && !goes_on {
            found.push(String::new());
        }
    }
    found.retain(|s| !s.is_empty());
    found
}

/// A line of Markdown without the marks that mean nothing in plain text.
fn without_marks(line: &str) -> String {
    let line = line.trim_start_matches(['#', '>', ' ']);
    let line = ["- ", "* ", "+ "]
        .iter()
        .find_map(|mark| line.strip_prefix(mark))
        .unwrap_or(line)
        .replace(['`', '*'], "");
    // `[text](target)` keeps its text.
    let mut out = String::new();
    let mut rest = line.as_str();
    while let Some((before, link)) = rest.split_once('[') {
        out.push_str(before);
        rest = link;
        if let Some((text, target)) = link.split_once("](")
            && let Some((_, after)) = target.split_once(')')
            && !text.contains('[')
        {
            out.push_str(text);
            rest = after;
        } else {
            out.push('[');
        }
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;
    use AgentStudioCmd::*;
    #[cfg(unix)]
    use zeile_core::{KeyInput, LogicalKey};
    #[cfg(unix)]
    use zeile_protocol::live::{
        LIVE_PROTOCOL, LiveAnswer, LiveError, LiveErrorCode, LiveHealth, LivePlace, LiveRequest,
    };
    #[cfg(unix)]
    use zeile_services::live::{LiveClient, LiveClientError};
    #[cfg(unix)]
    use zeile_ui_rune::{EditorHost as _, LiveCmd};

    fn studio(name: &str) -> (PathBuf, Controller) {
        let dir = crate::test_dir(name);
        let mut c = Controller::new(crate::controller::ControllerOptions::isolated(&dir));
        c.agents.set_providers(crate::scenes::demo_providers());
        (dir, c)
    }

    fn view(c: &Controller) -> AgentLive {
        c.agents.view.as_ref().unwrap().live.clone()
    }

    fn done(c: &mut Controller, id: &str, text: &str) {
        c.on_agent_stream(id, AgentStreamEvent::Delta(text.into()));
        c.on_agent_stream(id, AgentStreamEvent::Completed { duration_ms: 5 });
    }

    #[test]
    fn a_grant_belongs_to_one_thread_and_ends_with_it() {
        let (dir, mut c) = studio("live-grant");
        c.open_agent_studio();
        assert_eq!(view(&c).scope, None, "off by default");
        c.agent_command(SetLive(Some(LiveScope::Interface)));
        assert_eq!(view(&c).scope, Some(LiveScope::Interface));
        // A draft for something else starts without it.
        c.agent_command(NewThread);
        assert_eq!(view(&c).scope, None);
        c.agent_command(SetLive(Some(LiveScope::Edit)));
        c.agent_command(ComposerEdit("Restyle the tabs".into()));
        c.agent_command(SendPrompt);
        let id = c.agents.active.clone();
        assert_eq!(c.agents.live.scope(&id), Some(LiveScope::Edit));
        assert!(!view(&c).next_turn, "the first turn has it already");
        c.agent_command(NewThread);
        assert_eq!(view(&c).scope, None);
        c.agent_command(SelectThread(id.clone()));
        done(&mut c, &id, "Done");
        // Switched on later, it waits for a turn that can have the token.
        c.agent_command(SetLive(None));
        assert_eq!(view(&c).scope, None);
        c.agent_command(ComposerEdit("More".into()));
        c.agent_command(SendPrompt);
        c.agent_command(SetLive(Some(LiveScope::Interface)));
        assert!(view(&c).next_turn);
        done(&mut c, &id, "Done");
        c.agent_command(Settle(id.clone()));
        assert_eq!(c.agents.live.scope(&id), None);
        c.agent_command(Settle(id.clone()));
        assert_eq!(view(&c).scope, None, "reopening does not grant it again");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ending_every_session_also_ends_grants_not_used_yet() {
        let (dir, mut c) = studio("live-end-all");
        c.start_live(&dir).unwrap();
        c.open_agent_studio();
        c.agent_command(SetLive(Some(LiveScope::Edit)));
        c.agent_command(ComposerEdit("Restyle the tabs".into()));
        c.agent_command(SendPrompt);
        let id = c.agents.active.clone();
        c.agent_command(NewThread);
        c.agent_command(SetLive(Some(LiveScope::Interface)));
        c.command(zeile_ui_rune::UiCommand::Live(
            zeile_ui_rune::LiveCmd::End { session: None },
        ));
        assert_eq!(c.agents.live.scope(&id), None);
        assert_eq!(view(&c).scope, None, "the draft's too");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    const EMPTY: &str = "import editor
pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView() }
";

    /// Real turns of a stand-in for Claude Code, which connects when a test does.
    #[cfg(unix)]
    struct Turns {
        dir: PathBuf,
        c: Controller,
        id: String,
        n: usize,
    }

    #[cfg(unix)]
    impl Turns {
        /// Each turn says where its key is and ends the way a file tells it to.
        const AGENT: &'static str = r#"#!/bin/sh
n=$(( $(cat turn 2>/dev/null || echo 0) + 1 ))
echo $n > turn
for arg do case "$arg" in */mcp.json) cat "$arg" > new; mv new config-$n ;; esac; done
while [ ! -s end-$n ]; do sleep 0.01; done
printf '%s\n' '{"type":"result","subtype":"success","duration_ms":3}'
exit "$(cat end-$n)"
"#;

        fn new(name: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let (dir, mut c) = studio(name);
            let agent = dir.join("agent");
            std::fs::write(&agent, Self::AGENT).unwrap();
            std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o700)).unwrap();
            c.start_live(&dir).unwrap();
            c.open_agent_studio();
            c.agents.prefs.paths.insert("claude".into(), agent);
            c.agents.composer.provider_id = "claude".into();
            c.agent_command(SetLive(Some(LiveScope::Edit)));
            c.opts.system = true;
            let mut turns = Self {
                dir,
                c,
                id: String::new(),
                n: 0,
            };
            turns.send("One");
            turns.id = turns.c.agents.active.clone();
            turns
        }

        fn send(&mut self, text: &str) {
            self.c.agent_command(ComposerEdit(text.into()));
            self.c.agent_command(SendPrompt);
        }

        fn until<T>(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> Option<T>) -> T {
            let begun = std::time::Instant::now();
            loop {
                self.c.poll(0.0);
                if let Some(found) = done(self) {
                    return found;
                }
                assert!(begun.elapsed().as_secs() < 20, "waiting for {what}");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }

        /// The token of the next turn, once its agent runs.
        fn token(&mut self) -> String {
            self.n += 1;
            let config = self.dir.join(format!("config-{}", self.n));
            let config = self.until("the turn", |_| std::fs::read_to_string(&config).ok());
            let config: serde_json::Value = serde_json::from_str(&config).unwrap();
            let key = &config["mcpServers"]["zeile"]["env"]["ZEILE_LIVE_KEY"];
            zeile_services::live::live_key(Path::new(key.as_str().unwrap())).unwrap()
        }

        fn end(&mut self, code: u8) {
            let end = self.dir.join(format!("end-{}", self.n));
            std::fs::write(end, code.to_string()).unwrap();
        }

        fn settled(&mut self, status: ThreadStatus) {
            self.until("the end", |t| {
                (t.c.agents.thread(&t.id)?.status == status).then_some(())
            });
        }

        /// Whether the window lets someone in who knows `token`.
        fn opens(&mut self, token: &str) -> bool {
            self.connect(token).is_ok()
        }

        /// The agent, let in by `token`.
        fn connect(&mut self, token: &str) -> Result<LiveClient, LiveError> {
            let mut client = LiveClient::connect(self.c.live_socket().unwrap()).unwrap();
            let hello = LiveRequest::Hello {
                protocol: LIVE_PROTOCOL,
                client: "Claude Code".into(),
                token: Some(token.into()),
                code: None,
            };
            self.call(&mut client, hello)?;
            Ok(client)
        }

        fn call(
            &mut self,
            client: &mut LiveClient,
            request: LiveRequest,
        ) -> Result<LiveAnswer, LiveError> {
            let id = client.send(request).unwrap();
            let moment = std::time::Duration::from_millis(2);
            self.until("an answer", |_| match client.wait(id, moment) {
                Ok(answer) => Some(Ok(answer)),
                Err(LiveClientError::Refused(e)) => Some(Err(*e)),
                Err(LiveClientError::TimedOut) => None,
                Err(e) => panic!("{e}"),
            })
        }
    }

    #[cfg(unix)]
    impl Drop for Turns {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_ends_with_its_turn_however_that_ends() {
        let mut t = Turns::new("live-turns");
        let first = t.token();
        assert!(t.opens(&first));
        // The next message waits and starts the moment this turn is done.
        t.send("Two");
        t.end(0);
        let second = t.token();
        assert!(!t.opens(&first) && t.opens(&second));
        t.end(3);
        t.settled(ThreadStatus::Failed);
        assert!(!t.opens(&second), "failed");
        assert_eq!(
            t.c.agents.live.scope(&t.id),
            Some(LiveScope::Edit),
            "the grant stays"
        );

        t.send("Three");
        let third = t.token();
        assert!(t.opens(&third));
        // The second press gives up on an agent that is still going away, so its last
        // event comes when the thread is ready for the next turn.
        t.c.stop_agent_thread(&t.id.clone());
        t.c.stop_agent_thread(&t.id.clone());
        assert!(!t.opens(&third), "stopped");
        t.until("the agent to go", |t| {
            t.send("Four");
            (t.c.agents.thread(&t.id)?.status == ThreadStatus::Working).then_some(())
        });
        let fourth = t.token();
        for _ in 0..50 {
            t.c.poll(0.0);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(t.opens(&fourth), "nothing late takes it away");

        // Less counts at once, and nothing has to be connected for that.
        t.c.agent_command(SetLive(Some(LiveScope::Interface)));
        assert!(!t.opens(&fourth));
        t.end(0);
        t.settled(ThreadStatus::Done);
        t.c.agents
            .prefs
            .paths
            .insert("claude".into(), t.dir.join("not-there"));
        t.send("Five");
        t.settled(ThreadStatus::Failed);
        let id = t.id.clone();
        assert!(!t.c.has_live_link(&id), "it never started");
    }

    #[cfg(unix)]
    #[test]
    fn what_a_thread_made_follows_the_switch_at_once() {
        let mut t = Turns::new("live-turns-less");
        let token = t.token();
        let mut agent = t.connect(&token).unwrap();
        let source = EMPTY
            .replace(
                "ev: editor.Event) -> editor.StateEnvelope {",
                "ev: editor.Event) -> editor.StateEnvelope uses [editor.propose_edit] {",
            )
            .replace(
                "{ state }",
                "{ let _ = editor.propose_edit(1, 0, 0, \"x\")\n state }",
            );
        let put = LiveRequest::Put {
            name: "mark".into(),
            source,
            base: None,
            place: Some(LivePlace::Right),
            reset: false,
            dry_run: false,
            note: String::new(),
        };
        let answer = t.call(&mut agent, put);
        assert!(
            matches!(&answer, Ok(LiveAnswer::Module(m)) if m.health == LiveHealth::Running),
            "{answer:?}"
        );
        let runs = |t: &Turns| t.c.plugins.plugin("live_mark").unwrap().is_runnable();
        // Between two turns, too.
        t.end(0);
        t.settled(ThreadStatus::Done);
        assert!(runs(&t));
        t.c.agent_command(SetLive(Some(LiveScope::Interface)));
        assert!(!runs(&t));
        t.c.agent_command(SetLive(Some(LiveScope::Edit)));
        assert!(!runs(&t), "more counts from the next turn on");
        t.send("Two");
        t.token();
        assert!(runs(&t));
        t.end(0);
        t.settled(ThreadStatus::Done);
    }

    #[cfg(unix)]
    #[test]
    fn end_stops_an_agent_that_lost_the_window_while_it_worked() {
        for less in [Some(LiveScope::Interface), None] {
            let mut t = Turns::new("live-turns-end");
            t.token();
            t.c.agent_command(SetLive(less));
            // Nobody else goes on here before it is done.
            if less.is_some() {
                t.c.live_command(LiveCmd::AskOf {
                    provider: "codex".into(),
                });
                let why = t.c.live_ask_target().unwrap_err();
                assert!(why.contains("still works"), "{why}");
            }
            t.c.live_command(LiveCmd::End { session: None });
            t.settled(ThreadStatus::Failed);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_bar_says_who_works_before_the_agent_has_connected() {
        let mut t = Turns::new("live-turns-bar");
        let bar = |c: &Controller| {
            let clients = &c.live_ui().unwrap().clients;
            clients
                .iter()
                .map(|a| (a.name.clone(), a.activity.clone(), a.working))
                .collect::<Vec<_>>()
        };
        let working = vec![(
            "Claude Code".to_owned(),
            "is working on it".to_owned(),
            true,
        )];
        t.c.poll(0.0);
        assert_eq!(bar(&t.c), working);
        let token = t.token();
        let agent = t.connect(&token).unwrap();
        t.c.poll(0.0);
        assert_eq!(bar(&t.c), working, "connecting is no news");
        t.end(0);
        t.settled(ThreadStatus::Done);
        t.until("an empty bar", |t| bar(&t.c).is_empty().then_some(()));
        drop(agent);
        // A wish shows at once.
        t.c.ask_live_agent("Show a timer").unwrap();
        t.c.poll(0.0);
        let wish = vec![(
            "Claude Code".to_owned(),
            "is working on “Show a timer”".to_owned(),
            true,
        )];
        assert_eq!(bar(&t.c), wish);
        // Agents hang up before their turn is over, and the bar must not wait for more.
        let token = t.token();
        drop(t.connect(&token).unwrap());
        for _ in 0..20 {
            t.c.poll(0.0);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(bar(&t.c), wish);
        t.end(0);
        t.settled(ThreadStatus::Done);
        t.until("an empty bar", |t| bar(&t.c).is_empty().then_some(()));
    }

    #[cfg(unix)]
    #[test]
    fn a_new_wish_lets_the_agent_ask_again_for_what_was_denied() {
        let put = |source: &str, base| LiveRequest::Put {
            name: "mark".into(),
            source: source.into(),
            base,
            place: Some(LivePlace::Right),
            reset: false,
            dry_run: false,
            note: String::new(),
        };
        let commits = EMPTY.replace(
            "ev: editor.Event) -> editor.StateEnvelope { state }",
            "ev: editor.Event) -> editor.StateEnvelope uses [editor.git_commit] {
    let _ = editor.git_commit(\"x\")
    state
}",
        );
        let mut t = Turns::new("live-turns-denied");
        let token = t.token();
        let mut agent = t.connect(&token).unwrap();
        t.call(&mut agent, put(EMPTY, None)).unwrap();
        let waits = |answer: Result<LiveAnswer, LiveError>| match answer.unwrap() {
            LiveAnswer::Module(m) => matches!(m.health, LiveHealth::NeedsApproval { .. }),
            other => panic!("{other:?}"),
        };
        assert!(waits(t.call(&mut agent, put(&commits, Some(1)))));
        t.c.close_agent_studio();
        let ago = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(5))
            .unwrap();
        t.c.studio.last_input = Some(ago);
        t.until("the prompt", |t| t.c.prompt.as_ref().map(|_| ()));
        t.c.live_command(LiveCmd::EnterPrompt);
        t.c.prompt.as_mut().unwrap().opened_at = ago;
        t.c.handle_key(KeyInput::new(LogicalKey::Enter));
        assert!(t.c.capability_prompt().is_none());
        let denied = |answer: Result<LiveAnswer, LiveError>| {
            answer.is_err_and(|e| e.code == LiveErrorCode::Denied)
        };
        assert!(denied(t.call(&mut agent, put(&commits, Some(1)))));
        // Coming back in the same turn changes nothing.
        let mut again = t.connect(&token).unwrap();
        assert!(denied(t.call(&mut again, put(&commits, Some(1)))));

        t.end(0);
        t.settled(ThreadStatus::Done);
        t.c.open_agent_studio();
        t.send("Commit it after all");
        let token = t.token();
        let mut agent = t.connect(&token).unwrap();
        assert!(waits(t.call(&mut agent, put(&commits, Some(1)))));
        t.end(0);
        t.settled(ThreadStatus::Done);
    }

    /// The card and the prompt must not say different things.
    #[cfg(unix)]
    #[test]
    fn the_answer_of_an_agent_follows_its_permission() {
        let put = |source: &str, base| LiveRequest::Put {
            name: "mark".into(),
            source: source.into(),
            base,
            place: Some(LivePlace::Right),
            reset: false,
            dry_run: false,
            note: String::new(),
        };
        let asks_for = |uses: &str, body: &str| {
            EMPTY.replace(
                "-> editor.StateEnvelope { state }",
                &format!(
                    "-> editor.StateEnvelope uses [{uses}] {{\n    let _ = {body}\n    state\n}}"
                ),
            )
        };
        let commits = asks_for("editor.git_commit", "editor.git_commit(\"x\")");
        let types = asks_for("editor.terminal_send", "editor.terminal_send(\"x\")");
        let news = |text: &str, asks| LiveNews {
            text: text.into(),
            asks,
            ..LiveNews::default()
        };
        let ago = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(9));
        for (name, yes) in [("live-card-yes", true), ("live-card-no", false)] {
            let mut t = Turns::new(name);
            let id = t.id.clone();
            let token = t.token();
            let mut agent = t.connect(&token).unwrap();
            t.call(&mut agent, put(EMPTY, None)).unwrap();
            t.c.close_agent_studio();
            t.c.studio.last_input = Some(std::time::Instant::now());
            t.call(&mut agent, put(&commits, Some(1))).unwrap();
            let question = "Which side should it be on?";
            t.c.show_live_news(&id, 0, news(question, true));
            t.c.poll(0.0);
            let card = |t: &Turns| t.c.live_ui().unwrap().news.clone().unwrap();
            let needs = card(&t).needs;
            let wants = "Claude Code wants its mark panel to change your Git repository";
            assert_eq!(needs.unwrap().question, wants);

            let answer = |t: &mut Turns| {
                let module = "live_mark".to_owned();
                t.c.live_command(LiveCmd::Review { module });
                let prompt = t.c.prompt.as_mut().unwrap();
                prompt.opened_at = ago.unwrap();
                let plugin = prompt.ui.plugin.clone();
                t.c.decide_capabilities(&plugin, yes);
                t.c.poll(0.0);
            };
            let result = if yes {
                "The mark panel may change your Git repository now."
            } else {
                "You did not allow this change. The mark panel stays as it was."
            };
            answer(&mut t);
            let now = card(&t);
            assert_eq!(
                (now.answered.as_deref(), now.text.as_str()),
                (Some(result), question),
                "the question still wants its answer"
            );
            assert!(now.asks && now.needs.is_none());

            // Without a call since the answer, an agent does not know it.
            t.c.live_command(LiveCmd::DismissNews { id: now.id });
            t.until("its start", |t| {
                let plugin = t.c.plugins.plugin("live_mark")?;
                (plugin.is_runnable() && t.c.live_ui()?.news.is_none()).then_some(())
            });
            let base = if yes { 2 } else { 1 };
            t.call(&mut agent, put(&types, Some(base))).unwrap();
            answer(&mut t);
            let mut result =
                result.replace("change your Git repository", "run commands in a terminal");
            if !yes {
                t.call(&mut agent, LiveRequest::Status).unwrap();
                result = "It works without that too.".into();
            }
            let says = if yes {
                "Zeile is waiting for you."
            } else {
                &result
            };
            t.c.show_live_news(&id, 0, news(says, false));
            t.c.poll(0.0);
            assert_eq!(card(&t).text, result);
            t.end(0);
            t.settled(ThreadStatus::Done);
        }
    }

    /// Somebody else's change waits too, and comes first.
    #[cfg(unix)]
    #[test]
    fn review_on_the_card_opens_the_question_it_names() {
        let commits = EMPTY.replace(
            "-> editor.StateEnvelope { state }",
            "-> editor.StateEnvelope uses [editor.git_commit] {
    let _ = editor.git_commit(\"x\")
    state
}",
        );
        let put = |name: &str| LiveRequest::Put {
            name: name.into(),
            source: commits.clone(),
            base: None,
            place: Some(LivePlace::Right),
            reset: false,
            dry_run: false,
            note: String::new(),
        };
        let mut t = Turns::new("live-card-names");
        t.c.close_agent_studio();
        t.c.studio.last_input = Some(std::time::Instant::now());
        let token = t.token();
        let mut agent = t.connect(&token).unwrap();
        t.call(&mut agent, put("zebra")).unwrap();
        let other = t.c.live_link("other", LiveScope::Interface).unwrap();
        let mut other = t.connect(&other.token).unwrap();
        t.call(&mut other, put("ant")).unwrap();
        let id = t.id.clone();
        t.c.show_live_news(&id, 0, LiveNews::default());
        t.c.poll(0.0);
        let ui = t.c.live_ui().unwrap();
        assert_eq!(ui.permission.as_ref().unwrap().module, "live_ant");
        let needs = ui.news.as_ref().unwrap().needs.clone().unwrap();
        assert_eq!(
            needs.question,
            "Claude Code wants its zebra panel to change your Git repository"
        );
        t.c.live_command(LiveCmd::Review {
            module: needs.module,
        });
        assert_eq!(t.c.capability_prompt().unwrap().plugin, "live_zebra");
    }

    #[cfg(unix)]
    #[test]
    fn opening_another_project_ends_turns_and_their_links() {
        let mut t = Turns::new("live-turns-switch");
        let token = t.token();
        let other = t.dir.join("other");
        std::fs::create_dir(&other).unwrap();
        t.c.switch_project(other.to_str().unwrap()).unwrap();
        t.settled(ThreadStatus::Failed);
        assert!(!t.opens(&token));
        let other = std::fs::canonicalize(other).unwrap();
        let dir = t.dir.clone();
        t.until("the new root", |_| {
            let found = zeile_services::live::live_instances(&dir);
            (found.first()?.root == other).then_some(())
        });
    }

    #[test]
    fn the_ask_field_names_who_gets_the_next_wish() {
        let (dir, mut c) = studio("live-ask-target");
        c.agents.prefs.preferred_provider = "codex".into();
        // Asking is the only sure way to learn who gets it.
        let asked = |c: &mut Controller| {
            let named = c.live_ask_target();
            let before = c.agents.threads.len();
            let told = c.ask_live_agent("Show a timer");
            assert_eq!(named.is_ok(), told.is_ok(), "{told:?}");
            (named.ok(), c.agents.threads.len() - before)
        };
        let (named, new) = asked(&mut c);
        assert_eq!((named.as_deref(), new), (Some("Codex CLI"), 1));
        // Another live thread, used last, in the same project.
        c.open_agent_studio();
        c.agents.composer.provider_id = "claude".into();
        c.agent_command(SetLive(Some(LiveScope::Interface)));
        c.agent_command(ComposerEdit("Restyle the tabs".into()));
        c.agent_command(SendPrompt);
        let id = c.agents.active.clone();
        let (named, new) = asked(&mut c);
        assert_eq!((named.as_deref(), new), (Some("Claude Code"), 0));
        // With other work queued it takes no wish.
        c.agents.queued.get_mut(&id).unwrap().ask = false;
        assert_eq!(asked(&mut c), (None, 0));

        // A window on another project has nothing to do with either.
        c.root = dir.join("elsewhere");
        let (named, new) = asked(&mut c);
        assert_eq!((named.as_deref(), new), (Some("Codex CLI"), 1));
        assert_eq!(c.agents.threads[0].project_path, c.root);
        c.agents.threads.clear();
        c.agents.prefs.preferred_provider = "gemini".into();
        for p in &mut c.agents.providers {
            p.available = true;
        }
        assert_eq!(asked(&mut c), (None, 0));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_provider_without_tools_never_shows_the_switch_as_on() {
        let (dir, mut c) = studio("live-unsupported");
        c.open_agent_studio();
        c.agents.composer.provider_id = "gemini".into();
        c.agent_command(SetLive(Some(LiveScope::Interface)));
        let live = view(&c);
        assert_eq!(live.scope, None);
        assert!(live.unavailable.contains("Gemini CLI"));
        assert!(c.agents.notice.contains("Gemini CLI"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_queued_message_waits_when_the_grant_changed() {
        let (dir, mut c) = studio("live-queue");
        c.open_agent_studio();
        c.agent_command(SetLive(Some(LiveScope::Edit)));
        for text in ["One", "Two"] {
            c.agent_command(ComposerEdit(text.into()));
            c.agent_command(SendPrompt);
        }
        let id = c.agents.active.clone();
        assert!(!c.agents.queued[&id].paused);
        c.agent_command(SetLive(None));
        done(&mut c, &id, "Done");
        assert!(c.agents.queued[&id].paused);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn asking_starts_a_live_thread_without_touching_the_studio() {
        let (dir, mut c) = studio("live-ask");
        c.agents.prefs.preferred_provider = "codex".into();
        c.agents.composer.text = "half a thought".into();
        let (provider, active) = (
            c.agents.composer.provider_id.clone(),
            c.agents.active.clone(),
        );
        assert!(c.ask_live_agent("  ").is_err());
        c.ask_live_agent("Show a timer\nat the top").unwrap();
        assert!(!c.agents.open);
        assert_eq!(c.agents.active, active);
        assert_eq!(c.agents.composer.provider_id, provider);
        assert_eq!(c.agents.composer.text, "half a thought");
        let t = c.agents.threads[0].clone();
        assert_eq!(
            (t.title.as_str(), t.provider_id.as_str()),
            ("Show a timer", "codex")
        );
        assert_eq!(t.runtime_mode, RuntimeMode::ApprovalRequired);
        assert_eq!(c.agents.live.scope(&t.id), Some(LiveScope::Interface));
        // The thread says what was granted and shows the wish as it was typed.
        assert_eq!(t.turns[0].role, "system");
        assert!(t.turns[0].text.contains("Live is on for this thread"));
        assert_eq!(t.turns[1].text, "Show a timer\nat the top");

        // Wishes typed while it works wait together and go out as one turn.
        c.ask_live_agent("Bigger").unwrap();
        c.ask_live_agent("And blue").unwrap();
        assert_eq!(c.agents.threads.len(), 1);
        c.on_agent_stream(&t.id, AgentStreamEvent::Delta("Let me look first.".into()));
        c.on_agent_stream(&t.id, AgentStreamEvent::ToolCall(AgentToolCall::default()));
        done(&mut c, &t.id, "There is a timer now. It has two buttons.");
        let news = c.live_news().unwrap().clone();
        assert_eq!(news.text, "There is a timer now. It has two buttons.");
        assert_eq!(news.client, "Codex CLI");
        assert!(!news.asks && !news.failed);
        let turns = &c.agents.thread(&t.id).unwrap().turns;
        assert_eq!(turns[3].text, "Bigger\n\nAnd blue");
        c.on_agent_stream(&t.id, AgentStreamEvent::Failed("Out of credit".into()));
        let failed = c.live_news().unwrap();
        assert_eq!(failed.text, "Out of credit");
        assert_eq!(failed.wish, "Bigger\n\nAnd blue");
        assert!(failed.failed && failed.id > news.id);
        // Idle again: the same thread takes the next one at once.
        c.ask_live_agent("Red after all").unwrap();
        assert_eq!(c.agents.threads.len(), 1);
        assert!(busy(c.agents.thread(&t.id).unwrap()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_answer_to_a_wish_is_its_first_sentences_and_its_question() {
        for (answer, shown, asks) in [
            (
                "The **timer** is on the [right](x.md). It takes `25` minutes.\n\nAll tests pass.",
                "The timer is on the right. It takes 25 minutes. All tests pass.",
                false,
            ),
            (
                "Done!\n\n```morrow\nlet x = 1?\n```\n\nA timer is on the right.",
                "A timer is on the right.",
                false,
            ),
            (
                "## All done\nIt ticks now, e.g. on the right.",
                "It ticks now, e.g. on the right.",
                false,
            ),
            (
                "Here is what changed:\n\n- A timer\n- A bell",
                "Here is what changed: A timer A bell",
                false,
            ),
            (
                "It ticks now. It is blue. Should it make a sound? I can add one.",
                "It ticks now. It is blue. Should it make a sound?",
                true,
            ),
            (
                "The count is there. It is wrong for files with tabs. One. Two more words. \
                 Three more words here.",
                "The count is there. It is wrong for files with tabs. Two more words.",
                false,
            ),
            ("Which side?\n\n- left\n- right", "Which side?", true),
            (
                "Is it blue? Yes.\n\nIt is blue now.",
                "It is blue now.",
                false,
            ),
            ("Done.", "Done.", false),
            ("  \n", "", false),
        ] {
            assert_eq!(first_words(answer, false), (shown.to_owned(), asks));
        }
        // An agent that says it all before its last step.
        let told = "I read the guide first.\n\nThe timer is there. Enjoy it.";
        assert_eq!(first_words(told, true).0, "The timer is there.");
        // The second one may matter most, so it is at least begun.
        let long = format!(
            "It counts. It is there now. But {}not yet.",
            "for some files ".repeat(20)
        );
        let (text, _) = first_words(&long, false);
        assert!(text.starts_with("It is there now. But for some"), "{text}");
        assert!(text.ends_with('…') && text.chars().count() <= SHORT_CHARS);
        for endless in ["é".repeat(500), "Wort ".repeat(200)] {
            let (text, _) = first_words(&format!("{endless} Really?"), false);
            assert!(text.chars().count() <= ANSWER_CHARS, "{text}");
            assert!(text.contains('…'));
        }
    }

    #[test]
    fn without_an_agent_the_field_knows_why_and_nothing_is_searched_in_tests() {
        let (dir, mut c) = studio("live-ask-nobody");
        c.agents.providers.clear();
        let why = c.live_ask_target().unwrap_err();
        assert!(why.starts_with("Install Claude Code, Codex or Pi"), "{why}");
        c.find_agents();
        c.poll_agent_models();
        assert!(c.live_ask_target().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Whoever the person asks next can go on with the panel, and only that one.
    #[cfg(unix)]
    #[test]
    fn another_agent_goes_on_with_what_the_last_one_made() {
        let mut t = Turns::new("live-hand-over");
        let paths = &mut t.c.agents.prefs.paths;
        let agent = paths["claude"].clone();
        paths.insert("codex".into(), agent);
        t.c.close_agent_studio();
        let put = |base: Option<u64>| LiveRequest::Put {
            name: "timer".into(),
            source: EMPTY.into(),
            base,
            place: Some(LivePlace::Right),
            reset: false,
            dry_run: false,
            note: String::new(),
        };
        let token = t.token();
        let mut claude = t.connect(&token).unwrap();
        t.call(&mut claude, put(None)).unwrap();

        // The one at work is not cut off, and the person can still choose it.
        let to = |t: &mut Turns| {
            t.c.poll(0.0);
            let ui = t.c.live_ui().unwrap();
            let next = ui.ask_agents.iter().find(|a| a.next).unwrap();
            (next.id.clone(), ui.ask_to.clone())
        };
        t.c.agent_command(SelectProvider("codex".into()));
        assert_eq!(to(&mut t), ("codex".into(), None));
        let why = t.c.ask_live_agent("Bigger").unwrap_err();
        assert!(why.starts_with("Claude Code still works"), "{why}");
        let ask = |provider: &str| LiveCmd::AskOf {
            provider: provider.into(),
        };
        t.c.live_command(ask("claude"));
        assert_eq!(to(&mut t), ("claude".into(), Some("Claude Code".into())));
        // Only this wish: a chosen agent is the one asked last from then on.
        t.end(0);
        t.settled(ThreadStatus::Done);
        t.c.live_command(ask("nobody"));
        assert_eq!(to(&mut t).0, "claude");
        t.c.live_command(ask("codex"));
        assert_eq!(to(&mut t), ("codex".into(), Some("Codex CLI".into())));
        let threads = t.c.agents.threads.len();
        t.c.live_command(LiveCmd::Ask("Bigger".into()));
        assert_eq!(t.c.agents.threads.len(), threads + 1);
        let codex = t.c.agents.threads[0].clone();
        assert_eq!(codex.provider_id, "codex");
        let said = &codex.turns[0].text;
        assert!(said.contains("what Claude Code made"), "{said}");
        assert_eq!(t.c.agents.live.scope(&t.id), None, "one owner at a time");
        assert_eq!(to(&mut t), ("codex".into(), Some("Codex CLI".into())));

        // The same session, so its changes, grants and limits go on too.
        let link = t.c.live_link(&codex.id, LiveScope::Interface).unwrap();
        let mut agent = t.connect(&link.token).unwrap();
        let mut second = put(Some(1));
        if let LiveRequest::Put { source, .. } = &mut second {
            source.push_str("// Bigger\n");
        }
        t.call(&mut agent, second).unwrap();
        t.c.poll(0.0);
        let ui = t.c.live_ui().unwrap();
        assert_eq!((ui.clients.len(), ui.changes.len()), (1, 2));
    }

    #[test]
    fn a_new_default_gets_the_next_wish() {
        let (dir, mut c) = studio("live-new-default");
        c.ask_live_agent("Show a timer").unwrap();
        let id = c.agents.threads[0].id.clone();
        done(&mut c, &id, "Done");
        c.open_agent_studio();
        c.agent_command(SelectProvider("codex".into()));
        assert_eq!(c.live_ask_target().as_deref(), Ok("Codex CLI"));
        c.ask_live_agent("Count the TODOs").unwrap();
        assert_eq!(c.agents.threads[0].provider_id, "codex");
        // One that cannot change the window leaves the live agent where it is.
        for p in &mut c.agents.providers {
            p.available = true;
        }
        c.agent_command(SelectProvider("gemini".into()));
        assert_eq!(c.live_ask_target().as_deref(), Ok("Codex CLI"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Looking for agents runs away from the window, and what it finds can be asked.
    #[cfg(unix)]
    #[test]
    fn an_agent_installed_later_is_found_without_a_restart() {
        let mut t = Turns::new("live-find-agents");
        t.token();
        t.end(0);
        t.settled(ThreadStatus::Done);
        let id = t.id.clone();
        t.c.end_agent_live(&id);
        // One that cannot change the window does not help.
        t.c.agents.providers.retain(|p| p.id == "gemini");
        t.c.agents.providers[0].available = true;
        t.c.agents_changed();
        t.until("the reason", |t| t.c.live_ui()?.ask_refusal.clone());
        t.c.live_command(LiveCmd::FindAgents);
        assert!(t.c.live_ask_target().is_err(), "nothing waited for it");
        t.until("Claude Code", |t| t.c.live_ui()?.ask_to.clone());
        assert_eq!(t.c.live_ui().unwrap().ask_refusal, None);
    }

    #[cfg(unix)]
    #[test]
    fn stop_in_the_bar_ends_the_turn_and_keeps_what_was_made() {
        let mut t = Turns::new("live-bar-stop");
        t.token();
        t.end(0);
        t.settled(ThreadStatus::Done);
        t.c.ask_live_agent("Show a timer\non the right").unwrap();
        t.c.poll(0.0);
        let shown = |t: &Turns| t.c.live_ui().unwrap().clients[0].clone();
        assert_eq!(shown(&t).activity, "is working on “Show a timer”");
        assert!(shown(&t).can_stop);
        let token = t.token();
        let mut agent = t.connect(&token).unwrap();
        t.call(
            &mut agent,
            LiveRequest::Api {
                query: "timer".into(),
            },
        )
        .unwrap();
        t.c.poll(0.0);
        assert_eq!(shown(&t).activity, "is looking something up");
        let put = LiveRequest::Put {
            name: "timer".into(),
            source: EMPTY.into(),
            base: None,
            place: Some(LivePlace::Right),
            reset: false,
            dry_run: false,
            note: String::new(),
        };
        t.call(&mut agent, put).unwrap();
        // A wish that waits behind the turn goes with it, but not without a word.
        t.c.ask_live_agent("Bigger").unwrap();
        let session = shown(&t).session;
        t.c.live_command(LiveCmd::Stop { session });
        assert!(!t.opens(&token), "at once");
        t.settled(ThreadStatus::Failed);
        t.c.poll(0.0);
        let ui = t.c.live_ui().unwrap();
        assert!(ui.clients.is_empty(), "{:?}", ui.clients);
        assert_eq!(ui.changes.len(), 1, "what it made stays");
        let news = ui.news.clone().unwrap();
        assert!(news.stopped && !news.failed);
        assert_eq!(news.wish, "Bigger");
        assert_eq!(news.text, "It did not get to “Bigger”.");
        assert!(t.c.agents.queued.is_empty());
        // The next wish goes to the same thread.
        let thread = news.thread;
        t.c.live_command(LiveCmd::Answer {
            thread,
            text: "Smaller".into(),
        });
        assert_eq!(t.c.agents.threads.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn end_stops_the_agents_too_and_leaves_no_card() {
        for (name, all) in [("live-end-turn", true), ("live-end-session", false)] {
            let mut t = Turns::new(name);
            t.c.close_agent_studio();
            t.token();
            t.end(0);
            t.settled(ThreadStatus::Done);
            t.c.ask_live_agent("Show a timer").unwrap();
            let token = t.token();
            let _agent = t.connect(&token).unwrap();
            t.c.ask_live_agent("Bigger").unwrap();
            t.c.poll(0.0);
            let session = t.c.live_ui().unwrap().clients[0].session.clone();
            t.c.live_command(LiveCmd::End {
                session: (!all).then_some(session),
            });
            assert!(!t.opens(&token));
            assert!(t.c.agents.queued.is_empty(), "nothing is left to do");
            // The stand-in would work on for as long as nobody stops it.
            t.settled(ThreadStatus::Failed);
            t.c.poll(0.0);
            assert_eq!(t.c.live_ui().unwrap().news, None);
            assert_eq!(t.c.agents.live.scope(&t.id), None);
        }
    }

    /// Live came on while an ordinary turn ran, which has nothing to do with the window.
    #[cfg(unix)]
    #[test]
    fn end_leaves_a_turn_alone_that_never_had_the_window() {
        let mut t = Turns::new("live-end-other");
        t.token();
        t.end(0);
        t.settled(ThreadStatus::Done);
        t.c.agent_command(SetLive(None));
        t.send("Run the tests");
        t.c.agent_command(SetLive(Some(LiveScope::Interface)));
        t.c.live_command(LiveCmd::End { session: None });
        t.n += 1;
        t.end(0);
        t.settled(ThreadStatus::Done);
    }

    #[cfg(unix)]
    #[test]
    fn a_change_that_is_ready_after_stop_does_not_appear() {
        let put = |name: &str| LiveRequest::Put {
            name: name.into(),
            source: EMPTY.into(),
            base: None,
            place: Some(LivePlace::Right),
            reset: false,
            dry_run: false,
            note: String::new(),
        };
        let api = || LiveRequest::Api {
            query: "timer".into(),
        };
        // Stop in the bar, and Stop + send in Agent Studio.
        for (name, bar) in [("live-late-put", true), ("live-late-put-send", false)] {
            let mut t = Turns::new(name);
            let id = t.id.clone();
            let token = t.token();
            let mut agent = t.connect(&token).unwrap();
            let release = t.c.hold_worker(true);
            agent.send(put("late")).unwrap();
            // Answers come in order, so the window has the change by then.
            t.call(&mut agent, api()).unwrap();
            t.c.poll(0.0);
            if bar {
                let session = t.c.live_ui().unwrap().clients[0].session.clone();
                t.c.live_command(LiveCmd::Stop { session });
            } else {
                t.c.agent_command(ComposerEdit("Something else".into()));
                t.c.agent_command(Steer);
            }
            assert!(!t.c.has_live_link(&id), "at once, not when it is gone");
            drop(release);
            if bar {
                t.settled(ThreadStatus::Failed);
            } else {
                t.token();
            }
            for _ in 0..50 {
                t.c.poll(0.0);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(t.c.live_ui().unwrap().changes.is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_wish_right_after_stop_is_done_once_the_agent_has_stopped() {
        let mut t = Turns::new("live-wish-after-stop");
        t.token();
        t.end(0);
        t.settled(ThreadStatus::Done);
        t.c.ask_live_agent("Show a timer").unwrap();
        t.token();
        t.c.poll(0.0);
        let session = t.c.live_ui().unwrap().clients[0].session.clone();
        t.c.live_command(LiveCmd::Stop { session });
        assert!(busy(t.c.agents.thread(&t.id).unwrap()), "still going away");
        t.c.ask_live_agent("Show a clock").unwrap();
        t.c.ask_live_agent("A big one").unwrap();
        let token = t.token();
        assert!(t.opens(&token));
        assert!(t.c.agents.queued.is_empty());
        let turns = &t.c.agents.thread(&t.id).unwrap().turns;
        let asked = turns.iter().rfind(|turn| turn.role == "user").unwrap();
        assert_eq!(asked.text, "Show a clock\n\nA big one");
    }

    #[cfg(unix)]
    #[test]
    fn an_answer_names_what_changed_for_this_wish() {
        let mut t = Turns::new("live-news");
        t.c.agents.open = false;
        t.token();
        t.end(0);
        t.settled(ThreadStatus::Done);
        let put = |name: &str| LiveRequest::Put {
            name: name.into(),
            source: EMPTY.into(),
            base: None,
            place: Some(LivePlace::Right),
            reset: false,
            dry_run: false,
            note: String::new(),
        };
        for name in ["first", "second"] {
            t.c.ask_live_agent(&format!("Show {name}")).unwrap();
            let token = t.token();
            let mut agent = t.connect(&token).unwrap();
            t.call(&mut agent, put(name)).unwrap();
            t.end(0);
            t.settled(ThreadStatus::Done);
        }
        t.c.poll(0.0);
        let news = t.c.live_ui().unwrap().news.clone().unwrap();
        assert_eq!(news.modules, ["live_second"]);
        assert!(!news.unchanged);
        t.c.live_command(LiveCmd::DismissNews { id: news.id - 1 });
        assert!(t.c.live_news().is_some(), "another one was dismissed");
        t.c.live_command(LiveCmd::DismissNews { id: news.id });
        assert!(t.c.live_news().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_card_says_when_nothing_changed() {
        let mut t = Turns::new("live-news-nothing");
        t.c.agents.open = false;
        t.token();
        t.end(0);
        t.settled(ThreadStatus::Done);
        // Only looks, puts a module, takes it away again.
        for (what, unchanged) in [("look", true), ("put", false), ("remove", false)] {
            t.c.ask_live_agent(what).unwrap();
            let token = t.token();
            let mut agent = t.connect(&token).unwrap();
            let request = match what {
                "look" => LiveRequest::Status,
                "put" => LiveRequest::Put {
                    name: "first".into(),
                    source: EMPTY.into(),
                    base: None,
                    place: Some(LivePlace::Right),
                    reset: false,
                    dry_run: false,
                    note: String::new(),
                },
                _ => LiveRequest::Remove {
                    name: "first".into(),
                },
            };
            t.call(&mut agent, request).unwrap();
            t.end(0);
            t.settled(ThreadStatus::Done);
            assert_eq!(t.c.live_news().unwrap().unchanged, unchanged, "{what}");
        }
    }

    #[test]
    fn the_status_line_forgets_a_wish_once_its_turn_moves_on() {
        let (dir, mut c) = studio("live-ask-status");
        let status = |c: &Controller| c.ws.status().map(|s| s.text.clone()).unwrap_or_default();
        c.ask_live_agent("Show a timer").unwrap();
        assert!(status(&c).starts_with("Asked "), "{}", status(&c));
        let id = c.agents.threads[0].id.clone();
        c.ask_live_agent("Bigger").unwrap();
        assert!(status(&c).contains("after its current turn"));
        done(&mut c, &id, "Done.");
        assert_eq!(status(&c), "", "the second turn runs now");
        c.on_agent_stream(&id, AgentStreamEvent::Completed { duration_ms: 5 });
        c.ask_live_agent("Red").unwrap();
        // What someone else said meanwhile stays.
        c.status(Severity::Info, "Saved");
        done(&mut c, &id, "Done.");
        assert_eq!(status(&c), "Saved");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn asking_prefers_the_open_live_thread_and_keeps_queued_work_apart() {
        let (dir, mut c) = studio("live-ask-queue");
        c.open_agent_studio();
        for text in ["First", "Second"] {
            c.agent_command(NewThread);
            c.agent_command(SetLive(Some(LiveScope::Interface)));
            c.agent_command(ComposerEdit(text.into()));
            c.agent_command(SendPrompt);
        }
        let first = c.agents.threads[1].id.clone();
        c.agent_command(SelectThread(first.clone()));
        c.agent_command(ComposerEdit("Then run the tests".into()));
        c.agent_command(SendPrompt);
        let error = c.ask_live_agent("Bigger digits").unwrap_err();
        assert!(error.contains("already waits"), "{error}");
        assert_eq!(c.agents.queued[&first].text, "Then run the tests");
        c.agent_command(RemoveQueued);
        c.ask_live_agent("Bigger digits").unwrap();
        assert_eq!(c.agents.queued[&first].text, "Bigger digits");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_answer_goes_to_who_asked_or_to_nobody() {
        let (dir, mut c) = studio("live-answer");
        c.start_live(&dir).unwrap();
        c.ask_live_agent("Show a timer").unwrap();
        let a = c.agents.threads[0].id.clone();
        c.open_agent_studio();
        c.agent_command(NewThread);
        c.agent_command(SetLive(Some(LiveScope::Interface)));
        c.agent_command(ComposerEdit("Restyle the tabs".into()));
        c.agent_command(SendPrompt);
        let b = c.agents.active.clone();
        c.close_agent_studio();
        done(&mut c, &b, "They are blue.");
        done(&mut c, &a, "Which side?");
        let answer = |c: &mut Controller, text: &str| {
            let thread = c.live_news().unwrap().thread.clone();
            assert_eq!(thread, a);
            let text = text.to_owned();
            c.live_command(LiveCmd::Answer { thread, text });
        };
        let asked = |c: &Controller, id: &str| {
            let turns = &c.agents.thread(id).unwrap().turns;
            let user = turns.iter().rfind(|t| t.role == "user").unwrap();
            user.text.clone()
        };
        answer(&mut c, "Left");
        assert!(c.live_news().is_none(), "answered");
        assert_eq!(asked(&c, &a), "Left");
        assert_eq!(asked(&c, &b), "Restyle the tabs");

        // Without its grant nobody else gets what was meant for it.
        done(&mut c, &a, "How wide?");
        c.end_agent_live(&a);
        answer(&mut c, "Very");
        let ui = c.live_ui().unwrap();
        assert_eq!(ui.refused_asks, 1, "the field keeps the text");
        assert_eq!(ui.news, None, "it cannot be answered any more");
        assert_eq!(asked(&c, &a), "Left");
        assert_eq!(asked(&c, &b), "Restyle the tabs");
        assert_eq!(c.agents.threads.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deleting_a_thread_forgets_the_wish_it_worked_on() {
        let (dir, mut c) = studio("live-ask-delete");
        c.ask_live_agent("Show a timer").unwrap();
        let id = c.agents.threads[0].id.clone();
        c.agent_command(DeleteThread(id));
        assert!(c.agents.live.asked.is_empty());
        assert!(c.agents.live.told.is_none());
        assert!(c.ws.status().is_none_or(|s| !s.text.starts_with("Asked")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn asking_never_swaps_in_another_provider() {
        let (dir, mut c) = studio("live-ask-provider");
        c.agents.prefs.preferred_provider = "gemini".into();
        for p in &mut c.agents.providers {
            p.available = true;
        }
        let error = c.ask_live_agent("Show a timer").unwrap_err();
        assert!(error.contains("Gemini CLI"), "{error}");
        c.agents.providers.clear();
        assert!(c.ask_live_agent("Show a timer").is_err());
        assert!(c.agents.threads.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
