//! The person works on the code of a live module, in the tab [`super::super::edit`] opens.

use zeile_core::{BufferId, ByteOffset, ChangeSet, Edit, Transaction};
use zeile_core::{LogicalKey, TextDocument};
use zeile_protocol::live::MAX_LIVE_SOURCE_BYTES;
use zeile_ui_rune::ConflictBanner;

use super::*;

const TALLY: &str = "live_tally";

impl Window {
    /// A window with an agent's panel, open in a tab.
    fn editing(name: &str, source: &str) -> (Self, LiveClient, BufferId) {
        let mut w = Self::open(name);
        let mut agent = w.granted("Claude Code", LiveScope::Interface);
        w.module(&mut agent, put("tally", source, None, LivePlace::Right));
        w.press(LiveCmd::Edit {
            module: TALLY.into(),
        });
        let tab = w.c.ws.active_buffer_id();
        assert_eq!(w.tab(tab).title(), "tally.mr (live)");
        (w, agent, tab)
    }

    fn tab(&self, id: BufferId) -> &TextDocument {
        self.c.text_doc(id).unwrap()
    }

    pub(super) fn code(&self, id: BufferId) -> String {
        self.tab(id).text().to_string()
    }

    pub(super) fn unsaved(&self, id: BufferId) -> bool {
        self.tab(id).is_modified()
    }

    /// Edits the text as typing does.
    pub(super) fn retype(&mut self, id: BufferId, old: &str, new: &str) {
        self.retype_quietly(id, old, new);
        self.frame();
    }

    /// The same before the window polls again.
    fn retype_quietly(&mut self, id: BufferId, old: &str, new: &str) {
        let at = self.code(id).find(old).unwrap();
        let edit = Edit::new(ByteOffset(at), ByteOffset(at + old.len()), new);
        let change = Transaction::new(ChangeSet::new(vec![edit]).unwrap());
        self.c.ws.apply_transaction(id, &change).unwrap();
    }

    pub(super) fn line(&mut self, line: &str) {
        self.key(KeyInput::new(LogicalKey::Escape));
        for c in line.chars() {
            self.key(KeyInput::char(c));
        }
        self.key(KeyInput::new(LogicalKey::Enter));
        self.frame();
    }

    pub(super) fn save(&mut self, id: BufferId) {
        self.line(":w");
        self.until("the save", |w| !w.unsaved(id));
    }

    fn shown(&self) -> String {
        self.title(TALLY).unwrap_or_default()
    }

    /// The lines with an error, counted from one.
    fn marks(&self, id: BufferId) -> Vec<usize> {
        let marks = self.c.decorations.get(&id);
        let lines = marks.map(|d| d.diagnostics_by_line.keys().map(|line| line + 1));
        lines.into_iter().flatten().collect()
    }

    fn toasted(&self, text: &str) -> bool {
        let mut toasts = self.c.toasts().iter();
        toasts.any(|t| format!("{}: {}", t.title, t.detail).contains(text))
    }

    pub(super) fn status_text(&self) -> String {
        let status = self.c.ws.status().map(|s| s.text.clone());
        status.unwrap_or_default()
    }

