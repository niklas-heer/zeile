//! Versions that stop and ask again: which one an answer is about, and what comes next.

use zeile_plugin_host::source_sha256;

use super::kept::asks_to_edit;
use super::*;

const MARK: &str = "live_mark";
const EDIT: &str = "editor.propose_edit";
const TERMINAL: &str = "editor.terminal_snapshot_json";

/// One module, everything that was sent for it, and everything the person allowed it.
struct Play {
    w: Window,
    agent: Option<LiveClient>,
    scope: LiveScope,
    /// What was sent last, and where to.
    sent: Option<(String, LivePlace)>,
    allowed: BTreeSet<String>,
}

impl Play {
    fn new(test: &str) -> Self {
        let mut w = Window::open(test);
        let agent = Some(w.granted("Agent", LiveScope::Edit));
        Self {
            w,
            agent,
            scope: LiveScope::Edit,
            sent: None,
            allowed: BTreeSet::new(),
        }
    }

    /// Sends version `note`. Its first letter says what it needs: to edit, the terminal, both
    /// or nothing. One with an x fails at every press. An `=` is the last one once more, at the
    /// other side.
    fn send(&mut self, note: &str) {
        let edits = (
            "editor.propose_edit, editor.buffer_id",
            "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")\n",
        );
        let reads = (TERMINAL, "let _ = editor.terminal_snapshot_json()\n");
        let needs = match note.as_bytes()[0] {
            b'e' => vec![edits],
            b't' => vec![reads],
            b'b' => vec![edits, reads],
            _ => Vec::new(),
        };
        let (uses, mut body): (Vec<_>, String) = needs.into_iter().unzip();
        if note.contains('x') {
            body.push_str("let _ = [1][5]\n");
        }
        let source = acting(&uses.join(", "), &body).replace("Acting", note);
        let source = source.replace(" uses []", "");
        let (source, place) = match self.sent.take().filter(|_| note.starts_with('=')) {
            Some((last, LivePlace::Right)) => (last, LivePlace::Left),
            Some((last, _)) => (last, LivePlace::Right),
            None => (source, LivePlace::Right),
        };
        self.sent = Some((source.clone(), place.clone()));
        let agent = self.agent.as_mut().unwrap();
        let base = self.w.status(agent).modules.first().map(|m| m.generation);
        let mut put = put("mark", &source, base, place);
        if let LiveRequest::Put { note: said, .. } = &mut put {
            *said = note.into();
        }
        // The person may have said no to exactly this, or paused.
        let _ = self.w.call(agent, put);
    }

    fn come_back(&mut self, scope: LiveScope) {
        self.agent = None;
        self.w.until("the goodbye", |w| w.ui().clients.is_empty());
        self.agent = Some(self.w.granted("Agent", scope));
        self.scope = scope;
    }

    fn step(&mut self, step: &str) {
        match step {
            "yes" | "no" => self.answer(step == "yes"),
            "undo" => self.w.undo(),
            "pause" => self.w.press(LiveCmd::Pause),
            "resume" => self.w.press(LiveCmd::Resume),
            "Interface" => self.come_back(LiveScope::Interface),
            "Edit" => self.come_back(LiveScope::Edit),
            "press" => (0..3).for_each(|_| self.w.click(MARK, "go")),
            note => self.send(note),
        }
        self.w.until("the worker", |w| w.c.live.work.awaited() == 0);
        self.w.frame();
        if self.w.c.plugins.plugin(MARK).is_none() {
            self.allowed.clear();
        }
        self.check(step);
    }

    /// Answers the question about the module, if there is one.
    fn answer(&mut self, yes: bool) {
        self.w.press(LiveCmd::Review {
            module: MARK.into(),
        });
        let Some(asked) = self.w.c.prompt.as_ref().map(|p| p.request.clone()) else {
            return;
        };
        if yes {
            self.allowed.extend(asked.added.externs);
            self.w.say_yes();
            return;
        }
        let before = self.versions();
        self.w.say_no();
        self.w.frame();
        let after = self.versions();
        for (note, generation, state) in before {
            let gone = !after.iter().any(|(left, ..)| *left == note);
            let meant = generation == asked.generation;
            let failed = matches!(state, LiveChangeState::RolledBack(_));
            assert!(!gone || meant || failed, "it took {note} away: {after:?}");
        }
    }

    fn versions(&self) -> Vec<(String, u64, LiveChangeState)> {
        let changes = self.w.c.live.changes.iter();
        changes
            .map(|c| (c.note.clone(), c.generation, c.state.clone()))
            .collect()
    }

    /// The timeline in one line: `e1 t2?` when the second version waits.
    fn timeline(&self) -> String {
        let versions = self.versions().into_iter().map(|(note, _, state)| {
            let mark = match state {
                LiveChangeState::Applied => "",
                LiveChangeState::Waiting => "?",
                LiveChangeState::RolledBack(_) => "!",
            };
            note + mark
        });
        versions.collect::<Vec<_>>().join(" ")
    }

    fn check(&mut self, after: &str) {
        let timeline = self.timeline();
        let told = format!("after {after}: {timeline}");
        let Some(module) = self.w.c.plugins.plugin(MARK) else {
            assert_eq!(timeline, "", "{told}");
            return;
        };
        if module.is_runnable() {
            for name in &module.capabilities.externs {
                let needs_yes = match name.as_str() {
                    TERMINAL => true,
                    EDIT => self.scope == LiveScope::Interface,
                    _ => false,
                };
                assert!(
                    !needs_yes || self.allowed.contains(name),
                    "{told} runs {name}"
                );
            }
        }
        // Whatever waits can be answered, and nothing else is said to wait.
        let waits = module.is_held() || module.has_pending_reload();
        assert_eq!(timeline.contains('?'), waits, "{told}");
        let paused = self.w.c.live.paused;
        assert!(
            paused || waits || module.is_runnable() || module.module.is_none(),
            "{told}"
        );
        if waits && !paused {
            self.w.press(LiveCmd::Review {
                module: MARK.into(),
            });
            let asked = self.w.c.prompt.as_ref().map(|p| p.request.clone());
            let now = self.w.c.plugins.pending_approval(MARK);
            assert!(asked.is_some() && asked == now, "{told} asks {asked:?}");
            self.w.press(LiveCmd::PutAside);
        }
    }
}

