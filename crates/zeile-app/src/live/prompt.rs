//! What a permission prompt says about something an agent made, in the person's words.
//!
//! The person did not install a live module or read its source, so its prompt names who
//! asks, what for, and what a yes means. No letter answers it: an agent decides when it
//! appears, and whoever is typing then must not approve anything.

use zeile_plugin_host::ApprovalRequest;
use zeile_protocol::live::LivePlace;
use zeile_protocol::{CapabilityKind, CapabilitySummary, capability_of};
use zeile_ui_rune::CapabilityAsk;

use super::side_of;
use super::work::bare;
use crate::controller::Controller;

/// A capability after "wants to".
const fn wish(kind: CapabilityKind) -> &'static str {
    match kind {
        CapabilityKind::ReadBuffer => "read the open file",
        CapabilityKind::ReadWorkspaceMetadata => "read file names, Git status and problems",
        CapabilityKind::ReadTerminal => "read your terminal",
        CapabilityKind::ReadAgent => "read what your agents do",
        CapabilityKind::ReadStats => "read your usage statistics",
        CapabilityKind::ReadForge => "read pull and merge requests",
        CapabilityKind::ReadStorage => "read what it saved",
        CapabilityKind::Navigate => "move around the editor",
        CapabilityKind::EditBuffer => "change your text",
        CapabilityKind::GitMutate => "change your Git repository",
        CapabilityKind::WriteForge => "change pull and merge requests",
        CapabilityKind::WriteStorage => "save its own data",
        CapabilityKind::AsyncWork => "run work in the background",
        CapabilityKind::Terminal => "run commands in a terminal",
        CapabilityKind::Projects => "switch to another project",
        CapabilityKind::Agent => "control your agents",
        CapabilityKind::ManagePlugins => "install and remove plugins",
        CapabilityKind::SignalPlugins => "send signals to other plugins",
        CapabilityKind::ReadWorkspaceFiles => "read other files in the project",
        CapabilityKind::FetchWeb => "go online",
    }
}

/// `todos panel`, or `lines item` for what sits in a bar or in the text.
fn thing(module: &str, place: &LivePlace) -> String {
    let panel = side_of(place).is_some() || matches!(place, LivePlace::Replace(_));
    format!(
        "{} {}",
        bare(module).replace('_', " "),
        if panel { "panel" } else { "item" }
    )
}

/// Everything `asks` reaches, one plain line each.
fn reaches(asks: &CapabilitySummary) -> Vec<String> {
    CapabilityKind::ALL
        .into_iter()
        .flat_map(|kind| {
            let externs = asks.externs.iter().filter_map(|name| capability_of(name));
            externs.filter(move |c| c.kind == kind)
        })
        .map(|c| {
            let mut words = c.description.chars();
            let first = words.next().map(|c| c.to_ascii_uppercase());
            first.into_iter().chain(words).collect()
        })
        .collect()
}

const fn may(lines: &[String]) -> &'static str {
    if lines.is_empty() {
        "It reads and changes nothing in the editor."
    } else {
        "From then on it may:"
    }
}

impl Controller {
    /// How to ask about `request` when an agent wrote it: a live module, or the copy of
    /// one the person keeps. The lines say exactly what a yes allows.
    pub(crate) fn live_ask(
        &self,
        request: &ApprovalRequest,
    ) -> Option<(CapabilityAsk, Vec<String>)> {
        let offered = self.plugins.has_offer(&request.name);
        // Replacing something means all of it, not only what is new.
        let mut lines = reaches(if offered {
            &request.capabilities
        } else {
            &request.added
        });
        if !request.shared_modules.is_empty() {
            lines.push(format!("Uses {}", request.shared_modules.join(", ")));
        }
        let kept = self.live.keeping.get(&request.name);
        if let Some(kept) = kept.filter(|kept| kept.replaces()) {
            if !offered {
                return None;
            }
            let ask = CapabilityAsk {
                title: format!(
                    "Replace the {} you kept?",
                    thing(&request.name, &kept.place)
                ),
                detail: format!(
                    "The live version takes its place, also next time. {}",
                    may(&lines)
                ),
                yes: "Replace".into(),
                ..CapabilityAsk::default()
            };
            return Some((ask, lines));
        }
        if let Some(kept) = kept {
            let thing = thing(&kept.live, &kept.place);
            let ask = CapabilityAsk {
                title: format!("Keep the {thing}?"),
                detail: format!(
                    "Zeile installs it, so it is there next time. {}",
                    may(&lines)
                ),
                yes: "Keep".into(),
                ..CapabilityAsk::default()
            };
            return Some((ask, lines));
        }
        let live = self.plugins.plugin(&request.name)?.live()?;
        let mut client = self.live.sessions.client(&live.session);
        if client.is_empty() {
            client = "An agent".into();
        }
        let thing = thing(&request.name, &live.place);
        let mut kinds = request.added.kinds.iter();
        let more = match (kinds.next(), kinds.next()) {
            (Some(only), None) => wish(*only),
            _ => "do more",
        };
        let (title, why) = if self.head_is_yours(&request.name) {
            let title = format!("Let the {thing} {more}?");
            (title, "The code you saved needs this. ")
        } else {
            (format!("{client} wants its {thing} to {more}"), "")
        };
        let ask = CapabilityAsk {
            title,
            detail: format!("{why}Your yes holds until you remove it. It may then:"),
            yes: "Allow".into(),
            ..CapabilityAsk::default()
        };
        Some((ask, lines))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_it_reaches_is_said_in_plain_words() {
        let asks = CapabilitySummary::from_reaches(["editor.git_commit", "editor.propose_edit"]);
        let lines = reaches(&asks);
        assert_eq!(lines.len(), 2);
        for line in lines {
            assert!(line.starts_with(char::is_uppercase), "{line}");
            assert!(!line.contains("editor."), "{line}");
        }
        assert_eq!(thing("live_my_todos", &LivePlace::Right), "my todos panel");
        assert_eq!(thing("live_lines", &LivePlace::Surfaces), "lines item");
    }
}
