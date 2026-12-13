//! Morrow source views decorate the existing document. They own no text, cursor,
//! undo state, native callbacks or file handles.
use zeile_core::{BufferId, Revision};
use zeile_display::{DisplayFace, IslandKind, PluginProjection};
use zeile_plugin_host::LoadedPlugin;
use zeile_protocol::{Language, SourceView, UiDocument};

use crate::{controller::Controller, convert};

fn current_view(
    plugin: &LoadedPlugin,
    buffer: BufferId,
    revision: Revision,
) -> Option<&SourceView> {
    if !plugin.is_runnable() || plugin.view_dirty || plugin.last_error.is_some() {
        return None;
    }
    let source = plugin.view.as_ref()?.source.as_ref()?;
    (u64::try_from(source.buffer_id) == Ok(buffer.0)
        && u64::try_from(source.revision) == Ok(revision.0))
    .then_some(source)
}

impl Controller {
    /// Resolve conflicts in stable plugin-name order. A format gesture is never
    /// broadcast to multiple tools.
    pub(crate) fn language_provider(&self, buffer: BufferId) -> Option<(&str, &Language)> {
        let doc = self.text_doc(buffer)?;
        let name = doc.title();
        let ext = std::path::Path::new(&name).extension()?.to_str()?;
        self.plugins.active_plugins().find_map(|p| {
            let language = p.module.as_ref()?.extensions.language.as_ref()?;
            language
                .extensions
                .iter()
                .any(|s| s.eq_ignore_ascii_case(ext))
                .then_some((p.name.as_str(), language))
        })
    }

    pub(crate) fn format_with_plugin(&mut self) -> bool {
        let buffer = self.ws.active_buffer_id();
        let Some((plugin, lang)) = self.language_provider(buffer) else {
            return false;
        };
        if self.source != Some(buffer) || lang.formatter.is_empty() {
            return false;
        }
        let (plugin, action) = (plugin.to_owned(), lang.formatter.clone());
        self.run_plugin_command(&plugin, &action);
        true
    }

    pub(crate) fn publish_source_views(&mut self) {
        let current = self.source_revision();
        if let Some(old) = self.extensions.projected.take()
            && Some(old) != current.map(|(id, _)| id)
            && let Some(deco) = self.decorations.get_mut(&old)
            && deco.plugin.take().is_some()
        {
            self.bump();
        }
        let Some((buffer, revision)) = current else {
            return;
        };
        let mut projection = PluginProjection {
            revision,
            ..Default::default()
        };
        let Some(doc) = self.text_doc(buffer) else {
            return;
        };
        let count = doc.text().line_count();
        let owner = self.language_provider(buffer).map(|(name, _)| name);
        for p in self.plugins.active_plugins() {
            let Some(source) = current_view(p, buffer, revision) else {
                continue;
            };
            let Some(spec) = p.module.as_ref().map(|m| &m.extensions) else {
                continue;
            };
            if !spec.live && spec.language.is_none()
                || spec.language.is_some() && owner != Some(&p.name)
            {
                continue;
            }
            for b in &source.blocks {
                if b.last < count {
                    projection.blocks.push(IslandKind::PluginBlock {
                        plugin: p.name.clone(),
                        id: b.id.clone(),
                        start_line: b.first,
                        end_line: b.last,
                    });
                }
            }
            for h in &source.highlights {
                if h.line >= count {
                    continue;
                }
                let line = projection.highlights.entry(h.line).or_default();
                if line.len() + h.spans.len() > 256 {
                    continue;
                }
                for span in &h.spans {
                    if let Some(scope) = convert::face_scope(span.face) {
                        line.push((span.start, span.end, DisplayFace::from_theme_face(scope)));
                    }
                }
            }
        }
        let next = (!projection.blocks.is_empty() || !projection.highlights.is_empty())
            .then_some(projection);
        self.extensions.projected = next.as_ref().map(|_| buffer);
        if self
            .decorations
            .get(&buffer)
            .and_then(|d| d.plugin.as_ref())
            != next.as_ref()
        {
            self.decorations.entry(buffer).or_default().plugin = next;
            self.bump();
        }
    }

