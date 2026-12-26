//! An agent changes a plugin the person kept from a live session.

use super::*;

fn ask_source(name: &str) -> LiveRequest {
    LiveRequest::Source { name: name.into() }
}

fn look(name: &str) -> LiveRequest {
    LiveRequest::Look {
        name: Some(name.into()),
    }
}

/// A window where the person kept `source` as `name`, at the right.
fn kept(test: &str, name: &str, source: &str) -> (Window, LiveClient) {
    let mut w = Window::open(test);
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(&mut agent, put(name, source, None, LivePlace::Right));
    w.press(LiveCmd::Keep { module: None });
    w.approve(name);
    assert!(w.docked(name));
    (w, agent)
}

impl Window {
    /// The agent finds the kept plugin, reads it and sends the next version, as the guide
    /// says.
    fn change_kept(&mut self, agent: &mut LiveClient, name: &str, source: &str) -> LiveModule {
        let status = self.status(agent);
        let known = status.kept.iter().find(|k| k.name == name);
        let base = known.expect("the status lists it").generation;
        self.call(agent, ask_source(name)).unwrap();
        self.module(agent, change(name, source, base))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("config/plugins/{name}.mr"))
    }

    fn on_disk(&self, name: &str) -> String {
        std::fs::read_to_string(self.file(name)).unwrap()
    }

    fn told(&self) -> String {
        let toasts = self.c.toasts();
        let told = toasts
            .iter()
            .map(|t| format!("{}: {}\n", t.title, t.detail));
        told.collect()
    }

    pub(super) fn undo(&mut self) {
        self.press(LiveCmd::Undo { to: None });
    }
}

