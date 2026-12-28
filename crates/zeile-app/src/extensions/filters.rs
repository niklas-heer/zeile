//! A typing filter is an explicit choice for one buffer and one plugin build.
//! It runs after key resolution, never on a prompt, shortcut, or pasted text.
use super::{BufferId, Controller, KeyInput, Severity};
use zeile_core::KeyStep;
use zeile_plugin_host::playground::TypingFilter;

pub(super) struct InputFilter {
    pub(super) owner: String,
    generation: u64,
    hash: String,
    buffer: BufferId,
    runner: TypingFilter,
}

impl Controller {
    pub(crate) fn set_input_filter(&mut self, name: &str) {
        if name == "off" {
            self.extensions.filter = None;
            self.status(Severity::Info, "Typing filter off");
        } else if !self.may_take_typing() {
            return;
        } else if let Some(plugin) = self.plugins.plugin(name)
            && self.ws.active_document().is_some()
            && let Some(mut runner) = TypingFilter::new(plugin)
            && runner.apply(plugin, "a").is_some()
        {
            self.extensions.filter = Some(InputFilter {
                runner,
                owner: name.to_owned(),
                buffer: self.ws.active_buffer_id(),
                generation: plugin.generation,
                hash: plugin.sha256.clone(),
            });
            self.status(
                Severity::Info,
                format!("Typing filter {name} · :input-filter off to stop"),
            );
        } else {
            self.status(
                Severity::Warning,
                "Choose an approved editing plugin with a pure filter_insert function",
            );
            return;
        }
        self.publish_surfaces();
    }

    pub(crate) fn expire_input_filter(&mut self) {
        if let Some(f) = &self.extensions.filter
            && (self.ws.active_buffer_id() != f.buffer
                || self.plugins.plugin(&f.owner).is_none_or(|p| {
                    !p.is_runnable()
                        || p.has_pending_reload()
                        || p.generation != f.generation
                        || p.sha256 != f.hash
                }))
        {
            self.extensions.filter = None;
            self.publish_surfaces();
        }
    }

    fn filter_failed(&mut self) {
        self.extensions.filter = None;
        self.publish_surfaces();
        self.status(
            Severity::Warning,
            "Typing filter stopped. Original text kept.",
        );
    }

    /// What `key` means now. Text it types is in the buffer already.
    pub(crate) fn filtered_key(&mut self, key: KeyInput) -> KeyStep {
        self.expire_input_filter();
        let Some((runner, plugin)) = self
            .extensions
            .filter
            .as_mut()
            .and_then(|f| Some((&mut f.runner, self.plugins.plugin(&f.owner)?)))
        else {
            return self.ws.resolve_key(key, std::convert::identity);
        };
        let mut failed = false;
        let step = self.ws.resolve_key(key, |text| {
            runner.apply(plugin, &text).unwrap_or_else(|| {
                failed = true;
                text
            })
        });
        if failed {
            self.filter_failed();
        }
        step
    }

    pub(crate) fn filtered_commit(&mut self, text: &str) -> String {
        self.expire_input_filter();
        if let Some((runner, plugin)) = self
            .extensions
            .filter
            .as_mut()
            .and_then(|f| Some((&mut f.runner, self.plugins.plugin(&f.owner)?)))
        {
            if let Some(result) = runner.apply(plugin, text) {
                return result;
            }
            self.filter_failed();
        }
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{controller::ControllerOptions, test_dir};
    use zeile_core::{LanguageId, LogicalKey};
    use zeile_ui_rune::EditorHost;

    #[test]
    fn workshop_typing_filter_follows_insert_mode_undo_and_buffer_lifetime() {
        let root = test_dir("typing-filter");
        let mut c = Controller::new(ControllerOptions::isolated(&root));
        c.open_text(&root.join("file.rs"), "", LanguageId::Rust);
        c.app_command("input-filter editing");
        assert!(c.extensions.filter.is_some());
        c.handle_key(KeyInput::char('i'));
        c.handle_key(KeyInput::char('“'));
        c.ime_commit("café”");
        c.handle_key(KeyInput::new(LogicalKey::Escape));
        assert_eq!(
            c.ws.active_document().unwrap().text().to_string(),
            "\"café\""
        );
        c.handle_key(KeyInput::char('u'));
        assert_eq!(c.ws.active_document().unwrap().text().to_string(), "");
        c.open_text(&root.join("next.rs"), "", LanguageId::Rust);
        c.sync();
        assert!(c.extensions.filter.is_none());
        c.app_command("input-filter buffers");
        assert!(c.extensions.filter.is_none());
        c.app_command("input-filter editing");
        assert_eq!(c.filtered_commit(&"a".repeat(4097)), "a".repeat(4097));
        assert!(c.extensions.filter.is_none());
    }
}
