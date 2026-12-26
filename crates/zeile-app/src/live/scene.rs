//! A live session for the `live` scene: real modules and a real timeline, without a client.
//!
//! The scene is a picture, so nothing here listens, connects or waits for anybody. Its
//! modules take the same way as an agent's: a job, [`prepare`], and the commit that puts
//! them in front of the person. Only the bar's line about who is connected is set by hand,
//! because there is no connection.

use std::collections::BTreeSet;

use zeile_plugin_host::{LiveCommit, prepare};
use zeile_protocol::live::live_plugin_name;
use zeile_ui_rune::{LiveClientView, LiveUi};

use super::{Committed, LiveState, session::Session};
use crate::controller::{Controller, ControllerOptions};
use crate::scenes::LiveSceneChange;

/// No client can get it: theirs are numbered.
const SESSION: &str = "scene";
/// Matches the interpreter's need for deep recursion, as the live worker has it.
const STACK: usize = 8 * 1024 * 1024;

impl Controller {
    /// Whether this window neither reads nor writes anything of the person, and offers no
    /// live sessions.
    fn can_show_live_scene(&self) -> bool {
        self.live.server.is_none()
            && self.opts == ControllerOptions::isolated(self.opts.root.clone())
    }

    /// Shows `changes` as `client` would have made them, `activity` being the last thing
    /// it did. Refuses in a window that belongs to a person.
    pub(crate) fn show_live_scene(
        &mut self,
        client: &str,
        activity: &str,
        changes: &[LiveSceneChange<'_>],
    ) -> Result<(), String> {
        if !self.can_show_live_scene() {
            return Err("the live scene needs an isolated window".into());
        }
        self.clear_live_scene();
        self.live.ui = Some(LiveUi::default());
        let mut session = Session::default();
        session.id = SESSION.into();
        session.client = client.into();
        self.live.sessions.list.push(session);
        for change in changes {
            self.commit_scene_change(change)?;
        }
        // The outline around a fresh change fades with the clock. A picture has none.
        self.live.pulses.clear();
        self.live.changed();
        self.publish_live();
        if let Some(ui) = &mut self.live.ui {
            ui.clients = vec![LiveClientView {
                session: SESSION.into(),
                name: client.into(),
                activity: activity.into(),
                working: true,
                can_stop: true,
            }];
        }
        Ok(())
    }

    fn commit_scene_change(&mut self, change: &LiveSceneChange<'_>) -> Result<(), String> {
        let name = live_plugin_name(change.module).ok_or("not a module name")?;
        let (snapshot, seen) = self.live_snapshot(&name, change.source, &BTreeSet::new());
        let base = self.plugins.live_source(&name).map(|(n, _)| n);
        let before = base.map(|_| self.place_of(&name));
        let scope = self.live.sessions.scope(SESSION);
        let source = change.source.to_owned();
        let job = self
            .plugins
            .live_job(SESSION, &name, source, base, false, scope, snapshot)
            .map_err(|e| e.message)?;
        let prepared = std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || prepare(job))
            .map_err(|e| e.to_string())?
            .join()
            .map_err(|_| "preparing the module panicked")?
            .map_err(|e| self.plugins.prepare_failed(e).message)?;
        let place = Some(change.place.clone());
        let done = self
            .plugins
            .commit_live(prepared, place, change.note.into())
            .map_err(|e| e.message)?;
        let LiveCommit::Done(module) = done else {
            return Err(format!("`{name}` changed while it was prepared"));
        };
        let committed = Committed {
            new: true,
            author: super::Author::Approved,
            note: change.note.into(),
            place: before,
        };
        self.live_committed(&name, module, committed, &seen);
        Ok(())
    }

    /// Takes the scene's session down with everything it made. Does nothing in a window
    /// that belongs to a person.
    pub(crate) fn clear_live_scene(&mut self) {
        if self.live.ui.is_none() || !self.can_show_live_scene() {
            return;
        }
        for name in self.plugins.end_live_session(SESSION) {
            self.live_module_gone(&name);
        }
        let mut fresh = LiveState::default();
        fresh.work.reload_in_place = self.live.work.reload_in_place;
        self.live = fresh;
    }
}

#[cfg(test)]
mod tests {
    use zeile_protocol::live::LivePlace;

    use super::*;

    const EMPTY: &str = r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "T") }
"#;

    fn show(c: &mut Controller, source: &str) -> Result<(), String> {
        let change = LiveSceneChange {
            module: "panel",
            source,
            place: LivePlace::Right,
            note: "First version",
        };
        c.show_live_scene("Claude Code", "changed panel", &[change])
    }

    #[test]
    fn a_window_of_a_person_refuses_the_scene() {
        let dir = crate::test_dir("live-scene-refused");
        let isolated = ControllerOptions::isolated(&dir);
        for opts in [
            ControllerOptions {
                lockfile_path: Some(dir.join("capabilities.json")),
                ..isolated.clone()
            },
            ControllerOptions {
                config_path: Some(dir.join("config.mr")),
                ..isolated.clone()
            },
            ControllerOptions {
                session_path: Some(dir.join("session.json")),
                ..isolated.clone()
            },
        ] {
            let mut c = Controller::new(opts);
            assert!(show(&mut c, EMPTY).is_err());
            assert!(c.live_ui().is_none());
            assert!(c.plugins.live_modules().is_empty());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_window_that_offers_live_sessions_keeps_them() {
        let dir = crate::test_dir("scene");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        c.start_live(&dir.join("run")).unwrap();
        assert!(show(&mut c, EMPTY).is_err());
        c.clear_live_scene();
        assert!(c.live_ui().is_some() && c.live_socket().is_some());
        c.shutdown_now();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_scene_leaves_nothing_behind() {
        let dir = crate::test_dir("live-scene-clear");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        show(&mut c, EMPTY).unwrap();
        assert!(c.is_live("live_panel"));
        assert_eq!(c.live_ui().unwrap().changes.len(), 1);
        assert!(c.live_dock_names().contains(&"live_panel".to_owned()));

        // It has no more rights than any other session.
        let asks = EMPTY.replace(
            "{ state }",
            "uses [editor.agent_control] { let _ = editor.agent_control(\"stop\", \"\", \"\")\n state }",
        );
        assert!(show(&mut c, &asks.replace("pub pure fn update", "pub fn update")).is_err());

        show(&mut c, EMPTY).unwrap();
        c.clear_live_scene();
        assert!(c.live_ui().is_none());
        assert!(c.plugins.live_modules().is_empty());
        assert!(c.live_dock_names().is_empty());
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