#[test]
fn a_wish_about_a_kept_panel_changes_that_panel() {
    let source = tally("Kept", 1);
    let (mut w, mut agent) = kept("live-kept", "tally", &source);
    w.click("tally", "add");
    // It is neither replaced unread nor built a second time by accident.
    let next = tally("Next", 5);
    let e = w.refused(&mut agent, put("tally", &next, None, LivePlace::Right));
    let base = e.current.expect("the generation to build on");
    assert_eq!(e.code, LiveErrorCode::Stale);
    assert!(e.message.contains("read its source"), "{e:?}");
    w.refused(&mut agent, change("tally", &next, base));
    assert!(w.docked("tally") && w.state("tally") == r#"{"count":1}"#);
    let read = w.call(&mut agent, ask_source("tally")).unwrap();
    assert!(matches!(read, LiveAnswer::Text { text } if text == source));

    let module = w.module(&mut agent, change("tally", &next, base));
    assert_eq!(
        (module.name.as_str(), module.generation, &module.place),
        ("live_tally", base + 1, &LivePlace::Right)
    );
    // One panel, in its place, with its state.
    assert!(w.docked("live_tally") && !w.docked("tally"));
    assert_eq!(w.c.chrome().layout.panels.len(), 1);
    assert!(w.status(&mut agent).kept.is_empty());
    w.click("live_tally", "add");
    assert_eq!(w.state("live_tally"), r#"{"count":6}"#);

    let undo = LiveRequest::Undo { name: None };
    let back = w.module(&mut agent, undo);
    assert_eq!((back.name.as_str(), back.generation), ("tally", base));
    assert!(w.docked("tally") && !w.docked("live_tally"));
    w.click("tally", "add");
    assert_eq!(w.state("tally"), r#"{"count":2}"#);

    // The end of the session brings it back too.
    w.change_kept(&mut agent, "tally", &next);
    assert_eq!(w.state("live_tally"), r#"{"count":2}"#);
    w.press(LiveCmd::End { session: None });
    assert!(w.docked("tally") && w.on_disk("tally") == source);
}

#[test]
fn timers_and_saved_data_go_on_under_a_change_and_after_it() {
    let (mut w, mut agent) = kept("live-kept-goes-on", "clock", CLOCK);
    let ticks = |w: &Window, name: &str| w.state(name).parse::<u32>().unwrap();
    let goes_on = |w: &mut Window, name: &str| {
        let now = ticks(w, name);
        w.until(name, |w| ticks(w, name) > now);
    };
    w.click("clock", "go");
    goes_on(&mut w, "clock");
    let next = CLOCK.replace("\"Go\"", "\"Start\"");
    w.change_kept(&mut agent, "clock", &next);
    goes_on(&mut w, "live_clock");
    let rested = ticks(&w, "clock");
    goes_on(&mut w, "live_clock");
    assert_eq!(ticks(&w, "clock"), rested, "it rests");
    w.undo();
    goes_on(&mut w, "clock");
    // The same when it becomes the next version of the plugin.
    w.change_kept(&mut agent, "clock", &next);
    w.press(LiveCmd::Keep { module: None });
    let kept = ticks(&w, "live_clock");
    w.approve("clock");
    assert!(ticks(&w, "clock") >= kept);
    goes_on(&mut w, "clock");
    assert_eq!(w.told(), "");
}

#[test]
fn what_a_kept_plugin_saved_is_there_for_its_next_version() {
    let (mut w, mut agent) = kept("live-kept-storage", "memo", MEMO);
    w.click("memo", "first");
    assert_eq!(w.title("memo").as_deref(), Some("first"));
    let next = MEMO.replace("\"sidebar\"", "\"sidebar \"");
    w.change_kept(&mut agent, "memo", &next);
    assert_eq!(w.title("live_memo").as_deref(), Some("first"));
    // What the change saves is not the plugin's until the person keeps it.
    w.click("live_memo", "second");
    assert_eq!(w.title("live_memo").as_deref(), Some("second"));
    w.undo();
    assert_eq!(w.title("memo").as_deref(), Some("first"));
    w.change_kept(&mut agent, "memo", &next);
    w.click("live_memo", "third");
    w.press(LiveCmd::Keep { module: None });
    w.approve("memo");
    assert_eq!(w.title("memo").as_deref(), Some("third"));
}

#[test]
fn keeping_the_change_replaces_the_plugin_once_the_person_agrees() {
    let source = tally("Kept", 1);
    let (mut w, mut agent) = kept("live-kept-replace", "tally", &source);
    let next = tally("Next", 5);
    w.change_kept(&mut agent, "tally", &next);
    let config = std::fs::read_to_string(w.dir.join("config/config.mr")).unwrap();

    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    let ask = w.c.capability_prompt().unwrap().ask.clone().unwrap();
    assert_eq!(ask.title, "Replace the tally panel you kept?");
    assert_eq!(ask.yes, "Replace");
    // A no changes nothing: Enter presses Deny until the person moves the choice.
    w.rest();
    w.key(KeyInput::new(LogicalKey::Enter));
    assert!(w.c.capability_prompt().is_none());
    assert!(w.docked("live_tally") && w.on_disk("tally") == source);

    w.click("live_tally", "add");
    w.press(LiveCmd::Keep { module: None });
    w.approve("tally");
    assert!(w.c.plugins.plugin("live_tally").is_none());
    assert_eq!(w.on_disk("tally"), next);
    assert!(w.docked("tally") && w.c.dock_panel("tally").unwrap().title == "Next");
    assert_eq!(w.state("tally"), r#"{"count":5}"#);
    let after = std::fs::read_to_string(w.dir.join("config/config.mr")).unwrap();
    assert_eq!(after, config, "it is there once, where it was");
    assert!(!w.file("tally_2").exists() && w.ui().changes.is_empty());

    // The lockfile knows, so the next session can go on from here.
    let lock = std::fs::read_to_string(w.dir.join("config/capabilities.json")).unwrap();
    assert!(lock.contains(&zeile_plugin_host::source_sha256(&next)));
    let third = tally("Third", 1);
    w.change_kept(&mut agent, "tally", &third);
    w.press(LiveCmd::Keep { module: None });
    // The agent goes on while the person reads. They get what they were asked about.
    let head = w.c.plugins.plugin("live_tally").unwrap().generation;
    w.module(&mut agent, change("tally", &tally("Fourth", 1), head));
    w.say_yes();
    assert_eq!(w.on_disk("tally"), third);
    assert!(w.docked("live_tally") && !w.docked("tally"));
    w.press(LiveCmd::End { session: None });
    assert_eq!(w.c.dock_panel("tally").unwrap().title, "Third");
}

#[test]
fn a_file_the_person_changed_is_never_replaced() {
    let (mut w, mut agent) = kept("live-kept-file", "tally", &tally("Kept", 1));
    let (next, mine) = (tally("Next", 1), tally("Mine", 1));
    w.change_kept(&mut agent, "tally", &next);
    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    // It changes while they read the question.
    std::fs::write(w.file("tally"), &mine).unwrap();
    w.say_yes();
    assert_eq!(w.on_disk("tally"), mine);
    assert!(w.docked("live_tally"));
    // Keep makes a second one then, and says so.
    w.press(LiveCmd::Keep { module: None });
    w.approve("tally_2");
    assert_eq!((w.on_disk("tally"), w.on_disk("tally_2")), (mine, next));

    // The agent hears where to work.
    w.c.reload_plugins();
    w.until("the reload", |w| {
        w.title("tally").as_deref() == Some("Mine")
    });
    assert!(
        w.status(&mut agent)
            .kept
            .iter()
            .all(|k| k.name == "tally_2")
    );
    let e = w.refused(&mut agent, ask_source("tally"));
    let path = w.file("tally").display().to_string();
    assert!(e.message.contains(&path), "{e:?}");
}

#[test]
fn a_pause_shows_what_is_installed() {
    let (mut w, mut agent) = kept("live-kept-pause", "tally", &tally("Kept", 1));
    w.change_kept(&mut agent, "tally", &tally("Next", 1));
    w.click("live_tally", "add");
    w.press(LiveCmd::Pause);
    assert!(w.docked("tally") && !w.docked("live_tally"));
    assert_eq!(w.state("tally"), r#"{"count":0}"#);
    w.press(LiveCmd::Resume);
    assert!(w.docked("live_tally") && !w.docked("tally"));
    assert_eq!(w.state("live_tally"), r#"{"count":1}"#);
}

#[test]
fn a_change_that_keeps_failing_brings_the_kept_one_back() {
    let (mut w, mut agent) = kept("live-kept-fails", "tally", &tally("Kept", 1));
    let failing = tally("Next", 1).replace(
        "detail: read(state).count.to_string()",
        "detail: (1 / (1 - read(state).count)).to_string()",
    );
    w.change_kept(&mut agent, "tally", &failing);
    w.click("live_tally", "add");
    w.until("the kept one", |w| w.docked("tally"));
    assert!(!w.docked("live_tally"));
    let toast = w.c.toasts().last().unwrap().detail.clone();
    assert!(toast.contains("the version you kept"), "{toast}");
}

#[test]
fn a_kept_plugin_is_looked_at_and_edited_by_name() {
    let source = tally("Kept", 1);
    let (mut w, mut agent) = kept("live-kept-look", "tally", &source);
    let module = w.module(&mut agent, look("tally"));
    assert_eq!((&*module.name, &module.place), ("tally", &LivePlace::Right));
    assert!(module.view.contains("Kept") && !module.layout.is_empty());
    let picture = LiveRequest::Picture {
        name: "tally".into(),
    };
    assert!(w.module(&mut agent, picture).picture.is_some());
    // The person edits its file: nothing live is needed for that.
    w.line(":live edit tally");
    let open = w.c.ws.active_document().and_then(|d| d.path());
    assert_eq!(open, Some(&*w.file("tally")));
    // The palette knows it too.
    w.line(":enew");
    w.c.open_command_palette();
    for c in "edit kept tally".chars() {
        w.key(KeyInput::char(c));
    }
    w.key(KeyInput::new(LogicalKey::Enter));
    let open = w.c.ws.active_document().and_then(|d| d.path());
    assert_eq!(open, Some(&*w.file("tally")));
}

#[test]
fn ending_a_change_says_that_the_kept_version_is_back() {
    let (mut w, mut agent) = kept("live-kept-tab", "tally", &tally("Kept", 1));
    w.change_kept(&mut agent, "tally", &tally("Next", 1));
    w.line(":live edit tally");
    let tab = w.c.ws.active_buffer_id();
    w.retype(tab, "\"Next\"", "\"Mine\"");
    w.save(tab);
    w.press(LiveCmd::End { session: None });
    assert!(w.docked("tally"));
    let said = w.status_text();
    assert!(said.contains("The tally you kept is back"), "{said}");
    assert!(w.unsaved(tab) && w.code(tab).contains("Mine"));
}

#[test]
fn a_kept_plugin_in_the_sidebar_changes_there() {
    let mut w = Window::open("live-kept-sidebar");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = tally("Kept", 1);
    w.module(&mut agent, put("tally", &source, None, LivePlace::Surfaces));
    w.press(LiveCmd::Keep { module: None });
    w.approve("tally");
    w.c.show_sidebar("tally");
    let open = |w: &Window| w.c.sidebar_plugin.clone().unwrap_or_default();
    assert_eq!(open(&w), "tally");
    w.change_kept(&mut agent, "tally", &tally("Next", 1));
    assert_eq!(open(&w), "live_tally");
    assert!(!w.docked("live_tally"));
    w.undo();
    assert_eq!(open(&w), "tally");
}

#[test]
fn a_closed_kept_panel_stays_closed_under_a_change_and_after_it() {
    let (mut w, mut agent) = kept("live-kept-closed", "tally", &tally("Kept", 1));
    let open = |w: &Window| {
        let names = w.c.open_panels();
        let ours = names.into_iter().filter(|n| n.ends_with("tally"));
        ours.collect::<Vec<_>>()
    };
    let close = |w: &mut Window, name: &str| {
        w.c.command(UiCommand::ClosePanel(name.into()));
        w.frame();
    };
    close(&mut w, "tally");
    let seen = w.change_kept(&mut agent, "tally", &tally("Next", 1));
    assert!(open(&w).is_empty(), "{:?}", open(&w));
    let told = format!("{:?}", seen.diagnostics);
    assert!(told.contains("The person closed its panel"), "{told}");
    // Its name opens the version that runs, at the edge and not in the sidebar.
    w.c.panel_line("tally");
    assert_eq!(open(&w), ["live_tally"]);
    assert!(w.docked("live_tally") && w.c.sidebar_plugin.is_none());
    w.undo();
    assert_eq!(open(&w), ["tally"]);

    // Closed while it changes, it is closed after an undo and after End.
    w.change_kept(&mut agent, "tally", &tally("Next", 1));
    close(&mut w, "live_tally");
    w.undo();
    assert!(open(&w).is_empty(), "{:?}", open(&w));
    w.change_kept(&mut agent, "tally", &tally("Next", 1));
    w.press(LiveCmd::Pause);
    assert!(open(&w).is_empty(), "{:?}", open(&w));
    w.press(LiveCmd::Resume);
    // So is the kept change.
    w.press(LiveCmd::Keep { module: None });
    w.approve("tally");
    assert!(open(&w).is_empty(), "{:?}", open(&w));
    w.c.command(UiCommand::OpenPanel("tally".into()));
    assert_eq!(open(&w), ["tally"]);
    assert_eq!(w.title("tally").as_deref(), Some("Next"));
}

#[test]
fn a_no_to_a_change_does_not_say_that_the_kept_panel_is_gone() {
    let (mut w, mut agent) = kept("live-kept-no", "tally", &tally("Kept", 1));
    let reads = acting(
        "editor.terminal_snapshot_json",
        "let _ = editor.terminal_snapshot_json()",
    );
    w.change_kept(&mut agent, "tally", &reads);
    assert!(w.docked("tally") && !w.docked("live_tally"));
    let request = w.c.plugins.pending_approvals().remove(0);
    let said = w.c.answer_words(&request, false).unwrap().text;
    assert!(said.contains("stays as it was"), "{said}");
}

#[test]
fn a_change_of_a_kept_panel_needs_no_room_of_its_own() {
    let mut w = Window::open("live-kept-room");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let names = ["a", "b", "c", "d"];
    for name in names {
        let source = tally(name, 1);
        w.module(&mut agent, put(name, &source, None, LivePlace::Right));
        w.press(LiveCmd::Keep { module: None });
        w.approve(name);
    }
    w.change_kept(&mut agent, "c", &tally("Next", 1));
    assert_eq!(w.c.open_panels(), ["a", "b", "d", "live_c"]);
    // Asking for the kept one by name gives the one that runs.
    w.c.show_sidebar("c");
    assert_eq!(w.c.sidebar_plugin.as_deref(), Some("live_c"));
    w.c.close_panel("live_c");
    w.press(LiveCmd::End { session: None });
    w.c.panel_line("c");
    assert_eq!(w.c.open_panels(), names);
}

#[test]
fn a_kept_plugin_belongs_to_the_person_and_not_to_one_session() {
    let (mut w, mut agent) = kept("live-kept-other", "tally", &tally("Kept", 1));
    let mut other = w.granted("Other", LiveScope::Interface);
    w.change_kept(&mut other, "tally", &tally("Next", 1));
    // While it changes, it is the module of whoever changes it.
    assert!(w.status(&mut agent).kept.is_empty());
    let next = tally("Late", 1);
    w.refused(&mut agent, put("tally", &next, None, LivePlace::Right));
    assert_eq!(w.title("live_tally").as_deref(), Some("Next"));
}

/// A panel that reads the terminal and keeps what it read in its state on a press.
const TERMINAL: &str = r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope(json: "nothing") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [editor.terminal_snapshot_json] {
    if let editor.Event::Action(a) = ev {
        return editor.StateEnvelope(json: a.name + editor.terminal_snapshot_json())
    }
    state
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "Terminal", panel: editor.panel("sidebar", []))
}
"#;

/// The panel the code of [`TERMINAL`] becomes once it no longer reads anything.
fn harmless(title: &str) -> String {
    let (head, _) = TERMINAL.split_once("pub fn update").unwrap();
    let (_, view) = TERMINAL.split_once("pub pure fn view").unwrap();
    let update = "pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> \
                  editor.StateEnvelope { state }\npub pure fn view";
    format!("{head}{update}{view}").replace("\"Terminal\"", &format!("\"{title}\""))
}

impl Window {
    /// What installed `name` has on disk under the key `name`, in this project.
    fn saved(&self, name: &str) -> Option<String> {
        self.c.stored(name)?.get("name").cloned()
    }

    /// Goes to another project, without touching the sessions of whoever runs the test.
    fn work_in(&mut self, folder: &str) {
        let dir = self.dir.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let session = self.c.opts.session_path.take();
        self.c.switch_project(dir.to_str().unwrap()).unwrap();
        self.c.opts.session_path = session;
        self.c.live_root_changed();
        self.frame();
    }
}

#[test]
fn an_update_from_disk_that_takes_the_place_of_the_offer_costs_nothing() {
    for paused in [false, true] {
        let (mut w, mut agent) = kept("live-kept-displaced", "tally", &tally("Kept", 1));
        w.change_kept(&mut agent, "tally", &tally("Next", 1));
        w.press(LiveCmd::Keep { module: None });
        w.until("the prompt", |w| w.c.capability_prompt().is_some());
        if paused {
            // The installed one runs meanwhile, so an approval of it finds it running.
            w.press(LiveCmd::Pause);
        }
        let mine = acting(
            "editor.terminal_snapshot_json",
            "let _ = editor.terminal_snapshot_json()",
        );
        std::fs::write(w.file("tally"), &mine).unwrap();
        w.c.reload_plugins();
        w.until("the usual prompt", |w| {
            w.c.capability_prompt().is_some_and(|p| p.ask.is_none())
        });
        w.rest();
        w.c.decide_capabilities("tally", true);
        w.until("the update", |w| {
            w.c.plugins.pending_approval("tally").is_none() && !w.c.live.work.approving("tally")
        });
        w.frame();
        assert_eq!(w.on_disk("tally"), mine);
        let installed = w.c.plugins.plugin("tally").expect("it is still there");
        assert_eq!(
            installed
                .module
                .as_ref()
                .unwrap()
                .sources
                .get_by_name("main")
                .unwrap()
                .text,
            mine
        );
        assert!(w.c.plugins.plugin("live_tally").is_some(), "nobody kept it");
        assert!(!w.status_text().contains("Kept"), "{}", w.status_text());
        assert!(w.told().contains("Could not keep tally"), "{}", w.told());
    }
}

#[test]
fn reading_the_same_file_again_leaves_the_question_open() {
    let (mut w, mut agent) = kept("live-kept-same", "tally", &tally("Kept", 1));
    let next = tally("Next", 1);
    w.change_kept(&mut agent, "tally", &next);
    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    w.c.reload_plugins();
    w.approve("tally");
    assert_eq!(w.on_disk("tally"), next);
}

#[test]
fn nothing_is_in_the_plugins_folder_before_the_yes() {
    let mut w = Window::open("live-keep-staged");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = tally("Keeper", 1);
    w.module(&mut agent, put("tally", &source, None, LivePlace::Right));
    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    assert!(!w.file("tally").exists());
    // A file that appears there belongs to somebody else, whatever the answer is.
    std::fs::write(w.file("tally"), "mine").unwrap();
    w.rest();
    w.key(KeyInput::new(LogicalKey::Escape));
    assert_eq!(w.on_disk("tally"), "mine");
    std::fs::remove_file(w.file("tally")).unwrap();

    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    std::fs::write(w.file("tally"), "mine").unwrap();
    w.say_yes();
    w.frame();
    assert_eq!(w.on_disk("tally"), "mine");
    assert!(w.docked("live_tally") && w.c.plugins.plugin("tally").is_none());
    assert!(w.c.plugins.lockfile().get("tally").is_none());
    assert!(w.told().contains("Could not keep tally"), "{}", w.told());

    // The next one gets a free name, and its file and its approval come together.
    w.press(LiveCmd::Keep { module: None });
    w.approve("tally_2");
    assert_eq!(w.on_disk("tally_2"), source);
    // Its own file is the one that is watched from now on.
    std::fs::write(w.file("tally_2"), tally("Mine", 1)).unwrap();
    w.c.reload_plugins();
    w.until("the reload", |w| {
        w.title("tally_2").as_deref() == Some("Mine")
    });
}

#[test]
fn closing_the_window_before_the_answer_leaves_no_file() {
    let mut w = Window::open("live-keep-quit");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = tally("Keeper", 1);
    w.module(&mut agent, put("tally", &source, None, LivePlace::Right));
    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    w.c.shutdown_now();
    assert!(!w.file("tally").exists());
}

#[test]
fn what_a_change_saves_stays_in_its_project() {
    let (mut w, mut agent) = kept("live-kept-projects", "memo", MEMO);
    w.click("memo", "in-a");
    w.work_in("other");
    w.click("memo", "in-b");
    w.work_in("work");
    assert_eq!(w.saved("memo").as_deref(), Some("in-a"));
    w.change_kept(&mut agent, "memo", &MEMO.replace("\"Go\"", "\"Save\""));
    w.click("live_memo", "changed-in-a");
    w.work_in("other");
    w.c.refresh_plugin_now("live_memo");
    assert_eq!(w.title("live_memo").as_deref(), Some("in-b"));
    w.press(LiveCmd::Keep { module: None });
    w.approve("memo");
    assert_eq!(w.saved("memo").as_deref(), Some("in-b"));
    w.work_in("work");
    assert_eq!(w.saved("memo").as_deref(), Some("changed-in-a"));
}

#[test]
fn what_the_installed_version_saved_meanwhile_stays() {
    let (mut w, mut agent) = kept("live-kept-meanwhile", "memo", MEMO);
    let next = |n: &str| MEMO.replace("\"Go\"", &format!("\"{n}\""));
    w.click("memo", "first");
    w.change_kept(&mut agent, "memo", &next("One"));
    w.press(LiveCmd::Pause);
    w.click("memo", "second");
    w.press(LiveCmd::Resume);
    assert_eq!(w.title("live_memo").as_deref(), Some("second"));
    w.press(LiveCmd::Keep { module: None });
    w.approve("memo");
    assert_eq!(w.saved("memo").as_deref(), Some("second"));
    assert_eq!(w.told(), "");

    // Both wrote: what is installed wins, and the person hears about it.
    w.change_kept(&mut agent, "memo", &next("Two"));
    w.click("live_memo", "third");
    w.press(LiveCmd::Pause);
    w.click("memo", "fourth");
    w.press(LiveCmd::Resume);
    assert_eq!(w.title("live_memo").as_deref(), Some("third"));
    w.press(LiveCmd::Keep { module: None });
    w.approve("memo");
    assert_eq!(w.saved("memo").as_deref(), Some("fourth"));
    assert!(w.told().contains("saved something else"), "{}", w.told());
}

#[test]
fn a_change_installed_under_another_name_takes_all_it_knows_along() {
    let (mut w, mut agent) = kept("live-kept-second", "memo", MEMO);
    w.click("memo", "first");
    w.change_kept(&mut agent, "memo", &MEMO.replace("\"Go\"", "\"One\""));
    let mine = MEMO.replace("\"Go\"", "\"Mine\"");
    std::fs::write(w.file("memo"), &mine).unwrap();
    w.c.reload_plugins();
    // The person sees what they wrote, next to the change.
    w.until("the reload", |w| w.docked("memo") && w.docked("live_memo"));
    w.press(LiveCmd::Keep { module: None });
    w.approve("memo_2");
    assert_eq!(w.saved("memo_2").as_deref(), Some("first"));
    assert_eq!(
        (w.saved("memo").as_deref(), w.on_disk("memo")),
        (Some("first"), mine)
    );
}

#[test]
fn what_a_newer_change_saves_after_a_keep_is_kept_too() {
    let (mut w, mut agent) = kept("live-kept-twice", "memo", MEMO);
    w.click("memo", "first");
    let base = w.change_kept(&mut agent, "memo", &MEMO.replace("\"Go\"", "\"One\""));
    w.click("live_memo", "second");
    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    let next = MEMO.replace("\"Go\"", "\"Two\"");
    w.module(&mut agent, change("memo", &next, base.generation));
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    w.frame();
    assert_eq!(w.saved("memo").as_deref(), Some("second"));
    w.click("live_memo", "third");
    w.press(LiveCmd::Keep { module: None });
    w.approve("memo");
    assert_eq!(w.saved("memo").as_deref(), Some("third"));
    assert!(!w.told().contains("saved something else"), "{}", w.told());
}

#[test]
fn a_change_never_sees_what_the_plugin_saves_with_new_permissions() {
    let (mut w, mut agent) = kept("live-kept-grew", "memo", MEMO);
    w.click("memo", "first");
    let next = MEMO.replace("\"Go\"", "\"Next\"");
    w.change_kept(&mut agent, "memo", &next);
    // The person gives the installed one the terminal, and it saves what it reads there.
    let reads = MEMO.replace(
        "[editor.storage_set]",
        "[editor.storage_set, editor.terminal_snapshot_json]",
    );
    let reads = reads.replace("a.name)", "a.name + editor.terminal_snapshot_json())");
    std::fs::write(w.file("memo"), &reads).unwrap();
    w.c.reload_plugins();
    w.until("the question", |w| w.c.capability_prompt().is_some());
    w.rest();
    w.c.decide_capabilities("memo", true);
    w.until("the reload", |w| {
        !w.c.plugins.rests("memo")
            && w.on_disk("memo") == reads
            && !w.c.plugins.plugin("memo").unwrap().has_pending_reload()
    });
    w.click("memo", "secret");
    assert!(w.saved("memo").unwrap().starts_with("secret"));
    w.work_in("other");
    w.work_in("work");
    let sees = w.c.live.storage("live_memo", &w.c.root);
    assert_eq!(sees.get("name").map(String::as_str), Some("first"));
}

#[test]
fn data_a_session_may_not_see_is_not_lost_when_its_change_is_kept() {
    let mut w = Window::open("live-kept-unseen");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let reads = MEMO
        .replace(
            "uses [editor.storage_set]",
            "uses [editor.storage_set, editor.terminal_snapshot_json]",
        )
        .replace(
            "let _ = editor.storage_set",
            "let _ = editor.terminal_snapshot_json()\n let _ = editor.storage_set",
        );
    w.module(&mut agent, put("memo", &reads, None, LivePlace::Right));
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    w.until("the panel", |w| w.docked("live_memo"));
    w.press(LiveCmd::Keep { module: None });
    w.approve("memo");
    w.click("memo", "secret");

    let forgets = MEMO
        .replace("uses [editor.storage_set]", "uses [editor.storage_remove]")
        .replace(
            "editor.storage_set(\"name\", a.name)",
            "editor.storage_remove(\"name\")",
        );
    w.change_kept(&mut agent, "memo", &forgets);
    assert_eq!(w.title("live_memo").as_deref(), Some("nothing"));
    w.press(LiveCmd::Keep { module: None });
    w.approve("memo");
    assert_eq!(w.saved("memo").as_deref(), Some("secret"));
}

#[test]
fn a_store_that_cannot_be_read_is_not_an_empty_one() {
    let (mut w, mut agent) = kept("live-kept-broken", "memo", MEMO);
    w.click("memo", "first");
    let store = w
        .files()
        .into_keys()
        .find(|p| p.to_str().unwrap().contains("plugin-storage"));
    let store = store.unwrap();
    w.change_kept(&mut agent, "memo", &MEMO.replace("\"Go\"", "\"One\""));
    w.click("live_memo", "second");
    std::fs::write(&store, "{ half").unwrap();
    w.press(LiveCmd::Keep { module: None });
    w.approve("memo");
    assert_eq!(std::fs::read_to_string(&store).unwrap(), "{ half");
    assert!(w.told().contains("could not be saved"), "{}", w.told());
}

#[test]
fn what_a_kept_plugin_learned_with_more_permissions_stays_with_it() {
    let mut w = Window::open("live-kept-learned");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(&mut agent, put("term", TERMINAL, None, LivePlace::Right));
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    w.until("the panel", |w| w.docked("live_term"));
    w.click("live_term", "secret");
    let plain = harmless("Plain");
    w.module(&mut agent, change("term", &plain, 1));
    assert!(w.state("live_term").contains("secret"));
    w.press(LiveCmd::Keep { module: None });
    w.approve("term");
    assert!(w.state("term").contains("secret"));

    let mut other = w.granted("Other", LiveScope::Interface);
    let e = w.refused(&mut other, look("term"));
    assert_eq!(e.code, LiveErrorCode::Refused);
    // Nor does a change of that session get it, and Keep does not launder it.
    let module = w.change_kept(&mut other, "term", &harmless("Next"));
    assert_eq!(module.state, "nothing");
    w.press(LiveCmd::Keep { module: None });
    w.approve("term");
    let lock = std::fs::read_to_string(w.dir.join("config/capabilities.json")).unwrap();
    let lock = zeile_plugin_host::CapabilityLockfile::from_json(&lock).unwrap();
    let entry = lock.get("term").unwrap();
    assert!(
        entry.externs.is_empty(),
        "it is not allowed more: {entry:?}"
    );
    assert!(entry.knows().reaches("editor.terminal_snapshot_json"));
}

/// A module that edits text and then one that does not, by a client that comes back with
/// `now` as its scope.
fn narrowed(test: &str, second: &str) -> (Window, LiveClient) {
    let mut w = Window::open(test);
    let mut agent = w.granted("Agent", LiveScope::Edit);
    let edits = acting(
        "editor.propose_edit, editor.buffer_id",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
    );
    w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    if !second.is_empty() {
        w.module(&mut agent, change("mark", second, 1));
    }
    drop(agent);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    let agent = w.granted("Agent", LiveScope::Interface);
    (w, agent)
}

#[test]
fn undo_does_not_bring_back_what_the_session_may_no_longer_do() {
    let (mut w, mut agent) = narrowed("live-narrow-undo", &tally("Plain", 1));
    let undo = LiveRequest::Undo {
        name: Some("mark".into()),
    };
    let e = w.refused(&mut agent, undo);
    assert_eq!(e.code, LiveErrorCode::Denied);
    w.undo();
    assert_eq!(w.title("live_mark").as_deref(), Some("Plain"));
}

/// Module `mark` stopped, and only the person's yes to editing starts it again.
pub(super) fn asks_to_edit(w: &mut Window) {
    let module = w.c.plugins.plugin("live_mark").unwrap();
    assert!(!module.is_runnable(), "{:?}", module.capabilities);
    assert!(!w.docked("live_mark"));
    w.until("the question", |w| w.c.capability_prompt().is_some());
    let request = w.c.plugins.pending_approval("live_mark").unwrap();
    assert!(request.added.reaches("editor.propose_edit"), "{request:?}");
}

#[test]
fn a_failing_version_does_not_bring_back_what_the_session_may_no_longer_do() {
    let failing = tally("Plain", 1).replace(
        "detail: read(state).count.to_string()",
        "detail: (1 / (1 - read(state).count)).to_string()",
    );
    let (mut w, _agent) = narrowed("live-narrow-fails", &failing);
    w.click("live_mark", "add");
    w.until("the rollback", |w| !w.c.toasts().is_empty());
    asks_to_edit(&mut w);
}

#[test]
fn a_running_version_stops_when_its_session_may_do_less() {
    let (mut w, mut agent) = narrowed("live-narrow-runs", "");
    let text = w.text();
    w.click("live_mark", "go");
    assert_eq!(w.text(), text);
    asks_to_edit(&mut w);
    assert_eq!(w.ui().changes[0].state, LiveChangeState::Waiting);
    // A pause and its end do not start it either.
    w.press(LiveCmd::Pause);
    w.press(LiveCmd::Resume);
    w.press(LiveCmd::Review {
        module: "live_mark".into(),
    });
    asks_to_edit(&mut w);
    w.say_yes();
    w.until("the panel", |w| w.docked("live_mark"));
    w.frame();
    assert_eq!(w.ui().changes[0].state, LiveChangeState::Applied);
    w.click("live_mark", "go");
    assert_ne!(w.text(), text);
    assert_eq!(w.status(&mut agent).modules[0].health, LiveHealth::Running);
}

#[test]
fn a_no_to_a_version_that_stopped_goes_back_to_one_that_may_run() {
    for first in [false, true] {
        let mut w = Window::open("live-narrow-no");
        let mut agent = w.granted("Agent", LiveScope::Edit);
        let edits = acting(
            "editor.propose_edit, editor.buffer_id",
            "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
        );
        let plain = tally("Plain", 1);
        let base = if first {
            None
        } else {
            w.module(&mut agent, put("mark", &plain, None, LivePlace::Right));
            Some(1)
        };
        w.module(&mut agent, put("mark", &edits, base, LivePlace::Right));
        drop(agent);
        w.until("the goodbye", |w| w.ui().clients.is_empty());
        let mut agent = w.granted("Agent", LiveScope::Interface);
        asks_to_edit(&mut w);
        let request = w.c.plugins.pending_approval("live_mark").unwrap();
        let said = w.c.answer_words(&request, false).unwrap().text;
        let expected = if first {
            "is not there"
        } else {
            "goes back to the version before"
        };
        assert!(said.contains(expected), "{said}");
        w.say_no();
        w.frame();
        if first {
            assert!(w.c.plugins.plugin("live_mark").is_none() && w.ui().changes.is_empty());
        } else {
            assert!(w.docked("live_mark"));
            assert_eq!(w.title("live_mark").as_deref(), Some("Plain"));
            assert_eq!(w.ui().changes.len(), 1);
            let base = w.status(&mut agent).modules[0].generation;
            let e = w.refused(&mut agent, change("mark", &edits, base));
            assert_eq!(e.code, LiveErrorCode::Denied);
        }
    }
}

#[test]
fn a_waiting_change_asks_for_what_its_session_may_no_longer_do() {
    let mut w = Window::open("live-narrow-waits");
    let mut agent = w.granted("Agent", LiveScope::Edit);
    let both = acting(
        "editor.propose_edit, editor.buffer_id, editor.git_commit",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")\n let _ = editor.git_commit(\"x\")",
    );
    w.module(&mut agent, put("mark", &both, None, LivePlace::Right));
    w.until("the question", |w| w.c.capability_prompt().is_some());
    let asked = w.c.plugins.pending_approval("live_mark").unwrap();
    assert!(!asked.added.reaches("editor.propose_edit"));
    drop(agent);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    let _agent = w.granted("Agent", LiveScope::Interface);
    let asked = w.c.plugins.pending_approval("live_mark").unwrap();
    assert!(asked.added.reaches("editor.propose_edit"), "{asked:?}");
    // The old question goes, because a yes to it would not cover that.
    w.until("the new question", |w| {
        let asks = w.c.prompt.as_ref().map(|p| &p.request.added);
        asks.is_some_and(|added| added.reaches("editor.propose_edit"))
    });
    w.say_yes();
    w.until("the panel", |w| w.docked("live_mark"));
}

#[test]
fn a_thread_that_may_only_change_the_window_stops_editing_text() {
    let mut w = Window::open("live-narrow-thread");
    let link = w.c.live_link("t1", LiveScope::Edit).unwrap();
    let mut agent = w.client();
    w.call(&mut agent, hello("Agent", Some(link.token.clone())))
        .unwrap();
    let edits = acting(
        "editor.propose_edit, editor.buffer_id",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
    );
    w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    w.c.live_link("t1", LiveScope::Interface).unwrap();
    w.frame();
    asks_to_edit(&mut w);
    // The other way round nobody has to answer again.
    w.c.live_link("t1", LiveScope::Edit).unwrap();
    w.frame();
    assert!(w.docked("live_mark"));
}

#[test]
fn a_clock_that_stopped_to_ask_goes_on_in_its_next_version() {
    let mut w = Window::open("live-narrow-clock");
    let mut agent = w.granted("Agent", LiveScope::Edit);
    let edits = CLOCK
        .replace("[editor.request_work]", "[editor.request_work, editor.propose_edit]")
        .replace(
            "            state\n",
            "            let _ = if false { editor.propose_edit(1, 0, 0, \"\") } else { false }\n            state\n",
        );
    w.module(&mut agent, put("clock", &edits, None, LivePlace::Right));
    w.click("live_clock", "go");
    let ticks = |w: &Window| w.state("live_clock").parse::<u32>().unwrap();
    let goes_on = |w: &mut Window| {
        let now = ticks(w);
        w.until("a tick", |w| ticks(w) > now);
    };
    goes_on(&mut w);
    drop(agent);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    let mut agent = w.granted("Agent", LiveScope::Interface);
    assert!(!w.c.plugins.plugin("live_clock").unwrap().is_runnable());
    w.module(&mut agent, change("clock", CLOCK, 1));
    goes_on(&mut w);
    // Going back brings its clock along too.
    drop(agent);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    let _agent = w.granted("Agent", LiveScope::Edit);
    w.undo();
    goes_on(&mut w);
    assert_eq!(w.c.running_timers("live_clock"), 1);
}

#[test]
fn a_waiting_change_does_not_take_over_a_file_edited_since() {
    let (mut w, mut agent) = kept("live-kept-waited", "tally", &tally("Kept", 1));
    let reads = acting(
        "editor.terminal_snapshot_json",
        "let _ = editor.terminal_snapshot_json()",
    );
    w.change_kept(&mut agent, "tally", &reads);
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    let mine = tally("Mine", 1);
    std::fs::write(w.file("tally"), &mine).unwrap();
    w.c.reload_plugins();
    w.until("the reload", |w| {
        w.title("tally").as_deref() == Some("Mine")
    });
    w.say_yes();
    w.until("the answer", |w| !w.c.toasts().is_empty());
    assert!(w.docked("tally") && !w.docked("live_tally"));
    // Nor does the next version that needs nobody's yes.
    let status = w.status(&mut agent);
    let base = status.modules[0].generation;
    let e = w.refused(&mut agent, change("tally", &tally("Next", 1), base));
    assert!(e.message.contains("Change the file itself"), "{e:?}");
    assert!(w.docked("tally") && w.on_disk("tally") == mine);
}

/// Starts `count` timers on one press and says how many ticked.
fn clocks(count: u32) -> String {
    let start: String = (0..count)
        .map(|n| format!("let _ = editor.request_work(editor.timer(\"clock{n}\", 60000, 60))\n"))
        .collect();
    acting("editor.request_work", &start)
}

#[test]
fn a_full_set_of_timers_goes_on_under_a_change_and_after_it() {
    let (mut w, mut agent) = kept("live-kept-timers", "four", &clocks(4));
    w.module(&mut agent, put("others", &clocks(4), None, LivePlace::Left));
    w.click("four", "go");
    w.click("live_others", "go");
    let timers = |w: &Window, name: &str| w.c.running_timers(name);
    assert_eq!((timers(&w, "four"), timers(&w, "live_others")), (4, 4));
    let next = clocks(4).replace("\"Go\"", "\"Start\"");
    let change = |w: &mut Window, agent: &mut LiveClient| {
        w.change_kept(agent, "four", &next);
        assert_eq!((timers(w, "live_four"), timers(w, "four")), (4, 0));
    };
    let back = |w: &Window| {
        assert_eq!((timers(w, "live_four"), timers(w, "four")), (0, 4));
        assert_eq!(timers(w, "live_others"), 4);
    };
    change(&mut w, &mut agent);
    w.undo();
    back(&w);
    change(&mut w, &mut agent);
    let gone = LiveRequest::Remove {
        name: "four".into(),
    };
    w.call(&mut agent, gone).unwrap();
    back(&w);
    change(&mut w, &mut agent);
    w.press(LiveCmd::Pause);
    assert_eq!((timers(&w, "live_four"), timers(&w, "four")), (0, 4));
    w.click("four", "go");
    w.press(LiveCmd::Resume);
    assert_eq!((timers(&w, "live_four"), timers(&w, "four")), (4, 0));
    assert_eq!(timers(&w, "live_others"), 4);
    w.press(LiveCmd::End { session: None });
    assert_eq!(timers(&w, "four"), 4);
}

#[test]
fn the_clock_goes_on_when_the_file_of_a_plugin_changes() {
    let (mut w, mut agent) = kept("live-kept-clock-file", "clock", CLOCK);
    let ticks = |w: &Window| w.state("clock").parse::<u32>().unwrap();
    let goes_on = |w: &mut Window| {
        let now = ticks(w);
        w.until("a tick", |w| ticks(w) > now);
    };
    let button = |label: &str| CLOCK.replace("\"Go\"", &format!("{label:?}"));
    let edit = |w: &mut Window, text: &str| {
        std::fs::write(w.file("clock"), text).unwrap();
        let before = w.c.plugins.plugin("clock").unwrap().generation;
        w.c.reload_plugins();
        w.until("the reload", |w| {
            let p = w.c.plugins.plugin("clock").unwrap();
            p.generation > before || p.has_pending_reload()
        });
    };
    w.click("clock", "go");
    goes_on(&mut w);
    // One that rests under a live change wakes with the edit.
    w.change_kept(&mut agent, "clock", &button("Live"));
    assert!(w.c.plugins.rests("clock"));
    edit(&mut w, &button("Start"));
    assert!(!w.c.plugins.rests("clock"));
    goes_on(&mut w);
    edit(&mut w, &button("Begin"));
    goes_on(&mut w);

    // An update that asks for more: the old version ticks until the yes, the new one after.
    let more = button("Again")
        .replace(
            "uses [editor.request_work]",
            "uses [editor.git_commit, editor.request_work]",
        )
        .replace(
            "            state\n",
            "            let _ = if false { editor.git_commit(\"x\") } else { false }\n            state\n",
        );
    edit(&mut w, &more);
    assert!(w.c.plugins.plugin("clock").unwrap().has_pending_reload());
    goes_on(&mut w);
    w.rest();
    w.c.decide_capabilities("clock", true);
    w.until("the update", |w| {
        !w.c.plugins.plugin("clock").unwrap().has_pending_reload()
    });
    goes_on(&mut w);

    // One that never asks for a timer is not told about any.
    let deaf = button("Quiet")
        .replace(" uses [editor.request_work]", "")
        .replace(
            "            let _ = editor.request_work(editor.timer(\"clock\", 100, 3000))\n",
            "",
        );
    edit(&mut w, &deaf);
    assert!(!w.c.plugins.plugin("clock").unwrap().has_pending_reload());
    assert_eq!(w.c.running_timers("clock"), 0);
}

/// Lets `client` ask to be let in, and returns what the window says about it.
fn knock(w: &mut Window, client: &str) -> zeile_ui_rune::LiveGrantPrompt {
    let mut waiting = w.client();
    waiting.send(hello(client, None)).unwrap();
    w.until("the grant prompt", |w| w.ui().grant.is_some());
    let prompt = w.ui().grant.clone().unwrap();
    drop(waiting);
    w.until("the empty door", |w| w.ui().grant.is_none());
    prompt
}

#[test]
fn whoever_comes_back_is_shown_with_what_its_modules_may_do() {
    let mut w = Window::open("live-back-allowed");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let edits = acting(
        "editor.propose_edit",
        "let _ = editor.propose_edit(1, 0, 0, \"!\")",
    );
    w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    w.module(
        &mut agent,
        put("plain", &tally("Plain", 1), None, LivePlace::Left),
    );
    w.until("the question", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    w.until("the panel", |w| w.docked("live_mark"));
    assert!(knock(&mut w, "Agent").keeps.is_empty(), "nobody takes over");
    drop(agent);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    let prompt = knock(&mut w, "Agent");
    assert_eq!(prompt.continues.len(), 2);
    let may = |may: &str, names: &[&str]| {
        let names = names.iter().map(|n| format!("live_{n}"));
        (may.to_owned(), names.collect::<Vec<_>>())
    };
    assert_eq!(prompt.keeps, [may("change your text", &["mark"])]);
    // The yes keeps it, as it said.
    let mut agent = w.granted("Agent", LiveScope::Interface);
    assert!(w.c.plugins.plugin("live_mark").unwrap().is_runnable());
    // However many there are, every permission is named.
    for (name, source) in [("notes", &*edits), ("pad", &edits), ("zterm", TERMINAL)] {
        w.module(&mut agent, put(name, source, None, LivePlace::Right));
        w.press(LiveCmd::Review {
            module: format!("live_{name}"),
        });
        w.say_yes();
        w.until("the panel", |w| w.docked(&format!("live_{name}")));
    }
    drop(agent);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    let all = [
        may("read your terminal", &["zterm"]),
        may("change your text", &["mark", "notes", "pad"]),
    ];
    assert_eq!(knock(&mut w, "Agent").keeps, all);
}

#[test]
fn another_agent_gets_none_of_the_permissions_of_the_last_one() {
    let mut w = Window::open("live-hand-over-allowed");
    let link = w.c.live_link("t1", LiveScope::Interface).unwrap();
    let mut agent = w.client();
    let first = hello("One", Some(link.token.clone()));
    w.call(&mut agent, first).unwrap();
    let edits = acting(
        "editor.propose_edit",
        "let _ = editor.propose_edit(1, 0, 0, \"!\")",
    );
    w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    w.until("the question", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    w.until("the panel", |w| w.docked("live_mark"));
    w.c.revoke_live_link("t1");
    w.c.hand_over_live("t1", "t2");
    w.c.live_link("t2", LiveScope::Interface).unwrap();
    w.frame();
    asks_to_edit(&mut w);
}

fn undo_term() -> LiveRequest {
    LiveRequest::Undo {
        name: Some("term".into()),
    }
}

impl Window {
    /// An agent of thread `thread` with its own link.
    fn linked(&mut self, thread: &str) -> LiveClient {
        let link = self.c.live_link(thread, LiveScope::Interface).unwrap();
        let mut agent = self.client();
        self.call(&mut agent, hello(thread, Some(link.token)))
            .unwrap();
        agent
    }

    fn hand_over(&mut self, from: &str, to: &str) -> LiveClient {
        self.c.revoke_live_link(from);
        self.c.hand_over_live(from, to);
        self.linked(to)
    }

    /// Everything a session can ask about its module `term`, and that no answer tells it.
    fn hides_term(&mut self, agent: &mut LiveClient) {
        let eval = LiveRequest::Eval {
            expression: "state.json".into(),
            module: Some("term".into()),
        };
        let picture = LiveRequest::Picture {
            name: "term".into(),
        };
        let press = LiveRequest::Send {
            name: "term".into(),
            action: Action::new("go"),
        };
        let base = self.status(agent).modules[0].generation;
        let next = change("term", &harmless("Next"), base);
        let mut dry = next.clone();
        if let LiveRequest::Put { dry_run, .. } = &mut dry {
            *dry_run = true;
        }
        let mut fresh = next.clone();
        if let LiveRequest::Put { reset, .. } = &mut fresh {
            *reset = true;
        }
        for request in [look("term"), picture, press, eval, dry, fresh, next] {
            let e = self.refused(agent, request.clone());
            assert_eq!(e.code, LiveErrorCode::Refused, "{request:?}: {e:?}");
            assert!(e.message.contains("editor.terminal_snapshot_json"), "{e:?}");
            assert!(!e.message.contains("secret"), "{e:?}");
        }
        let status = format!("{:?}", self.status(agent));
        assert!(!status.contains("secret"), "{status}");
        let source = self.call(agent, ask_source("term")).unwrap();
        assert!(matches!(source, LiveAnswer::Text { text } if text.contains("import editor")));
    }
}

#[test]
fn the_next_agent_does_not_see_what_a_panel_read_for_the_last_one() {
    let mut w = Window::open("live-hand-over-hidden");
    let mut agent = w.linked("t1");
    w.module(&mut agent, put("term", TERMINAL, None, LivePlace::Right));
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    w.until("the panel", |w| w.docked("live_term"));
    w.click("live_term", "secret");
    let mut agent = w.hand_over("t1", "t2");
    // It stopped. What it read is in its state, and in that of a version without the call.
    w.hides_term(&mut agent);
    let mut agent = w.hand_over("t2", "t1");
    w.until("the question", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    assert!(w.module(&mut agent, look("term")).state.contains("secret"));
    let base = w.status(&mut agent).modules[0].generation;
    w.module(&mut agent, change("term", &harmless("Plain"), base));
    w.module(&mut agent, change("term", &harmless("Plainer"), base + 1));
    let mut agent = w.hand_over("t1", "t2");
    assert!(w.c.plugins.plugin("live_term").unwrap().is_runnable());
    w.hides_term(&mut agent);
    // An undo works, and tells as little.
    let undone = w.call(&mut agent, undo_term()).unwrap();
    let LiveAnswer::Text { text } = undone else {
        panic!("{undone:?}");
    };
    assert!(
        !text.contains("secret") && !text.contains("Removed"),
        "{text}"
    );
    assert_eq!(w.title("live_term").as_deref(), Some("Plain"));
    // It may ask the person, whose yes opens it.
    let base = w.status(&mut agent).modules[0].generation;
    let asks = w.module(&mut agent, change("term", TERMINAL, base));
    assert!(matches!(asks.health, LiveHealth::NeedsApproval { .. }));
    assert_eq!((asks.state.as_str(), asks.view.as_str()), ("", ""));
    w.until("the question", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    w.until("the version", |w| {
        w.title("live_term").as_deref() == Some("Terminal")
    });
    assert!(w.module(&mut agent, look("term")).state.contains("secret"));
}

#[test]
fn the_next_agent_does_not_hear_why_a_version_failed_with_what_it_read() {
    let mut w = Window::open("live-hand-over-failed");
    let mut agent = w.linked("t1");
    w.module(&mut agent, put("term", TERMINAL, None, LivePlace::Right));
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    w.until("the panel", |w| w.docked("live_term"));
    let fails = acting("", "let _ = [1][5]").replace(" uses []", "");
    w.module(&mut agent, change("term", &fails, 1));
    let reason =
        |w: &mut Window, agent: &mut LiveClient| match w.status(agent).modules.remove(0).health {
            LiveHealth::RolledBack { reason, .. } => reason,
            LiveHealth::NeedsApproval { .. } => String::new(),
            health => panic!("{health:?}"),
        };
    (0..3).for_each(|_| w.click("live_term", "go"));
    w.frame();
    assert!(reason(&mut w, &mut agent).contains("failed 3 times"));
    // The version with the call is back. One without it hides the reason all the same.
    let base = w.status(&mut agent).modules[0].generation;
    w.module(&mut agent, change("term", &harmless("Plain"), base));
    let fails = fails.replace("Acting", "Again");
    w.module(&mut agent, change("term", &fails, base + 1));
    (0..3).for_each(|_| w.click("live_term", "go"));
    w.frame();
    assert!(reason(&mut w, &mut agent).contains("failed 3 times"));
    let mut agent = w.hand_over("t1", "t2");
    let told = reason(&mut w, &mut agent);
    assert!(
        !told.is_empty() && !told.contains("failed 3 times"),
        "{told}"
    );
}

#[test]
fn a_session_that_may_do_less_sees_a_stopped_module_again_after_a_yes() {
    let mut w = Window::open("live-narrowed-hidden");
    let mut agent = w.granted("Agent", LiveScope::Edit);
    let edits = acting(
        "editor.propose_edit",
        "let _ = editor.propose_edit(1, 0, 0, \"!\")",
    );
    w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    drop(agent);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let e = w.refused(&mut agent, look("mark"));
    assert_eq!(e.code, LiveErrorCode::Refused);
    assert!(e.message.contains("editor.propose_edit"), "{e:?}");
    w.until("the question", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    assert!(!w.module(&mut agent, look("mark")).view.is_empty());
}
