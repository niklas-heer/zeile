//! Morrow source views decorate the existing document. They own no text, cursor,
//! undo state, native callbacks or file handles.
//!
//! Language tools (completions, diagnostics, symbols) follow the same rules: they apply
//! only to the active source buffer at the exact revision the plugin saw, and vanish the
//! moment the text moves on.
use std::collections::BTreeMap;

use zeile_core::{BufferId, LineIdx, Revision, TreeSitterEdit};
use zeile_display::{
    DiagSeverity, DisplayFace, InlineDiagnostic, IslandKind, PluginProjection, follow_diagnostics,
};
use zeile_plugin_host::LoadedPlugin;
use zeile_protocol::{
    CompletionItem, Extensions, Language, LanguageTools, MAX_COMPLETIONS, SourceView, SymbolInfo,
    UiDocument,
};

use crate::{controller::Controller, convert, plugins::Part};

/// The live plugin output, only if it is fresh and describes `buffer` at `revision`.
fn fresh_view(plugin: &LoadedPlugin) -> Option<&zeile_protocol::PluginView> {
    if !plugin.is_runnable() || plugin.view_dirty || plugin.last_error.is_some() {
        return None;
    }
    plugin.view.as_ref()
}

fn at(buffer_id: i64, revision_id: i64, buffer: BufferId, revision: Revision) -> bool {
    u64::try_from(buffer_id) == Ok(buffer.0) && u64::try_from(revision_id) == Ok(revision.0)
}

fn current_view(
    plugin: &LoadedPlugin,
    buffer: BufferId,
    revision: Revision,
) -> Option<&SourceView> {
    let source = fresh_view(plugin)?.source.as_ref()?;
    at(source.buffer_id, source.revision, buffer, revision).then_some(source)
}

fn current_tools(
    plugin: &LoadedPlugin,
    buffer: BufferId,
    revision: Revision,
) -> Option<&LanguageTools> {
    let tools = fresh_view(plugin)?.language_tools.as_ref()?;
    at(tools.buffer_id, tools.revision, buffer, revision).then_some(tools)
}

/// A live plugin decorates any document; a language plugin only the files it owns.
fn decorates(spec: &Extensions, plugin: &str, owner: Option<&str>) -> bool {
    match spec.language {
        Some(_) => owner == Some(plugin),
        None => spec.live,
    }
}

fn severity(name: &str) -> DiagSeverity {
    match name {
        "warning" => DiagSeverity::Warning,
        "info" => DiagSeverity::Info,
        "hint" => DiagSeverity::Hint,
        _ => DiagSeverity::Error,
    }
}

/// Plugin language tools projected onto one buffer revision. The diagnostics are the
/// exact items merged into that buffer's inline diagnostics, so they can be taken out
/// again without touching LSP or authoring results.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct ToolProjection {
    buffer: Option<BufferId>,
    revision: Revision,
    completions: Vec<CompletionItem>,
    diagnostics: BTreeMap<usize, Vec<InlineDiagnostic>>,
    symbols: Vec<SymbolInfo>,
}

