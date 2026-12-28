//! Who is connected, what they may do, and who is still waiting at the door.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use serde_json::Value;
use zeile_protocol::live::{
    LIVE_PROTOCOL, LiveAnswer, LiveError, LiveErrorCode, LiveRequest, LiveScope,
};
use zeile_services::live::{LiveConn, MAX_LIVE_CLIENT_NAME};
use zeile_ui_rune::LiveGrantPrompt;

use super::{Caller, guide};
use crate::controller::Controller;

/// A client the person just turned away is not asked about again for this long, so a
/// program that keeps knocking cannot wear them down.
pub(super) const DENIED_FOR: Duration = Duration::from_secs(20);

/// One session: the grant of the person, and everything done under it.
#[derive(Default)]
pub(super) struct Session {
    pub(super) id: String,
    pub(super) client: String,
    pub(super) scope: LiveScope,
    /// Agent Studio's thread, when the grant came from there.
    thread: Option<String>,
    conns: BTreeSet<LiveConn>,
    /// What it did last, to read after its name.
    pub(super) activity: String,
    /// Orders sessions by their last act.
    pub(super) acted: u64,
    /// Settings it overrides, by id.
    pub(super) style: BTreeMap<String, Value>,
    /// Its tokens and rules.
    pub(super) sheet: zeile_protocol::StyleSheet,
    /// Orders the overrides of several sessions.
    pub(super) styled: u64,
    /// Keys it bound, as in `keybindings`.
    pub(super) keys: BTreeMap<String, String>,
    /// Orders the keys of several sessions.
    pub(super) bound: u64,
    /// What the person agreed to lose to its keys.
    pub(super) allowed: Vec<zeile_core::Displaced>,
}

impl Session {
    pub(super) fn is_connected(&self) -> bool {
        !self.conns.is_empty()
    }
}

/// A client waiting for the person's answer.
struct Knock {
    id: u64,
    caller: Caller,
    client: String,
    code: String,
    pid: Option<u32>,
}

/// A token an agent of Agent Studio holds.
struct Link {
    thread: String,
    token: String,
}

#[derive(Default)]
pub(super) struct Sessions {
    pub(super) list: Vec<Session>,
    knocks: Vec<Knock>,
    links: Vec<Link>,
    denied: Vec<(Option<u32>, String, Instant)>,
    last: u64,
}

impl Sessions {
    fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    pub(super) fn get(&self, id: &str) -> Option<&Session> {
        self.list.iter().find(|s| s.id == id)
    }

    pub(super) fn get_mut(&mut self, id: &str) -> Option<&mut Session> {
        self.list.iter_mut().find(|s| s.id == id)
    }

    pub(super) fn of_conn(&self, conn: LiveConn) -> Option<&Session> {
        self.list.iter().find(|s| s.conns.contains(&conn))
    }

    pub(super) fn connected(&self, conn: LiveConn) -> bool {
        self.of_conn(conn).is_some()
    }

    pub(super) fn scope(&self, id: &str) -> LiveScope {
        self.get(id).map_or_else(LiveScope::default, |s| s.scope)
    }

    pub(super) fn client(&self, id: &str) -> String {
        self.get(id).map(|s| s.client.clone()).unwrap_or_default()
    }

    /// Whether an agent of Agent Studio works on a turn that may use `session`. It counts
    /// before it has connected, or a slow start would look like nothing happens.
    pub(super) fn is_working(&self, session: &Session) -> bool {
        session.thread.is_some()
            && self
                .links
                .iter()
                .any(|l| Some(&l.thread) == session.thread.as_ref())
    }

    /// Records what `session` is doing, or did.
    pub(super) fn acted(&mut self, session: &str, activity: String) {
        let at = self.next();
        if let Some(s) = self.get_mut(session) {
            s.activity = activity;
            s.acted = at;
        }
    }

    /// Like [`Self::acted`], for what only shows that an agent is still at it. Any other
    /// client would seem to do it for as long as it stays connected.
    pub(super) fn busy_with(&mut self, session: &str, activity: &str) {
        if self.get(session).is_some_and(|s| self.is_working(s)) {
            self.acted(session, activity.to_owned());
        }
    }

    pub(super) fn thread(&self, session: &str) -> Option<&str> {
        self.get(session)?.thread.as_deref()
    }

    pub(super) fn of_thread(&self, thread: &str) -> Option<&Session> {
        self.list
            .iter()
            .find(|s| s.thread.as_deref() == Some(thread))
    }

    pub(super) fn style_order(&mut self) -> u64 {
        self.next()
    }