    pub(super) fn source(&mut self, client: &mut LiveClient, name: &str) -> String {
        let source = LiveRequest::Source { name: name.into() };
        match self.call(client, source).unwrap() {
            LiveAnswer::Text { text } => text,
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn what_an_agent_said_goes_with_the_change_it_is_about() {
    let mut w = Window::open("live-news-undone");
    let link = w.c.live_link("t1", LiveScope::Interface).unwrap();
    let mut agent = w.client();
    w.call(&mut agent, hello("Codex", Some(link.token)))
        .unwrap();
    let says = |w: &mut Window, mark| {
        let text = "It counts 15 minutes. Shall it beep?".into();
        let news = LiveNews {
            text,
            asks: true,
            ..LiveNews::default()
        };
        w.c.show_live_news("t1", mark, news);
    };
    let one = put("tally", &tally("One", 1), None, LivePlace::Right);
    w.module(&mut agent, one);
    let mark = w.c.live_mark();
    w.module(&mut agent, change("tally", &tally("Two", 1), 1));
    says(&mut w, mark);
    w.press(LiveCmd::Undo { to: None });
    assert!(w.c.live_news().is_none(), "the person took it back");

    // What the agent takes back itself is no news either.
    says(&mut w, 0);
    w.call(&mut agent, LiveRequest::Undo { name: None })
        .unwrap();
    assert!(w.c.live_news().is_none());

    // Nor is what Zeile took down.
    let bad = item("status", "bad").replace(
        "    editor.PluginView(",
        "    let _ = [1, 2, 3, 4, 5][editor.line_count()]\n    editor.PluginView(",
    );
    w.module(&mut agent, put("lines", &bad, None, LivePlace::Surfaces));
    says(&mut w, 0);
    let news = w.c.live_news().cloned();
    w.key(KeyInput::char('i'));
    w.key(KeyInput::new(LogicalKey::Enter));
    w.key(KeyInput::new(LogicalKey::Enter));
    assert_eq!(w.c.live_news().cloned(), news, "nothing was taken back yet");
    w.until("the rollback", |w| w.toasted("Took back lines"));
    assert!(w.c.live_news().is_none());

    // One about something else stays.
    let two = put("two", &tally("Two", 1), None, LivePlace::Right);
    w.module(&mut agent, two);
    let mark = w.c.live_mark();
    let three = put("three", &tally("Three", 1), None, LivePlace::Right);
    w.module(&mut agent, three);
    says(&mut w, mark);
    let two = Some("two".to_owned());
    w.call(&mut agent, LiveRequest::Undo { name: two }).unwrap();
    assert!(w.c.live_news().is_some());
    let three = "three".to_owned();
    w.call(&mut agent, LiveRequest::Remove { name: three })
        .unwrap();
    assert!(w.c.live_news().is_none());
}

#[test]
fn news_from_an_agent_leaves_out_what_the_person_changed() {
    let mut w = Window::open("live-edit-news");
    let link = w.c.live_link("t1", LiveScope::Interface).unwrap();
    let mut agent = w.client();
    w.call(&mut agent, hello("Codex", Some(link.token)))
        .unwrap();
    let source = tally("One", 1);
    w.module(&mut agent, put("tally", &source, None, LivePlace::Right));
    w.c.show_live_news("t1", 0, LiveNews::default());
    assert_eq!(w.c.live_news().unwrap().modules, [TALLY]);

    let mark = w.c.live_mark();
    w.press(LiveCmd::Edit {
        module: TALLY.into(),
    });
    let tab = w.c.ws.active_buffer_id();
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.save(tab);
    assert_eq!(w.shown(), "Mine");
    w.c.show_live_news("t1", mark, LiveNews::default());
    assert!(w.c.live_news().unwrap().modules.is_empty());
}

#[test]
fn the_person_saves_their_own_version_and_the_agent_builds_on_it() {
    let (mut w, mut agent, tab) = Window::editing("live-edit", &tally("One", 1));
    assert_eq!(w.code(tab), tally("One", 1));
    assert_eq!(w.tab(tab).language(), LanguageId::Morrow);
    assert!(!w.unsaved(tab));
    w.until("the colours", |w| {
        let shown = w.c.decorations.get(&tab);
        shown.is_some_and(|d| !d.syntax_runs_by_line.is_empty())
    });
    w.click(TALLY, "add");
    w.click(TALLY, "add");

    // The window goes on while the worker is busy, and what is typed then is not lost.
    w.retype(tab, "\"One\"", "\"Mine\"");
    let release = w.c.hold_worker(true);
    w.line(":w");
    assert!(w.unsaved(tab) && w.shown() == "One");
    w.retype(tab, "\"Mine\"", "\"Next\"");
    drop(release);
    w.until("the version of the person", |w| w.shown() == "Mine");
    assert_eq!(w.state(TALLY), r#"{"count":2}"#, "state is carried over");
    assert!(w.unsaved(tab) && w.code(tab).contains("\"Next\""));
    w.save(tab);
    assert_eq!(w.shown(), "Next");
    let last = w.ui().changes.last().unwrap();
    assert!(last.yours && last.client == "You" && last.generation == 3);
    assert_eq!(w.ui().clients[0].activity, "changed tally", "not by itself");
    assert!(w.status_text().contains("your version"));
    assert!(w.files().iter().all(|(_, text)| !text.contains("\"Next\"")));

    // An agent that has not seen it cannot replace it.
    let e = w.refused(&mut agent, change("tally", &tally("Old", 1), 1));
    assert_eq!((e.code, e.current), (LiveErrorCode::Stale, Some(3)));
    assert!(e.message.contains("the person wrote"), "{}", e.message);
    for request in [
        LiveRequest::Undo {
            name: Some("tally".into()),
        },
        LiveRequest::Remove {
            name: "tally".into(),
        },
    ] {
        assert_eq!(w.refused(&mut agent, request).code, LiveErrorCode::Denied);
    }
    assert_eq!(w.shown(), "Next");
    let source = w.source(&mut agent, "tally");
    assert!(source.contains("\"Next\""), "it gets the person's text");

    // The tab goes along with what it makes of it, and nothing moves under the caret.
    let caret = source.find("text: ").unwrap();
    let pane = w.c.ws.active_pane_id();
    w.c.ws.pane_mut(pane).unwrap().selections = zeile_core::SelectionSet::single(ByteOffset(caret));
    let newer = source.replace("import editor\n", "import editor\n// A note.\n");
    w.module(&mut agent, change("tally", &newer, 3));
    w.frame();
    assert_eq!(w.code(tab), newer);
    assert!(!w.unsaved(tab));
    let doc = w.tab(tab).text().clone();
    let at = w.c.ws.active_pane().selections.primary().cursor(&doc);
    assert_eq!(at.0, newer.find("text: ").unwrap());

    // What the agent did itself it can take back. The tab shows what runs again.
    let undo = LiveRequest::Undo { name: None };
    w.call(&mut agent, undo.clone()).unwrap();
    w.frame();
    assert_eq!(w.code(tab), source);
    assert_eq!(w.refused(&mut agent, undo).code, LiveErrorCode::Denied);
}

#[test]
fn a_version_that_does_not_work_changes_nothing_and_shows_where() {
    let (mut w, _agent, tab) = Window::editing("live-edit-broken", &tally("One", 1));
    w.click(TALLY, "add");
    let good = w.code(tab);
    let line = 1 + good.lines().position(|l| l.contains("button(")).unwrap();
    w.retype(tab, "\"Add\"", "Ad");
    w.line(":w");
    w.until("the error", |w| w.toasted("Tally was not changed"));
    assert!(w.toasted(&format!("Line {line}: ")), "{:?}", w.c.toasts());
    assert_eq!(w.marks(tab), [line]);
    assert!(w.unsaved(tab) && w.code(tab).contains("Ad,"));
    assert_eq!((w.shown(), w.ui().changes.len()), ("One".into(), 1));
    assert_eq!(w.state(TALLY), r#"{"count":1}"#);

    // The marks follow the text until it works, without another save.
    w.retype(tab, "import editor\n", "import editor\n\n");
    w.until("the mark one line down", |w| w.marks(tab) == [line + 1]);
    assert!(w.status_text().starts_with("tally was not changed: "));
    w.retype(tab, "Ad,", "\"Plus\",");
    // What it said was wrong is no longer wrong.
    w.until("a clean text", |w| w.status_text().is_empty());
    assert!(w.marks(tab).is_empty());
    assert!(w.unsaved(tab), "checking is not saving");
    w.save(tab);
    assert_eq!(w.state(TALLY), r#"{"count":1}"#);

    // A test that fails refuses it too, and is run again as the text changes.
    let end = w.code(tab);
    let test = format!("{end}\ntest \"sum\" {{ assert_eq(1, 2) }}\n");
    w.retype(tab, &end, &test);
    w.line(":w");
    w.until("the failed test", |w| !w.marks(tab).is_empty());
    assert_eq!(w.ui().changes.len(), 2);
    w.retype(tab, "assert_eq(1, 2)", "assert_eq(1, 3)");
    w.until("the test again", |w| !w.marks(tab).is_empty());
    w.retype(tab, "assert_eq(1, 3)", "assert_eq(1, 1)");
    w.until("a test that passes", |w| w.marks(tab).is_empty());
    w.save(tab);
}

#[test]
fn the_error_behind_the_others_is_the_one_that_is_named() {
    let (mut w, mut agent, tab) = Window::editing("live-edit-cause", &tally("One", 1));
    let source = w.code(tab);
    let line = 1 + source.lines().position(|l| l.contains("\"Add\"")).unwrap();
    w.retype(tab, "\"Add\", ", "\"Add\", ), ");
    w.line(":w");
    w.until("the error", |w| w.toasted("Tally was not changed"));
    // The compiler also complains about the function around it, which begins earlier.
    assert!(w.marks(tab).len() > 1 && w.marks(tab)[0] < line);
    let named = format!("Line {line}: expected");
    assert!(w.toasted(&named), "{:?}", w.c.toasts());
    let e = w.refused(&mut agent, change("tally", &w.code(tab), 1));
    let first = &e.diagnostics[0];
    assert_eq!(first.line, u32::try_from(line).unwrap());
    assert!(e.message.contains(&first.message), "{e:?}");
}

#[test]
fn nothing_replaces_unsaved_text_but_the_person() {
    let (mut w, mut agent, tab) = Window::editing("live-edit-both", &tally("One", 1));
    let (mine, theirs) = (tally("Mine", 1), tally("Theirs", 1));
    let both = |w: &mut Window, agent: &mut LiveClient| {
        let base = w.status(agent).modules[0].generation;
        w.source(agent, "tally");
        w.module(agent, change("tally", &tally("Theirs", 1), base));
        w.frame();
    };
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.retype(tab, "\"One\"", "\"Mine\"");
    assert_eq!(w.code(tab), mine);
    both(&mut w, &mut agent);
    assert_eq!(w.code(tab), mine);
    assert!(w.status_text().contains("Your text stays"));
    assert!(w.c.conflict().is_none(), "no question before it matters");

    let asked = ConflictBanner {
        path: "tally".into(),
        live: Some("Claude Code".into()),
    };
    w.line(":w");
    assert_eq!(w.c.conflict(), Some(&asked));
    assert_eq!((w.code(tab), w.shown()), (mine.clone(), "Theirs".into()));
    let decide = |w: &mut Window, theirs| {
        w.c.command(UiCommand::ConflictDecision {
            reload_from_disk: theirs,
        });
        w.frame();
        assert!(w.c.conflict().is_none());
    };
    decide(&mut w, true);
    assert_eq!(w.code(tab), theirs);
    assert!(!w.unsaved(tab));
    // Their own text is one undo away.
    w.line(":undo");
    assert!(w.unsaved(tab) && w.code(tab) == mine);
    w.save(tab);
    assert_eq!(w.shown(), "Mine");

    w.retype(tab, "\"Mine\"", "\"More\"");
    both(&mut w, &mut agent);
    w.line(":w");
    assert_eq!(w.c.conflict(), Some(&asked));
    decide(&mut w, false);
    w.until("the person's version", |w| w.shown() == "More");
    // The agent's version is one undo away.
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.shown(), "Theirs");
    assert_eq!(w.code(tab), theirs);

    // The commands every file has.
    w.retype(tab, "\"Theirs\"", "\"Mine\"");
    both(&mut w, &mut agent);
    assert!(!w.unsaved(tab) || w.code(tab) != theirs);
    let other = tally("Another", 1);
    let base = w.status(&mut agent).modules[0].generation;
    w.module(&mut agent, change("tally", &other, base));
    w.line(":w!");
    w.until("the person's version", |w| w.shown() == "Mine");
    w.retype(tab, "\"Mine\"", "\"Lost\"");
    w.line(":reload");
    assert!(!w.unsaved(tab) && w.code(tab).contains("\"Mine\""));

    // A change that is taken back before the person saves asks nothing.
    w.retype(tab, "\"Mine\"", "\"Last\"");
    both(&mut w, &mut agent);
    w.line(":w");
    assert!(w.c.conflict().is_some());
    w.press(LiveCmd::Undo { to: None });
    assert!(w.c.conflict().is_none());
    w.save(tab);
    assert_eq!(w.shown(), "Last");
}

#[test]
fn a_tab_outlives_its_module_and_a_kept_one_becomes_its_file() {
    let (mut w, mut agent, tab) = Window::editing("live-edit-life", &tally("One", 1));
    // Pause: the text can change, but nothing runs.
    w.press(LiveCmd::Pause);
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.line(":w");
    assert!(w.status_text().contains("paused"));
    assert!(w.unsaved(tab));
    w.press(LiveCmd::Resume);
    w.save(tab);
    assert_eq!(w.shown(), "Mine");

    // Undo takes the person's own change back, and the tab with it.
    w.press(LiveCmd::Undo { to: None });
    assert!(w.code(tab).contains("\"One\"") && !w.unsaved(tab));
    w.line(":undo");
    w.save(tab);
    assert_eq!(w.shown(), "Mine");

    // Keep: the tab goes on as the file, with the edits that were not saved yet.
    w.retype(tab, "\"Mine\"", "\"Later\"");
    w.press(LiveCmd::Keep { module: None });
    w.approve("tally");
    let file = w.dir.join("config/plugins/tally.mr");
    assert_eq!(w.tab(tab).path(), Some(file.as_path()));
    assert!(w.unsaved(tab) && w.code(tab).contains("\"Later\""));
    assert!(std::fs::read_to_string(&file).unwrap().contains("\"Mine\""));
    w.line(":w");
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("\"Later\"")
    );

    // End: nothing else has the person's version now, so the window asks before it goes.
    let other = tally("Other", 1);
    w.module(&mut agent, put("other", &other, None, LivePlace::Left));
    w.line(":live edit other");
    let tab = w.c.ws.active_buffer_id();
    w.retype(tab, "\"Other\"", "\"Kept safe\"");
    w.save(tab);
    w.press(LiveCmd::End { session: None });
    assert_eq!(w.tab(tab).title(), "other.mr");
    assert!(w.unsaved(tab) && w.code(tab).contains("\"Kept safe\""));
    assert!(!w.c.on_close_request());
    w.key(KeyInput::new(LogicalKey::Escape));
    w.line(":w");
    assert!(w.unsaved(tab), "it has no file yet");
    let path = w.dir.join("work/mine.mr");
    w.line(&format!(":w {}", path.display()));
    assert!(!w.unsaved(tab) && path.is_file());
}

#[test]
fn a_module_that_goes_or_comes_back_is_not_mistaken_for_another() {
    let (mut w, mut agent, tab) = Window::editing("live-edit-gone", &tally("One", 1));
    let remove = LiveRequest::Remove {
        name: "tally".into(),
    };
    w.retype(tab, "\"One\"", "\"Mine\"");
    // It goes while the person's version is on its way, and another takes its name.
    let release = w.c.hold_worker(true);
    w.line(":w");
    w.call(&mut agent, remove).unwrap();
    let id = agent
        .send(put("tally", &tally("New", 1), None, LivePlace::Right))
        .unwrap();
    drop(release);
    w.wait(&mut agent, id).unwrap();
    assert_eq!(w.shown(), "New");
    assert!(w.unsaved(tab) && w.code(tab).contains("\"Mine\""));
    assert_eq!(w.tab(tab).title(), "tally.mr", "it belongs to nothing now");
    // The new one opens in a tab of its own.
    w.line(":live edit");
    assert_ne!(w.c.ws.active_buffer_id(), tab);
    assert!(w.text().contains("\"New\""));
}

#[test]
fn more_than_the_module_may_do_asks_and_a_no_keeps_the_text() {
    let (mut w, _agent, tab) = Window::editing("live-edit-ask", &tally("One", 1));
    let reads = acting(
        "editor.terminal_snapshot_json",
        "let _ = editor.terminal_snapshot_json()",
    );
    for allowed in [false, false, true] {
        let old = w.code(tab);
        if old != reads {
            w.retype(tab, &old, &reads);
        }
        w.line(":w");
        w.until("the question", |w| w.status_text().contains("permission"));
        assert!(w.unsaved(tab), "nothing runs it yet");
        w.rest();
        let ask = w.c.capability_prompt().expect("it asks").ask.clone();
        let ask = ask.unwrap();
        assert_eq!(ask.title, "Let the tally panel read your terminal?");
        assert!(ask.detail.starts_with("The code you saved"));
        if allowed {
            w.say_yes();
        } else {
            w.rest();
            w.say_no();
        }
        w.until("the answer", |w| {
            w.c.plugins.pending_approvals().is_empty() && (w.shown() == "Acting") == allowed
        });
        assert_eq!(w.code(tab), reads, "their text stays");
        assert_eq!(w.unsaved(tab), !allowed);
    }
    let last = w.ui().changes.last().unwrap();
    assert!(last.yours && last.state == LiveChangeState::Applied);
    assert_eq!(w.ui().changes.len(), 2);
}

#[test]
fn a_version_of_the_person_that_keeps_failing_goes_back_without_their_text() {
    let mut w = Window::open("live-edit-rollback");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let good = item("status", "good");
    w.module(&mut agent, put("lines", &good, None, LivePlace::Surfaces));
    let note = w.c.ws.active_buffer_id();
    w.line(":live edit lines");
    let tab = w.c.ws.active_buffer_id();
    // It works for the code and fails for the short note.
    w.retype(
        tab,
        "    editor.PluginView(title: \"Item\"",
        "    let _ = 100 / (editor.line_count() / 5)\n    editor.PluginView(title: \"Item\"",
    );
    w.save(tab);
    let mine = w.code(tab);
    w.c.ws.show_buffer(note);
    w.key(KeyInput::char('i'));
    w.key(KeyInput::char('x'));
    w.until("the rollback", |w| {
        let last = w.ui().changes.last().unwrap();
        matches!(last.state, LiveChangeState::RolledBack(_))
    });
    w.frame();
    assert_eq!(w.code(tab), mine);
    assert!(w.unsaved(tab), "it does not run, so it is not saved");
    // Another try is written against what runs now.
    w.c.ws.show_buffer(tab);
    w.retype(tab, "/ 5)", "/ 1)");
    w.save(tab);
    assert!(w.c.conflict().is_none());
}

#[test]
fn the_code_is_reached_from_the_palette_and_a_command() {
    let mut w = Window::open("live-edit-ways");
    w.line(":live edit");
    assert!(w.status_text().contains("no live module"));
    let mut agent = w.granted("Agent", LiveScope::Interface);
    for name in ["tally", "other"] {
        let source = tally(name, 1);
        w.module(&mut agent, put(name, &source, None, LivePlace::Right));
    }
    w.line(":live edit");
    assert_eq!(w.tab(w.c.ws.active_buffer_id()).title(), "other.mr (live)");
    w.line(":live edit nothing");
    assert!(w.status_text().contains("named nothing"));

    w.c.open_command_palette();
    for c in "edit live tally".chars() {
        w.key(KeyInput::char(c));
    }
    w.key(KeyInput::new(LogicalKey::Enter));
    let tab = w.c.ws.active_buffer_id();
    assert_eq!(w.tab(tab).title(), "tally.mr (live)");
    // The same module has one tab.
    let count = w.c.ws.buffers().count();
    w.line(":live edit other");
    w.line(":live edit tally");
    assert_eq!(w.c.ws.active_buffer_id(), tab);
    assert_eq!(w.c.ws.buffers().count(), count);
    // Every tab is saved together.
    w.retype(tab, "\"tally\"", "\"both\"");
    w.line(":wa");
    w.until("the save", |w| !w.unsaved(tab));
    assert_eq!(w.shown(), "both");
    // Closed while unsaved, it asks first.
    w.retype(tab, "\"both\"", "\"lost\"");
    w.c.close_buffer(tab);
    assert!(w.c.text_doc(tab).is_some() && w.toasted("has unsaved changes"));
}

#[test]
fn a_save_that_finishes_late_leaves_a_copy_that_is_saved() {
    let (mut w, _agent, tab) = Window::editing("live-edit-copy", &tally("One", 1));
    w.retype(tab, "\"One\"", "\"Mine\"");
    let release = w.c.hold_worker(true);
    w.line(":w");
    w.retype(tab, "\"Mine\"", "\"More\"");
    let path = w.dir.join("work/copy.mr");
    w.line(&format!(":w {}", path.display()));
    assert!(!w.unsaved(tab));
    drop(release);
    w.until("the version of the person", |w| w.shown() == "Mine");
    w.frame();
    assert!(!w.unsaved(tab), "the file has this text");
}

#[test]
fn a_save_that_finishes_late_marks_only_its_own_tab() {
    for switch in [false, true] {
        let (mut w, _agent, tab) = Window::editing("live-edit-late", &tally("One", 1));
        w.retype(tab, "\"One\"", "\"Mine\"");
        let sent = w.tab(tab).revision();
        let release = w.c.hold_worker(true);
        w.line(":w");
        let path = w.dir.join("work/mine.mr");
        w.line(&format!(":w {}", path.display()));
        let other = if switch {
            let next = w.dir.join("next");
            std::fs::create_dir_all(&next).unwrap();
            // The session of the next project would go to the state directory of the user.
            w.c.opts.session_path = None;
            w.c.open_recent_project(&next.display().to_string());
            let note = next.join("note.txt");
            std::fs::write(&note, "text").unwrap();
            // The buffers of the next project get the same ids again.
            while w.c.text_doc(tab).is_none() {
                w.c.open_scratch("filler", "", LanguageId::Plain);
            }
            tab
        } else {
            tab
        };
        while w.tab(other).revision() < sent || !w.unsaved(other) {
            let end = w.code(other).len();
            let edit = Edit::new(ByteOffset(end), ByteOffset(end), "!");
            let change = Transaction::new(ChangeSet::new(vec![edit]).unwrap());
            w.c.ws.apply_transaction(other, &change).unwrap();
        }
        assert_eq!(w.tab(other).revision() == sent, switch);
        drop(release);
        w.until("the version of the person", |w| w.shown() == "Mine");
        w.frame();
        assert!(w.unsaved(other), "switched: {switch}");
        // The code is still there for a tab of its own.
        w.line(":live edit tally");
        assert!(w.text().contains("\"Mine\""));
    }
}

#[test]
fn keep_leaves_unsaved_edits_in_the_file_of_the_plugin() {
    for newer in [false, true] {
        let (mut w, mut agent, tab) = Window::editing("live-edit-unsaved", &tally("One", 1));
        w.retype(tab, "\"One\"", "\"Mine\"");
        if newer {
            w.module(&mut agent, change("tally", &tally("Theirs", 1), 1));
        }
        let runs = w.shown();
        w.press(LiveCmd::Keep { module: None });
        w.approve("tally");
        let file = w.dir.join("config/plugins/tally.mr");
        let written = || std::fs::read_to_string(&file).unwrap();
        assert_eq!(w.tab(tab).path(), Some(file.as_path()));
        assert!(w.unsaved(tab) && w.code(tab).contains("\"Mine\""));
        assert_eq!(written(), tally(&runs, 1));
        assert_eq!(w.title("tally"), Some(runs.clone()));
        assert!(w.toasted("Kept tally: This is the version that ran."));

        // What the agent wrote since the person began is not replaced without a question.
        w.line(":w");
        assert_eq!(w.c.conflict().is_some(), newer);
        if newer {
            assert_eq!(written(), tally("Theirs", 1));
            w.line(":w!");
        }
        assert_eq!(written(), w.code(tab));
        assert!(!w.unsaved(tab));
        w.c.reload_plugins();
        w.until("the saved version", |w| {
            w.title("tally").as_deref() == Some("Mine")
        });
    }
}

#[test]
fn keep_never_takes_a_file_somebody_changed_for_the_kept_code() {
    for edited in [false, true] {
        let (mut w, _agent, tab) = Window::editing("live-edit-kept", &tally("One", 1));
        w.press(LiveCmd::Keep { module: None });
        w.until("the prompt", |w| w.c.capability_prompt().is_some());
        if edited {
            w.retype(tab, "\"One\"", "\"Mine\"");
        }
        let file = w.dir.join("config/plugins/tally.mr");
        let outside = tally("Outside", 1);
        std::fs::write(&file, &outside).unwrap();
        w.say_yes();
        w.frame();
        // The file is somebody else's, so the module and its tab stay what they were.
        assert_eq!(std::fs::read_to_string(&file).unwrap(), outside);
        assert!(w.toasted("Could not keep tally") && w.docked(TALLY));
        assert_eq!(w.tab(tab).title(), "tally.mr (live)");
        assert_eq!(
            (w.unsaved(tab), w.code(tab).contains("Mine")),
            (edited, edited)
        );
    }
}

#[test]
fn text_that_waits_for_a_yes_is_not_saved_yet() {
    let (mut w, _agent, tab) = Window::editing("live-edit-waits", &tally("One", 1));
    let reads = acting(
        "editor.terminal_snapshot_json",
        "let _ = editor.terminal_snapshot_json()",
    );
    w.retype(tab, &tally("One", 1), &reads);
    w.line(":w");
    w.until("the question", |w| w.status_text().contains("permission"));
    // Closing it now would leave the text to an answer that may be no.
    w.c.close_buffer(tab);
    assert!(w.c.text_doc(tab).is_some() && w.toasted("has unsaved changes"));
    assert!(!w.c.on_close_request());
    w.key(KeyInput::new(LogicalKey::Escape));
    // Saving again reminds them and sends nothing.
    w.line(":w");
    assert_eq!(w.ui().changes.len(), 2);
    // Taking it back keeps the text, written against what runs.
    w.press(LiveCmd::Undo { to: None });
    assert!(w.unsaved(tab) && w.code(tab) == reads);
    w.line(":w");
    w.until("the question", |w| w.status_text().contains("permission"));
    assert!(w.c.conflict().is_none());
    // What they type while it waits is not part of what they allow.
    w.retype(tab, "\"Go\"", "\"Now\"");
    w.say_yes();
    w.until("the yes", |w| w.shown() == "Acting");
    w.frame();
    assert!(w.unsaved(tab));
    w.save(tab);
}

#[test]
fn an_agent_cannot_take_the_persons_version_away_behind_a_question() {
    let (mut w, mut agent, tab) = Window::editing("live-edit-behind", &tally("One", 1));
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.save(tab);
    let base = 2;
    let reads = acting(
        "editor.terminal_snapshot_json",
        "let _ = editor.terminal_snapshot_json()",
    );
    w.source(&mut agent, "tally");
    w.module(&mut agent, change("tally", &reads, base));
    let remove = LiveRequest::Remove {
        name: "tally".into(),
    };
    let e = w.refused(&mut agent, remove.clone());
    assert_eq!(e.code, LiveErrorCode::Denied, "{}", e.message);
    // Its own change it can take back, and only that.
    let undo = LiveRequest::Undo {
        name: Some("tally".into()),
    };
    w.call(&mut agent, undo.clone()).unwrap();
    assert!(w.c.plugins.pending_approvals().is_empty());
    for request in [undo, remove] {
        assert_eq!(w.refused(&mut agent, request).code, LiveErrorCode::Denied);
    }
    assert_eq!(w.shown(), "Mine");
}

#[test]
fn who_wrote_a_version_outlasts_the_timeline() {
    let (mut w, mut agent, tab) = Window::editing("live-edit-long", &tally("One", 1));
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.save(tab);
    for n in 0..super::super::MAX_CHANGES {
        let shown = json!({ "line_numbers": n % 2 == 0 });
        w.style(&mut agent, shown).unwrap();
    }
    assert!(w.ui().changes.iter().all(|c| !c.yours));
    let remove = LiveRequest::Remove {
        name: "tally".into(),
    };
    assert_eq!(w.refused(&mut agent, remove).code, LiveErrorCode::Denied);
    assert_eq!(w.shown(), "Mine");
}

#[test]
fn the_persons_version_may_do_what_the_session_may_do_now() {
    let mut w = Window::open("live-edit-scope");
    let mut agent = w.granted("Agent", LiveScope::Edit);
    let source = tally("One", 1);
    w.module(&mut agent, put("tally", &source, None, LivePlace::Right));
    drop(agent);
    w.until("the goodbye", |w| {
        w.ui().clients.iter().all(|c| c.name != "Agent")
    });
    let _agent = w.granted("Agent", LiveScope::Interface);
    w.line(":live edit tally");
    let tab = w.c.ws.active_buffer_id();
    let edits = acting(
        "editor.propose_edit, editor.buffer_id",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
    );
    w.retype(tab, &source, &edits);
    w.line(":w");
    w.until("the answer", |w| !w.status_text().contains("Checking"));
    assert!(w.status_text().contains("your permission"));
    assert_eq!(w.shown(), "One");
}

#[test]
fn an_agent_has_to_read_what_the_person_wrote() {
    let (mut w, mut agent, tab) = Window::editing("live-edit-read", &tally("One", 1));
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.save(tab);
    let old = tally("Old", 1);
    // The number of the current version does not make up for not knowing it.
    for base in [1, 2, 2] {
        let e = w.refused(&mut agent, change("tally", &old, base));
        assert_eq!((e.code, e.current), (LiveErrorCode::Stale, Some(2)));
        assert!(e.message.contains("the person wrote"), "{}", e.message);
    }
    assert_eq!(w.shown(), "Mine");
    w.source(&mut agent, "tally");
    w.module(&mut agent, change("tally", &old, 2));
    // A version it has read stays read when it comes back, and one it has not does not.
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.shown(), "Mine");
    w.retype(tab, "\"Mine\"", "\"Next\"");
    w.save(tab);
    let e = w.refused(&mut agent, change("tally", &old, 5));
    assert_eq!((e.code, e.current), (LiveErrorCode::Stale, Some(5)));
    w.press(LiveCmd::Undo { to: None });
    w.module(&mut agent, change("tally", &old, 6));
}

#[test]
fn saving_everything_tells_what_was_not_written() {
    let (mut w, _agent, tab) = Window::editing("live-edit-all", &tally("One", 1));
    let note = w.dir.join("work/note.txt");
    let id = w.c.buffer_for_path(&note).unwrap();
    w.retype(id, "one", "mine");
    std::fs::write(&note, "somebody else").unwrap();
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.line(":wa");
    w.until("the save", |w| !w.unsaved(tab));
    assert!(w.toasted("file changed on disk"), "{:?}", w.c.toasts());
    assert!(w.unsaved(id));
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "somebody else");
}

#[test]
fn a_question_about_a_live_tab_goes_when_it_becomes_a_file() {
    let (mut w, mut agent, tab) = Window::editing("live-edit-detach", &tally("One", 1));
    for polled in [false, true] {
        w.line(":live edit tally");
        let tab = if polled {
            w.c.ws.active_buffer_id()
        } else {
            tab
        };
        w.retype(tab, "    ]))", "    ])) // Mine.");
        let source = w.source(&mut agent, "tally");
        let base = w.status(&mut agent).modules[0].generation;
        let newer = source.replace("import editor\n", "import editor\n// Theirs.\n");
        w.module(&mut agent, change("tally", &newer, base));
        w.line(":w");
        assert!(w.c.conflict().is_some());
        let path = w.dir.join(format!("work/mine_{polled}.mr"));
        w.c.ws
            .execute_command_line(&format!("w {}", path.display()));
        w.retype_quietly(tab, "// Mine.", "// Mine, later.");
        if polled {
            w.frame();
            assert!(w.c.conflict().is_none());
        }
        w.c.command(UiCommand::ConflictDecision {
            reload_from_disk: true,
        });
        assert!(w.code(tab).contains("// Mine, later."));
        w.frame();
    }
}

#[test]
fn quitting_asks_for_code_that_only_this_window_has() {
    let (mut w, mut agent, tab) = Window::editing("live-edit-quit", &tally("One", 1));
    assert!(w.c.on_close_request(), "the agent wrote it");
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.save(tab);
    let asked = |w: &mut Window| {
        let asked = w.c.quit_confirm().cloned();
        w.key(KeyInput::new(LogicalKey::Escape));
        assert!(!w.c.quit_requested());
        asked.is_some_and(|q| q.dirty == 0 && q.live == ["tally"] && q.message().contains("Keep"))
    };
    assert!(!w.c.on_close_request() && asked(&mut w));
    for line in [":q", ":qa"] {
        w.line(line);
        assert!(asked(&mut w), "{line}");
    }
    // The code outlives its tab, and so does the question.
    w.c.close_buffer(tab);
    assert!(w.c.text_doc(tab).is_none());
    assert!(!w.c.on_close_request() && asked(&mut w));

    // What the agent made of it since is not the person's any more.
    let theirs = w
        .source(&mut agent, "tally")
        .replace("\"Mine\"", "\"Theirs\"");
    w.module(&mut agent, change("tally", &theirs, 2));
    assert!(w.c.on_close_request());
    w.press(LiveCmd::Undo { to: None });
    assert!(!w.c.on_close_request() && asked(&mut w));

    // Kept, it is safe.
    w.press(LiveCmd::Keep { module: None });
    w.approve("tally");
    assert!(w.c.on_close_request());
    w.line(":q");
    assert!(w.c.quit_requested());
}

#[test]
fn a_forced_quit_asks_nothing() {
    let (mut w, _agent, tab) = Window::editing("live-edit-force", &tally("One", 1));
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.save(tab);
    w.line(":q!");
    assert!(w.c.quit_requested() && w.c.quit_confirm().is_none());
}

#[test]
fn code_that_is_too_long_is_not_sent() {
    let (mut w, _agent, tab) = Window::editing("live-edit-size", &tally("One", 1));
    let end = w.code(tab);
    let long = format!("{end}// {}\n", "x".repeat(MAX_LIVE_SOURCE_BYTES));
    w.retype(tab, &end, &long);
    w.line(":w");
    let limit = format!("{} KiB is the most", MAX_LIVE_SOURCE_BYTES / 1024);
    assert!(w.status_text().contains(&limit), "{}", w.status_text());
    assert_eq!(w.c.live.work.awaited(), 0);
    assert!(w.unsaved(tab));
}

#[test]
fn whoever_goes_on_has_to_read_what_the_person_wrote() {
    let mut w = Window::open("live-edit-new-reader");
    let link = w.c.live_link("t1", LiveScope::Interface).unwrap();
    let mut agent = w.client();
    w.call(&mut agent, hello("One", Some(link.token))).unwrap();
    w.module(
        &mut agent,
        put("tally", &tally("One", 1), None, LivePlace::Right),
    );
    w.line(":live edit tally");
    let tab = w.c.ws.active_buffer_id();
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.save(tab);
    w.until("the version", |w| w.title(TALLY).as_deref() == Some("Mine"));
    w.source(&mut agent, "tally");

    // Another agent knows the generation and not the text.
    w.c.revoke_live_link("t1");
    w.c.hand_over_live("t1", "t2");
    let link = w.c.live_link("t2", LiveScope::Interface).unwrap();
    let mut other = w.client();
    w.call(&mut other, hello("Two", Some(link.token))).unwrap();
    let base = w.status(&mut other).modules[0].generation;
    let next = tally("Two", 1);
    let e = w.refused(&mut other, change("tally", &next, base));
    assert_eq!(e.code, LiveErrorCode::Stale);
    w.source(&mut other, "tally");
    // The next turn of the same agent remembers it.
    let link = w.c.live_link("t2", LiveScope::Interface).unwrap();
    let mut other = w.client();
    w.call(&mut other, hello("Two", Some(link.token))).unwrap();
    w.module(&mut other, change("tally", &next, base));
}

#[test]
fn a_client_that_comes_back_has_to_read_again() {
    let (mut w, mut agent, tab) = Window::editing("live-edit-back", &tally("One", 1));
    w.retype(tab, "\"One\"", "\"Mine\"");
    w.save(tab);
    w.until("the version", |w| w.title(TALLY).as_deref() == Some("Mine"));
    w.source(&mut agent, "tally");
    drop(agent);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    // Anyone can use that name.
    let mut other = w.granted("Claude Code", LiveScope::Interface);
    let base = w.status(&mut other).modules[0].generation;
    let e = w.refused(&mut other, change("tally", &tally("Two", 1), base));
    assert_eq!(e.code, LiveErrorCode::Stale);
}