impl Controller {
    /// Resolve conflicts in stable plugin-name order. A format gesture is never
    /// broadcast to multiple tools. A live module only serves files no installed plugin
    /// does: it must not take the person's formatter away.
    pub(crate) fn language_provider(&self, buffer: BufferId) -> Option<(&str, &Language)> {
        let doc = self.text_doc(buffer)?;
        let name = doc.title();
        let ext = std::path::Path::new(&name).extension()?.to_str()?;
        let from = |live: bool| {
            self.plugins
                .active_plugins()
                .filter(move |p| p.live().is_some() == live)
                .find_map(|p| {
                    let language = p.module.as_ref()?.extensions.language.as_ref()?;
                    language
                        .extensions
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(ext))
                        .then_some((p.name.as_str(), language))
                })
        };
        from(false).or_else(|| from(true))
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
        self.publish_language_tools();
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
            if !decorates(spec, &p.name, owner) {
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

    /// Collect fresh language tools for the active source buffer and swap them into the
    /// editor: inline diagnostics, the symbol fallback, and completion candidates.
    fn publish_language_tools(&mut self) {
        let mut next = ToolProjection::default();
        if let Some((buffer, revision)) = self.source_revision()
            && let Some(doc) = self.text_doc(buffer)
        {
            let text = doc.text();
            let count = text.line_count();
            let owner = self.language_provider(buffer).map(|(name, _)| name);
            next.buffer = Some(buffer);
            next.revision = revision;
            for p in self.plugins.active_plugins() {
                let Some(spec) = p.module.as_ref().map(|m| &m.extensions) else {
                    continue;
                };
                if !decorates(spec, &p.name, owner) {
                    continue;
                }
                let Some(tools) = current_tools(p, buffer, revision) else {
                    continue;
                };
                for item in &tools.completions {
                    if next.completions.len() < MAX_COMPLETIONS && !next.completions.contains(item)
                    {
                        next.completions.push(item.clone());
                    }
                }
                for d in tools.diagnostics.iter().filter(|d| d.line < count) {
                    let row = text.line_text_without_newline(LineIdx(d.line));
                    let start = row.floor_char_boundary(d.start.min(row.len()));
                    let end = usize::try_from(d.end)
                        .map_or(row.len(), |end| row.ceil_char_boundary(end.min(row.len())))
                        .max(start);
                    next.diagnostics
                        .entry(d.line)
                        .or_default()
                        .push(InlineDiagnostic {
                            start,
                            end,
                            severity: severity(&d.severity),
                            message: format!("{} · {}", p.name, d.message),
                        });
                }
                if next.symbols.is_empty() {
                    next.symbols = tools
                        .symbols
                        .iter()
                        .filter(|s| s.line < count)
                        .cloned()
                        .collect();
                }
            }
            if next.completions.is_empty() && next.diagnostics.is_empty() && next.symbols.is_empty()
            {
                next = ToolProjection::default();
            }
        }
        if next == self.extensions.tools {
            return;
        }
        let old = std::mem::replace(&mut self.extensions.tools, next);
        if old.diagnostics != self.extensions.tools.diagnostics
            || old.buffer != self.extensions.tools.buffer
        {
            if let Some(id) = old.buffer
                && let Some(deco) = self.decorations.get_mut(&id)
            {
                for (line, items) in &old.diagnostics {
                    if let Some(shown) = deco.diagnostics_by_line.get_mut(line) {
                        for item in items {
                            if let Some(i) = shown.iter().position(|d| d == item) {
                                shown.remove(i);
                            }
                        }
                        if shown.is_empty() {
                            deco.diagnostics_by_line.remove(line);
                        }
                    }
                }
            }
            if let Some(id) = self.extensions.tools.buffer {
                self.merge_plugin_diagnostics(id);
            }
            self.bump();
        }
        if old.symbols != self.extensions.tools.symbols
            || (!old.symbols.is_empty() && old.buffer != self.extensions.tools.buffer)
        {
            self.part_changed(Part::Symbols);
            self.refresh_plugin("outline");
            self.bump();
        }
    }

    /// The plugin diagnostics on screen moved with the text of `buffer`. Their copy here has to
    /// say where they are now, or they could not be taken away.
    pub(crate) fn follow_plugin_diagnostics(&mut self, buffer: BufferId, edits: &[TreeSitterEdit]) {
        let tools = &mut self.extensions.tools;
        if tools.buffer == Some(buffer) {
            follow_diagnostics(&mut tools.diagnostics, edits);
        }
    }

    /// Add the current plugin diagnostics for `buffer` to its inline diagnostics. Call
    /// after anything that replaces those wholesale, such as a language server publish.
    pub(crate) fn merge_plugin_diagnostics(&mut self, buffer: BufferId) {
        let tools = &self.extensions.tools;
        if tools.buffer != Some(buffer) || tools.diagnostics.is_empty() {
            return;
        }
        let shown = &mut self
            .decorations
            .entry(buffer)
            .or_default()
            .diagnostics_by_line;
        for (line, items) in &tools.diagnostics {
            shown
                .entry(*line)
                .or_default()
                .extend(items.iter().cloned());
        }
    }

    /// Outline symbols for `buffer`: the host's own, or else a plugin's for this revision.
    pub(crate) fn buffer_symbols(&self, buffer: BufferId) -> &[SymbolInfo] {
        match self.symbols.get(&buffer) {
            Some(own) if !own.is_empty() => own,
            _ => self
                .fresh_tools(buffer)
                .map_or(&[][..], |t| t.symbols.as_slice()),
        }
    }

    fn fresh_tools(&self, buffer: BufferId) -> Option<&ToolProjection> {
        let tools = &self.extensions.tools;
        (tools.buffer == Some(buffer) && self.text_doc(buffer)?.revision() == tools.revision)
            .then_some(tools)
    }

    /// Plugin completion candidates for `buffer` that extend `prefix`, in plugin order.
    /// Empty when the buffer moved past the revision the plugin saw.
    pub(crate) fn plugin_completions(&self, buffer: BufferId, prefix: &str) -> Vec<CompletionItem> {
        let Some(tools) = self.fresh_tools(buffer) else {
            return Vec::new();
        };
        let lower = prefix.to_ascii_lowercase();
        tools
            .completions
            .iter()
            .filter(|c| {
                c.label.to_ascii_lowercase().starts_with(&lower) && c.insert_text() != prefix
            })
            .cloned()
            .collect()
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
    fn plugin_language_tools_complete_check_and_outline_the_current_revision() {
        use zeile_core::{KeyInput, LogicalKey};
        use zeile_display::DiagSeverity;
        use zeile_ui_rune::UiOverlay;

        let dir = test_dir("language-tools");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        let id = c.open_text(
            &dir.join("trip.pack"),
            include_str!("../../../examples/language_tools/trip.pack"),
            LanguageId::Plain,
        );
        c.plugins
            .load_from_source(
                "language_tools",
                include_str!("../../../examples/language_tools/src/language_tools.mr"),
            )
            .unwrap();
        c.poll_extensions();
        assert!(c.buffer_symbols(id).is_empty(), "nothing before approval");
        c.plugins.approve_plugin("language_tools").unwrap();
        c.poll_extensions();
        assert_eq!(c.language_name(id), Some("Packing list"));

        let diagnostics = |c: &Controller| -> Vec<(usize, usize, usize, DiagSeverity)> {
            c.decorations(id)
                .map(|d| {
                    d.diagnostics_by_line
                        .iter()
                        .flat_map(|(l, ds)| ds.iter().map(|d| (*l, d.start, d.end, d.severity)))
                        .collect()
                })
                .unwrap_or_default()
        };
        assert_eq!(
            diagnostics(&c),
            [
                (3, 0, 4, DiagSeverity::Error),
                (7, 5, 8, DiagSeverity::Error)
            ]
        );
        assert!(
            c.decorations(id).unwrap().diagnostics_by_line[&3][0]
                .message
                .starts_with("language_tools · Unknown keyword `itme`")
        );
        // A language server publish keeps the plugin's findings.
        c.set_diagnostics(dir.join("trip.pack"), Vec::new());
        assert_eq!(diagnostics(&c).len(), 2);
        // They move with the text, and the plugin's next answer takes the place of these.
        c.goto(0, 0);
        for key in "Ox".chars().map(KeyInput::char) {
            c.handle_key(key);
        }
        c.handle_key(KeyInput::new(LogicalKey::Escape));
        c.sync();
        assert_eq!(
            diagnostics(&c).iter().map(|d| d.0).collect::<Vec<_>>(),
            [4, 8]
        );
        c.poll_extensions();
        let lines = |c: &Controller| diagnostics(c).iter().map(|d| d.0).collect::<Vec<_>>();
        assert!(
            [4, 8]
                .iter()
                .all(|line| lines(&c).iter().filter(|l| *l == line).count() == 1)
        );
        c.handle_key(KeyInput::char('u'));
        c.poll_extensions();
        assert_eq!(lines(&c), [3, 7]);

        let names = |c: &Controller| {
            c.buffer_symbols(id)
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&c), ["Clothes", "Tech"]);
        c.goto(6, 0);
        assert_eq!(c.active_symbol(), "Tech");

        // Complete an item name already on the list.
        c.goto(8, 0);
        for key in "oitem 1 ra".chars().map(KeyInput::char) {
            c.handle_key(key);
        }
        c.poll_extensions();
        c.run_command(CommandId::TriggerCompletion);
        let Some(UiOverlay::Completion(menu)) = c.overlay() else {
            panic!("expected plugin completions, got {:?}", c.ws.status());
        };
        assert_eq!(menu.rows[0].label, "rain jacket");
        c.handle_key(KeyInput::new(LogicalKey::Enter));
        let text = c.text_doc(id).unwrap().text().to_string();
        assert!(text.ends_with("last\nitem 1 rain jacket\n"), "{text:?}");

        // Results for an older revision never apply.
        c.handle_key(KeyInput::char('x'));
        assert!(c.plugin_completions(id, "").is_empty());
        assert!(c.buffer_symbols(id).is_empty());
        c.poll_extensions();
        assert_eq!(names(&c), ["Clothes", "Tech"]);
        assert!(!c.plugin_completions(id, "").is_empty());

        // Unloading the plugin clears everything it contributed.
        c.plugins.unload("language_tools");
        c.poll_extensions();
        assert!(diagnostics(&c).is_empty());
        assert!(c.buffer_symbols(id).is_empty());
        assert!(c.plugin_completions(id, "").is_empty());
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