    /// Forgets a connection. Its session stays, with what it made.
    pub(super) fn hung_up(&mut self, conn: LiveConn) {
        self.knocks.retain(|k| k.caller.conn != conn);
        for session in &mut self.list {
            session.conns.remove(&conn);
        }
    }

    /// The session of a client let in without a token. One that comes back under its name
    /// continues where it was, or its own modules would be out of its reach.
    fn admit(&mut self, client: &str, scope: LiveScope) -> usize {
        let known = self.left_behind(client);
        let i = known.unwrap_or_else(|| self.add(client, None));
        self.list[i].scope = scope;
        i
    }

    /// The session a client that calls itself `client` would take over.
    fn left_behind(&self, client: &str) -> Option<usize> {
        self.list
            .iter()
            .position(|s| s.thread.is_none() && !s.is_connected() && s.client == client)
    }

    fn add(&mut self, client: &str, thread: Option<&str>) -> usize {
        let n = self.next();
        self.list.push(Session {
            id: format!("s{n}"),
            client: client.to_owned(),
            thread: thread.map(str::to_owned),
            ..Session::default()
        });
        self.list.len() - 1
    }

    /// Drops sessions that can neither act nor be acted on any more.
    pub(super) fn sweep(&mut self, owns: impl Fn(&str) -> bool) {
        let links = &self.links;
        self.list.retain(|s| {
            s.is_connected()
                || !s.style.is_empty()
                || !s.sheet.is_empty()
                || !s.keys.is_empty()
                || owns(&s.id)
                || links.iter().any(|l| Some(&l.thread) == s.thread.as_ref())
        });
    }
}