    pub(crate) fn block_panel(
        &self,
        buffer: BufferId,
        plugin: &str,
        id: &str,
    ) -> Option<&UiDocument> {
        let (active, revision) = self.source_revision()?;
        if active != buffer || self.ws.active_buffer_id() != buffer {
            return None;
        }
        current_view(self.plugins.plugin(plugin)?, buffer, revision)?
            .blocks
            .iter()
            .find(|b| b.id == id)
            .map(|b| &b.panel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{controller::ControllerOptions, test_dir};
    use zeile_core::{CommandId, LanguageId};
    use zeile_display::{Projection, RowKind, RowSpec};
    use zeile_ui_rune::{EditorHost, UiCommand};

    fn row(c: &Controller, line: usize) -> RowSpec {
        let pane = c.ws.active_pane();
        let fallback = Default::default();
        let p = Projection::new(
            c.ws.active_buffer().unwrap(),
            pane.projection,
            &pane.selections,
            &[],
            c.decorations(pane.buffer_id).unwrap_or(&fallback),
            None,
        );
        p.row_spec(p.source_line_to_row(line))
    }

    #[test]
    fn pulse_projects_edits_and_reveals_original_source() {
        let mut c = Controller::new(ControllerOptions::isolated(test_dir("pulse-edit")));
        c.apply_scene("pulse");
        let buffer = c.ws.active_buffer_id();
        assert_eq!(c.language_name(buffer), Some("Pulse"));
        assert!(
            matches!(
                row(&c, 3).kind,
                RowKind::Island(IslandKind::PluginBlock { .. })
            ),
            "{:?}",
            c.ws.status()
        );
        let before = c.text_doc(buffer).unwrap().text().to_string();
        let button = c
            .source_panel(buffer, "pulse", "habit-3")
            .unwrap()
            .nodes
            .iter()
            .find(|n| n.text.contains("Mon"))
            .unwrap()
            .action
            .clone()
            .unwrap();
        c.plugin_action("pulse", button);
        assert_eq!(
            c.text_doc(buffer).unwrap().text().to_string(),
            before.replacen("1110100", "0110100", 1)
        );
        c.poll_extensions();
        assert!(row(&c, 3).is_island(), "a click keeps the tracker visible");
        let monday = &c
            .source_panel(buffer, "pulse", "habit-3")
            .unwrap()
            .nodes
            .iter()
            .find(|n| n.text.contains("Mon"))
            .unwrap();
        assert!(!monday.active);
        c.run_command(CommandId::Undo);
        c.poll_extensions();
        assert_eq!(c.text_doc(buffer).unwrap().text().to_string(), before);
        c.goto(3, 0);
        let source = row(&c, 3);
        assert_eq!(source.text, "track 1110100  Morning pages");
        assert!(source.runs.iter().any(|r| r.face == DisplayFace::Keyword));
        c.goto(0, 0);
        c.command(UiCommand::ToggleProjection);
        assert_eq!(row(&c, 3).text, source.text);
        c.command(UiCommand::ToggleProjection);
        assert!(row(&c, 3).is_island());
        c.plugins.unload("pulse");
        c.poll_extensions();
        assert_eq!(row(&c, 3).text, source.text);
        assert_eq!(c.language_name(buffer), None);
    }

    #[test]
    fn format_is_explicit_scoped_to_the_file_and_undoable() {
        let dir = test_dir("pulse-format");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        let input = "week 1\r\ntrack   1110100    Café  \r\ntrack 0000010 Test\r\n";
        let id = c.open_text(&dir.join("tasks.pulse"), input, LanguageId::Plain);
        c.plugins
            .load_from_source(
                "pulse",
                include_str!("../../../examples/pulse/src/pulse.mr"),
            )
            .unwrap();
        c.poll_extensions();
        assert_eq!(c.language_name(id), None);
        assert!(!row(&c, 1).is_island());
        c.plugins.approve_plugin("pulse").unwrap();
        c.poll_extensions();
        assert!(row(&c, 1).is_island());
        assert_eq!(c.text_doc(id).unwrap().text().to_string(), input);
        c.run_command(CommandId::FormatBuffer);
        assert_eq!(
            c.text_doc(id).unwrap().text().to_string(),
            "week 1\r\ntrack 1110100  Café\r\ntrack 0000010  Test\r\n",
            "{:?}",
            c.ws.status()
        );
        c.run_command(CommandId::Undo);
        assert_eq!(c.text_doc(id).unwrap().text().to_string(), input);
        let other = c.open_text(&dir.join("tasks.txt"), input, LanguageId::Plain);
        c.poll_extensions();
        assert_eq!(c.language_name(other), None);
        assert!(!row(&c, 1).is_island());
        assert!(!c.format_with_plugin());
        c.run_plugin_command("pulse", "format");
        c.dispatch_plugin_action("pulse", zeile_protocol::Action::new("format"));
        assert_eq!(c.text_doc(other).unwrap().text().to_string(), input);
        let mut entries = Vec::new();
        c.extend_palette(&mut entries);
        assert!(
            entries
                .iter()
                .all(|(_, label)| !label.starts_with("pulse ·"))
        );
        assert!(c.decorations(id).is_none_or(|d| d.plugin.is_none()));
    }

    #[test]
    fn pulse_goal_survives_a_restart_and_stays_out_of_the_file() {
        let dir = test_dir("pulse-memory");
        let open = || {
            let mut c = Controller::new(ControllerOptions {
                session_path: Some(dir.join("session.json")),
                ..ControllerOptions::isolated(&dir)
            });
            c.open_scratch(
                "week.pulse",
                "week 1\ntrack 1110100  Morning pages",
                LanguageId::Plain,
            );
            c.plugins
                .load_from_source(
                    "pulse",
                    include_str!("../../../examples/pulse/src/pulse.mr"),
                )
                .unwrap();
            c.plugins.approve_plugin("pulse").unwrap();
            c.poll_extensions();
            c
        };
        let goal = |c: &Controller| {
            c.source_panel(c.ws.active_buffer_id(), "pulse", "habit-1")
                .unwrap()
                .nodes
                .iter()
                .find(|n| n.id.ends_with(".goal"))
                .unwrap()
                .max
        };
        let mut c = open();
        assert_eq!(goal(&c), 4);
        c.dispatch_plugin_action("pulse", zeile_protocol::Action::new("goal").with_text("6"));
        c.poll_extensions();
        assert_eq!(goal(&c), 6);
        assert!(!c.ws.active_document().unwrap().is_modified());
        drop(c);
        assert_eq!(goal(&open()), 6);
    }
}