#[test]
fn an_answer_is_about_the_version_that_was_shown() {
    let table = [
        ("e1 t2 Interface no", "e1?"),
        ("e1 t2 Interface no yes", "e1"),
        ("e1 t2 Interface no no", ""),
        ("e1 t2 Interface yes", "e1 t2"),
        ("e1 t2 Interface undo", "e1?"),
        ("e1 t2 Interface undo undo", ""),
        ("e1 t2 Interface p3", "e1 p3"),
        ("e1 t2 Interface t3 no", "e1?"),
        ("e1 t2 Interface Edit no", "e1"),
        ("p1 e2 Interface no", "p1"),
        ("p1 e2 Interface pause resume no", "p1"),
        ("p1 e2 e3 Interface no", "p1 e2?"),
        ("p1 e2 e3 Interface no no", "p1"),
        ("p1 e2 e3 Interface undo", "p1 e2?"),
        ("p1 e2 e3 Interface yes undo", "p1 e2"),
        ("e1 px2 Interface press", "e1? px2!"),
        ("e1 px2 Interface press no", ""),
        ("e1 px2 Interface press undo", "e1?"),
        ("e1 px2 Interface press yes", "e1 px2!"),
        ("p1 e2 px3 Interface press no", "p1"),
        ("e1 px2 t3 Interface press", "e1? px2! t3?"),
        ("e1 px2 t3 Interface press no", "e1? px2!"),
        ("e1 px2 t3 Interface press no no", ""),
        ("e1 px2 t3 Interface press yes", "e1 px2! t3"),
        ("e1 =2 Interface no", "e1?"),
        ("e1 =2 Interface no yes", "e1"),
        ("e1 =2 Interface no no", ""),
        ("e1 Interface =2 no", "e1?"),
        ("e1 Interface =2 yes", "e1 =2"),
        ("p1 e2 =3 Interface no no", "p1"),
    ];
    let mut wrong = Vec::new();
    for (steps, expected) in table {
        let mut play = Play::new("live-held-table");
        for step in steps.split(' ') {
            play.step(step);
        }
        let timeline = play.timeline();
        if timeline != expected {
            wrong.push(format!("{steps}: {timeline:?} and not {expected:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Any order of these steps keeps what [`Play::check`] and [`Play::answer`] demand.
#[test]
fn no_order_of_answers_and_grants_breaks_the_rules() {
    const STEPS: [&str; 18] = [
        "p",
        "e",
        "t",
        "b",
        "px",
        "ex",
        "=",
        "=",
        "press",
        "press",
        "yes",
        "no",
        "no",
        "undo",
        "pause",
        "Interface",
        "Interface",
        "Edit",
    ];
    for seed in 1..=4_u64 {
        let mut play = Play::new("live-held-random");
        let mut taken = Vec::new();
        let mut random = seed;
        for n in 0..40 {
            random = random
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let step = STEPS[(random >> 33) as usize % STEPS.len()];
            let paused = play.w.c.live.paused;
            let step = match step {
                // Nobody gets in and no version goes out while live changes are paused.
                _ if paused && step != "undo" => "resume".to_owned(),
                "p" | "e" | "t" | "b" | "px" | "ex" | "=" => format!("{step}{n}"),
                step => step.to_owned(),
            };
            taken.push(step.clone());
            eprintln!("seed {seed}: {}", taken.join(" "));
            play.step(&step);
        }
    }
}

#[test]
fn a_no_leaves_the_same_code_at_another_place_alone() {
    let mut w = Window::open("live-held-same-code");
    let mut agent = w.granted("Agent", LiveScope::Edit);
    let edits = "let _ = editor.propose_edit(1, 0, 0, \"!\")\n\
                 return editor.StateEnvelope(json: a.name + \"!\")";
    let source = acting(EDIT, edits);
    w.module(&mut agent, put("mark", &source, None, LivePlace::Right));
    w.click(MARK, "go");
    w.module(&mut agent, put("mark", &source, Some(1), LivePlace::Left));
    drop(agent);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    let _agent = w.granted("Agent", LiveScope::Interface);
    w.until("the question", |w| w.c.capability_prompt().is_some());
    w.say_no();
    w.frame();
    let module = w.c.plugins.plugin(MARK).expect("the first one is left");
    assert!(module.is_held());
    assert_eq!(module.live().unwrap().place, LivePlace::Right);
    assert_eq!(w.state(MARK), "go!");
    // Its own question opens later, as after every no.
    w.c.live.denied_at = None;
    asks_to_edit(&mut w);
}

#[test]
fn a_no_to_an_old_question_says_nothing_about_the_new_one() {
    let mut w = Window::open("live-held-late-no");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let edits = |label: &str| {
        let edits = "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")";
        acting("editor.propose_edit, editor.buffer_id", edits).replace("Acting", label)
    };
    w.module(
        &mut agent,
        put("mark", &edits("One"), None, LivePlace::Right),
    );
    w.until("the question", |w| w.c.capability_prompt().is_some());
    w.rest();
    let shown = w.c.prompt.take();
    w.module(&mut agent, change("mark", &edits("Two"), 1));
    // The window has not drawn the new question yet when the answer comes.
    w.c.prompt = shown;
    w.c.decide_capabilities(MARK, false);
    let waits = w.c.plugins.pending_approval(MARK).expect("Two still waits");
    assert_eq!(waits.source_hash, source_sha256(&edits("Two")));
    w.press(LiveCmd::Review {
        module: MARK.into(),
    });
    asks_to_edit(&mut w);
}

#[test]
fn a_change_that_loses_its_permission_while_it_starts_asks_again() {
    let mut w = Window::open("live-held-starting");
    let link = w.c.live_link("t1", LiveScope::Interface).unwrap();
    let mut agent = w.client();
    w.call(&mut agent, hello("One", Some(link.token))).unwrap();
    let plain = acting("editor.line_count", "let _ = editor.line_count()");
    w.module(&mut agent, put("mark", &plain, None, LivePlace::Right));
    // The person writes the version that needs their yes.
    w.line(":live edit mark");
    let tab = w.c.ws.active_buffer_id();
    let all = w.code(tab);
    let edits = acting(EDIT, "let _ = editor.propose_edit(1, 0, 0, \"!\")");
    w.retype(tab, &all, &edits);
    w.line(":w");
    w.until("the question", |w| w.c.capability_prompt().is_some());
    let busy = w.c.hold_worker(true);
    w.say_yes();
    w.c.revoke_live_link("t1");
    w.c.hand_over_live("t1", "t2");
    drop(busy);
    w.until("the worker", |w| w.c.live.work.awaited() == 0);
    w.until("the question", |w| w.c.capability_prompt().is_some());
    assert_eq!(w.title(MARK).as_deref(), Some("Acting"));
    assert_eq!(w.ui().changes.len(), 2);
    // It is still theirs, so the new agent cannot replace it unread.
    let link = w.c.live_link("t2", LiveScope::Interface).unwrap();
    let mut agent = w.client();
    w.call(&mut agent, hello("Two", Some(link.token))).unwrap();
    let base = w.status(&mut agent).modules[0].generation;
    let e = w.refused(&mut agent, change("mark", &plain, base));
    assert_eq!(e.code, LiveErrorCode::Stale);
    w.say_yes();
    w.until("the version", |w| {
        let module = w.c.plugins.plugin(MARK).unwrap();
        module.is_runnable() && module.capabilities.reaches(EDIT)
    });
}