/// A client's name for itself, as one short plain line.
fn client_name(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    let name: String = words
        .join(" ")
        .chars()
        // Marks that reorder or hide text would let a name read as something else.
        .filter(|c| !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
        .take(MAX_LIVE_CLIENT_NAME)
        .collect();
    // The timeline calls the person that.
    if name.is_empty() || name.eq_ignore_ascii_case(super::YOU) {
        "A program".to_owned()
    } else {
        name
    }
}

/// Compares in the same time wherever the first difference is.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

impl Controller {
    /// The client waiting longest, and what a yes would hand it. Anyone can use the name of
    /// a client that left, so the person has to see that.
    pub(super) fn live_grant_prompt(&self) -> Option<LiveGrantPrompt> {
        let sessions = &self.live.sessions;
        let knock = sessions.knocks.first()?;
        let session = sessions.left_behind(&knock.client);
        let modules = session.map(|i| {
            let id = &sessions.list[i].id;
            let mine = self.plugins.live_modules().into_iter();
            mine.filter(|m| m.session == *id).map(|m| m.name).collect()
        });
        let modules: Vec<String> = modules.unwrap_or_default();
        let mut keeps = self.keeps(&modules);
        if let Some(i) = session {
            let theirs = modules.iter().flat_map(|name| self.agreed_keys(name));
            let agreed = sessions.list[i].allowed.iter().chain(theirs);
            super::keys::add_agreed_keys(&mut keeps, agreed);
        }
        Some(LiveGrantPrompt {
            id: knock.id,
            client: knock.client.clone(),
            code: knock.code.clone(),
            keeps,
            continues: modules,
        })
    }

    /// Clients that look for the window of a project find this one under its new root.
    pub(crate) fn live_root_changed(&mut self) {
        let modules = self.live.saved.keys().cloned().collect::<Vec<_>>();
        for name in modules {
            self.see_kept(&name);
        }
        if let Some(server) = &self.live.server {
            server.set_root(&self.root);
        }
        self.live.changed();
    }

    /// The Ask field names the agent that gets the next wish, also while Agent Studio is
    /// closed, so it has to follow when that is another one.
    pub(crate) fn check_ask_target(&mut self) {
        let Some(ui) = self.live_ui() else {
            return;
        };
        let known = match self.live_ask_target() {
            Ok(name) => ui.ask_to.as_ref() == Some(&name),
            Err(why) => ui.ask_refusal.as_ref() == Some(&why),
        };
        if !known || ui.ask_agents != self.live_ask_agents() {
            self.live.changed();
        }
    }

    pub(super) fn hello(&mut self, caller: Caller, request: LiveRequest) {
        let LiveRequest::Hello {
            protocol,
            client,
            token,
            code,
        } = request
        else {
            return;
        };
        let refuse = |c: &Self, code, message: &str| {
            c.answer(caller, Err(LiveError::new(code, message)));
        };
        if protocol != LIVE_PROTOCOL {
            refuse(
                self,
                LiveErrorCode::Invalid,
                "This Zeile speaks another version of the live protocol. Use the `zeile` that \
                 belongs to the running editor.",
            );
            return;
        }
        let client = client_name(&client);
        let sessions = &mut self.live.sessions;
        if let Some(token) = token {
            let thread = sessions
                .links
                .iter()
                .find(|l| same_secret(&l.token, &token))
                .map(|l| l.thread.clone());
            let session = sessions
                .list
                .iter()
                .position(|s| thread.is_some() && s.thread == thread);
            let Some(i) = session else {
                refuse(
                    self,
                    LiveErrorCode::Denied,
                    "This session has ended. The person can turn it on again in Agent Studio.",
                );
                return;
            };
            sessions.list[i].client = client;
            self.welcome(caller, i);
            return;
        }
        if self.live.paused {
            self.answer(caller, Err(super::paused_error()));
            return;
        }
        let pid = self
            .live
            .server
            .as_ref()
            .and_then(|s| s.peer_pid(caller.conn));
        let sessions = &mut self.live.sessions;
        sessions
            .denied
            .retain(|(_, _, at)| at.elapsed() < DENIED_FOR);
        let denied = sessions
            .denied
            .iter()
            .filter(|(p, name, _)| *name == client || (p.is_some() && *p == pid))
            .map(|(_, _, at)| DENIED_FOR.saturating_sub(at.elapsed()))
            .max();
        if let Some(left) = denied {
            let message = format!(
                "The person just said no. Zeile can ask them again in {} s.",
                left.as_secs() + 1
            );
            refuse(self, LiveErrorCode::Denied, &message);
            return;
        }
        let id = sessions.next();
        sessions.knocks.push(Knock {
            id,
            caller,
            client,
            code: code
                .map(|c| client_name(&c).chars().take(12).collect())
                .unwrap_or_default(),
            pid,
        });
        self.live.changed();
    }

    fn welcome(&mut self, caller: Caller, session: usize) {
        let session = &mut self.live.sessions.list[session];
        session.conns.insert(caller.conn);
        if session.thread.is_none() {
            session.activity.clear();
        }
        let answer = LiveAnswer::Welcome {
            session: session.id.clone(),
            scope: session.scope,
            zeile: env!("CARGO_PKG_VERSION").to_owned(),
            guide: guide::GUIDE.to_owned(),
        };
        self.answer(caller, Ok(answer));
        self.live.changed();
    }

    /// The person's answer to grant prompt `id`; `None` turns the client away.
    pub(super) fn answer_knock(&mut self, id: u64, scope: Option<LiveScope>) {
        let sessions = &mut self.live.sessions;
        let Some(i) = sessions.knocks.iter().position(|k| k.id == id) else {
            return;
        };
        let knock = sessions.knocks.remove(i);
        if let Some(scope) = scope {
            let i = sessions.admit(&knock.client, scope);
            let id = sessions.list[i].id.clone();
            self.plugins.forget_live_reads(&id);
            self.welcome(knock.caller, i);
            self.live_scope_changed(&id);
        } else {
            sessions
                .denied
                .push((knock.pid, knock.client, Instant::now()));
            let e = LiveError::new(LiveErrorCode::Denied, "The person said no.");
            self.answer(knock.caller, Err(e));
        }
        self.live.changed();
    }

    /// Lets an agent in as `thread` without asking again: the person granted it where they
    /// started it. Any earlier link of the thread stops working. `None` while live
    /// sessions are not on offer.
    pub(crate) fn live_link(
        &mut self,
        thread: &str,
        scope: LiveScope,
    ) -> Option<zeile_services::LiveLink> {
        let socket = self.live.server.as_ref()?.socket().to_owned();
        let program = std::env::current_exe().ok()?;
        let token = zeile_services::live::live_secret().ok()?;
        self.revoke_live_link(thread);
        let sessions = &mut self.live.sessions;
        let i = sessions
            .list
            .iter()
            .position(|s| s.thread.as_deref() == Some(thread))
            .unwrap_or_else(|| sessions.add("Agent", Some(thread)));
        sessions.list[i].scope = scope;
        sessions.list[i].activity = "is working on it".into();
        sessions.links.push(Link {
            thread: thread.to_owned(),
            token: token.clone(),
        });
        let id = sessions.list[i].id.clone();
        self.live_scope_changed(&id);
        Some(zeile_services::LiveLink {
            program,
            socket,
            token,
        })
    }

    /// The person allows the agent of `thread` no more than `scope`, starting now.
    pub(crate) fn narrow_live_thread(&mut self, thread: &str, scope: LiveScope) {
        let mut sessions = self.live.sessions.list.iter_mut();
        let session = sessions.find(|s| s.thread.as_deref() == Some(thread));
        if let Some(session) = session.filter(|s| scope < s.scope) {
            session.scope = scope;
            let id = session.id.clone();
            self.live_scope_changed(&id);
        }
    }

    /// Shows the agent of `thread` under `name` until it says its own.
    pub(crate) fn name_live_agent(&mut self, thread: &str, name: String) {
        let mut sessions = self.live.sessions.list.iter_mut();
        if let Some(session) = sessions.find(|s| s.thread.as_deref() == Some(thread)) {
            session.client = name;
        }
        self.live.changed();
    }

    /// Says in the bar what the agent of `thread` works on, until it does something there.
    pub(crate) fn live_wish(&mut self, thread: &str, wish: &str) {
        let sessions = &mut self.live.sessions;
        if let Some(id) = sessions.of_thread(thread).map(|s| s.id.clone()) {
            let wish = super::one_line(wish.lines().next().unwrap_or_default());
            sessions.acted(&id, format!("is working on “{wish}”"));
        }
        self.live.changed();
    }

    /// Ends the grant of `thread` and hangs up on its agent. What it made stays until the
    /// person undoes or ends it.
    pub(crate) fn revoke_live_link(&mut self, thread: &str) {
        self.live.sessions.links.retain(|l| l.thread != thread);
        let conns = self
            .live
            .sessions
            .list
            .iter()
            .filter(|s| s.thread.as_deref() == Some(thread))
            .flat_map(|s| s.conns.iter().copied())
            .collect::<Vec<_>>();
        self.hang_up(&conns);
        self.sweep_sessions();
        // Without a connection nothing else says that nobody works any more.
        self.live.changed();
    }

    /// What the agent of thread `from` made belongs to the one of `to` from now on, who has
    /// nothing of its own yet. The person asked it to go on. They allowed the modules more
    /// for the other agent, so what needs that stops and asks again. The keys of the other
    /// agent go.
    pub(crate) fn hand_over_live(&mut self, from: &str, to: &str) {
        let mut sessions = self.live.sessions.list.iter_mut();
        if let Some(session) = sessions.find(|s| s.thread.as_deref() == Some(from)) {
            session.thread = Some(to.to_owned());
            let id = session.id.clone();
            self.plugins.forget_live_reads(&id);
            self.plugins.forget_live_grants(&id);
            self.drop_live_keys(&id);
            self.live_scope_changed(&id);
        }
    }

    /// The person asked the agent of `thread` for something, so what they said no to before
    /// may be sent again. It still asks them.
    pub(crate) fn forgive_live(&mut self, thread: &str) {
        let list = &self.live.sessions.list;
        if let Some(s) = list.iter().find(|s| s.thread.as_deref() == Some(thread)) {
            self.plugins.forgive_live_session(&s.id);
        }
    }

    #[cfg(test)]
    pub(crate) fn has_live_link(&self, thread: &str) -> bool {
        self.live.sessions.links.iter().any(|l| l.thread == thread)
    }

    fn hang_up(&mut self, conns: &[LiveConn]) {
        for &conn in conns {
            if let Some(server) = &self.live.server {
                server.close(conn);
            }
            self.live_closed(conn);
        }
    }

    /// Ends `session`, or every session: hangs up, voids its grant, and takes down what
    /// was not kept.
    pub(super) fn end_live(&mut self, session: Option<&str>) {
        let ended: Vec<(String, Option<String>)> = self
            .live
            .sessions
            .list
            .iter()
            .filter(|s| session.is_none_or(|id| id == s.id))
            .map(|s| (s.id.clone(), s.thread.clone()))
            .collect();
        for (id, thread) in ended {
            if let Some(thread) = thread {
                self.live.sessions.links.retain(|l| l.thread != thread);
                // Its next message would connect it again.
                self.end_agent_work(&thread);
            }
            let conns: Vec<_> = self
                .live
                .sessions
                .get(&id)
                .map(|s| s.conns.iter().copied().collect())
                .unwrap_or_default();
            self.hang_up(&conns);
            for name in self.plugins.end_live_session(&id) {
                self.live_module_gone(&name);
            }
            self.live.changes.retain(|c| c.session != id);
            self.live.sessions.list.retain(|s| s.id != id);
        }
        if session.is_none() {
            // A thread the person allowed may not have connected yet.
            self.end_all_agent_live();
            self.live.personal.clear();
            self.live.changes.retain(|c| c.session != super::PERSON);
        }
        self.apply_live_style();
        self.live_keys_ended();
        self.arrange_live_modules();
        self.live.changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_name_is_one_plain_line() {
        assert_eq!(client_name("Claude\nCode\u{7}  3"), "Claude Code 3");
        assert_eq!(client_name("evil\u{202e}edoC"), "eviledoC");
        assert_eq!(client_name(" \n "), "A program");
        assert_eq!(client_name("yo\u{200b}u"), "A program");
        assert_eq!(client_name(&"x".repeat(500)).len(), MAX_LIVE_CLIENT_NAME);
    }

    #[test]
    fn secrets_match_only_as_a_whole() {
        assert!(same_secret("abc", "abc"));
        assert!(!same_secret("abc", "abd") && !same_secret("abc", "ab") && !same_secret("", "a"));
    }

    #[cfg(unix)]
    #[test]
    fn a_prompt_says_whose_modules_a_known_name_would_take_over() {
        use zeile_protocol::live::{LiveAnswer, LivePlace};
        use zeile_services::live::{LiveClient, LiveClientError};
        use zeile_ui_rune::{EditorHost as _, LiveCmd};

        const MODULE: &str = r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "Timer", panel: editor.panel("sidebar", []))
}
"#;
        let dir = crate::test_dir("live-continues");
        let mut c = Controller::new(crate::controller::ControllerOptions::isolated(&dir));
        c.start_live(&dir).unwrap();
        fn until(c: &mut Controller, mut done: impl FnMut(&Controller) -> bool) {
            let begun = Instant::now();
            while !done(c) {
                assert!(begun.elapsed() < Duration::from_secs(20));
                c.poll(0.0);
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let connect = |c: &Controller| LiveClient::connect(c.live_socket().unwrap()).unwrap();
        let hello = |name: &str| LiveRequest::Hello {
            protocol: LIVE_PROTOCOL,
            client: name.into(),
            token: None,
            code: None,
        };
        let mut agent = connect(&c);
        agent.send(hello("Agent")).unwrap();
        until(&mut c, |c| c.live_grant_prompt().is_some());
        let prompt = c.live_grant_prompt().unwrap();
        assert!(prompt.continues.is_empty());
        c.answer_knock(prompt.id, Some(LiveScope::Interface));
        let id = agent
            .send(LiveRequest::Put {
                name: "timer".into(),
                source: MODULE.into(),
                base: None,
                place: Some(LivePlace::Right),
                reset: false,
                dry_run: false,
                note: String::new(),
            })
            .unwrap();
        until(&mut c, |_| match agent.wait(id, Duration::from_millis(1)) {
            Ok(LiveAnswer::Module(_)) => true,
            Err(LiveClientError::TimedOut) => false,
            other => panic!("{other:?}"),
        });

        // While it is there, nobody can take over from it.
        let mut other = connect(&c);
        other.send(hello("Agent")).unwrap();
        until(&mut c, |c| c.live_grant_prompt().is_some());
        assert!(c.live_grant_prompt().unwrap().continues.is_empty());
        // It leaves, and the person takes its module down, while the prompt waits.
        drop(agent);
        until(&mut c, |c| {
            c.live_grant_prompt().unwrap().continues == ["live_timer"]
        });
        c.live_command(LiveCmd::Undo { to: Some(0) });
        assert!(c.live_grant_prompt().unwrap().continues.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_client_turned_away_for_an_earlier_no_hears_when_to_come_back() {
        use zeile_services::live::{LiveClient, LiveClientError};
        use zeile_ui_rune::EditorHost as _;

        let dir = crate::test_dir("live-denied-lately");
        let mut c = Controller::new(crate::controller::ControllerOptions::isolated(&dir));
        c.start_live(&dir).unwrap();
        let mut answer = |no: bool| {
            let mut client = LiveClient::connect(c.live_socket().unwrap()).unwrap();
            let hello = LiveRequest::Hello {
                protocol: LIVE_PROTOCOL,
                client: "Terminal".into(),
                token: None,
                code: None,
            };
            let id = client.send(hello).unwrap();
            let begun = Instant::now();
            loop {
                assert!(begun.elapsed() < Duration::from_secs(20));
                c.poll(0.0);
                if let Some(prompt) = c.live_grant_prompt() {
                    assert!(no, "nobody is asked again");
                    c.answer_knock(prompt.id, None);
                }
                match client.wait(id, Duration::from_millis(1)) {
                    Err(LiveClientError::TimedOut) => {}
                    Err(LiveClientError::Refused(e)) => return e.message,
                    other => panic!("{other:?}"),
                }
            }
        };
        assert_eq!(answer(true), "The person said no.");
        let again = answer(false);
        assert!(
            again.contains("just said no") && again.contains(" s."),
            "{again}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
